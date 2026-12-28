//! Lecteur de fichiers de plugin Bethesda (`.esm` / `.esp`), format TES4 tel qu'utilisé par
//! Fallout 3 et Fallout New Vegas.
//!
//! Un `.esm` est une suite de *records* de 24 octets d'en-tête + données, regroupés dans des
//! *GRUP* imbriqués. On parcourt le tout en une passe, en ne décodant que ce qui sert au rendu :
//! les objets de base et leur modèle, les références qui les placent dans le monde, et les
//! blocs de terrain.
//!
//! # Différences avec la version précédente
//!
//! - **Le fichier est mappé en mémoire** au lieu d'être lu par `read_exact` record par record.
//!   Sur `FalloutNV.esm` (246 Mo, ~500 000 records) ça supprime des centaines de milliers
//!   d'appels système.
//! - **Tous les types d'objets ayant un modèle sont indexés**, pas seulement les `STAT`. Avant,
//!   toute référence pointant sur une porte, un conteneur, un meuble, un arbre ou un objet
//!   ramassable était silencieusement jetée — l'essentiel du décor d'une ville.
//! - **Le worldspace est suivi** : les références de la Mojave, de Zion et du Big MT partagent
//!   le même repère de coordonnées locales. Sans distinction, elles se superposent.
//! - **Aucun filtre géographique codé en dur** : le découpage de la zone à charger appartient à
//!   l'appelant (`render::world`), pas au parseur.

use std::collections::{HashMap, HashSet};
use std::io::Read;
#[cfg(test)]
use std::{io, path::Path};
use std::sync::Arc;

pub mod ammo;
pub mod auras;
pub mod combat_style;
pub mod casino;
pub mod commute;
pub mod cover;
pub mod dialogue;
pub mod challenges;
pub mod durability;
pub mod explosion;
pub mod gestures;
pub mod image;
pub mod impact;
pub mod laid;
pub mod load_order;
pub mod magic;
pub mod map;
pub mod radiation;
pub mod radio;
pub mod recipes;
pub mod soundscape;
pub mod stage;
pub mod stores;
pub mod summon;
pub mod wreck;
pub mod renewal;
pub mod terminal;
mod terrain;
pub mod cameras;
pub mod trade;
pub mod vats;
pub mod vistas;
pub mod water;

pub use dialogue::{Condition, Info, Topic};
pub use load_order::LoadOrder;
pub use stores::{Lock, Stores};
pub use terrain::{LandBounds, TerrainRegion};

use flate2::read::{DeflateDecoder, ZlibDecoder};

use super::nif::swaps::{self, Swap};

/// Bit du champ `flags` d'un record : les données sont compressées en zlib.
const FLAG_COMPRESSED: u32 = 0x0004_0000;

/// Bit « visible de loin » de l'en-tête d'un record.
///
/// C'est la case que coche le concepteur pour qu'un objet figure dans les blocs de LOD pré-cuits
/// du jeu. Elle désigne donc exactement l'ensemble des objets qui ont une silhouette lointaine —
/// une information qu'aucun autre champ ne donne, et sans laquelle on ne peut pas savoir lesquels
/// ont le droit de s'effacer avec la distance.
const FLAG_VISIBLE_WHEN_DISTANT: u32 = 0x0000_8000;

/// Taille de l'en-tête d'un record ou d'un GRUP (identique pour les deux en TES4/FO3/FNV).
const HEADER_SIZE: usize = 24;

/// Côté d'une cellule extérieure, en unités du moteur.
pub const CELL_SIZE: f32 = 4096.0;

/// Nombre de points de hauteur par côté d'une cellule de terrain.
pub const LAND_GRID: usize = 33;

/// Nombre de points par côté d'un quadrant. Les quadrants partagent leur rangée de bord, d'où
/// `33 / 2 + 1` et non `33 / 2`.
pub const QUADRANT_GRID: usize = LAND_GRID / 2 + 1;

// Types de GRUP dont on a besoin (cf. la spec TES4).
/// Groupe de premier niveau : tous les records d'une même signature.
const GRUP_TOP: i32 = 0;
const GRUP_WORLD_CHILDREN: i32 = 1;
const GRUP_INTERIOR_CELL_BLOCK: i32 = 2;
const GRUP_INTERIOR_CELL_SUB_BLOCK: i32 = 3;
const GRUP_TOPIC_CHILDREN: i32 = 7;

/// Un objet de base plaçable : tout record qui porte un sous-record `MODL`.
#[derive(Debug, Clone)]
pub struct BaseObject {
    /// Signature du record (`STAT`, `DOOR`, `CONT`, `TREE`...), utile pour filtrer ou déboguer.
    pub kind: [u8; 4],
    /// Chemin du modèle, relatif au dossier `Meshes\`.
    pub model: String,
    /// L'objet figure dans les blocs de LOD pré-cuits (cf. `FLAG_VISIBLE_WHEN_DISTANT`).
    pub visible_when_distant: bool,
}

impl BaseObject {
    pub fn kind_str(&self) -> &str {
        std::str::from_utf8(&self.kind).unwrap_or("????")
    }
}

/// Un arbre SpeedTree (`TREE` dont le modèle est un `.spt`).
#[derive(Debug, Clone, PartialEq)]
pub struct Tree {
    /// Largeur et hauteur de sa silhouette (`BNAM`).
    pub size: [f32; 2],
    /// Image de ses rameaux (`ICON`), dans `textures\trees\leaves`.
    pub leaves: Option<String>,
    /// Part de lumière que perdent les feuilles au cœur de l'arbre (`CNAM`, cinquième valeur).
    pub dimming: f32,
}

/// Largeur et hauteur du panneau. La sphère qui l'englobe doit rester calculable.
fn tree_size(body: &[u8]) -> Option<[f32; 2]> {
    let data = subrecord(body, b"BNAM")?;
    if data.len() != 8 {
        return None;
    }
    let (w, h) = (f32_at(data, 0), f32_at(data, 4));
    (w > 0. && h > 0. && (w * w + h * h).is_finite()).then_some([w, h])
}

/// Le milieu de la boîte d'un modèle (`OBND`), s'il en a une à la taille d'une porte. Certaines
/// sont nulles, et celle d'un champ de force fait mille unités de large.
fn door_centre(body: &[u8]) -> Option<[f32; 3]> {
    let bounds = subrecord(body, b"OBND")?;
    let side = |i: usize| Some(f32::from(i16::from_le_bytes([*bounds.get(2 * i)?, *bounds.get(2 * i + 1)?])));
    let (mut centre, mut widest) = ([0.0; 3], 0.0f32);
    for (axis, middle) in centre.iter_mut().enumerate() {
        let (low, high) = (side(axis)?, side(axis + 3)?);
        *middle = (low + high) * 0.5;
        widest = widest.max(high - low);
    }
    (1.0..=600.0).contains(&widest).then_some(centre)
}

/// La boîte d'une porte trop large pour la sphère qu'on vise d'ordinaire : les grilles de Freeside
/// et du Strip, les battants doubles, le pan de la tente de Caesar.
///
/// La grille d'égout aussi, dont la boîte est un puits de 199 unités sous la plaque : le milieu en
/// est hors de portée, même à la verticale. C'est l'entrée de Dead Money, posée deux fois en tout.
fn wide_door(body: &[u8]) -> Option<[[f32; 3]; 2]> {
    const WIDE: f32 = 200.0;
    const DEEP: f32 = 150.0;
    let bounds = subrecord(body, b"OBND").filter(|b| b.len() >= 12)?;
    let corner = |at: usize| std::array::from_fn(|i| f32::from(i16::from_le_bytes([bounds[at + 2 * i], bounds[at + 2 * i + 1]])));
    let (low, high): ([f32; 3], [f32; 3]) = (corner(0), corner(6));
    let shaft = high[2] <= 0.0 && high[2] - low[2] > DEEP;
    (shaft || (0..2).any(|axis| high[axis] - low[axis] > WIDE)).then_some([low, high])
}

/// Une instance d'objet placée dans le monde (`REFR`).
///
/// Les champs reflètent ce que porte le format, pas seulement ce que le renderer consomme
/// aujourd'hui : `form_id` et `cell` serviront au streaming par cellule et à l'identification
/// des références (portes liées, objets scriptés).
#[allow(dead_code)]
#[derive(Debug, Clone, Default)]
pub struct Reference {
    pub form_id: u32,
    /// FormID de l'objet de base à instancier (sous-record `NAME`).
    pub base_id: u32,
    pub position: [f32; 3],
    /// Rotation en radians, dans l'ordre X, Y, Z.
    pub rotation: [f32; 3],
    /// Facteur d'échelle (`XSCL`), 1.0 par défaut.
    pub scale: f32,
    /// FormID du worldspace conteneur, ou 0 pour un intérieur.
    pub worldspace: u32,
    /// Coordonnées de la cellule extérieure conteneuse, si connue.
    pub cell: Option<(i32, i32)>,
    /// FormID de la `CELL` qui la contient, extérieure comme intérieure.
    ///
    /// C'est ce qui distingue deux intérieurs qui se superposent : les 388 cellules closes du jeu
    /// partagent un même repère et s'y chevauchent allègrement — le Prospector Saloon et l'usine de
    /// Sunset Sarsaparilla occupent tous deux les environs de Z = 3 500. Sans ce champ, rien ne
    /// dirait laquelle des deux une position désigne.
    pub cell_form: u32,
    /// `true` si la référence est marquée « initialement désactivée » (`XESP`/flag 0x800).
    pub initially_disabled: bool,
    /// Référence liée (`XLKR`), ou 0.
    ///
    /// C'est par ce fil que passent les routes de patrouille : le personnage est lié à un premier
    /// marqueur, qui est lié au suivant, et ainsi de suite. Le plugin ne range la route nulle part
    /// ailleurs — le paquet de patrouille, lui, ne dit que « suis ton lien ».
    pub linked: u32,
    /// Où mène cette porte (`XTEL`), si elle mène quelque part.
    ///
    /// 1 108 références en portent un dans la Mojave, toutes de 32 octets exactement — la
    /// destination, sa pose, et quatre octets de drapeaux propres à New Vegas.
    pub teleport: Option<Teleport>,
    /// Correction du rayon de la lumière posée (`XRDS`), en unités, à **ajouter** à celui du
    /// record `LIGH`.
    ///
    /// Additive, et non pas de remplacement ni multiplicative : mesuré sur les 6 821 couples du
    /// plugin, `rayon + XRDS` est toujours strictement positif (de 27 à plusieurs milliers) alors
    /// que la valeur brute descend à -709, et aucun rapport constant ne relie les deux.
    pub radius_delta: Option<f32>,
    /// Combien d'exemplaires la référence représente (`XCNT`), 1 par défaut.
    ///
    /// Une boîte de munitions posée sur une étagère n'est pas vingt références mais une seule qui
    /// en vaut vingt : c'est ce nombre-là qui entre dans le sac quand on la ramasse.
    pub count: i32,
    /// Le volume de la référence quand c'en est un (`XPRM`) : une boîte ou une sphère invisible
    /// qui déclenche un script quand on y entre — le testeur d'énergie de Doc Mitchell, la porte
    /// de sa maison.
    pub primitive: Option<Primitive>,
}

/// L'autre bout d'une porte (`XTEL`).
///
/// Une porte ne connaît pas la cellule où elle mène : elle connaît la **porte d'en face**. C'est
/// cette porte-là qui sait dans quelle cellule elle se trouve, et c'est devant elle qu'on ressort
/// — d'où `position`, qui n'est pas la position de la porte d'arrivée mais celle du seuil devant
/// elle, là où le joueur doit se retrouver debout.
#[derive(Debug, Clone, Copy)]
pub struct Teleport {
    /// FormID de la porte d'arrivée.
    pub door: u32,
    /// Où poser le joueur en arrivant, dans le repère de la cellule d'arrivée.
    pub position: [f32; 3],
    /// Vers où le tourner, en radians, dans l'ordre X, Y, Z.
    pub rotation: [f32; 3],
}

/// Une source de lumière (`LIGH`).
///
/// Le jeu s'en sert pour tout ce qui éclaire sans être le soleil : un feu de bidon, une ampoule
/// sous un auvent, un néon de casino. Le modèle est simple — une sphère de couleur et de rayon
/// donnés, sans direction — et il l'est réellement : sur les 305 lumières posées dans la Mojave,
/// **aucune** n'est un projecteur, et aucune n'est éteinte au départ.
#[derive(Debug, Clone, Copy)]
pub struct Light {
    /// Portée en unités du jeu. Médiane 256, jusqu'à 1 024.
    pub radius: f32,
    pub color: [u8; 3],
    /// Voir les constantes `light_flag`.
    pub flags: u32,
    /// Exposant de l'atténuation. Vaut 1,00 pour 288 des 305 lumières extérieures ; les autres
    /// sont à 0,50 (halo plus large) ou 2,00 (plus resserré).
    pub falloff: f32,
    /// Multiplicateur d'intensité (`FNAM`). Médiane 1,2 et jusqu'à 4,0 : ce n'est donc pas une
    /// opacité mais bien un gain, et l'ignorer aplatit toutes les lumières du jeu au même éclat.
    pub fade: f32,
}

/// Drapeaux d'un record `LIGH` (`DATA`, décalage 12).
///
/// Seuls ceux qu'on rencontre réellement dans le monde extérieur sont nommés ; `Spot`,
/// `Ombre spot` et `Éteinte par défaut` existent dans le format mais aucune des 305 lumières
/// posées ne les porte.
pub mod light_flag {
    /// Vacillement rapide : c'est le drapeau des feux de bidon, et 176 des 305 lumières
    /// extérieures de la Mojave le portent.
    pub const FLICKER: u32 = 0x0008;
    pub const FLICKER_SLOW: u32 = 0x0040;
    pub const PULSE: u32 = 0x0080;
    pub const PULSE_SLOW: u32 = 0x0100;
}

/// Une couche de texture peinte par-dessus la texture de base d'un quadrant (`ATXT` + `VTXT`).
///
/// C'est le mécanisme qui donne au sol du Mojave ses transitions — et surtout **ses routes** :
/// le bitume n'est pas un maillage posé sur le terrain, c'est une texture peinte dessus avec
/// une opacité par sommet qui s'estompe sur les bas-côtés.
#[derive(Debug, Clone)]
pub struct LandLayer {
    /// FormID du `LTEX` à peindre.
    pub texture: u32,
    /// Quadrant concerné, même numérotation que `Land::base_textures`.
    pub quadrant: usize,
    /// Rang de la couche : les plus élevées se peignent par-dessus les plus basses.
    pub layer: i16,
    /// Opacité de chaque point de la grille du quadrant (17x17), en ligne d'abord. Les points
    /// absents du `VTXT` valent 0 : la couche y est totalement transparente.
    pub alphas: Vec<f32>,
}

/// Le relief d'une cellule extérieure (`LAND`).
#[derive(Debug, Clone)]
pub struct Land {
    pub worldspace: u32,
    pub grid: (i32, i32),
    /// Hauteur du coin sud-ouest, point de départ de l'encodage différentiel.
    pub base_height: f32,
    /// 33x33 deltas de hauteur, en ligne d'abord (sud vers nord, ouest vers est).
    pub heights: Vec<i8>,
    /// FormID du `LTEX` de base de chaque quadrant : 0 = sud-ouest, 1 = sud-est,
    /// 2 = nord-ouest, 3 = nord-est. `None` quand la cellule n'en déclare pas.
    pub base_textures: [Option<u32>; 4],
    /// Couches peintes par-dessus, tous quadrants confondus, dans l'ordre du fichier.
    pub layers: Vec<LandLayer>,
}

/// Drapeau « cette cellule a de l'eau » (`CELL.DATA`, premier octet).
pub const CELL_HAS_WATER: u8 = 0x02;

/// La nappe d'eau d'une cellule extérieure.
///
/// Le jeu ne modélise pas ses lacs : il n'en donne qu'une **cote**, cellule par cellule, et pose
/// un plan horizontal à cette hauteur sur toute la cellule. Le relief fait le reste — la rive est
/// simplement l'endroit où le terrain remonte au-dessus du plan, et le fond du lac celui où il
/// descend en dessous. C'est aussi pour cela qu'un lac de la Mojave n'a pas une cote unique : le
/// Colorado descend d'une cellule à l'autre, chacune portant la sienne.
#[derive(Debug)]
pub struct WaterCell {
    pub source: water::Source,
    pub worldspace: u32,
    pub grid: (i32, i32),
    /// Cote de la surface, en unités du jeu.
    pub height: f32,
}

/// L'éclairage propre à une cellule close (`XCLL`, 40 octets, ou le `LGTM` dont elle hérite).
///
/// Un intérieur n'a pas de soleil : ce qui l'éclaire, c'est cette ambiance-là plus les `LIGH`
/// posées dedans. Le `directional` n'est pas une seconde ambiance mais la lampe fictive que le
/// moteur d'origine ajoute pour que les murs ne soient pas parfaitement plats ; il est toujours
/// plus sombre que l'ambiance dans les 388 cellules du jeu.
#[derive(Debug, Clone, Copy, Default)]
pub struct Lighting {
    pub ambient: [u8; 3],
    pub directional: [u8; 3],
    pub fog: [u8; 3],
    /// Distance à laquelle le brouillard commence. Médiane 64 unités : il est sur vous.
    pub fog_near: f32,
    /// Distance à laquelle il masque tout. Médiane 3 750 unités, soit à peine une cellule —
    /// c'est ce qui donne aux couloirs du jeu leur fond noir plutôt qu'un mur net.
    pub fog_far: f32,
    /// Exposant qui courbe la montée du brouillard.
    pub fog_power: f32,
}

/// Où se tient une référence : son lieu — 0 pour la Mojave —, sa place et son cap.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Standing {
    pub place: u32,
    pub position: [f32; 3],
    pub yaw: f32,
}

/// Une cellule intérieure : un lieu clos, avec son repère, son éclairage et ses habitants.
///
/// Elle porte ses propres références au lieu de les verser dans [`EsmContents::references`], et
/// c'est tout l'intérêt : on ne monte qu'une cellule à la fois, celle où le joueur se tient. Le
/// jeu en compte 388, de 1 à 2 802 références, médiane 177.
#[derive(Debug, Clone, Default)]
pub struct Interior {
    pub editor_id: String,
    /// Le nom que le joueur lit — « Prospector Saloon » — déjà traduit. Vide pour les cellules
    /// techniques que rien ne mène à visiter.
    pub name: String,
    pub lighting: Lighting,
    /// Son étalonnage (`XCIM`), nul quand elle n'en a pas. Voir [`EsmContents::looks`].
    pub look: u32,
    /// Le décor et les objets.
    pub references: Vec<Reference>,
    /// Les habitants (`ACHR`, `ACRE`).
    pub actors: Vec<Reference>,
    /// C'est un petit monde à ciel ouvert — Freeside, le Strip — et non une pièce : voir
    /// [`EsmContents::open_worlds`].
    pub open: bool,
}

/// Une herbe (`GRAS`) : un buisson que le moteur sème lui-même sur le sol.
///
/// Aucune référence ne place ces plantes — c'est ce qui les distingue de tout le reste du décor.
/// Le plugin dit seulement quelles textures de sol en portent (`LTEX.GNAM`) et à quelle densité ;
/// le moteur les dissémine à l'exécution. Sans ce mécanisme, le désert reste une étendue de sable
/// nue là où le jeu montre du buisson et des touffes sèches.
#[derive(Debug, Clone, Default)]
pub struct Grass {
    /// Maillage à semer, relatif à `meshes\`.
    pub model: String,
    /// Chance qu'un point de la grille de semis porte une touffe, sur 255.
    pub density: u8,
    /// Pentes, en degrés, entre lesquelles la plante accepte de pousser.
    pub slope: (f32, f32),
    /// Écart maximal, en unités du jeu, entre le point de la grille et la touffe elle-même.
    pub position_range: f32,
    /// Variation relative de taille, de part et d'autre de 1.
    pub height_range: f32,
    /// Variation relative de teinte : de quoi éviter un champ monochrome.
    ///
    /// `DATA` porte encore, après ce champ, la période de la houle et un octet de drapeaux ; ni
    /// l'une ni les autres ne sont lus, faute d'animation de vent dans le rendu.
    pub color_range: f32,
}

/// Un son (`SOUN`) : un fichier, et de quoi décider comment le faire entendre.
///
/// Le plugin en range 3 190. Ils ne portent pas de position : celle-ci vient de la référence qui
/// les pose, ou de l'objet qui les émet.
#[derive(Debug, Clone, Default)]
pub struct Sound {
    /// Chemin relatif au dossier `Sound\`. **Se termine par `\` dans 1 620 cas sur 3 190** : c'est
    /// alors un dossier de variantes, et le moteur en tire une au hasard à chaque déclenchement.
    /// C'est ainsi que huit pas sur du sable ne sonnent pas huit fois pareil.
    pub file: String,
    /// En deçà de cette distance le son est à plein volume. Médiane 120 unités.
    pub min_distance: f32,
    /// Au-delà, il est inaudible. Médiane 1 500 unités, jusqu'à 25 500 pour les explosions
    /// lointaines de Nellis.
    pub max_distance: f32,
    /// Réduction fixe du volume, en décibels. Médiane 10,1 dB, jusqu'à 100 (soit le silence).
    pub attenuation: f32,
    /// Volume en pourcents à cinq distances régulièrement réparties entre `min` et `max`.
    ///
    /// Presque toujours (2 423 fois sur 3 054) `100, 50, 20, 5, 0` : une décroissance bien plus
    /// rapide que l'inverse de la distance, qui est ce qui donne au jeu ses ambiances resserrées.
    pub curve: [u8; 5],
    /// Voir [`sound_flag`].
    pub flags: u32,
    /// Heures où il commence et cesse de s'entendre (`SNDD`, octets 11 et 10). Égales : toujours.
    /// Environ 146 sons en ont : les insectes de nuit de 17 h à 4 h 30, les oiseaux de 5 h 30 à 9 h 30.
    pub hours: (f32, f32),
}

impl Sound {
    /// Le son tourne en boucle tant qu'on ne l'arrête pas.
    pub fn looping(&self) -> bool {
        self.flags & sound_flag::LOOP != 0
    }

    /// Le son ne se place pas dans l'espace : il sort des deux enceintes à volume égal.
    pub fn flat(&self) -> bool {
        self.flags & sound_flag::TWO_D != 0
    }

    /// Est-ce son heure ? Une plage peut passer minuit.
    pub fn heard_at(&self, hour: f32) -> bool {
        let (start, stop) = self.hours;
        match start.total_cmp(&stop) {
            std::cmp::Ordering::Equal => true,
            std::cmp::Ordering::Less => (start..stop).contains(&hour),
            std::cmp::Ordering::Greater => hour >= start || hour < stop,
        }
    }

    /// Le son se rejoue tout seul, à intervalles irréguliers, tant que son émetteur est là.
    pub fn intermittent(&self) -> bool {
        self.flags & (sound_flag::PLAY_AT_RANDOM | sound_flag::RANDOM_LOCATION) != 0
    }

    /// Gain linéaire correspondant à l'atténuation fixe du record.
    ///
    /// L'évaluation de la courbe, elle, n'est pas ici : c'est du mélange, pas de la lecture de
    /// format, et elle vit dans `audio::mixer::Falloff`. Ce module décrit ce que le fichier
    /// contient et s'arrête là — comme `Light`, qui porte un rayon sans savoir éclairer.
    pub fn fixed_gain(&self) -> f32 {
        10f32.powf(-self.attenuation / 20.0)
    }
}

/// Drapeaux d'un record `SOUN` (`SNDD`, décalage 4).
///
/// Chacun a été confronté aux 3 054 sons du plugin avant d'être nommé ici : `LOOP` colle à 324
/// des 384 noms de fichiers en `_lp`, contre 47 sur les 2 670 autres ; `TWO_D` marque des sons
/// dont l'identifiant d'éditeur finit littéralement par « 2D » (`WPNShotgunSawFire2D`) ;
/// `RANDOM_LOCATION` ne désigne que des dossiers de variantes (97 %) et jamais une boucle.
pub mod sound_flag {
    /// Hauteur tirée au sort à chaque déclenchement, pour casser la répétition.
    pub const RANDOM_PITCH: u32 = 0x0001;
    /// Se redéclenche tout seul, à intervalle irrégulier.
    pub const PLAY_AT_RANDOM: u32 = 0x0002;
    /// Position tirée au sort autour de l'auditeur plutôt que celle de l'émetteur.
    pub const RANDOM_LOCATION: u32 = 0x0008;
    pub const LOOP: u32 = 0x0010;
    /// Son « plat » : ni panoramique ni atténuation par la distance.
    pub const TWO_D: u32 = 0x0040;
}

/// Une piste de musique (`MUSC`).
#[derive(Debug, Clone, Default)]
pub struct MusicTrack {
    /// Chemin relatif au dossier `Music\`.
    pub file: String,
    /// Correction de volume en décibels (`ANAM`), de -7,7 à +6 dans le plugin.
    pub decibels: f32,
}

/// Les sons qu'un objet de base émet, quels qu'en soient les sous-records d'origine.
///
/// Trois familles se rangent ici : la boucle d'un activateur (générateur, néon, ventilateur —
/// 216 `ACTI` en portent), et les deux claquements d'une porte.
#[derive(Debug, Clone, Copy, Default)]
pub struct ObjectSounds {
    /// Son continu tant que l'objet est là. `0` s'il n'y en a pas.
    pub looping: u32,
    pub open: u32,
    pub close: u32,
}

/// Un espace de monde (`WRLD`) : la Mojave, Zion, le Big MT, plus une poignée de petites cartes.
#[derive(Debug, Clone)]
pub struct Worldspace {
    pub form_id: u32,
    pub editor_id: String,
    /// FormID du `CLMT` qui règle le ciel de cette carte (`CNAM`), ou 0.
    pub climate: u32,
    /// Son étalonnage (`INAM`), ou 0. Voir [`EsmContents::looks`].
    pub look: u32,
    /// Fond et limites de la carte du Pip-Boy, quand la zone en possède une.
    pub map: Option<map::WorldMap>,
}

// --- Ciel et météo ---------------------------------------------------------------------------

/// Familles de couleurs d'un record `WTHR`, dans l'ordre où son sous-record `NAM0` les range.
///
/// Le sous-record fait 240 octets : dix familles de six moments de RGBA. Les noms viennent de ce
/// que les valeurs décrivent — la première famille est noire la nuit et bleu-violet le jour, la
/// cinquième est orange à l'aube et crème à midi. Rien dans le fichier ne les nomme.
pub mod sky_color {
    /// Zénith.
    pub const SKY_UPPER: usize = 0;
    /// Brouillard proche : la teinte dont se voile le décor à distance.
    pub const FOG: usize = 1;
    /// Lumière ambiante, celle qui remplit les faces à l'ombre.
    pub const AMBIENT: usize = 3;
    /// Couleur de la directionnelle du soleil.
    pub const SUNLIGHT: usize = 4;
    /// Couleur du disque solaire lui-même.
    pub const SUN: usize = 5;
    /// Bas du ciel, entre le zénith et l'horizon.
    pub const SKY_LOWER: usize = 7;
    /// La bande où le ciel rencontre le sol.
    pub const HORIZON: usize = 8;
    /// Nombre de familles rangées dans `NAM0`.
    pub const FAMILIES: usize = 10;
}

/// Moments de la journée pour lesquels un `WTHR` donne une couleur.
///
/// Fallout 3 n'en avait que quatre ; New Vegas a ajouté midi et minuit à la fin, d'où les 240
/// octets de `NAM0` au lieu de 160. Beaucoup de météos laissent les deux derniers à zéro : le
/// moteur retombe alors sur le jour et la nuit, et `Weather::color` fait pareil.
pub mod sky_time {
    pub const SUNRISE: usize = 0;
    pub const DAY: usize = 1;
    pub const SUNSET: usize = 2;
    pub const NIGHT: usize = 3;
    pub const NOON: usize = 4;
    pub const MIDNIGHT: usize = 5;
    pub const COUNT: usize = 6;
}

/// Les quatre couches de nuages d'un `WTHR`, dans l'ordre où le record les range.
///
/// Ce ne sont pas quatre couches interchangeables : les noms de textures que le jeu leur donne
/// disent à quoi chacune sert, et la mesure est franche. Sur les 98 météos du jeu, `DNAM` reçoit
/// dix-huit fois `urbancloudovercast**upper**01` et douze fois `wastelandcloudcloudy**upper**01`,
/// tandis que `BNAM` reçoit vingt-trois fois `wastelandcloudcloudy**lower**01` — ce sont les deux
/// plafonds, haut et bas. `CNAM` et `ANAM` ne reçoivent jamais que `wastelandcloudhorizon01` et
/// `02`, des bandeaux de cumulus posés sur une arête : ce sont les anneaux d'horizon.
///
/// Le maillage `meshes\sky\clouds.nif` du jeu dit la même chose et donne l'ordre de dessin, ses
/// quatre sous-maillages étant nommés `CloudDome`, `HorizonLayerClear`, `HorizonLayerOvercast`,
/// `LowerLayer` — soit exactement l'ordre des sous-records.
pub mod cloud_layer {
    /// `DNAM` : le plafond haut, dessiné au fond.
    pub const UPPER: usize = 0;
    /// `CNAM` : le premier anneau d'horizon.
    pub const HORIZON_NEAR: usize = 1;
    /// `ANAM` : le second anneau d'horizon.
    pub const HORIZON_FAR: usize = 2;
    /// `BNAM` : le plafond bas, dessiné par-dessus tout le reste.
    pub const LOWER: usize = 3;
    pub const COUNT: usize = 4;
}

/// Une couche de nuages d'une météo.
#[derive(Debug, Clone, Default)]
pub struct CloudLayer {
    /// Chemin de la texture tel que le fichier l'écrit, relatif à `textures\`.
    ///
    /// `sky\alpha.dds` — une image de 32x32 entièrement transparente — est la façon dont le jeu
    /// éteint une couche : c'est la valeur de 55 des 98 `DNAM`, 73 des `CNAM` et 77 des `ANAM`.
    /// Rien ne la traite à part, et rien n'a besoin de le faire : elle ne peint rien.
    pub texture: String,
    /// Teinte de la couche à chaque moment de la journée (`PNAM`), en sRGB 0..1.
    pub colors: [[f32; 3]; sky_time::COUNT],
    /// Vitesse de défilement de la couche, ramenée à 0..1 (`ONAM`).
    pub speed: f32,
}

/// Une météo (`WTHR`) : tout ce qui donne sa couleur au ciel et au brouillard.
#[derive(Debug, Clone)]
pub struct Weather {
    pub editor_id: String,
    /// `[famille][moment]`, en sRGB 0..1. Voir `sky_color` et `sky_time`.
    ///
    /// Se lit par `color()`, jamais directement : c'est là que sont appliqués les replis des
    /// moments non renseignés. Le champ n'est visible dans le module que pour permettre aux tests
    /// du ciel de fabriquer une météo aux couleurs reconnaissables.
    pub(crate) colors: [[[f32; 3]; sky_time::COUNT]; sky_color::FAMILIES],
    /// Quels moments le fichier renseigne vraiment. Voir `Weather::color`.
    pub(crate) time_used: [bool; sky_time::COUNT],
    /// `FNAM` : début et fin du brouillard de jour, puis de nuit, en unités du jeu.
    pub fog_day: (f32, f32),
    pub fog_night: (f32, f32),
    /// Exposants qui courbent le brouillard, de jour et de nuit.
    pub fog_power: (f32, f32),
    /// `DATA[4]` : intensité du halo solaire, 0..255 dans le fichier, ramené ici à 0..1.
    pub sun_glare: f32,
    /// `DATA[0]` : force du vent, 0..255 dans le fichier, ramenée ici à 0..1.
    ///
    /// C'est le seul chiffre que le jeu publie sur le vent — il n'en donne pas la direction, qui
    /// vit dans l'exécutable. Les météos de la Mojave l'emploient franchement : le ciel dégagé
    /// souffle à 0,20 et la tempête de sable à 1,00.
    pub wind_speed: f32,
    /// `DATA[11]` : temps clair, couvert, pluie, neige, un bit chacun. C'est ce que regardent les
    /// bruits des régions.
    pub class: u8,
    /// `SNAM` : ce qui s'entend tant qu'elle dure. Neuf météos en ont, dont la pluie de Zion.
    pub sounds: Vec<u32>,
    /// Les quatre couches de nuages, indexées par `cloud_layer`.
    pub clouds: [CloudLayer; cloud_layer::COUNT],
}

impl Weather {
    /// Couleur d'une famille à un moment donné, en sRGB 0..1.
    ///
    /// Midi et minuit sont les deux moments que New Vegas a ajoutés aux quatre de Fallout 3, et
    /// beaucoup de météos ne les ont jamais remplis. La colonne est alors laissée à zéro et il
    /// faut retomber sur le jour et la nuit — mais **en bloc**, pas famille par famille.
    ///
    /// La nuance n'est pas théorique : la colonne « minuit » de `NVWastelandClearNight` est noire
    /// pour neuf familles sur dix, et porte pour la dixième un turquoise vif que rien n'explique.
    /// Traité case par case, ce reliquat peignait un liseré cyan sur tout l'horizon de vingt
    /// heures à minuit. Une colonne presque vide est une colonne inutilisée, et sa seule valeur
    /// survivante n'est qu'un clic oublié dans l'éditeur.
    pub fn color(&self, family: usize, time: usize) -> [f32; 3] {
        if self.time_used[time] {
            return self.colors[family][time];
        }
        match time {
            sky_time::NOON => self.colors[family][sky_time::DAY],
            sky_time::MIDNIGHT => self.colors[family][sky_time::NIGHT],
            _ => self.colors[family][time],
        }
    }

    /// Teinte d'une couche de nuages à un moment donné, avec le même repli que `color`.
    pub fn cloud_color(&self, layer: usize, time: usize) -> [f32; 3] {
        let colors = &self.clouds[layer].colors;
        if self.time_used[time] {
            return colors[time];
        }
        match time {
            sky_time::NOON => colors[sky_time::DAY],
            sky_time::MIDNIGHT => colors[sky_time::NIGHT],
            _ => colors[time],
        }
    }
}

/// Une entrée de la liste de météos d'un climat (`CLMT.WLST`), sur douze octets.
///
/// La variable globale est ce qui départage la liste. Les entrées du jeu portent toutes une chance
/// de 100 %, ce qui ne permet de choisir personne ; mais celles qui traînent une globale ne valent
/// que quand le jeu l'allume. Le climat de la Mojave en est l'exemple exact : sa première entrée
/// est `NVWastelandClearNight`, conditionnée par la globale `VNight`, et la seconde est
/// `NVWastelandClear`, sans condition. Prendre la première venue mettait donc la météo de nuit en
/// plein midi — et avec elle son unique couche de nuages, dont la texture n'existe même pas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WeatherChance {
    /// FormID du `WTHR`.
    pub weather: u32,
    /// Poids de tirage, en pourcents.
    pub chance: u32,
    /// FormID de la globale qui conditionne l'entrée, ou 0 si elle vaut toujours.
    pub global: u32,
}

/// Un climat (`CLMT`) : quelles météos une carte peut avoir, et à quelles heures le soleil se
/// lève et se couche.
#[derive(Debug, Clone)]
pub struct Climate {
    pub editor_id: String,
    /// Les `WTHR` possibles, dans l'ordre du sous-record `WLST`.
    pub weathers: Vec<WeatherChance>,
    /// Début et fin du lever, puis du coucher, en heures décimales.
    ///
    /// Le fichier les code sur un octet, par pas de dix minutes : `36` vaut six heures du matin.
    pub sunrise: (f32, f32),
    pub sunset: (f32, f32),
    /// `FNAM` : la texture du disque solaire, relative à `textures\`.
    pub sun_texture: String,
    /// `GNAM` : la texture du halo qui l'entoure.
    pub glare_texture: String,
    /// Combien de jours dure chaque phase de la lune (`TNAM[5] & 0x3F`).
    ///
    /// Les huit phases de Masser s'enchaînent à ce rythme : le climat par défaut de la Mojave
    /// porte 3, soit un cycle lunaire complet de vingt-quatre jours.
    pub moon_phase_days: u32,
}

impl Default for Climate {
    /// Le climat de repli n'invente rien d'exotique : six heures de lever, dix-huit de coucher,
    /// ce que donne à peu près n'importe quel climat du jeu.
    fn default() -> Self {
        Self {
            editor_id: String::new(),
            weathers: Vec::new(),
            sunrise: (6.0, 8.0),
            sunset: (18.0, 20.0),
            sun_texture: String::new(),
            glare_texture: String::new(),
            moon_phase_days: 3,
        }
    }
}

/// Les huit textures de phase de Masser, dans l'ordre du cycle.
///
/// Le jeu ne nomme cette liste nulle part : les fichiers sont dans `textures\sky\` et leurs noms
/// donnent l'ordre — nouvelle lune, croissant, premier quartier, gibbeuse croissante, pleine, puis
/// les mêmes en décroissant. `masser_new.dds` fait 8x8 pixels et est entièrement transparente :
/// c'est la nouvelle lune, et elle se dessine donc toute seule comme il faut.
pub const MOON_PHASES: [&str; 8] = [
    "sky\\masser_new.dds",
    "sky\\masser_one_wax.dds",
    "sky\\masser_half_wax.dds",
    "sky\\masser_three_wax.dds",
    "sky\\masser_full.dds",
    "sky\\masser_three_wan.dds",
    "sky\\masser_half_wan.dds",
    "sky\\masser_one_wan.dds",
];

// --- Acteurs ---------------------------------------------------------------------------------

/// Emplacements du corps que couvre un vêtement (`ARMO.BMDT`).
pub mod biped {
    pub const HEAD: u32 = 0x0000_0001;
    pub const HAIR: u32 = 0x0000_0002;
    pub const UPPER_BODY: u32 = 0x0000_0004;
    pub const LEFT_HAND: u32 = 0x0000_0008;
    pub const RIGHT_HAND: u32 = 0x0000_0010;
    /// Un chapeau : la chevelure reste, mais rabattue (sa forme `Hat`).
    pub const HAT: u32 = 0x0000_0400;
}

/// Les maillages qui composent un corps, pour un sexe donné.
///
/// Ils viennent du record `RACE`, qui les range en deux sections marquées `NAM0` (la tête) et
/// `NAM1` (le corps), chacune découpée par sexe (`MNAM`, `FNAM`) puis numérotée par `INDX`.
#[derive(Debug, Default, Clone)]
pub struct BodyParts {
    pub head: Option<String>,
    pub upper_body: Option<String>,
    pub left_hand: Option<String>,
    pub right_hand: Option<String>,
    /// Peau du visage (`ICON` du morceau de tête 0). Le maillage de tête est le même pour toutes
    /// les races humaines ; c'est elle qui fait d'un visage un jeune, un vieux ou une goule — le
    /// fichier, lui, cite toujours `male\headhuman.dds`, y compris pour une tête de femme.
    pub head_texture: Option<String>,
    /// Les deux yeux, gauche puis droit (morceaux de tête 6 et 7).
    pub eyes: [Option<String>; 2],
    /// Intérieur de la bouche, dents du bas, dents du haut et langue (tête 2 à 5).
    pub mouth: [Option<String>; 4],
    /// Peau du torse et des bras, et celle des mains (`ICON` des morceaux de corps 0 et 1). Toutes
    /// les races les déclarent, et elles s'imposent aussi à la peau que montre un vêtement : celui
    /// d'une goule cite la peau d'un humain, et l'armure de cuir des femmes celle d'une enfant.
    pub body_texture: Option<String>,
    pub hand_texture: Option<String>,
    /// La teinte du corps (`MODL` du morceau de corps 3) : un `.egt`, pas un maillage. Les mêmes
    /// coefficients que ceux du visage y donnent la couleur de peau du torse et des mains.
    pub body_tint: Option<String>,
}

/// Une race (`RACE`) : ce qui décide de l'apparence d'un personnage avant ses vêtements.
#[derive(Debug, Default, Clone)]
pub struct Race {
    pub male: BodyParts,
    pub female: BodyParts,
    /// Coiffure par défaut (`DNAM`), homme puis femme. Sert aux personnages qui n'en déclarent
    /// aucune — c'est le cas de tous les figurants, qui sont légion.
    pub default_hair: [u32; 2],
    /// Le visage moyen de la race, homme puis femme. Ceux des personnages s'y **ajoutent** :
    /// mesuré sur Cliff Briscoe, sa teinte précalculée n'est retrouvée qu'en sommant ses `FGTS`
    /// et ceux de sa race (écart moyen de 1,9 niveau sur 255, contre 40 avec les siens seuls).
    pub face: [FaceGen; 2],
    /// Son nom (`FULL`), celui que le Reflectron affiche : « Blanc », « Hispanique »…
    pub name: String,
    /// Bit 0 des drapeaux de `DATA` : le joueur peut la choisir. Quatre races du plugin le sont,
    /// les quatre jeunes ; leurs versions âgées et les goules ne le sont pas.
    pub playable: bool,
    /// Les coiffures que le Reflectron propose pour elle (`HNAM`), dans l'ordre du plugin.
    pub hairs: Vec<u32>,
    /// Les yeux qu'il propose (`ENAM`).
    pub eyes: Vec<u32>,
}

impl Race {
    pub fn body(&self, female: bool) -> &BodyParts {
        if female { &self.female } else { &self.male }
    }

    /// Les deux races ont-elles la même peau, pour ce sexe ?
    fn same_skin(&self, other: &Race, female: bool) -> bool {
        let same = |a: &Option<String>, b: &Option<String>| match (a, b) {
            (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
            (a, b) => a.is_none() && b.is_none(),
        };
        let (mine, theirs) = (self.body(female), other.body(female));
        same(&mine.body_texture, &theirs.body_texture) && same(&mine.hand_texture, &theirs.hand_texture)
    }

    pub fn hair(&self, female: bool) -> u32 {
        self.default_hair[usize::from(female)]
    }

    pub fn face(&self, female: bool) -> &FaceGen {
        &self.face[usize::from(female)]
    }
}

impl FaceGen {
    /// Ce visage posé sur celui de sa race : coefficient par coefficient, la somme des deux.
    pub fn over(&self, race: &FaceGen) -> FaceGen {
        let add = |own: &[f32], base: &[f32]| -> Vec<f32> {
            (0..own.len().max(base.len()))
                .map(|i| own.get(i).copied().unwrap_or(0.0) + base.get(i).copied().unwrap_or(0.0))
                .collect()
        };
        FaceGen {
            shape: add(&self.shape, &race.shape),
            asymmetry: add(&self.asymmetry, &race.asymmetry),
            tint: add(&self.tint, &race.tint),
        }
    }
}

/// Ce qui distingue un visage d'un autre : les coefficients FaceGen d'un personnage.
///
/// Le jeu n'enregistre aucune tête toute faite. Il range, à côté du maillage commun, cinquante
/// déformations symétriques et trente asymétriques (`.egm`) et cinquante variations de teinte
/// (`.egt`) ; chaque personnage n'en garde que le dosage. Ces valeurs sont absolues : celles de la
/// race ne servent que de point de départ dans l'éditeur.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct FaceGen {
    /// `FGGS` : forme symétrique, 50 coefficients.
    pub shape: Vec<f32>,
    /// `FGGA` : forme asymétrique, 30 coefficients.
    pub asymmetry: Vec<f32>,
    /// `FGTS` : teinte, 50 coefficients.
    pub tint: Vec<f32>,
}

/// Une coiffure (`HAIR`).
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Hair {
    pub model: String,
    /// Sa texture (`ICON`). Plusieurs coiffures partagent un maillage — `HairBase.nif` sert à la
    /// moitié des hommes de la Mojave — et ne se distinguent que par elle.
    pub texture: Option<String>,
    /// Son nom au Reflectron (`FULL`).
    pub name: String,
    /// `DATA` : 1 jouable, 2 pas pour les hommes, 4 pas pour les femmes.
    pub flags: u8,
}

/// Ce que le Reflectron sait d'un choix du plugin — des yeux (`EYES`) ou un élément du visage
/// (`HDPT`) : son nom, ses drapeaux, et ce qu'il assemble.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Feature {
    pub name: String,
    /// `DATA`, comme pour les coiffures : 1 jouable, 2 pas pour les hommes, 4 pas pour les
    /// femmes.
    pub flags: u8,
    /// Les éléments qu'un `HDPT` assemble (`HNAM`) : les barbes « mixtes » du plugin n'ont pas
    /// de maillage à elles, mais une moustache et un bouc.
    pub parts: Vec<u32>,
    /// Son maillage, s'il en a un.
    pub model: String,
}

/// Les drapeaux communs aux coiffures, aux yeux et aux éléments du visage.
pub mod choice {
    pub const PLAYABLE: u8 = 1;
    pub const NOT_MALE: u8 = 2;
    pub const NOT_FEMALE: u8 = 4;

    /// Le joueur peut-il porter ce choix, de ce sexe ?
    pub fn offered(flags: u8, female: bool) -> bool {
        let refused = if female { NOT_FEMALE } else { NOT_MALE };
        flags & PLAYABLE != 0 && flags & refused == 0
    }
}

const INITIALLY_DISABLED: u32 = 0x0000_0800;

/// Données du groupe « Use Stats » du GECK. Un zéro explicite désigne un
/// cadavre placé. L'absence de DATA reste distincte d'une santé nulle.
#[derive(Debug, Default, Clone, Copy)]
pub struct ActorStats {
    pub base_health: i32,
    pub endurance: u8,
    /// Sa Force : ce que peut porter un compagnon.
    pub strength: u8,
    pub level: u16,
    pub auto_calc: bool,
    pub player_mult: bool,
    pub min_level: u16,
    pub max_level: u16,
    /// Les dégâts d'une attaque de créature, à mains nues ou à crocs (`DATA`+8 d'un `CREA`) ;
    /// 0 pour un personnage, qui frappe avec son arme.
    pub attack_damage: i16,
    /// Ses compétences (`DNAM` d'un `NPC_`), du Troc aux Mains nues.
    pub skills: [u8; 14],
}

impl ActorStats {
    /// Sa compétence, par numéro de caractéristique : 32 pour le Troc, 45 pour les Mains nues.
    pub fn skill(&self, code: u32) -> f32 {
        code.checked_sub(32).and_then(|rank| self.skills.get(rank as usize)).map_or(0.0, |&skill| f32::from(skill))
    }
}

/// Un personnage de base (`NPC_`) ou une créature (`CREA`).
#[derive(Debug, Default, Clone)]
pub struct Actor {
    pub stats: Option<ActorStats>,
    pub creature: bool,
    /// Fiche BPTD qui relie le squelette aux cibles du V.A.T.S.
    pub body_data: u32,
    /// Pour une créature, le joueur peut engager la conversation (ACBS, bit 21).
    pub allow_pc_dialogue: bool,
    pub essential: bool,
    pub aggression: u8,
    /// Nom affiché, dans la langue de l'installation.
    pub name: String,
    /// Les pièces du corps d'une créature (`NIFZ`), chemins complets depuis `Meshes\` : le
    /// squelette (`MODL`) ne porte aucune géométrie, le corps est rangé à côté de lui
    /// (`creatures\NVGecko\skeleton.nif` et `NVGecko.NIF`).
    pub parts: Vec<String>,
    /// FormID de la `RACE` (`RNAM`), ou 0 pour une créature qui porte son propre modèle.
    pub race: u32,
    /// FormID de la coiffure (`HNAM`), ou 0 : on prend alors celle de la race.
    pub hair: u32,
    /// Éléments du visage (PNAM vers HDPT), dont les sourcils et la moustache.
    pub head_parts: Vec<u32>,
    /// Le visage, si le personnage en déclare un.
    pub face: Option<FaceGen>,
    /// Couleur des cheveux (`HCLR`). Les textures de coiffure sont en niveaux de gris : c'est
    /// cette couleur qui fait d'une même calvitie celle de Doc Mitchell, grise, ou une brune.
    pub hair_color: Option<[u8; 3]>,
    /// FormID des yeux (`ENAM`, vers `EYES`), ou 0.
    pub eyes: u32,
    /// Le personnage dont viennent réellement le visage et la coiffure : celui-ci (0), ou le
    /// patron dont il reprend les traits. Rempli par [`EsmContents::resolved_actor`].
    pub face_owner: u32,
    /// Bit 0 de `ACBS` : le personnage est une femme.
    pub female: bool,
    /// Bit 2 de `ACBS` : un visage que le Reflectron propose tout fait.
    pub preset: bool,
    /// FormID du `NPC_` dont celui-ci hérite (`TPLT`), ou 0.
    ///
    /// Le jeu s'en sert massivement : la plupart des figurants ne déclarent ni race ni inventaire
    /// et renvoient à un modèle commun. Sans suivre ce lien, ils n'ont pas de corps.
    pub template: u32,
    /// Contenu de l'inventaire (`CNTO`), d'où sortent les vêtements portés.
    pub inventory: Vec<u32>,
    /// Le même contenu avec ses quantités : ce que son corps rend quand on le fouille.
    pub stock: Vec<(u32, i32)>,
    /// Modèle propre, pour les créatures qui n'ont pas de race.
    pub model: String,
    /// Paquets d'IA (`PKID`), du plus prioritaire au moins prioritaire.
    pub packages: Vec<u32>,
    /// Ce que ce personnage reprend de son patron (deux derniers octets d'`ACBS`).
    ///
    /// Contrairement à la race ou à l'inventaire, dont on devine l'héritage à ce que le champ est
    /// vide, les paquets s'héritent sur une case cochée — et il faut la lire, parce qu'un
    /// figurant peut parfaitement n'avoir aucun paquet de son plein droit.
    pub template_flags: u16,
    /// Type de voix (`VTCK`) : le dossier où sont rangées ses répliques enregistrées, et ce
    /// qu'interroge `GetIsVoiceType`, la deuxième condition la plus fréquente des dialogues.
    pub voice: u32,
    /// Les factions (`SNAM`) et le rang dans chacune.
    pub factions: Vec<(u32, i8)>,
    /// La classe (`CNAM`).
    pub class: u32,
    /// Son karma (`ACBS`, flottant à l'octet 16) : 900 pour Sunny Smiles, −500 pour un Poudrier.
    pub karma: f32,
    /// À qui il prête main-forte (`AIDT`, octet 14) : 0 personne, 1 ses alliés, 2 ses amis aussi.
    pub assistance: u8,
    /// Son courage (`AIDT`+1), de 0 — il fuit — à 4 — il ne fuit jamais.
    pub confidence: u8,
    /// Comment il se bat (`ZNAM`, un `CSTY`), ou 0.
    pub combat_style: u32,
    /// Ce qu'il achète (`AIDT`, octets 8 à 11) : voir [`trade::service`].
    pub services: u32,
}

/// Ce qu'une faction change à un crime commis contre ses membres.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Faction {
    /// Voler ces gens-là ne coûte pas de karma (`DATA`, bit 1) : 44 factions sur 682.
    pub evil: bool,
    /// Elle poursuit les crimes (`DATA`, bit 8) : 188 factions, dont celle de Goodsprings.
    pub tracks_crime: bool,
    /// La communauté (`REPU`) dont ses membres font partie (`WMI1`), ou 0.
    pub reputation: u32,
}

impl Faction {
    fn parse(body: &[u8]) -> Self {
        let flags = subrecord(body, b"DATA").unwrap_or_default();
        let bit = |byte: usize, mask: u8| flags.get(byte).is_some_and(|&b| b & mask != 0);
        Self { evil: bit(0, 2), tracks_crime: bit(1, 1), reputation: u32_subrecord(body, b"WMI1").unwrap_or(0) }
    }
}

/// Une communauté auprès de qui le joueur se fait un nom.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Reputation {
    pub name: String,
    /// L'emblème que montre le Pip-Boy.
    pub icon: String,
    /// La renommée ou l'infamie qu'il faut pour atteindre le dernier palier : de 10 pour la Société
    /// du Gant blanc à 100 pour la Légion.
    pub scale: f32,
}

impl Reputation {
    fn parse(body: &[u8]) -> Self {
        Self {
            name: string_subrecord(body, b"FULL").unwrap_or_default(),
            icon: string_subrecord(body, b"ICON").unwrap_or_default(),
            scale: subrecord(body, b"DATA").filter(|d| d.len() >= 4).map_or(0.0, |d| f32_at(d, 0)),
        }
    }
}

/// Bit d'`ACBS.template_flags` : reprendre les paquets d'IA du patron.
///
/// Les données le désignent sans ambiguïté : parmi les 3 723 fiches à patron, les paquets diffèrent
/// de ceux du patron dans 2 % des cas quand il est mis, et 64 % quand il ne l'est pas. `0x0200`,
/// lui, est la case du script (0 % contre 31 %) : la prendre pour celle des paquets remplaçait la
/// journée de figurants qui avaient la leur, et laissait debout toute la nuit les habitants du
/// « Gris » de North Vegas.
const TEMPLATE_PACKAGES: u16 = 0x0020;

/// Bit d'`ACBS.template_flags` : reprendre les traits du patron — race, sexe, visage, coiffure,
/// yeux. 744 personnages du jeu le cochent tout en gardant leurs propres valeurs, que le moteur
/// d'origine ignore alors : `DocAATEMPLATE` et ses semblables.
const TEMPLATE_TRAITS: u16 = 0x0001;

/// Un vêtement ou une armure (`ARMO`), réduit à ce qui se voit.
#[derive(Debug, Default, Clone)]
pub struct Armor {
    /// Emplacements couverts (`BMDT`), cf. le module `biped`.
    pub slots: u32,
    /// Modèle porté, par sexe : `MODL` pour les hommes, `MOD3` pour les femmes.
    pub male_model: String,
    pub female_model: String,
    /// Seuil de dégâts (`DNAM`, flottant à l'octet 4) : ce que chaque coup perd en traversant la
    /// pièce. 6 pour l'armure de cuir, 12 pour l'armure de métal, 15 pour l'armure de combat,
    /// 0 pour la combinaison de l'abri 21 et les tenues de la Mojave. L'entier de l'octet 0,
    /// la résistance de Fallout 3, vaut 0 sur toutes celles qu'on a relevées.
    pub threshold: f32,
    /// Une armure assistée (`BMDT`, bit 5 du second mot) : il faut avoir appris à la porter.
    pub powered: bool,
}

impl Armor {
    pub fn model(&self, female: bool) -> Option<&str> {
        let chosen = if female && !self.female_model.is_empty() {
            &self.female_model
        } else {
            &self.male_model
        };
        (!chosen.is_empty()).then_some(chosen.as_str())
    }
}

/// L'onglet du Pip-Boy sous lequel un objet se range.
///
/// L'ordre de la déclaration est celui des onglets à l'écran, et c'est lui qui trie l'inventaire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ItemKind {
    /// `WEAP`.
    Weapon,
    /// `ARMO` : vêtements, armures, chapeaux, lunettes.
    Apparel,
    /// `ALCH` et `BOOK` : nourriture, drogues, et les magazines qui montent une compétence.
    Aid,
    /// `MISC`, `KEYM`, `IMOD`, `CCRD`, `CHIP`, `CMNY` : tout le reste, capsules comprises.
    Misc,
    /// `AMMO`.
    Ammo,
    /// `NOTE` : ne va pas dans le sac mais dans l'onglet « Données ».
    Note,
}

pub const ITEM_KINDS: [ItemKind; 5] =
    [ItemKind::Weapon, ItemKind::Apparel, ItemKind::Aid, ItemKind::Misc, ItemKind::Ammo];

/// Le titre d'une note est dans `FULL`. Son contenu dépend du type indiqué par `DATA` :
/// le même champ `TNAM` contient du texte ou, pour un enregistrement, un FormID.
#[derive(Debug, Clone, PartialEq)]
pub enum Note {
    Text(String),
    Image(String),
    Recording { topic: u32, speaker: u32 },
}

fn parse_note(body: &[u8]) -> Option<Note> {
    match *subrecord(body, b"DATA")?.first()? {
        1 => {
            let text = string_subrecord(body, b"TNAM")?;
            // Le plugin français mêle les fins de ligne Windows et Unix.
            (!text.trim().is_empty()).then(|| Note::Text(text.replace("\r\n", "\n").replace('\r', "\n")))
        }
        2 => string_subrecord(body, b"XNAM").filter(|s| !s.trim().is_empty()).map(Note::Image),
        3 => Some(Note::Recording {
            topic: u32_subrecord(body, b"TNAM").filter(|&id| id != 0)?,
            speaker: u32_subrecord(body, b"SNAM").filter(|&id| id != 0)?,
        }),
        _ => None,
    }
}

/// Un objet qu'on peut porter : ce que le Pip-Boy en affiche.
///
/// Le nom n'est pas ici : il vit dans [`EsmContents::names`], comme celui de tout record.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Item {
    pub kind: ItemKind,
    /// Prix de base, en capsules.
    pub value: i32,
    /// Poids unitaire, dans l'unité de la charge maximale.
    pub weight: f32,
}

/// Décode ce qu'un record d'objet portable dit de son prix et de son poids.
///
/// Chaque signature range ces deux nombres à sa façon, et les dispositions ci-dessous ont été
/// relevées sur les 2 973 records d'objets de `FalloutNV.esm`, pas supposées :
///
/// | record | `DATA`                                   | prix      | poids         |
/// |--------|------------------------------------------|-----------|---------------|
/// | `WEAP` | prix, état, poids, dégâts, chargeur (15) | `DATA`+0  | `DATA`+8      |
/// | `ARMO` | prix, état, poids (12)                   | `DATA`+0  | `DATA`+8      |
/// | `MISC` `KEYM` `IMOD` | prix, poids (8)            | `DATA`+0  | `DATA`+4      |
/// | `BOOK` | drapeaux, compétence, prix, poids (10)   | `DATA`+2  | `DATA`+6      |
/// | `ALCH` | poids seul (4)                           | `ENIT`+0  | `DATA`+0      |
/// | `AMMO` | vitesse, drapeaux, prix, chargeur (13)   | `DATA`+8  | `DAT2`+8      |
/// | `CCRD` `CMNY` | prix seul (4)                     | `DATA`+0  | aucun         |
///
/// Les munitions sont la seule vraie surprise : leur poids n'existe que depuis le mode Hardcore
/// de New Vegas, et il a été ajouté dans un sous-record à part, `DAT2`, plutôt qu'au bout de
/// `DATA`. Deux des 92 munitions du jeu n'en ont pas, et ne pèsent donc rien.
fn parse_item(sig: &[u8], body: &[u8]) -> Option<Item> {
    let data = subrecord(body, b"DATA").unwrap_or(&[]);
    let int = |d: &[u8], at: usize| (d.len() >= at + 4).then(|| i32_at(d, at)).unwrap_or(0);
    let float = |d: &[u8], at: usize| {
        (d.len() >= at + 4).then(|| f32_at(d, at)).filter(|w| w.is_finite()).unwrap_or(0.0)
    };
    let (kind, value, weight) = match sig {
        b"WEAP" => (ItemKind::Weapon, int(data, 0), float(data, 8)),
        b"ARMO" => (ItemKind::Apparel, int(data, 0), float(data, 8)),
        b"MISC" | b"KEYM" | b"IMOD" => (ItemKind::Misc, int(data, 0), float(data, 4)),
        b"BOOK" => (ItemKind::Aid, int(data, 2), float(data, 6)),
        b"ALCH" => {
            let enit = subrecord(body, b"ENIT").unwrap_or(&[]);
            (ItemKind::Aid, int(enit, 0), float(data, 0))
        }
        b"AMMO" => {
            let dat2 = subrecord(body, b"DAT2").unwrap_or(&[]);
            (ItemKind::Ammo, int(data, 8), float(dat2, 8))
        }
        b"CCRD" | b"CMNY" => (ItemKind::Misc, int(data, 0), 0.0),
        b"CHIP" => (ItemKind::Misc, 0, 0.0),
        b"NOTE" => (ItemKind::Note, 0, 0.0),
        _ => return None,
    };
    Some(Item { kind, value, weight: weight.max(0.0) })
}

/// Un objet que le jeu ne montre pas au joueur : les armes, tenues et munitions que leurs porteurs gardent
/// pour eux. 74 armes, 55 tenues et 16 munitions, dont la « Magical Companion Ammo » des compagnons.
fn is_concealed(sig: &[u8], body: &[u8]) -> bool {
    let (field, at, bit): (&[u8; 4], usize, u8) = match sig {
        b"WEAP" => (b"DNAM", 12, 0x80),
        b"ARMO" => (b"BMDT", 4, 0x40),
        b"AMMO" => (b"DATA", 4, 0x02),
        _ => return false,
    };
    subrecord(body, field).and_then(|d| d.get(at)).is_some_and(|flags| flags & bit != 0)
}

/// Les trois champs de PROJ.DATA qui déterminent la portée d'un lancer.
/// La gravité est un facteur de celle du monde, la vitesse en unités du jeu par seconde.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Projectile {
    pub gravity: f32,
    pub speed: f32,
    pub range: f32,
}

fn parse_projectile(body: &[u8]) -> Option<Projectile> {
    let data = subrecord(body, b"DATA").filter(|data| data.len() >= 16)?;
    let (gravity, speed, range) = (f32_at(data, 4), f32_at(data, 8), f32_at(data, 12));
    (gravity.is_finite() && gravity >= 0. && speed.is_finite() && speed > 0. && range.is_finite() && range >= 0.)
        .then_some(Projectile { gravity, speed, range })
}

/// Ce qu'une arme dit de son tir.
///
/// Relevé sur `WeapNV9mmPistol` et `WeapNVVarmintRifle`, dont on connaît les chiffres du jeu :
/// 16 et 18 points de dégâts, 13 et 5 balles par chargeur. `DATA` fait 15 octets — prix, état,
/// poids, puis dégâts (`i16`, +12) et chargeur (`u8`, +14). `DNAM` en fait 204, dont on ne lit
/// que ce qui sert à tirer.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Weapon {
    /// Le type d'animation (`DNAM`+0) : 0 mains nues, 1 et 2 corps à corps, 3 et 4 pistolets,
    /// 5 à 7 fusils, 8 poignée, 9 lance-roquettes, au-delà les armes lancées et les mines. C'est
    /// ce que rend `GetWeaponAnimType`, à un près : le jeu y compte à partir de 1.
    pub anim_type: u8,
    /// L'allonge d'une arme de mêlée (`DNAM`+8), que `fCombatDistance` multiplie : 0,5 pour un
    /// couteau, 1,3 pour un pieu. Zéro quand le record ne dit rien, comme pour les poings.
    pub reach: f32,
    /// Ce qu'on en entend (`VNAM`) : 0 bruyante (57 armes du jeu), 1 normale (119), 2 silencieuse (85).
    pub sound_level: u8,
    /// Le champ de vision en visant (`DNAM`+28), en degrés, ou zéro.
    pub sight_field: f32,
    /// Elle a une lunette (0x04), d'origine ou à acheter : voir `scoped` dans la vue subjective.
    pub scope: bool,
    /// Elle n'a pas de pose de visée (0x40).
    pub unsighted: bool,
    /// Dégâts de base d'un projectile.
    pub damage: f32,
    /// Bonus fixe de dégâts en cas de coup critique (`CRDT`+0).
    pub critical_damage: u16,
    /// Multiplicateur de la probabilité, pas des dégâts (`CRDT`+4). Zéro interdit le critique.
    pub critical_multiplier: f32,
    /// Balles par chargeur.
    pub clip: u32,
    /// Cartouche d'origine, ou 0 pour une arme qui n'en use pas.
    pub ammo: u32,
    /// Liste de munitions donnée par NAM0, ou 0 si l'arme désigne directement la cartouche.
    pub ammo_list: u32,
    /// Munitions consommées par tir (`DNAM`+14).
    pub ammo_use: u32,
    /// L'arme tire tant qu'on tient la détente (`DNAM`+12, bit 1).
    pub automatic: bool,
    /// L'arme fait partie du corps de qui s'en sert (`DNAM`+12, bit 5) : la mitrailleuse d'un
    /// robot, déjà dans son modèle.
    pub embedded: bool,
    /// Tirs par seconde au plus (`DNAM`+88) : 3,125 pour le pistolet 9 mm.
    pub shots_per_second: f32,
    /// FormID du projectile (`DNAM`+36), distinct du nombre de projectiles.
    pub projectile: u32,
    /// Projectiles par tir (`DNAM`+42) : plus d'un pour un fusil à pompe.
    pub projectiles: u32,
    /// Dispersion minimale, en degrés (`DNAM`+16).
    pub min_spread: f32,
    /// Ce qu'elle disperse en plus, tirée à la hanche (`DNAM`+20) : 3° pour le .357, 4° pour la carabine
    /// d'assaut, rien pour la plupart.
    pub hip_spread: f32,
    /// Chance de base du V.A.T.S. (DNAM+40), distincte de la compétence de l’attaque spéciale.
    pub vats_chance: u8,
    /// Le bit 3 du second jeu d'indicateurs impose le coût propre à cette arme.
    pub vats_cost: Option<f32>,
    /// Portée au-delà de laquelle les dégâts tombent (`DNAM`+48), en unités du jeu.
    pub max_range: f32,
    /// En deçà, un habitant recule plutôt que de tirer à bout portant (`DNAM`+44) : 256 pour le
    /// pistolet 9 mm, 768 pour le fusil de service.
    pub min_range: f32,
    /// Les habitants y épuisent leurs munitions (`DNAM`+56, bit 1) : les lance-grenades, la dynamite. Les
    /// autres armes n'en manquent jamais dans leurs mains.
    pub spends_ammo: bool,
    /// Ce qu'elle fait d'un membre à bout (`DNAM`+52) : 0 selon le membre, 1 le tranche toujours, 2 le
    /// fait toujours éclater, 3 le laisse entier.
    pub on_hit: u8,
    /// Durée du rechargement, en secondes (`DNAM`+92).
    pub reload_time: f32,
    /// Le bruit du tir entendu par le tireur (`XNAM`), puis par les autres (premier `SNAM`).
    pub sound_2d: u32,
    pub sound_3d: u32,
    /// Le bruit d'un chargeur vide (`TNAM`) — le « clic » de la détente.
    pub sound_empty: u32,
    /// Le bruit de l'arme qu'on sort (`NAM9`).
    pub sound_equip: u32,
    /// Le bruit d'un coup paré avec elle (`NAM6`), pour une arme de mêlée.
    pub sound_block: u32,
    /// L'objet qui sert de modèle à la première personne (`WNAM`, un `STAT`).
    pub first_person: u32,
    /// La séquence de tir (`DNAM`+41) : 26 `AttackLeft`, 32 `AttackRight`, puis de six en six
    /// `Attack3` à `Attack8` et `AttackLoop` ; 255 laisse le choix au moteur. Le fusil à
    /// vermines tire avec `Attack8` (68), le 10 mm avec `AttackRight` (32).
    pub attack_anim: u8,
    /// La séquence de rechargement (`DNAM`+15) : 0 pour `ReloadA`, 1 pour `ReloadB`, et ainsi de
    /// suite. Le fusil à vermines recharge avec `ReloadM` (12).
    pub reload_anim: u8,
    /// La force dont une mort projette le corps (`DNAM`+180, « Kill Impulse ») : 4 pour le 9 mm, 25
    /// pour le fusil à pompe de chasse, 45 pour le fusil antimatériel. 185 armes sur 262 la
    /// laissent à zéro : elle se déduit alors des dégâts (`fDeathForce…`).
    pub kill_impulse: f32,
}

impl Weapon {
    /// Elle quitte la main : grenades (10), mines (11 et 12), lances et couteaux (13).
    pub fn is_thrown(&self) -> bool {
        self.anim_type >= 10
    }
}

fn parse_weapon(body: &[u8]) -> Weapon {
    let data = subrecord(body, b"DATA").unwrap_or(&[]);
    let dnam = subrecord(body, b"DNAM").unwrap_or(&[]);
    let form = |sig: &[u8; 4]| subrecord(body, sig).filter(|d| d.len() >= 4).map_or(0, |d| u32_at(d, 0));
    let byte = |d: &[u8], at: usize| d.get(at).copied().unwrap_or(0);
    let float = |at: usize| (dnam.len() >= at + 4).then(|| f32_at(dnam, at)).filter(|v| v.is_finite()).unwrap_or(0.0);
    let damage = (data.len() >= 14).then(|| i16::from_le_bytes([data[12], data[13]]) as f32).unwrap_or(0.0);
    let critical = subrecord(body, b"CRDT").filter(|d| d.len() >= 8);
    Weapon {
        anim_type: byte(dnam, 0),
        reach: float(8),
        sight_field: float(28).clamp(0.0, 120.0),
        scope: byte(dnam, 12) & 0x04 != 0,
        unsighted: byte(dnam, 12) & 0x40 != 0,
        sound_level: u32_subrecord(body, b"VNAM").map_or(1, |level| level.min(2) as u8),
        vats_chance: byte(dnam, 40),
        vats_cost: (byte(dnam, 56) & 8 != 0 && dnam.len() >= 72)
            .then(|| f32_at(dnam, 68)).filter(|n| n.is_finite() && *n > 0.),
        damage,
        critical_damage: critical.map_or(0, |d| u16_at(d, 0)),
        critical_multiplier: critical.map(|d| f32_at(d, 4)).filter(|v| v.is_finite() && *v > 0.).unwrap_or(0.),
        clip: byte(data, 14) as u32,
        ammo: form(b"NAM0"),
        ammo_list: 0,
        ammo_use: (byte(dnam, 14) as u32).max(1),
        automatic: byte(dnam, 12) & 0x02 != 0,
        embedded: byte(dnam, 12) & 0x20 != 0,
        shots_per_second: float(88),
        projectile: if dnam.len() >= 40 { u32_at(dnam, 36) } else { 0 },
        projectiles: (byte(dnam, 42) as u32).max(1),
        min_spread: float(16),
        hip_spread: float(20).clamp(0.0, 90.0),
        max_range: float(48),
        min_range: float(44),
        spends_ammo: byte(dnam, 56) & 2 != 0,
        on_hit: byte(dnam, 52),
        reload_time: float(92),
        sound_2d: form(b"XNAM"),
        sound_3d: form(b"SNAM"),
        sound_empty: form(b"TNAM"),
        sound_equip: form(b"NAM9"),
        sound_block: form(b"NAM6"),
        first_person: form(b"WNAM"),
        attack_anim: dnam.get(41).copied().unwrap_or(255),
        reload_anim: byte(dnam, 15),
        kill_impulse: float(180),
    }
}

/// Une entrée d'une liste de niveau (`LVLO`) : ce qu'elle donne, et à partir de quel niveau.
#[derive(Debug, Clone, Copy)]
pub struct LeveledEntry {
    /// Niveau de personnage à partir duquel l'entrée peut sortir.
    pub level: u16,
    /// Objet donné — souvent une autre liste de niveau.
    pub item: u32,
}

/// Ce qu'un paquet d'IA désigne comme lieu (`PLDT`), et donc où il envoie le personnage.
///
/// Le rayon qui accompagne le lieu n'est pas une tolérance d'arrivée : c'est l'étendue dans
/// laquelle le personnage a le droit de vaquer une fois sur place. Un bac à sable de rayon 512
/// veut dire « traîne dans ces six mètres », pas « arrive à six mètres près ».
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// Près d'une référence précise, désignée par son FormID.
    Reference(u32),
    /// Quelque part dans une cellule.
    Cell(u32),
    /// Là où le personnage se trouve déjà.
    Current,
    /// Près de la marque où l'éditeur l'a posé — de très loin le cas le plus utile, puisqu'il ne
    /// demande de résoudre aucun FormID : la marque, c'est la position de son propre `ACHR`.
    Mark,
    /// Le plus proche objet du FormID, ou du type, donné.
    Nearest(u32),
    /// Près de la référence liée par le `XLKR` du personnage.
    Linked,
    /// Le paquet ne dit pas où : c'est le cas des paquets de dialogue et d'usage d'arme.
    Anywhere,
}

/// Un paquet d'IA (`PACK`) : ce qu'un personnage fait, où, et à quelle heure.
///
/// Un personnage en porte une pile, du plus prioritaire au moins, et joue le premier dont
/// l'horaire et les conditions sont remplis. Les conditions (`CTDA`) sont rangées à part, dans
/// [`EsmContents::package_conditions`] : seule la machine à scripts sait les évaluer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Package {
    /// Type de paquet (`PKDT`), cf. [`Package::kind_str`].
    pub kind: u8,
    pub place: Place,
    /// Étendue autorisée autour du lieu, en unités.
    pub radius: f32,
    /// Heure de début, de 0 à 24, ou `None` si le paquet vaut à toute heure — le cas de 2 813
    /// des 4 163 paquets du jeu.
    pub hour: Option<f32>,
    /// Durée de validité en heures, à partir de `hour`. Zéro veut dire « jusqu'à ce qu'il soit
    /// achevé », ce qui pour nous revient à « toute la journée ».
    pub duration: f32,
    /// Bavarder avec ses voisins est permis pendant qu'on le suit.
    pub sociable: bool,
    /// À qui parler, et de quel sujet, pour un paquet de dialogue.
    pub address: Option<Address>,
    /// Qui suivre, ou accompagner (`PTDT`) ; 0 pour personne.
    pub leader: u32,
    /// À quelle distance le suivre, en unités : 330 pour un compagnon, 500 si on lui a dit de s'écarter.
    pub distance: f32,
}

/// Ce qu'un paquet de dialogue fait dire (`PTDT` et `PKDD`).
///
/// 293 des 332 visent le joueur, et 39 un habitant : les soldats en goguette sur le Strip, Parker qui
/// arrête Keith. Le visé est parfois celui qui parle : Jerry, au 188, déclame pour lui-même.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Address {
    pub to: u32,
    /// Le sujet, ou 0 pour la salutation : le cas de 67 paquets.
    pub topic: u32,
}

/// Déroule une route de patrouille de marqueur en marqueur, et dit si elle se referme.
///
/// `at` rend la position d'un marqueur et celui auquel il est lié. La chaîne est bornée deux fois : par
/// le nombre de marqueurs, et par ceux déjà vus. 139 des routes du jeu bouclent sur elles-mêmes, et une
/// boucle non détectée serait une boucle infinie.
pub fn route_from(start: u32, at: impl Fn(u32) -> Option<([f32; 3], u32)>) -> (Vec<[f32; 3]>, bool) {
    /// La plus longue route du jeu de base en compte une douzaine.
    const LONGEST: usize = 24;

    let mut markers = Vec::new();
    let mut seen: HashSet<u32> = HashSet::new();
    let mut form = start;
    while form != 0 && markers.len() < LONGEST {
        if !seen.insert(form) {
            // Revenu au premier marqueur : la route se parcourt en rond, et non en aller-retour.
            return (markers, form == start);
        }
        let Some((position, next)) = at(form) else { break };
        markers.push(position);
        form = next;
    }
    (markers, false)
}

/// Types de paquet, tels que l'octet de `PKDT` les numérote.
pub mod package {
    pub const FIND: u8 = 0;
    pub const FOLLOW: u8 = 1;
    pub const ESCORT: u8 = 2;
    pub const EAT: u8 = 3;
    pub const SLEEP: u8 = 4;
    pub const WANDER: u8 = 5;
    pub const TRAVEL: u8 = 6;
    pub const ACCOMPANY: u8 = 7;
    pub const USE_ITEM_AT: u8 = 8;
    pub const AMBUSH: u8 = 9;
    pub const FLEE: u8 = 10;
    pub const CAST_MAGIC: u8 = 11;
    pub const SANDBOX: u8 = 12;
    pub const PATROL: u8 = 13;
    pub const GUARD: u8 = 14;
    pub const DIALOGUE: u8 = 15;
    pub const USE_WEAPON: u8 = 16;
}

impl Package {
    pub fn kind_str(&self) -> &'static str {
        match self.kind {
            package::FIND => "chercher",
            package::FOLLOW => "suivre",
            package::ESCORT => "escorter",
            package::EAT => "manger",
            package::SLEEP => "dormir",
            package::WANDER => "flâner",
            package::TRAVEL => "voyager",
            package::ACCOMPANY => "accompagner",
            package::USE_ITEM_AT => "se servir de",
            package::AMBUSH => "embusquer",
            package::FLEE => "fuir",
            package::CAST_MAGIC => "lancer un sort",
            package::SANDBOX => "vaquer",
            package::PATROL => "patrouiller",
            package::GUARD => "garder",
            package::DIALOGUE => "dialoguer",
            package::USE_WEAPON => "tirer",
            _ => "?",
        }
    }

    /// Le paquet est-il de service à cette heure du jour ?
    ///
    /// L'intervalle passe minuit sans se plaindre : un paquet de nuit commence à 22 h pour dix
    /// heures, et il faut qu'il vaille encore à 3 h du matin.
    pub fn on_duty(&self, hour: f32) -> bool {
        let Some(start) = self.hour else { return true };
        if self.duration <= 0.0 || self.duration >= 24.0 {
            return true;
        }
        (hour - start).rem_euclid(24.0) < self.duration
    }
}

/// Un triangle du maillage de navigation, et ce qu'il touche.
#[derive(Debug, Clone, Copy, Default)]
pub struct NavTriangle {
    /// Rangs des trois sommets dans le maillage.
    pub corners: [u16; 3],
    /// Rang du triangle voisin par chacune des trois arêtes, ou -1 s'il n'y en a pas.
    ///
    /// L'arête `n` est celle qui part du sommet `n`. Un -1 est soit un bord du monde jouable,
    /// soit une couture avec le maillage de la cellule d'à côté — c'est là que le raccord entre
    /// maillages se joue.
    pub neighbours: [i16; 3],
}

/// Le maillage de navigation d'une cellule (`NAVM`) : la surface où un personnage a le droit de
/// poser le pied.
///
/// Le jeu le dessine à la main dans son éditeur, escaliers et passerelles compris, et il porte la
/// hauteur du sol avec lui. C'est donc à la fois le plan de marche et le relief praticable —
/// beaucoup plus juste que le champ de hauteurs du terrain, qui ignore tout ce qui est bâti.
#[derive(Debug, Clone, Default)]
pub struct NavMesh {
    /// Cellule à laquelle il appartient.
    pub cell: u32,
    pub worldspace: u32,
    pub grid: Option<(i32, i32)>,
    /// Sommets, **déjà en coordonnées monde** : aucune transformation à appliquer.
    pub vertices: Vec<[f32; 3]>,
    pub triangles: Vec<NavTriangle>,
}

/// Un écran de chargement (`LSCR`) : une image et le texte affiché dessus.
#[derive(Debug, Clone)]
pub struct LoadScreen {
    /// Identifiant stable du conseil indépendamment de la langue.
    pub editor_id: String,
    /// Chemin de l'image, relatif au dossier `Textures\`.
    pub texture: String,
    /// Le paragraphe affiché — anecdote sur le monde ou conseil de jeu.
    pub text: String,
}

/// Une caractéristique du personnage (`AVIF`) : les sept du S.P.E.C.I.A.L., les compétences, et
/// les valeurs dérivées comme les points de vie ou la charge maximale.
#[derive(Debug, Clone)]
pub struct ActorValue {
    /// Nom complet, dans la langue de l'installation.
    pub name: String,
    /// Le paragraphe que le Pip-Boy affiche quand on la sélectionne (`DESC`).
    pub description: String,
    /// L'illustration du Vault Boy qui l'accompagne (`ICON`), relative à `textures\`.
    pub icon: String,
    /// Son abréviation (`ANAM`) : « END ».
    pub short: String,
}

/// L'identifiant d'éditeur de chaque caractéristique, dans l'ordre de leur numéro.
const VALUE_NAMES: [&str; 77] = [
    "aggression", "confidence", "energy", "responsibility", "mood", "strength", "perception", "endurance", "charisma",
    "intelligence", "agility", "luck", "actionpoints", "carryweight", "critchance", "healrate", "health", "meleedamage",
    "damageresist", "poisonresist", "radresist", "speedmultiplier", "fatigue", "karma", "xp", "perceptioncondition",
    "endurancecondition", "leftattackcondition", "rightattackcondition", "leftmobilitycondition", "rightmobilitycondition",
    "braincondition", "barter", "bigguns", "energyweapons", "explosives", "lockpick", "medicine", "meleeweapons", "repair",
    "science", "smallguns", "sneak", "speech", "throwing", "unarmed", "inventoryweight", "paralysis", "invisibility",
    "chameleon", "nighteye", "detectliferange", "fireresist", "waterbreathing", "radiationrads", "bloodymess",
    "unarmeddamage", "assistance", "electricresist", "frostresist", "energyresist", "empresist", "variable01", "variable02",
    "variable03", "variable04", "variable05", "variable06", "variable07", "variable08", "variable09", "variable10",
    "ignorecrippledlimbs", "dehydration", "hunger", "sleepdeprevation", "damagethreshold",
];

/// Une aptitude ou un trait (`PERK`).
///
/// Le même record sert aux deux : c'est le premier octet de `DATA` qui fait d'une aptitude un
/// trait, ceux qu'on choisit chez Doc Mitchell. `FalloutNV.esm` en compte dix, tous au niveau 1,
/// à un rang, jouables et visibles (`DATA` = `01 01 01 01 00`).
#[derive(Debug, Clone, Default)]
pub struct Perk {
    pub editor_id: String,
    pub name: String,
    pub description: String,
    /// L'illustration du Vault Boy, relative à `textures\`.
    pub icon: String,
    pub is_trait: bool,
    pub min_level: u8,
    pub ranks: u8,
    pub playable: bool,
    pub hidden: bool,
}

/// Ce qu'un script pilote, et donc à quelle cadence il tourne (`SCPT.SCHR`, champ de type).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptKind {
    /// Attaché à un objet : tourne pour chaque exemplaire posé dans le monde, à chaque image.
    /// 2 105 des 2 576 scripts du jeu.
    Object,
    /// Attaché à une quête : un seul exemplaire, et au ralenti — voir [`Quest::delay`]. 322 scripts.
    Quest,
    /// Attaché à un effet : ne tourne que le temps de l'effet. 148 scripts.
    Effect,
}

/// Un script du jeu (`SCPT`).
///
/// Le plugin livre le **texte source** de la totalité de ses 2 576 scripts, en plus du bytecode
/// compilé. C'est un cadeau : on peut analyser un langage lisible et documenté au lieu de
/// rétro-concevoir une machine à pile propriétaire, et les 829 Kio de `SCDA` sont ignorables.
#[derive(Debug, Clone)]
pub struct Script {
    pub editor_id: String,
    pub kind: ScriptKind,
    /// Le source, tel que livré, retours à la ligne compris.
    pub source: String,
    /// Noms des variables locales tels que le compilateur les a enregistrés (`SLSD`/`SCVR`).
    ///
    /// Redondant avec les déclarations qu'on lira dans le source — et c'est justement l'intérêt :
    /// les deux listes doivent coïncider, sinon c'est que le source est périmé par rapport au
    /// bytecode, ou que notre analyseur a mal lu.
    pub variables: Vec<String>,
    /// L'index que le compilateur a donné à chacune (`SLSD`), dans le même ordre.
    ///
    /// Les noms suffisent au script, mais pas aux conditions : `GetQuestVariable VCG01 13`
    /// désigne la variable par cet index, qui n'est pas son rang — les index commencent à 1 et
    /// sautent les variables effacées.
    pub indices: Vec<u32>,
}

/// Une entrée de journal d'une étape de quête (`QUST.QSDT`).
///
/// Presque toujours seule dans son étape : 946 des 954 étapes qui en portent une n'en ont qu'une.
/// Les huit autres en alignent plusieurs, départagées par des conditions — la même étape se
/// raconte alors différemment selon ce que le joueur a fait pour y arriver. C'est rare, mais ça
/// concerne des quêtes qu'on voit vraiment (`VMQTops`, `VMS33`), d'où la liste plutôt qu'un champ
/// unique qu'on écraserait en silence.
#[derive(Debug, Clone)]
pub struct QuestLogEntry {
    /// Le paragraphe inscrit au journal du Pip-Boy (`CNAM`), souvent vide : beaucoup d'étapes ne
    /// sont que de la comptabilité interne.
    pub text: String,
    /// Le script joué au franchissement (`SCTX`), sans en-tête ni `begin` : c'est un corps de bloc
    /// nu. 737 des 1 028 étapes du jeu en portent un.
    pub result: String,
    /// L'étape achève la quête (`QSDT` bit 0).
    pub completes: bool,
    /// L'étape la fait échouer (`QSDT` bit 1).
    pub fails: bool,
    /// Ce qu'il faut pour que l'entrée vaille (`CTDA`). Huit étapes du jeu en ont plusieurs, une par
    /// dénouement : otages en vie, Grands Khans trahis, RNC corrompue.
    pub conditions: Vec<dialogue::Condition>,
}

/// Une étape de quête (`QUST.INDX`).
///
/// L'avancement d'une quête est un simple numéro qui monte ; franchir une étape exécute son script
/// de résultat et, éventuellement, inscrit un paragraphe au journal.
#[derive(Debug, Clone)]
pub struct QuestStage {
    /// Numéro d'étape, celui que manipulent `SetStage` et `GetStage`. Va de 0 à 200 par pas de 10.
    pub index: u16,
    /// Entrées de journal, dans l'ordre du fichier. Vide pour les 74 étapes muettes du jeu, qui ne
    /// marquent qu'un passage.
    pub entries: Vec<QuestLogEntry>,
}

/// Un objectif de quête (`QUST.QOBJ`) : une ligne de la liste des choses à faire.
#[derive(Debug, Clone)]
pub struct QuestObjective {
    /// Numéro d'objectif, celui que manipulent `SetObjectiveDisplayed` et `SetObjectiveCompleted`.
    pub index: i32,
    /// Le texte affiché au joueur (`NNAM`), déjà dans la langue de l'installation.
    pub text: String,
    /// Références visées (`QSTA`), celles que la boussole et la carte pointent.
    pub targets: Vec<QuestTarget>,
}

/// Une référence visée par un objectif (`QSTA`), et quand elle compte.
#[derive(Debug, Clone, PartialEq)]
pub struct QuestTarget {
    pub form: u32,
    /// Son `CTDA` : la fleur tant qu'on ne l'a pas, la porte tant qu'on est dehors.
    pub conditions: Vec<dialogue::Condition>,
}

/// Une quête (`QUST`).
///
/// Le mot est trompeur : sur les 436 quêtes du jeu, la plupart ne sont pas des aventures mais des
/// porte-scripts. Une quête sans étape ni objectif sert seulement à faire tourner son script en
/// arrière-plan — c'est ainsi que le jeu anime la radio, les factions ou la météo scénarisée.
#[derive(Debug, Clone)]
pub struct Quest {
    pub editor_id: String,
    /// Le titre affiché (`FULL`). Vide pour les quêtes qui ne sont que des porte-scripts.
    pub name: String,
    /// FormID du script de quête (`SCRI`), ou 0.
    pub script: u32,
    /// La quête démarre avec la partie (`DATA` bit 0) : 281 des 436 quêtes.
    pub start_enabled: bool,
    /// Une étape déjà franchie peut l'être de nouveau (`DATA` bit 3).
    pub repeats: bool,
    /// Priorité d'affichage dans le Pip-Boy.
    pub priority: u8,
    /// Délai entre deux tours du script de quête, en secondes (`DATA`).
    ///
    /// C'est ce qui rend tenable d'avoir des centaines de scripts vivants : ils ne tournent pas à
    /// chaque image mais toutes les cinq secondes par défaut.
    pub delay: f32,
    /// Étapes, dans l'ordre du fichier — donc croissant.
    pub stages: Vec<QuestStage>,
    pub objectives: Vec<QuestObjective>,
}

#[derive(Debug, Default, Clone)]
pub struct EsmStats {
    pub records_total: usize,
    pub references_interior: usize,
    pub decompression_failures: usize,
}

#[derive(Default)]
pub struct EsmContents {
    /// La pose des corps que le plugin pose déjà tombés, par référence.
    pub laid: HashMap<u32, laid::Laid>,
    /// Objets de base indexés par FormID.
    pub base_objects: HashMap<u32, BaseObject>,
    /// Les effets partagés (`ADDN`) par numéro : ce qu'un `AddOnNode` d'un modèle désigne.
    pub addons: HashMap<i32, String>,
    /// Les modèles des lumières qui en ont un, baril en feu ou lampe de mineur.
    pub lamp_models: HashSet<String>,
    /// Les arbres SpeedTree, par modèle.
    pub trees: HashMap<String, Tree>,
    pub references: Vec<Reference>,
    pub lands: Vec<Land>,
    /// Cellules extérieures qui portent de l'eau, avec la cote de sa surface.
    pub waters: Vec<WaterCell>,
    pub water: water::Water,
    pub worldspaces: Vec<Worldspace>,
    /// Les lieux de la carte, y compris ceux dont le joueur ne sait encore rien.
    pub markers: Vec<map::Marker>,
    /// Textures de terrain (`LTEX`) : FormID -> chemin, relatif à `Textures\`.
    pub land_textures: HashMap<u32, String>,
    /// Carte de normales TXST.TX01 par LTEX, si le jeu en fournit une.
    pub land_normals: HashMap<u32, String>,
    /// Herbes semées par chaque texture de terrain (`LTEX.GNAM`), dans l'ordre du fichier.
    ///
    /// Vingt des quatre-vingt-neuf `LTEX` du jeu en portent, presque toujours trois.
    pub land_grass: HashMap<u32, Vec<u32>>,
    /// Matière Havok de chaque texture de terrain (`LTEX.HNAM`, premier octet).
    ///
    /// C'est elle, et non l'image, qui dit sous quel pied on marche : voir [`havok_material`].
    pub land_materials: HashMap<u32, u8>,
    /// Records `GRAS`, indexés par FormID.
    pub grasses: HashMap<u32, Grass>,
    /// Sources de lumière (`LIGH`), indexées par FormID.
    ///
    /// Elles se placent comme n'importe quel objet, par un `REFR` qui pointe dessus — mais elles
    /// n'ont pas de modèle, donc rien à dessiner : c'est le renderer qui en fait de la lumière.
    pub lights: HashMap<u32, Light>,
    /// Réglages de jeu numériques (`GMST`), indexés par leur nom d'éditeur en minuscules.
    ///
    /// C'est là que vivent les constantes du gameplay — vitesse de marche, hauteur de saut,
    /// portées de détection. Le `.ini` ne contient que les réglages du moteur ; tout ce qui
    /// touche au comportement du personnage est ici, dans le plugin, et donc modifiable par un mod.
    pub settings: HashMap<String, f32>,
    /// Réglages de type chaîne (`GMST` dont le nom commence par `s`), même indexation.
    ///
    /// Ce sont les libellés de toute l'interface — « Continuer », « Nouvelle partie »,
    /// « Chargement en cours. » — déjà traduits dans la langue de l'installation. Les lire plutôt
    /// que de les réécrire, c'est obtenir gratuitement la bonne langue et la bonne formulation.
    pub texts: HashMap<String, String>,
    /// Les sujets de dialogue (`DIAL`), par FormID, chacun avec la liste de ses répliques.
    pub topics: HashMap<u32, Topic>,
    /// Les répliques (`INFO`), par FormID : 23 247 dans le jeu de base.
    pub infos: HashMap<u32, Info>,
    /// Les conditions de chaque paquet d'IA qui en porte : c'est par elles que Doc Mitchell
    /// passe du chevet au testeur, puis à sa chaise, au fil des étapes de la quête.
    pub package_conditions: HashMap<u32, Vec<Condition>>,
    /// Les conditions qu'une quête impose à toutes ses répliques, celles d'avant sa première étape.
    pub quest_conditions: HashMap<u32, Vec<Condition>>,
    /// Le nom d'éditeur des types de voix (`VTYP`) : c'est aussi le nom du dossier des voix.
    pub voice_types: HashMap<u32, String>,
    /// Les messages qui ouvrent une boîte à boutons, par FormID.
    pub message_boxes: HashMap<u32, MessageBox>,
    /// Les listes de formes (`FLST`), par FormID.
    pub form_lists: HashMap<u32, Vec<u32>>,
    /// Écrans de chargement du plugin, dans l'ordre du fichier.
    pub load_screens: Vec<LoadScreen>,
    /// Caractéristiques du personnage (`AVIF`), indexées par identifiant d'éditeur en minuscules.
    pub actor_values: HashMap<String, ActorValue>,
    /// Aptitudes et traits (`PERK`), par FormID.
    pub perks: HashMap<u32, Perk>,
    /// Le verre des lunettes (`MOD3`), par FormID d'arme : `interface\HUD\mildotscope.NIF`.
    pub scopes: HashMap<u32, String>,
    /// Ce que les armes (`WEAP`) disent de leur tir, par FormID. Leur prix et leur poids sont
    /// dans [`EsmContents::items`], comme ceux de tout objet.
    pub weapons: HashMap<u32, Weapon>,
    /// Projectiles et effets de munitions (AMMO et AMEF).
    pub ballistics: ammo::Ballistics,
    /// Paramètres de vol par FormID du projectile.
    pub projectiles: HashMap<u32, Projectile>,
    /// Les explosions (`EXPL`), et les projectiles qui en portent une, par FormID.
    pub explosions: HashMap<u32, explosion::Explosion>,
    pub charges: HashMap<u32, explosion::Charge>,
    /// Membres dans l’ordre de chaque BPTD, indexés par le FormID de la fiche.
    pub body_parts: HashMap<u32, Vec<vats::Part>>,
    /// Les lambeaux que laisse un membre arraché (`DEBR`).
    pub debris: HashMap<u32, Vec<(u8, String)>>,
    /// Les styles de combat (`CSTY`), par FormID.
    pub combat_styles: HashMap<u32, combat_style::CombatStyle>,
    /// Météos (`WTHR`) indexées par FormID.
    pub weathers: HashMap<u32, Weather>,
    /// Climats (`CLMT`) indexés par FormID.
    pub climates: HashMap<u32, Climate>,
    /// Références d'acteurs (`ACHR`) : les gens et les bêtes posés sur la carte.
    ///
    /// Séparées des `references` parce qu'elles se résolvent tout autrement : un `REFR` pointe sur
    /// un objet qui porte son modèle, un `ACHR` sur un personnage dont le corps s'assemble à partir
    /// de sa race et de ses vêtements.
    pub actor_refs: Vec<Reference>,
    /// Personnages et créatures de base (`NPC_`, `CREA`), indexés par FormID.
    pub actors: HashMap<u32, Actor>,
    /// Les factions (`FACT`) et les communautés dont le joueur se fait connaître (`REPU`).
    pub factions: HashMap<u32, Faction>,
    pub reputations: HashMap<u32, Reputation>,
    /// Relations de combat statiques, ordonnées de la faction vers sa cible.
    pub faction_reactions: HashMap<(u32, u32), u32>,
    /// Les patrons peuvent désigner une liste de créatures ou de PNJ.
    pub leveled_actors: HashMap<u32, Vec<LeveledEntry>>,
    pub races: HashMap<u32, Race>,
    pub armors: HashMap<u32, Armor>,
    /// Ce qui se ramasse et se porte, indexé par FormID : armes, vêtements, nourriture,
    /// munitions, clés, notes et le reste. Voir [`parse_item`].
    pub items: HashMap<u32, Item>,
    /// Ceux que le jeu ne montre jamais au joueur : voir [`is_concealed`].
    pub concealed: HashSet<u32>,
    /// Les meubles où l'on dort.
    pub beds: HashSet<u32>,
    /// Les notes lisibles, y compris celles sans modèle que les scripts donnent au joueur.
    pub notes: HashMap<u32, Note>,
    /// Répertoires des terminaux, verrouillés ou non, y compris les sous-menus sans modèle.
    pub terminals: HashMap<u32, terminal::Directory>,
    /// Serrures, coffres et propriétaires, partagés avec la machine à scripts.
    pub stores: Arc<Stores>,
    /// Qui fait commerce, de quoi, et dans quel coffre.
    pub trade: trade::Trade,
    pub casinos: HashMap<u32, casino::Casino>,
    /// Ce qui revient quand le joueur s'absente.
    pub renewal: Arc<renewal::Renewal>,
    /// Ce qui s'use, et avec quoi on le répare.
    pub durability: durability::Durability,
    pub challenges: challenges::Challenges,
    /// Les interphones, les balises et les radios posées (`TACT`), avec leur type de voix, ou 0 : un
    /// interphone n'a que celle de qui lui répond.
    pub talkers: HashMap<u32, u32>,
    /// Les images des objets dans les menus (`ICON`).
    pub icons: HashMap<u32, String>,
    /// Les recettes de l'établi, du feu de camp et de la presse.
    pub recipes: HashMap<u32, recipes::Recipe>,
    /// Ce qui joue où : repères de musique, jeux de pistes, ambiances.
    pub soundscape: soundscape::Soundscape,
    /// Le bruit des armes sur chaque matière.
    pub impacts: impact::Impacts,
    /// Drogues, nourriture, capacités et aptitudes, partagées avec la machine à scripts.
    pub magic: Arc<magic::Magic>,
    /// Les sources de radiations posées dans le monde.
    pub radiation: Arc<Vec<radiation::Marker>>,
    /// Les gestes et ce qui les fait jouer, partagés avec la scène.
    pub gestures: Arc<gestures::Gestures>,
    /// Les caméras du V.A.T.S. (`CAMS`, `CPTH`).
    pub cameras: Arc<cameras::Cameras>,
    /// Les effets d'image (`IMAD`), partagés avec la machine à scripts.
    pub image_effects: Arc<HashMap<u32, image::ImageEffect>>,
    /// Les étalonnages (`IMGS`), que les pièces désignent par leur `XCIM`.
    pub looks: HashMap<u32, image::Look>,
    /// Le milieu de chaque modèle de porte (`OBND`), dans son repère. L'origine d'une porte est
    /// souvent sur ses gonds : 238 des 1 108 portes de passage l'ont à plus de 25 unités du milieu.
    pub door_centres: HashMap<u32, [f32; 3]>,
    /// La boîte des portes larges ou en puits, par objet de base, dans le repère du modèle : voir `wide_door`.
    pub door_boxes: HashMap<u32, [[f32; 3]; 2]>,
    /// Le verbe que certains objets substituent à « Ouvrir » ou « Activer » (`XATO`), sur l'objet
    /// de base ou sur la référence : « Cueillir la fleur de broc », « Jouer au blackjack ».
    pub action_texts: HashMap<u32, String>,
    /// Listes de niveau (`LVLI`), indexées par FormID.
    pub leveled_items: HashMap<u32, Vec<LeveledEntry>>,
    /// Celles qui donnent toutes leurs entrées (`LVLF`, bit 2) : l'arme avec ses munitions, la tenue
    /// avec son casque.
    pub leveled_sets: HashSet<u32>,
    /// Celles qui peuvent ne rien donner, et les chances sur cent que cela arrive (`LVLD`).
    pub leveled_misses: HashMap<u32, u8>,
    /// Paquets d'IA (`PACK`), indexés par FormID.
    pub packages: HashMap<u32, Package>,
    /// Maillages de navigation (`NAVM`) des cellules extérieures, dans l'ordre du fichier.
    pub nav_meshes: Vec<NavMesh>,
    /// Les abris que ces maillages signalent.
    pub covers: cover::Covers,
    /// Coiffures (`HAIR`), indexées par FormID.
    pub hairs: HashMap<u32, Hair>,
    /// Yeux (`EYES`) : FormID -> texture de l'iris.
    pub eyes: HashMap<u32, String>,
    /// Le nom et les drapeaux des mêmes yeux, pour le Reflectron.
    pub eye_features: HashMap<u32, Feature>,
    /// Les éléments du visage (`HDPT`) : sourcils, barbes, moustaches.
    pub head_parts: HashMap<u32, Feature>,
    /// Sons (`SOUN`), indexés par FormID.
    pub sounds: HashMap<u32, Sound>,
    /// Sons indexés par identifiant d'éditeur en minuscules.
    ///
    /// Les pas se retrouvent ainsi : le plugin ne dit nulle part « voici le son du pas gauche
    /// courant sur du sable », il nomme le record `FSTSandRunL` et s'en remet à la convention.
    pub sounds_by_name: HashMap<String, u32>,
    /// Sons attachés à un objet de base (`ACTI`, `DOOR`, `LIGH`, `MSTT`, `CONT`).
    pub object_sounds: HashMap<u32, ObjectSounds>,
    /// Pistes de musique (`MUSC`), indexées par FormID.
    pub music: HashMap<u32, MusicTrack>,
    /// Stations que le Pip-Boy peut capter, par nom dans la langue du plugin.
    pub stations: Vec<radio::Station>,
    /// Variables globales (`GLOB`) numériques, par identifiant d'éditeur en minuscules.
    ///
    /// Une seule sert pour l'instant : `TimeScale`, le rapport entre le temps réel et l'heure du
    /// jeu.
    pub globals: HashMap<String, f32>,
    /// Scripts (`SCPT`), indexés par FormID.
    pub scripts: HashMap<u32, Script>,
    /// Quêtes (`QUST`), indexées par FormID.
    pub quests: HashMap<u32, Quest>,
    /// Script attaché à un objet (`SCRI`) : FormID de l'objet -> FormID du script.
    ///
    /// Table à part plutôt que champ dans [`BaseObject`], parce que les porteurs n'ont rien en
    /// commun : 18 signatures différentes, dont des `NPC_` qui n'ont pas de modèle et ne passent
    /// donc jamais par [`BaseObject`].
    pub object_scripts: HashMap<u32, u32>,
    /// Tout record nommé, par identifiant d'éditeur en minuscules.
    ///
    /// Les scripts ne connaissent pas les FormID : ils écrivent `SetStage VMS38 10` ou
    /// `CraigBooneRef.AddItem …`. Sans cet index, aucun script n'est exécutable. 72 194 entrées,
    /// 1,6 Mio de texte, et aucune collision de casse dans tout le plugin.
    pub forms_by_name: HashMap<String, u32>,
    /// Les autres porteurs d'un nom que deux plugins donnent à deux records : dix noms, tous entre
    /// DLC. Voir [`Self::named`].
    pub(crate) homonyms: HashMap<String, Vec<u32>>,
    /// Objet de base de chaque référence posée (`REFR`, `ACHR`, `ACRE`), par FormID.
    ///
    /// Distinct de [`Self::references`], qui ne garde que les placements extérieurs parce qu'eux
    /// seuls se dessinent : cet index-ci couvre les 314 133 références du plugin, intérieurs
    /// compris. Il existe pour une seule raison — retrouver le script d'une référence, qui vient
    /// toujours de son objet de base et jamais d'elle-même.
    ///
    /// Les trois signatures comptent, y compris `ACRE` que rien d'autre ne lit : Rex, ED-E et
    /// Lily sont des créatures pour le plugin, et leurs scripts de compagnon portent les
    /// variables que le reste du jeu vient lire.
    pub bases: HashMap<u32, u32>,
    /// État initial des acteurs pour les scripts, même hors des cellules montées.
    pub disabled_actors: Vec<u32>,
    /// Qui les scripts déplacent, et vers où (`MoveTo`), par identifiants d'éditeur en minuscules.
    pub(crate) moves: HashSet<(String, String)>,
    /// Les `PlaceAtMe` des scripts, et les doublures qu'ils appellent : voir [`summon`].
    pub(crate) calls: Vec<summon::Call>,
    pub spares: Arc<summon::Spares>,
    /// Ce qui se détruit, par objet de base, et les références de ces objets.
    pub wrecks: Arc<HashMap<u32, wreck::Wreck>>,
    pub wreck_sites: Arc<HashMap<u32, wreck::Site>>,
    /// À qui les scripts imposent un paquet (`AddScriptPackage`), et lequel.
    pub(crate) orders: HashSet<(String, String)>,
    /// La référence à laquelle chacune est liée (`XLKR`) : les étapes d'une patrouille.
    pub links: Arc<HashMap<u32, u32>>,
    /// Ce que les scripts font paraître et disparaître.
    pub stage: Arc<stage::Stage>,
    /// Ce qui ne se montre que vu de certaines régions.
    pub vistas: Arc<vistas::Vistas>,
    /// L'étendue de chaque région (`REGN`).
    pub territories: Arc<HashMap<u32, vistas::Territory>>,
    /// Où sont posées les références qu'un script peut nommer ou atteindre par un lien.
    pub places: Arc<HashMap<u32, Standing>>,
    /// Les habitants qu'un script peut faire venir dans un lieu où ils ne vivent pas, posés là où il
    /// les enverrait : voir [`EsmContents::plan_moves`].
    pub travellers: HashMap<u32, Vec<Reference>>,
    /// Ceux dont la journée se passe en plusieurs lieux, et les portes entre ces lieux : voir [`commute`].
    pub commuters: Vec<commute::Commuter>,
    pub passages: commute::Passages,
    /// Les cellules closes du jeu et tout ce qu'elles contiennent, par FormID de cellule.
    ///
    /// Elles ne rejoignent pas [`Self::references`] parce qu'elles ne se chargent pas comme le
    /// reste : on n'en monte qu'une, celle où le joueur entre. Y verser leurs 145 409 références
    /// mêlerait 388 repères distincts au repère unique de la Mojave.
    pub interiors: HashMap<u32, Interior>,
    /// Dans quelle cellule se trouve chaque porte qu'un `XTEL` désigne comme destination.
    ///
    /// Une porte ne dit pas où elle mène : elle dit **quelle porte** elle rejoint, et c'est cette
    /// porte-là qui sait où elle se trouve. Cet index est donc ce qui transforme « franchir cette
    /// porte » en « monter cette cellule ». 1 108 entrées, une par destination du plugin.
    pub door_cells: HashMap<u32, u32>,
    /// Le texte des messages (`MESG`), par FormID.
    ///
    /// `ShowMessage` est la quatrième fonction la plus appelée du jeu — 974 appels. Sans ce texte
    /// elle n'aurait rien à afficher : le `FULL` d'un `MESG` n'est que son titre, le corps du
    /// message est dans `DESC`.
    pub messages: HashMap<u32, String>,
    /// Nom affichable (`FULL`) de tout record qui en porte un, par FormID.
    ///
    /// L'identifiant d'éditeur est un nom de code — `GSGoodspringsSign`, `VMS38` — que le joueur
    /// ne doit jamais voir. Celui-ci est le nom traduit, celui qui s'affichera sous le réticule
    /// quand on visera une porte. 33 983 records en portent un.
    ///
    /// Une référence peut en porter un elle-même, qui l'emporte alors sur celui de son objet de
    /// base : 761 placements sont ainsi renommés à la main. Comme tout est indexé par FormID dans
    /// la même table, il suffit d'interroger la référence avant son objet — voir [`Self::name_of`].
    pub names: HashMap<u32, String>,
    /// Les plugins lus, par rang : l'octet haut de leurs FormID, et leur nom en minuscules. C'est
    /// sous ce nom que le jeu range leurs voix et leurs visages.
    pub plugins: Vec<(u8, String)>,
    pub stats: EsmStats,
}

impl EsmContents {
    /// Cartouches proposées au joueur, dans l'ordre de la liste puis de ses ajouts en jeu.
    /// Une arme qui désigne directement une cartouche n'hérite d'aucune liste.
    pub fn ammo_options(&self, weapon: &Weapon, additions: &[u32]) -> Vec<u32> {
        if !(3..=9).contains(&weapon.anim_type) || weapon.ammo == 0 {
            return Vec::new();
        }
        let (base, extra) = if weapon.ammo_list == 0 {
            (std::slice::from_ref(&weapon.ammo), &[][..])
        } else {
            let Some(list) = self.form_lists.get(&weapon.ammo_list) else { return Vec::new() };
            (list.as_slice(), additions)
        };
        let mut options = Vec::new();
        for &id in base.iter().chain(extra) {
            if id != 0 && !self.concealed.contains(&id)
                && self.items.get(&id).is_some_and(|item| item.kind == ItemKind::Ammo)
                && !options.contains(&id)
            {
                options.push(id);
            }
        }
        options
    }

    /// Range les petits mondes parmi les lieux où l'on entre par une porte.
    ///
    /// New Vegas n'est pas dans la Mojave : Freeside, le Strip, le Fort et les ruines de Boulder
    /// City sont des `WRLD` à part, chacun avec son repère, et l'histoire passe par tous. Le plus
    /// peuplé tient en 6 400 références, là où la Mojave en compte 148 000 : c'est la taille d'une
    /// grande pièce, et on les monte comme telle, à la première porte franchie. Un tel lieu porte le
    /// FormID de son `WRLD`.
    ///
    /// Seuls ceux où une porte mène sont rangés : l'enclos `FFEncounterWorld`, où le jeu garde ses
    /// rencontres en attente, n'est pas un endroit où aller. Ceux des DLC le sont tous dès qu'ils
    /// contiennent quelque chose : c'est un script, et non une porte, qui envoie à Dry Wells.
    pub fn open_worlds(&mut self, main: u32) {
        self.open_worlds_in(main, &|_| true);
    }

    /// Comme pour la carte entière, mais si un habitant peut venir en plusieurs
    /// endroits dehors, le préparer de préférence dans la zone que le jeu va monter.
    pub fn open_worlds_in(&mut self, main: u32, in_region: &dyn Fn(&[f32; 3]) -> bool) {
        // Un GRUP peut survivre au WRLD supprimé par un autre plugin. Sans
        // déclaration du monde, il n'y aura ni lieu ni porte d'arrivée à y ranger.
        let declared: HashSet<_> = self.worldspaces.iter().map(|w| w.form_id).collect();
        let worlds: HashMap<u32, u32> = self.references.iter()
            .filter(|r| r.worldspace != main && declared.contains(&r.worldspace))
            .map(|r| (r.form_id, r.worldspace))
            .collect();
        let doors = self.references.iter().chain(self.interiors.values().flat_map(|c| &c.references));
        let mut reached: HashSet<u32> = HashSet::new();
        for door in doors.filter_map(|r| r.teleport).map(|t| t.door) {
            if let Some(&world) = worlds.get(&door) {
                self.door_cells.insert(door, world);
                reached.insert(world);
            }
        }
        reached.extend(worlds.values().filter(|&&world| world >> 24 != 0));
        for world in self.worldspaces.iter().filter(|w| reached.contains(&w.form_id)) {
            let place = Interior {
                editor_id: world.editor_id.clone(),
                name: self.names.get(&world.form_id).cloned().unwrap_or_default(),
                open: true,
                ..Default::default()
            };
            self.interiors.insert(world.form_id, place);
        }
        for (list, actors) in [(&mut self.references, false), (&mut self.actor_refs, true)] {
            // Garder les objets du dehors dans leur tableau. Les autres rejoignent
            // directement leur lieu, dans l'ordre du fichier, sans liste intermédiaire.
            for reference in list.extract_if(.., |r| reached.contains(&r.worldspace)) {
                let place = self.interiors.get_mut(&reference.worldspace).expect("rangé juste au-dessus");
                if actors { place.actors.push(reference) } else { place.references.push(reference) }
            }
        }
        self.plan_commutes(main);
        self.plan_moves(main, in_region);
        self.plan_summons(main);
        self.plan_wrecks(main);
        self.plan_renewal(main);
        // Les repères et les épaves sont en place. Rendre l'espace des autres mondes.
        self.references.shrink_to_fit();
        self.actor_refs.shrink_to_fit();
        for land in Arc::make_mut(&mut self.territories).values_mut() {
            land.settle(main);
        }
    }

    /// Prépare les déplacements que les scripts commandent.
    ///
    /// Une histoire se joue rarement où ses personnages habitent : Benny est au Tops puis au Fort,
    /// les gardes du King descendent dans la rue, et le jeu les y met d'un `MoveTo`. Or un corps se
    /// lit et se place avec son lieu. Chaque lieu apprend donc d'avance qui peut y venir — 311
    /// venues, pour 171 habitants — et les garde absents jusque-là.
    ///
    /// Les destinations tenues dans une variable échappent à ce relevé : ce sont surtout des
    /// rencontres au hasard, qui restent dans leur propre lieu.
    fn plan_moves(&mut self, main: u32, in_region: &dyn Fn(&[f32; 3]) -> bool) {
        // Les scripts nomment des références, et les paquets qu'ils imposent en visent d'autres.
        let goals = self.packages.values().filter_map(|pack| match pack.place {
            Place::Reference(form) => Some(form),
            _ => None,
        });
        let mut wanted: HashSet<u32> = self.forms_by_name.values().copied().chain(goals).collect();
        let outside = self.references.iter().chain(&self.actor_refs).filter(|r| r.worldspace == main);
        let all = || {
            let inside = self.interiors.iter();
            let inside = inside.flat_map(|(&place, c)| c.references.iter().chain(&c.actors).map(move |r| (place, r)));
            outside.clone().map(|r| (0, r)).chain(inside)
        };
        // Réunir les cibles au relevé des liens pour ne chercher chaque
        // placement qu'une fois. Zéro est de loin la valeur la plus courante.
        let mut links = HashMap::new();
        let mut unlinked = false;
        for (_, r) in all() {
            if r.linked == 0 {
                unlinked = true;
            } else {
                wanted.insert(r.linked);
                links.insert(r.form_id, r.linked);
            }
        }
        if unlinked {
            wanted.insert(0);
        }
        wanted.extend(self.markers.iter().map(|m| m.arrival));
        let mut places = HashMap::new();
        for (place, r) in all() {
            if wanted.contains(&r.form_id) {
                places.insert(r.form_id, Standing { place, position: r.position, yaw: r.rotation[2] });
            }
        }
        // Un seul corps par lieu. Dehors, un repère trop loin de la zone chargée
        // écarterait le corps tout entier, même si un autre repère est tout près.
        let mut venues: HashMap<u32, HashMap<u32, Standing>> = HashMap::new();
        let mut visit = |who: u32, target: Standing| {
            let kept = venues.entry(who).or_default().entry(target.place).or_insert(target);
            if target.place == 0 && !in_region(&kept.position) && in_region(&target.position) {
                *kept = target;
            }
        };
        // Les deux ensembles de noms n'ont pas d'ordre. À portée égale, garder
        // les MoveTo avant les paquets imposés, puis le plus petit FormID du repère.
        let mut commands = Vec::with_capacity(self.moves.len() + self.orders.len());
        for (who, to) in &self.moves {
            if let (Some(&who), Some(&to)) = (self.forms_by_name.get(who), self.forms_by_name.get(to)) {
                commands.push((who, false, to));
            }
        }
        for (who, package) in &self.orders {
            let (Some(&who), Some(package)) = (self.forms_by_name.get(who), self.forms_by_name.get(package)) else { continue };
            if let Some(Place::Reference(goal)) = self.packages.get(package).map(|p| p.place) {
                commands.push((who, true, goal));
            }
        }
        commands.sort_unstable();
        for (who, _, goal) in commands {
            if let (Some(home), Some(&target)) = (places.get(&who), places.get(&goal))
                && home.place != target.place
            {
                visit(who, target);
            }
        }
        // Les paquets de l'habitant sont déjà dans l'ordre de priorité.
        for commuter in &self.commuters {
            for target in commuter.jobs.iter().flat_map(|(_, at)| at).filter(|at| at.place != commuter.home.place) {
                visit(commuter.form, *target);
            }
        }
        let mut travellers: HashMap<u32, Vec<Reference>> = HashMap::new();
        let actors = self.actor_refs.iter().chain(self.interiors.values().flat_map(|c| &c.actors));
        for actor in actors {
            for (&place, target) in venues.get(&actor.form_id).into_iter().flatten() {
                let open = place == 0 || self.interiors.get(&place).is_some_and(|c| c.open);
                travellers.entry(place).or_default().push(Reference {
                    position: target.position,
                    rotation: [0.0, 0.0, target.yaw],
                    worldspace: match place {
                        0 => main,
                        place if open => place,
                        _ => 0,
                    },
                    cell_form: place,
                    initially_disabled: true,
                    ..actor.clone()
                });
            }
        }
        // Le même ordre à chaque lancement : c'est lui qui numérote les habitants d'un lieu.
        for list in travellers.values_mut() {
            list.sort_by_key(|r| r.form_id);
        }
        self.links = Arc::new(links);
        self.places = Arc::new(places);
        self.travellers = travellers;
    }

    /// Retrouve un worldspace par son identifiant d'éditeur (insensible à la casse).
    pub fn worldspace_by_editor_id(&self, editor_id: &str) -> Option<&Worldspace> {
        self.worldspaces.iter().find(|w| w.editor_id.eq_ignore_ascii_case(editor_id))
    }

    /// Le monde à ciel ouvert de ce lieu, par son nom d'éditeur : `main` pour le dehors.
    pub fn world_named(&self, place: u32, main: &str) -> Option<String> {
        match place {
            0 => Some(main.to_string()),
            _ => self.worldspaces.iter().find(|w| w.form_id == place).map(|w| w.editor_id.clone()),
        }
    }

    /// Nom affichable d'une référence posée : le sien s'il a été redéfini, sinon celui de son
    /// objet de base.
    ///
    /// L'ordre compte : 761 placements portent un nom qui n'est pas celui de leur modèle — une
    /// porte générique devient « Porte du Prospector Saloon » à l'endroit précis où elle est
    /// posée. Interroger l'objet de base d'abord effacerait ces 761 exceptions.
    pub fn name_of(&self, reference: &Reference) -> Option<&str> {
        self.names
            .get(&reference.form_id)
            .or_else(|| self.names.get(&reference.base_id))
            .map(String::as_str)
    }

    fn christen(&mut self, name: String, form: u32) {
        use std::collections::hash_map::Entry;
        match self.forms_by_name.entry(name) {
            Entry::Vacant(free) => {
                free.insert(form);
            }
            Entry::Occupied(mut held) => {
                let other = held.insert(form);
                if other != form {
                    self.homonyms.entry(held.key().clone()).or_default().push(other);
                }
            }
        }
    }

    /// Le record qu'un nom désigne pour le script `asker` : celui de son propre plugin si plusieurs
    /// le portent. Cinq DLC ont ainsi chacun leur `WeapNVDLC00Faderator`.
    pub fn named(&self, name: &str, asker: u32) -> Option<u32> {
        let name = name.to_ascii_lowercase();
        let near = self.homonyms.get(&name).into_iter().flatten().find(|&&form| form >> 24 == asker >> 24);
        let last = self.forms_by_name.get(&name).copied();
        last.filter(|form| form >> 24 == asker >> 24).or(near.copied()).or(last)
    }

    /// Le nom du plugin qui déclare ce record, et son numéro **dans ce plugin** : c'est ainsi que
    /// le jeu nomme les fichiers de voix et de visage, `honesthearts.esm\00008a38_0.dds`.
    pub fn filed_under(&self, form: u32) -> (&str, u32) {
        let owner = self.plugins.iter().find(|&&(rank, _)| u32::from(rank) == form >> 24);
        (owner.map_or("falloutnv.esm", |(_, name)| name), form & 0x00FF_FFFF)
    }

    /// Valeur d'un `GMST`, ou `default` s'il est absent du plugin.
    pub fn setting(&self, name: &str, default: f32) -> f32 {
        self.settings.get(&name.to_lowercase()).copied().unwrap_or(default)
    }

    /// Libellé d'un `GMST` de type chaîne, ou `default` s'il est absent.
    ///
    /// Le repli n'est pas là pour être joli : il permet au moteur de démarrer sur une
    /// installation partielle, ou sur un plugin qui aurait renommé un réglage.
    pub fn text<'a>(&'a self, name: &str, default: &'a str) -> &'a str {
        self.texts.get(&name.to_lowercase()).map(String::as_str).unwrap_or(default)
    }

    /// Le nom et l'abréviation d'une caractéristique, par son numéro ; vides si elle n'en a pas.
    pub fn value_label(&self, code: u32) -> (&str, &str) {
        let value = VALUE_NAMES.get(code as usize).and_then(|name| self.actor_values.get(&format!("av{name}")));
        value.map_or(("", ""), |v| (v.name.as_str(), v.short.as_str()))
    }

    /// Nom complet d'une caractéristique (`AVIF`), ou `default`.
    pub fn actor_value<'a>(&'a self, editor_id: &str, default: &'a str) -> &'a str {
        self.actor_values
            .get(&editor_id.to_lowercase())
            .map(|v| v.name.as_str())
            .filter(|n| !n.is_empty())
            .unwrap_or(default)
    }

    /// Valeur d'une variable globale (`GLOB`), ou `default`.
    pub fn global(&self, name: &str, default: f32) -> f32 {
        self.globals.get(&name.to_lowercase()).copied().unwrap_or(default)
    }

    /// Le climat d'un worldspace, ou celui par défaut s'il n'en déclare pas.
    pub fn climate_of(&self, worldspace: u32) -> Climate {
        self.worldspaces
            .iter()
            .find(|w| w.form_id == worldspace)
            .and_then(|w| self.climates.get(&w.climate))
            .cloned()
            .unwrap_or_default()
    }

    /// Complète un personnage avec ce que ses modèles (`TPLT`) lui lèguent.
    ///
    /// Le jeu peuple la Mojave de figurants qui ne déclarent ni race ni inventaire et renvoient à
    /// un personnage commun ; sans suivre ce lien, ils n'auraient ni corps ni vêtements. Chaque
    /// champ absent est repris du premier ancêtre qui le remplit, ce qui est le comportement du
    /// moteur quand la case « hériter » correspondante est cochée — et elle l'est presque
    /// toujours. La chaîne est bornée : un plugin mal formé pourrait la refermer sur elle-même.
    pub fn resolved_actor(&self, base_id: u32) -> Option<Actor> {
        const MAX_DEPTH: usize = 8;

        let mut resolved = self.actors.get(&base_id)?.clone();
        let mut next = resolved.template;
        let mut traits = resolved.template_flags & TEMPLATE_TRAITS != 0;
        // ACBS+22, groupes indépendants (xEdit, wbDefinitionsFNV, wbTemplateFlags).
        // Le gecko VCG02 hérite du modèle, mais conserve ses 20 PV au lieu de 65.
        let mut inherit = resolved.template_flags;
        for _ in 0..MAX_DEPTH {
            if next == 0 {
                break;
            }
            // Comme pour les vêtements, la distribution initiale prend le premier
            // palier et reste stable au rechargement. Une liste peut en citer une autre.
            if let Some(entries) = self.leveled_actors.get(&next) {
                let Some(picked) = lowest_entry(entries, shuffle(base_id ^ next)) else { break };
                next = picked;
                continue;
            }
            let Some(parent) = self.actors.get(&next) else { break };
            if inherit & 0x02 != 0 {
                resolved.stats = parent.stats;
            }
            if inherit & 0x10 != 0 {
                resolved.aggression = parent.aggression;
                resolved.assistance = parent.assistance;
                resolved.confidence = parent.confidence;
                resolved.combat_style = parent.combat_style;
                resolved.services = parent.services;
            }
            if inherit & 0x04 != 0 {
                resolved.factions.clone_from(&parent.factions);
            }
            if inherit & 0x80 != 0 {
                resolved.essential = parent.essential;
                resolved.allow_pc_dialogue = parent.allow_pc_dialogue;
            }
            inherit &= parent.template_flags;
            // Le karma fait partie des traits, pour une créature comme pour une personne.
            if inherit & TEMPLATE_TRAITS != 0 {
                resolved.karma = parent.karma;
            }
            if traits && parent.race != 0 {
                resolved.race = parent.race;
                resolved.female = parent.female;
                resolved.hair = parent.hair;
                resolved.head_parts.clone_from(&parent.head_parts);
                resolved.face.clone_from(&parent.face);
                resolved.hair_color = parent.hair_color;
                resolved.eyes = parent.eyes;
                resolved.face_owner = next;
                // Le type de voix fait partie des traits : un figurant qui reprend le visage de
                // son patron en reprend aussi la voix.
                resolved.voice = parent.voice;
                traits = parent.template_flags & TEMPLATE_TRAITS != 0;
            }
            if resolved.race == 0 {
                resolved.race = parent.race;
                resolved.female = parent.female;
            }
            if resolved.hair == 0 {
                resolved.hair = parent.hair;
            }
            if resolved.voice == 0 {
                resolved.voice = parent.voice;
            }
            if resolved.factions.is_empty() {
                resolved.factions.clone_from(&parent.factions);
            }
            if resolved.inventory.is_empty() {
                resolved.inventory.clone_from(&parent.inventory);
                resolved.stock.clone_from(&parent.stock);
            }
            if resolved.creature && (traits || resolved.body_data == 0) && parent.body_data != 0 {
                resolved.body_data = parent.body_data;
                traits = parent.template_flags & TEMPLATE_TRAITS != 0;
            }
            if resolved.model.is_empty() {
                resolved.model.clone_from(&parent.model);
            }
            // Le corps d'une créature va avec son squelette : on reprend les deux du même patron.
            if resolved.parts.is_empty() && resolved.model.eq_ignore_ascii_case(&parent.model) {
                resolved.parts.clone_from(&parent.parts);
            }
            // Les paquets, eux, ne se devinent pas à ce que le champ est vide : c'est une case
            // cochée qui le dit, et il faut la reprendre du patron pour savoir si la chaîne
            // continue au-delà de lui.
            if resolved.template_flags & TEMPLATE_PACKAGES != 0 {
                resolved.packages.clone_from(&parent.packages);
                resolved.template_flags = parent.template_flags;
            }
            next = parent.template;
        }
        Some(resolved)
    }

    /// Déroule un objet d'inventaire jusqu'aux objets concrets qu'il désigne.
    ///
    /// Un personnage ne cite presque jamais un vêtement directement : il cite une liste de niveau,
    /// qui en cite d'autres, et seule la dernière contient des `ARMO`. Sur les habitants de
    /// Goodsprings, la totalité des entrées d'inventaire sont des `LVLI` — sans ce déroulé, toute
    /// la Mojave se promène en sous-vêtements.
    ///
    /// Le niveau retenu est le plus bas que la liste propose : c'est ce que le moteur donnerait à
    /// un joueur qui vient de commencer, donc l'équipement de début de partie. Entre plusieurs
    /// entrées de même niveau, `seed` tranche — le FormID du personnage, ce qui fait que deux
    /// figurants différents ne portent pas la même tenue tout en gardant un monde reproductible
    /// d'une exécution à l'autre.
    /// Les vêtements que ce personnage porte vraiment, par FormID d'`ARMO`.
    ///
    /// L'inventaire ne cite qu'exceptionnellement un vêtement : il cite des listes de niveau, à
    /// dérouler jusqu'aux `ARMO` qu'elles finissent par contenir. Un personnage porte souvent
    /// plusieurs pièces qui se recouvrent — une tenue *et* un chapeau *et* des lunettes — et
    /// seule la première à réclamer un emplacement le remplit ; une pièce sans modèle pour son
    /// sexe ne se porte pas. C'est la règle qui l'habille à l'écran, et celle qui compte son
    /// armure : ce qu'on voit sur lui est ce qui le protège.
    pub fn worn(&self, actor: &Actor, seed: u32) -> Vec<u32> {
        layer(self.closet(actor, seed).into_iter(), |item| self.armors[item].slots)
    }

    /// Toutes les tenues qu'il possède et qui se voient sur lui, dans l'ordre de son inventaire.
    pub fn closet(&self, actor: &Actor, seed: u32) -> Vec<u32> {
        let items = actor.inventory.iter().flat_map(|&item| self.unroll_item(item, seed));
        items.filter(|item| self.armors.get(item).is_some_and(|armor| armor.model(actor.female).is_some())).collect()
    }

    /// La race qui parle pour toutes celles de même peau : 24 races, mais cinq peaux par sexe.
    /// Une tenue ne se lit donc qu'une fois par peau, et non une fois par race.
    pub fn skin_race(&self, race: u32, female: bool) -> u32 {
        let Some(mine) = self.races.get(&race) else { return race };
        let alike = self.races.iter().filter(|(_, other)| mine.same_skin(other, female));
        alike.map(|(&id, _)| id).min().unwrap_or(race)
    }

    /// Le seuil de dégâts de ce que porte ce personnage : la somme de ses pièces.
    pub fn worn_threshold(&self, actor: &Actor, seed: u32) -> f32 {
        self.worn(actor, seed).iter().filter_map(|id| self.armors.get(id)).map(|a| a.threshold).sum()
    }

    pub fn unroll_item(&self, item: u32, seed: u32) -> Vec<u32> {
        let mut found = Vec::new();
        self.unroll_into(item, seed, 0, &mut found);
        found
    }

    fn unroll_into(&self, item: u32, seed: u32, depth: usize, found: &mut Vec<u32>) {
        /// Les listes du jeu s'imbriquent sur trois ou quatre niveaux ; au-delà, c'est un cycle.
        const MAX_DEPTH: usize = 8;

        let Some(entries) = self.leveled_items.get(&item) else {
            // Ce n'est plus une liste : c'est l'objet lui-même.
            return found.push(item);
        };
        if depth >= MAX_DEPTH {
            return;
        }
        // Le tirage est mêlé à l'identité de la liste : un même personnage ne prend donc pas la
        // même branche dans deux listes différentes, et sert aussi de graine à l'étage suivant.
        let draw = shuffle(seed ^ item);
        // `Raider2WeaponGunBackup25` ne donne son pistolet de secours qu'une fois sur quatre.
        let miss = self.leveled_misses.get(&item).copied().unwrap_or(0);
        if shuffle(draw ^ item) % 100 < u32::from(miss) {
            return;
        }
        // Un pillard tient son fusil de `WithAmmoNVCaravanShotgunLoot`, qui range à côté trois sortes
        // de munitions : n'en prendre qu'une entrée le désarmerait trois fois sur quatre.
        if self.leveled_sets.contains(&item) {
            let floor = entries.iter().map(|e| e.level).min();
            for entry in entries.iter().filter(|e| Some(e.level) == floor) {
                self.unroll_into(entry.item, draw, depth + 1, found);
            }
            return;
        }
        let Some(picked) = lowest_entry(entries, draw) else { return };
        self.unroll_into(picked, draw, depth + 1, found);
    }
}

/// Empile des tenues : chacune ne se porte que si elle couvre quelque chose de plus que les précédentes.
pub fn layer(items: impl Iterator<Item = u32>, slots: impl Fn(&u32) -> u32) -> Vec<u32> {
    let mut covered = 0;
    items
        .filter(|item| {
            let more = slots(item) & !covered != 0;
            covered |= slots(item);
            more
        })
        .collect()
}

fn lowest_entry(entries: &[LeveledEntry], draw: u32) -> Option<u32> {
    let floor = entries.iter().map(|e| e.level).min()?;
    let mut lowest = entries.iter().filter(|e| e.level == floor);
    lowest.nth(draw as usize % lowest.clone().count()).map(|e| e.item)
}

/// Brasse un entier de façon que chaque bit d'entrée touche chaque bit de sortie.
///
/// Un simple décalage ne suffit pas ici : c'est le **reste** de la division qui est lu, donc toute
/// l'information doit descendre jusqu'aux bits de poids faible. Une rotation de neuf crans laisse
/// justement les neuf derniers bits à zéro, ce qui fige le tirage sur la première entrée de toute
/// liste de taille paire — soit la moitié des listes du jeu, habillées à l'identique.
fn shuffle(seed: u32) -> u32 {
    let mut mixed = seed;
    mixed ^= mixed >> 16;
    mixed = mixed.wrapping_mul(0x7feb_352d);
    mixed ^= mixed >> 15;
    mixed = mixed.wrapping_mul(0x846c_a68b);
    mixed ^ (mixed >> 16)
}

/// Types de records lus avant même qu'une zone existe : les libellés, les écrans de chargement,
/// les noms des caractéristiques, le catalogue sonore, les globales à relier lors d'un import FOS,
/// et les aptitudes, dont les traits que la création du personnage propose.
///
/// Les sons y figurent parce que le menu principal en fait déjà usage — un clic doit s'entendre
/// avant que la moindre cellule ne soit chargée. Les 3 190 `SOUN` et 20 `MUSC` ne coûtent que
/// deux millisecondes de plus, à comparer aux trois secondes du plugin entier.
pub const INTERFACE_GROUPS: &[&[u8; 4]] = &[b"GMST", b"LSCR", b"AVIF", b"SOUN", b"MUSC", b"GLOB", b"PERK"];

/// Lit et décode un plugin complet, seul. Pour le jeu et ses DLC, voir [`LoadOrder::load`].
#[cfg(test)]
pub fn load(path: &Path) -> io::Result<EsmContents> {
    load_groups(path, None)
}

/// Lit un plugin en ne décodant que certains groupes de premier niveau.
///
/// Un `.esm` est trié par type de record, et chaque groupe de premier niveau annonce sa taille :
/// on peut donc sauter d'un bond ceux qui ne servent pas, sans les lire ni les décompresser. Le
/// menu principal doit s'afficher tout de suite, et il n'a besoin que de trois groupes minuscules
/// au milieu des 246 Mo du plugin — le monde, lui, attendra que le joueur demande à y entrer.
#[cfg(test)]
pub fn load_groups(path: &Path, groups: Option<&[&[u8; 4]]>) -> io::Result<EsmContents> {
    LoadOrder::single(path).load(groups)
}

/// Un GRUP ouvert : où il se termine, et de quel type il est.
struct OpenGroup {
    end: usize,
    kind: i32,
    label: u32,
}

/// Lit un plugin déjà en mémoire, seul.
#[cfg(test)]
pub fn parse_groups(data: &[u8], groups_wanted: Option<&[&[u8; 4]]>) -> EsmContents {
    parse_sources(&[load_order::Source::alone(data)], groups_wanted, None)
}

/// Lit des plugins à la suite, chacun remplaçant les records des précédents : voir [`load_order`].
///
/// `groups_wanted` restreint le parcours à certains groupes de premier niveau ; `None` décode tout.
fn parse_sources(
    sources: &[load_order::Source],
    groups_wanted: Option<&[&[u8; 4]]>,
    region: Option<TerrainRegion<'_>>,
) -> EsmContents {
    let mut merge = load_order::Merge::new(sources, groups_wanted);
    let mut data: &[u8] = &[];
    let mut out = EsmContents::default();
    let mut borrowed = Vec::new();
    let mut radio = radio::Index::default();
    let mut stores = Stores::default();
    let mut renewal = renewal::Renewal::default();
    let mut magic = magic::Magic::default();
    let mut irradiated = Vec::new();
    let mut gestures = gestures::Gestures::default();
    let mut cameras = cameras::Cameras::default();
    let mut image_effects = HashMap::new();
    let mut staged = stage::Notes::default();
    let mut lookouts = vistas::Vistas::default();
    let mut territories = HashMap::new();
    // À qui appartient la cellule qu'on traverse, et donc tout ce qu'elle contient sans le dire.
    let mut cell_owner = 0u32;
    let mut groups: Vec<OpenGroup> = Vec::new();
    let mut pos = 0usize;

    // Contexte courant, hérité des GRUP et des CELL déjà traversés.
    let mut worldspace: u32 = 0;
    let mut cell_coords: Option<(i32, i32)> = None;
    // La cellule qu'on traverse : les références qui suivent lui appartiennent jusqu'à la
    // prochaine `CELL`.
    let mut cell_form: u32 = 0;
    // Tampon réutilisé pour la décompression, pour ne pas réallouer à chaque record compressé.
    let mut scratch: Vec<u8> = Vec::new();
    let mut decoder = None;
    let mut terrain = terrain::Batch::default();
    let mut pending = Vec::new();

    // Résolution `LTEX -> TXST -> chemin` : les deux records peuvent apparaître dans n'importe
    // quel ordre, donc on relie les deux tables une fois le fichier entièrement parcouru.
    let mut ltex_to_txst: HashMap<u32, u32> = HashMap::new();
    let mut txst_images = HashMap::new();
    // Les textures de rechange, qui citent elles aussi des `TXST` : par record et par modèle, celui
    // qu'on voit posé, puis celui de l'homme et celui de la femme.
    let mut texture_sets: HashMap<u32, [String; 6]> = HashMap::new();
    let mut outfits: HashMap<(u32, usize), Vec<(String, u32)>> = HashMap::new();

    // Modèles d'éclairage (`LGTM`) et ce que chaque cellule leur emprunte (`LTMP` + `LNAM`). Le
    // record peut venir après les cellules qui s'en réclament, d'où la résolution différée : 273
    // des 388 intérieurs héritent ainsi tout ou partie de leur ambiance.
    let mut light_templates: HashMap<u32, Lighting> = HashMap::new();
    let mut inherits: Vec<(u32, u32, u32)> = Vec::new();

    while merge.advance(&mut data, &mut pos) {
        // Un nouveau fichier : rien de ce qui était ouvert dans le précédent ne vaut plus.
        if pos == 0 {
            groups.clear();
            (worldspace, cell_coords, cell_form, cell_owner) = (0, None, 0, 0);
            terrain = terrain::Batch::default();
        }
        // On referme les GRUP dont on a dépassé la fin.
        while groups.last().is_some_and(|g| pos >= g.end) {
            let closed = groups.pop();
            // En sortant d'un GRUP « enfants de worldspace », on quitte ce worldspace.
            if closed.is_some_and(|g| g.kind == GRUP_WORLD_CHILDREN) {
                worldspace = 0;
                cell_coords = None;
            }
        }

        let header_start = pos;
        let sig = &data[pos..pos + 4];
        let size = u32_at(data, pos + 4) as usize;

        if sig == b"GRUP" {
            let kind = u32_at(data, pos + 12) as i32;
            let label = merge.label(kind, u32_at(data, pos + 8));
            // `size` inclut l'en-tête ; on se protège d'une taille aberrante qui bouclerait.
            let end = header_start.saturating_add(size.max(HEADER_SIZE)).min(data.len());

            // Le label d'un groupe de premier niveau n'est pas un FormID mais la signature des
            // records qu'il contient : c'est ce qui permet de l'écarter en bloc.
            if let Some(wanted) = groups_wanted.filter(|_| kind == GRUP_TOP) {
                let label = &data[header_start + 8..header_start + 12];
                if !wanted.iter().any(|g| g.as_slice() == label) {
                    pos = end;
                    continue;
                }
            }

            if kind == GRUP_WORLD_CHILDREN {
                worldspace = label;
            }
            groups.push(OpenGroup { end, kind, label });
            pos += HEADER_SIZE;
            continue;
        }

        let flags = u32_at(data, pos + 8);
        let form_id = merge.form(u32_at(data, pos + 12));
        pos += HEADER_SIZE;

        // Un fichier coupé net : ce qui suit est perdu, mais pas les plugins d'après.
        let Some(raw) = data.get(pos..pos + size) else {
            pos = data.len();
            continue;
        };
        pos += size;
        out.stats.records_total += 1;

        if region.is_some() && sig == b"LAND" {
            if let Some(grid) = cell_coords
                && merge.fate(form_id, flags) == load_order::Fate::Read
            {
                pending.push(terrain::Pending {
                    world: worldspace,
                    grid,
                    source: merge.source(),
                    raw,
                    compressed: flags & FLAG_COMPRESSED != 0,
                });
            }
            continue;
        }

        // Corps du record, décompressé si nécessaire.
        let body: &[u8] = if flags & FLAG_COMPRESSED != 0 {
            // Pas de lecture anticipée pour le menu et les autres lectures par groupes.
            if groups_wanted.is_none() && sig == b"LAND"
                && let Some(bytes) = terrain.take(data, header_start)
            {
                scratch = bytes;
            } else if terrain::unpack(&mut decoder, raw, &mut scratch).is_none() {
                out.stats.decompression_failures += 1;
                continue;
            }
            if merge.is_translated() {
                merge.translate(sig, &mut scratch);
            }
            &scratch
        } else if merge.is_translated() {
            scratch.clear();
            scratch.extend_from_slice(raw);
            merge.translate(sig, &mut scratch);
            &scratch
        } else {
            raw
        };

        match merge.fate(form_id, flags) {
            load_order::Fate::Read => {}
            load_order::Fate::Dropped => continue,
            // Il se lira dans sa dernière version. D'ici là, ce qui le suit a besoin de sa place, et
            // son ancien nom reste valable : dix records changent de nom d'un plugin à l'autre.
            load_order::Fate::Replaced => {
                if let Some(name) = string_subrecord(body, b"EDID") {
                    out.forms_by_name.entry(name.to_lowercase()).or_insert(form_id);
                }
                match sig {
                    b"CELL" => {
                        cell_coords = parse_grid(body);
                        cell_form = form_id;
                        cell_owner = u32_subrecord(body, b"XOWN").unwrap_or(0);
                        if worldspace == 0 {
                            out.interiors.entry(form_id).or_default();
                        }
                    }
                    b"DIAL" => borrowed.extend(dialogue::borrowed_lines(body).into_iter().map(|(line, rank)| (form_id, line, rank))),
                    b"INFO" => {
                        if let Some(group) = groups.last().filter(|g| g.kind == GRUP_TOPIC_CHILDREN) {
                            out.topics.entry(group.label).or_default().infos.push(form_id);
                        }
                    }
                    _ => {}
                }
                continue;
            }
        }

        out.ballistics.read(sig, form_id, body);
        magic.read(sig, form_id, body);
        out.trade.read(sig, form_id, flags, body);
        if sig == b"CSNO" {
            out.casinos.extend(casino::Casino::read(body).map(|casino| (form_id, casino)));
        }
        renewal.read(sig, form_id, body);
        out.durability.read(sig, form_id, body);
        out.challenges.read(sig, form_id, body);
        out.impacts.read(sig, form_id, body);
        out.soundscape.read(sig, form_id, body, worldspace, cell_form);

        // Trois relevés qui n'appartiennent à aucune famille de records : n'importe quel record peut
        // porter un nom d'éditeur ou un nom affichable, et dix-huit signatures différentes portent
        // un script. Les recueillir ici, en une passe, évite d'avoir à y penser dans chacun des
        // bras du `match`.
        let mut editor_id: Option<&[u8]> = None;
        let mut display_name: Option<&[u8]> = None;
        let mut attached_script = 0u32;
        let mut base_object = 0u32;
        let placed = matches!(sig, b"REFR" | b"ACHR" | b"ACRE");
        if sig == b"CELL" {
            cell_owner = 0;
        }
        let mut fields = subrecords(body);
        for (sub, data) in fields.by_ref() {
            match sub {
                b"EDID" => editor_id = Some(data),
                b"FULL" => display_name = Some(data),
                b"SCRI" if data.len() >= 4 => attached_script = u32_at(data, 0),
                // `NAME` ne désigne l'objet de base que sur une référence posée : ailleurs, il
                // veut dire tout autre chose. D'où le garde sur la signature.
                b"NAME" if placed && data.len() >= 4 => base_object = u32_at(data, 0),
                b"XRDO" if sig == b"REFR" => radio.source(form_id, flags, data),
                b"XPRD" if sig == b"REFR" && data.len() >= 4 => {
                    gestures.halts.insert(form_id, f32_at(data, 0));
                }
                b"XLOC" if sig == b"REFR" => {
                    stores.locks.insert(form_id, Lock::parse(data));
                }
                b"XOWN" if data.len() >= 4 => match sig {
                    b"REFR" => {
                        stores.owners.insert(form_id, u32_at(data, 0));
                    }
                    b"CELL" => cell_owner = u32_at(data, 0),
                    _ => {}
                },
                // Le bit 3 : la porte est ouverte quand on arrive.
                b"XACT" if sig == b"REFR" && data.first().is_some_and(|flags| flags & 8 != 0) => {
                    stores.open.insert(form_id);
                }
                b"XATO" => {
                    let text = decode_string(data);
                    if !text.trim().is_empty() {
                        out.action_texts.insert(form_id, text);
                    }
                }
                b"XMRK" if sig == b"REFR" => {
                    if let Some(marker) = map::marker(body, form_id, worldspace, flags) {
                        out.markers.push(marker);
                    }
                }
                _ => {}
            }
        }
        // Une référence tronquée a pu perdre son verrou en fin de record.
        if sig == b"REFR" && !fields.complete() {
            stores.locks.entry(form_id).or_insert(Lock::parse(&[]));
        }
        if base_object != 0 {
            out.bases.insert(form_id, base_object);
            if matches!(sig, b"ACHR" | b"ACRE") && flags & INITIALLY_DISABLED != 0 {
                out.disabled_actors.push(form_id);
            }
        }
        if let Some(name) = editor_id {
            out.christen(decode_string(name).to_lowercase(), form_id);
        }
        if let Some(name) = display_name.filter(|d| !d.is_empty()) {
            let name = decode_string(name);
            if !name.is_empty() {
                out.names.insert(form_id, name);
            }
        }
        if attached_script != 0 {
            out.object_scripts.insert(form_id, attached_script);
        }

        // Dans une cellule close ? La question se pose pour la `CELL` elle-même comme pour chacune
        // des références qui la suivent, et la réponse est dans la pile des GRUP ouverts.
        let in_interior = groups
            .iter()
            .any(|g| g.kind == GRUP_INTERIOR_CELL_BLOCK || g.kind == GRUP_INTERIOR_CELL_SUB_BLOCK);

        // Les déplacements que les scripts commandent, quel que soit le record qui les porte.
        if groups_wanted.is_none() && matches!(sig, b"SCPT" | b"INFO" | b"PACK" | b"QUST" | b"TERM") {
            for (_, source) in subrecords(body).filter(|(kind, _)| *kind == b"SCTX") {
                let mut text = decode_string(source);
                let lines = script_lines(&mut text);
                note_moves(&lines, &mut out.moves);
                note_orders(&lines, &mut out.orders);
                summon::note(form_id, &lines, &mut out.calls);
                staged.script(form_id, &lines);
            }
        }

        match sig {
            b"WATR" => {
                out.water.types.insert(form_id, water::Profile::read(body));
            }
            b"PWAT" => {
                if let Some(plane) = water::Placeable::read(body) {
                    out.water.placed.insert(form_id, plane);
                }
            }
            b"WRLD" => {
                out.water.world(form_id, body);
                let editor_id = string_subrecord(body, b"EDID").unwrap_or_default();
                let climate = u32_subrecord(body, b"CNAM").unwrap_or(0);
                let map = map::world_map(body);
                let look = u32_subrecord(body, b"INAM").unwrap_or(0);
                out.worldspaces.push(Worldspace { form_id, editor_id, climate, look, map });
            }

            b"CELL" => {
                // `XCLC` ne figure que sur les cellules extérieures : son absence identifie un
                // intérieur, dont les coordonnées locales n'ont rien à voir avec la carte.
                cell_coords = parse_grid(body);
                cell_form = form_id;

                if in_interior {
                    if let (Some(template), Some(flags)) =
                        (u32_subrecord(body, b"LTMP"), u32_subrecord(body, b"LNAM"))
                    {
                        if template != 0 {
                            inherits.push((form_id, template, flags));
                        }
                    }
                    // Un plugin précédent a pu déjà meubler cette pièce.
                    let held = out.interiors.remove(&form_id).unwrap_or_default();
                    out.interiors.insert(
                        form_id,
                        Interior {
                            editor_id: string_subrecord(body, b"EDID").unwrap_or_default(),
                            name: string_subrecord(body, b"FULL").unwrap_or_default(),
                            lighting: subrecord(body, b"XCLL")
                                .and_then(parse_lighting)
                                .unwrap_or_default(),
                            look: u32_subrecord(body, b"XCIM").unwrap_or(0),
                            ..held
                        },
                    );
                }

                // L'eau de la cellule. `DATA` porte les drapeaux, dont le second dit qu'il y en a,
                // et `XCLW` la cote de sa surface. Les deux sont nécessaires : beaucoup de
                // cellules sèches portent quand même un `XCLW` — le jeu y écrit une valeur
                // sentinelle, souvent le plus grand flottant représentable, et la prendre au mot
                // poserait une nappe d'eau à cent millions d'unités au-dessus du désert. Elle
                // renvoie au niveau du monde (cf. `water::Water::settle`).
                let has_water = subrecord(body, b"DATA")
                    .and_then(|d| d.first())
                    .is_some_and(|f| f & CELL_HAS_WATER != 0);
                if has_water {
                    let height = subrecord(body, b"XCLW")
                        .filter(|d| d.len() >= 4)
                        .map(|d| f32_at(d, 0))
                        .filter(|h| h.is_finite() && h.abs() < 1.0e6);
                    if let Some(height) = height {
                        let source = water::Source::read(body, b"XCWT");
                        if in_interior {
                            out.water.interiors.insert(form_id, (height, source));
                        } else if let Some(grid) = cell_coords.filter(|_| worldspace != 0) {
                            out.waters.push(WaterCell { worldspace, grid, height, source });
                        }
                    } else if let Some(grid) = cell_coords.filter(|_| worldspace != 0 && !in_interior) {
                        out.water.unlevelled(worldspace, grid, water::Source::read(body, b"XCWT"));
                    }
                }
            }

            // Une référence ordinaire et une référence d'acteur ont exactement le même corps —
            // `NAME` désigne quoi placer, `DATA` où — mais elles ne se résolvent pas pareil, d'où
            // les deux listes.
            // Les `ACRE` — Rex, ED-E et les bêtes de la Mojave sont des créatures pour le plugin —
            // rejoignent les habitants, dedans comme dehors.
            b"REFR" | b"ACHR" | b"ACRE" => {
                if sig == b"REFR" && cell_owner != 0 && !stores.owners.contains_key(&form_id) {
                    stores.owners.insert(form_id, cell_owner);
                    stores.owned_cells.insert(form_id, cell_form);
                }
                staged.reference(form_id, body, flags);
                if let Some(reference) =
                    parse_reference(body, form_id, worldspace, cell_coords, cell_form, flags)
                {
                    irradiated.extend(radiation::Marker::read(body, &reference));
                    if let Some(laid) = laid::Laid::parse(body, &reference).filter(|_| sig != b"REFR") {
                        out.laid.insert(form_id, laid);
                    }
                    match (in_interior, sig) {
                        (true, b"REFR") => {
                            out.stats.references_interior += 1;
                            if let Some(cell) = out.interiors.get_mut(&cell_form) {
                                cell.references.push(reference);
                            }
                        }
                        (true, _) => {
                            out.stats.references_interior += 1;
                            if let Some(cell) = out.interiors.get_mut(&cell_form) {
                                cell.actors.push(reference);
                            }
                        }
                        (false, b"ACHR" | b"ACRE") => out.actor_refs.push(reference),
                        (false, _) => out.references.push(reference),
                    }
                }
            }

            // Une météo : dix familles de couleurs à six moments, plus les distances de brouillard.
            b"WTHR" => {
                if let Some(weather) = parse_weather(body) {
                    out.weathers.insert(form_id, weather);
                }
            }

            // Un climat : quelles météos, et à quelle heure le soleil bouge.
            b"CLMT" => {
                out.climates.insert(form_id, parse_climate(body));
            }

            // Un modèle d'éclairage d'intérieur. Même disposition d'octets qu'un `XCLL` de
            // cellule : c'est le même bloc de réglages, rangé une fois pour être partagé.
            b"LGTM" => {
                if let Some(lighting) = subrecord(body, b"DATA").and_then(parse_lighting) {
                    light_templates.insert(form_id, lighting);
                }
            }

            b"GLOB" => {
                if let (Some(name), Some(value)) =
                    (string_subrecord(body, b"EDID"), subrecord(body, b"FLTV"))
                {
                    if value.len() >= 4 {
                        out.globals.insert(name.to_lowercase(), f32_at(value, 0));
                    }
                }
            }

            b"RACE" => {
                out.races.insert(form_id, parse_race(body));
            }

            b"LVLI" => {
                let list = stores::LootList::parse(body);
                if list.gives_all() {
                    out.leveled_sets.insert(form_id);
                }
                if list.chance_none > 0 {
                    out.leveled_misses.insert(form_id, list.chance_none);
                }
                stores.lists.insert(form_id, list);
                out.leveled_items.insert(form_id, parse_leveled_list(body));
            }
            b"LVLN" | b"LVLC" => {
                out.leveled_actors.insert(form_id, parse_leveled_list(body));
            }
            b"REPU" => {
                out.reputations.insert(form_id, Reputation::parse(body));
            }
            b"FACT" => {
                out.factions.insert(form_id, Faction::parse(body));
                // xEdit, wbFactionRelations : faction, modificateur, réaction.
                for (sig, d) in subrecords(body) {
                    if sig == b"XNAM" && d.len() >= 12 {
                        out.faction_reactions.insert((form_id, u32_at(d, 0)), u32_at(d, 8));
                    }
                }
            }

            // Un paquet d'IA : ce qu'un personnage fait de sa journée.
            b"PACK" => {
                out.packages.insert(form_id, parse_package(body));
                gestures.read_routine(form_id, body);
                let conditions = dialogue::parse_conditions(body);
                if !conditions.is_empty() {
                    out.package_conditions.insert(form_id, conditions);
                }
            }

            b"IDLE" => gestures.read_idle(form_id, body),
            b"ANIO" => gestures.read_prop(body),
            b"IDLM" => gestures.read_marker(form_id, body),
            b"CAMS" => cameras.read_shot(form_id, body),
            b"CPTH" => cameras.read_path(form_id, body),
            b"REGN" => {
                lookouts.read(body);
                territories.insert(form_id, vistas::Territory::read(body));
            }
            b"IMGS" => {
                if let Some(look) = image::Look::read(body) {
                    out.looks.insert(form_id, look);
                }
            }
            b"IMAD" => {
                image_effects.insert(form_id, image::ImageEffect::read(body));
            }

            b"SCPT" => {
                out.scripts.insert(form_id, parse_script(body));
            }

            // Le corps du message, et non son titre : `FULL` nomme le record, `DESC` porte la
            // phrase que le joueur lira.
            b"MESG" => {
                if let Some(text) = string_subrecord(body, b"DESC").filter(|t| !t.is_empty()) {
                    out.messages.insert(form_id, text);
                }
                // `DNAM` bit 0 : une boîte au milieu de l'écran, qui attend un bouton, plutôt
                // qu'une notification dans le coin. Les boutons sont les `ITXT`, dans l'ordre :
                // leur rang est ce que `GetButtonPressed` rendra.
                let boxed = subrecord(body, b"DNAM").filter(|d| !d.is_empty()).is_some_and(|d| d[0] & 1 != 0);
                if boxed {
                    out.message_boxes.insert(
                        form_id,
                        MessageBox {
                            title: string_subrecord(body, b"FULL").unwrap_or_default(),
                            buttons: subrecords(body)
                                .filter(|&(sig, _)| sig == b"ITXT")
                                .map(|(_, data)| decode_string(data))
                                .collect(),
                        },
                    );
                }
            }

            b"QUST" => {
                radio.quest(form_id, body);
                out.quests.insert(form_id, parse_quest(body));
                let conditions = dialogue::quest_conditions(body);
                if !conditions.is_empty() {
                    out.quest_conditions.insert(form_id, conditions);
                }
            }

            // Les pièces closes ont aussi leur plan de marche. La carte locale les sélectionne
            // par cellule ; leurs coordonnées ne sont pas celles du monde extérieur.
            b"NAVM" if worldspace != 0 || in_interior => {
                if let Some(mesh) = parse_nav_mesh(body, worldspace, cell_coords) {
                    out.nav_meshes.push(mesh);
                    out.covers.read(body, worldspace);
                }
            }

            // Une coiffure. Elle n'a que son modèle d'intéressant : c'est un maillage habillé,
            // qui suit donc l'os de la tête comme le reste du corps.
            b"HAIR" => {
                if let Some(model) = string_subrecord(body, b"MODL").filter(|m| !m.is_empty()) {
                    let texture = string_subrecord(body, b"ICON").filter(|t| !t.is_empty());
                    let name = string_subrecord(body, b"FULL").unwrap_or_default();
                    let flags = subrecord(body, b"DATA").and_then(|d| d.first().copied()).unwrap_or(0);
                    out.hairs.insert(form_id, Hair { model, texture, name, flags });
                }
            }

            b"EYES" => {
                if let Some(texture) = string_subrecord(body, b"ICON").filter(|t| !t.is_empty()) {
                    out.eyes.insert(form_id, texture);
                }
                out.eye_features.insert(form_id, parse_feature(body));
            }

            // Les personnages et les créatures. `MODL` est absent des `NPC_` : leur corps
            // s'assemble à partir de la race, ce qui est justement ce que le bras par défaut du
            // `match` ne saurait pas faire.
            b"BPTD" => {
                out.body_parts.insert(form_id, vats::read(body));
            }
            b"DEBR" => {
                out.debris.insert(form_id, vats::read_debris(body));
            }
            b"CSTY" => {
                if let Some(style) = combat_style::CombatStyle::read(body) {
                    out.combat_styles.insert(form_id, style);
                }
            }
            b"NPC_" | b"CREA" => {
                out.actors.insert(form_id, parse_actor(body, sig == b"CREA"));
            }

            // Un vêtement. Son `MODL` est le modèle **porté** : plaqué sur un squelette, il n'a
            // aucun sens posé par terre, où c'est `MOD2` qu'il faut prendre. Les deux vivent donc
            // dans deux tables différentes, et le bras par défaut du `match` — qui aurait pris le
            // `MODL` — est court-circuité.
            b"ARMO" | b"ARMA" => {
                out.armors.insert(form_id, parse_armor(body));
                for (rank, sig) in [b"MO2S", b"MODS", b"MO3S"].into_iter().enumerate() {
                    outfits.insert((form_id, rank), swaps_of(body, sig));
                }
                // `ARMA` n'est qu'une pièce de rechange d'un `ARMO` — la version d'un casque
                // pour une autre race — et ne se ramasse jamais seule.
                if sig == b"ARMO" {
                    if let Some(item) = parse_item(sig, body) {
                        out.items.insert(form_id, item);
                    }
                    if is_concealed(sig, body) {
                        out.concealed.insert(form_id);
                    }
                }
                if let Some(model) = string_subrecord(body, b"MOD2").filter(|m| !m.is_empty()) {
                    out.base_objects.insert(
                        form_id,
                        BaseObject {
                            kind: [sig[0], sig[1], sig[2], sig[3]],
                            model,
                            visible_when_distant: flags & FLAG_VISIBLE_WHEN_DISTANT != 0,
                        },
                    );
                }
            }

            // Une texture de terrain ne porte pas son image directement : depuis Fallout 3,
            // `LTEX.TNAM` renvoie vers un record `TXST` (jeu de textures) dont `TX00` contient
            // le chemin de la diffuse. `ICON` reste utilisé par quelques records hérités.
            b"LTEX" => {
                if let Some(path) = string_subrecord(body, b"ICON").filter(|s| !s.is_empty()) {
                    out.land_textures.insert(form_id, path);
                }
                if let Some(txst_id) = u32_subrecord(body, b"TNAM") {
                    ltex_to_txst.insert(form_id, txst_id);
                }
                // Une texture de sol peut nommer plusieurs herbes, un `GNAM` par herbe.
                let grasses: Vec<u32> = subrecords(body)
                    .filter(|(sig, data)| *sig == b"GNAM" && data.len() >= 4)
                    .map(|(_, data)| u32_at(data, 0))
                    .collect();
                if !grasses.is_empty() {
                    out.land_grass.insert(form_id, grasses);
                }
                // `HNAM` porte trois octets de physique — matière, friction, restitution — dont
                // seul le premier nous sert : c'est lui qui décide du bruit des pas.
                if let Some(&material) = subrecord(body, b"HNAM").and_then(|d| d.first()) {
                    out.land_materials.insert(form_id, material);
                }
            }

            // Un son. `FNAM` nomme le fichier ou le dossier de variantes ; `SNDD` porte tout le
            // reste. Cent trente-six records héritent encore de la forme de Fallout 3, où les
            // mêmes champs sont éclatés entre `SNDX` (les douze premiers octets) et `ANAM` (la
            // courbe) : les lire aussi évite de perdre ces sons-là sans raison.
            b"SOUN" => {
                if let Some(sound) = parse_sound(body) {
                    if let Some(editor_id) = string_subrecord(body, b"EDID") {
                        out.sounds_by_name.insert(editor_id.to_lowercase(), form_id);
                    }
                    out.sounds.insert(form_id, sound);
                }
            }

            b"MUSC" => {
                if let Some(file) = string_subrecord(body, b"FNAM").filter(|s| !s.is_empty()) {
                    let decibels = f32_subrecord(body, b"ANAM").filter(|d| d.is_finite());
                    out.music
                        .insert(form_id, MusicTrack { file, decibels: decibels.unwrap_or(0.0) });
                }
            }

            b"GRAS" => {
                if let Some(grass) = parse_grass(body) {
                    out.grasses.insert(form_id, grass);
                }
            }

            b"LIGH" => {
                if let Some(light) = parse_light(body) {
                    out.lights.insert(form_id, light);
                }
                // 29 lumières sur 501 ont un corps, et 391 des 8 414 posées : 278 barils en feu et
                // 78 lampes de mineur. Sans lui, la fumée de Primm montait d'un trottoir nu.
                if let Some(model) = string_subrecord(body, b"MODL").filter(|model| !model.is_empty()) {
                    out.lamp_models.insert(model.clone());
                    let visible_when_distant = flags & FLAG_VISIBLE_WHEN_DISTANT != 0;
                    out.base_objects.insert(form_id, BaseObject { kind: *b"LIGH", model, visible_when_distant });
                }
            }

            b"ADDN" => {
                let index = subrecord(body, b"DATA").filter(|data| data.len() >= 4).map(|data| u32_at(data, 0) as i32);
                let model = string_subrecord(body, b"MODL").filter(|model| !model.is_empty());
                if let (Some(index), Some(model)) = (index, model) {
                    out.addons.insert(index, model);
                }
            }

            b"TXST" => {
                if let Some(path) = string_subrecord(body, b"TX00").filter(|s| !s.is_empty()) {
                    let normal = string_subrecord(body, b"TX01").filter(|s| !s.is_empty());
                    txst_images.insert(form_id, (path, normal));
                    let mut set: [String; 6] = Default::default();
                    for (rank, &slot) in swaps::SLOTS.iter().enumerate() {
                        set[slot] = string_subrecord(body, &[b'T', b'X', b'0', b'0' + rank as u8]).unwrap_or_default();
                    }
                    texture_sets.insert(form_id, set);
                }
            }

            b"LAND" => {
                if let Some(cell) = cell_coords.and_then(|grid| terrain::land(worldspace, grid, body)) {
                    out.lands.push(cell);
                }
            }

            // Le GRUP enfant porte le FormID du DIAL. Ne pas conserver en mémoire
            // les dizaines de milliers de répliques des autres conversations.
            b"DIAL" => {
                let topic = dialogue::parse_topic(body);
                let entry = out.topics.entry(form_id).or_default();
                let infos = std::mem::take(&mut entry.infos);
                *entry = Topic { infos, ..topic };
                borrowed.extend(dialogue::borrowed_lines(body).into_iter().map(|(line, rank)| (form_id, line, rank)));
            }

            // Une réplique : le GRUP qui l'enveloppe porte le FormID de son sujet.
            b"INFO" => {
                if let Some(group) = groups.last().filter(|g| g.kind == GRUP_TOPIC_CHILDREN) {
                    let topic = group.label;
                    let info = dialogue::parse_info(body, topic);
                    if !merge.defer_line(form_id, topic, info.quest, body) {
                        out.topics.entry(topic).or_default().infos.push(form_id);
                    }
                    out.infos.insert(form_id, info);
                }
            }

            // Une liste de formes (`FLST`) : 28 % des conditions de dialogue demandent « la voix
            // du locuteur est-elle dans cette liste ? » plutôt que de nommer une voix.
            b"RCPE" => {
                if let Some(recipe) = recipes::Recipe::parse(body) {
                    out.recipes.insert(form_id, recipe);
                }
            }

            b"FLST" => {
                out.form_lists.insert(
                    form_id,
                    subrecords(body)
                        .filter(|&(sig, data)| sig == b"LNAM" && data.len() >= 4)
                        .map(|(_, data)| u32_at(data, 0))
                        .collect(),
                );
            }

            b"VTYP" => {
                if let Some(name) = string_subrecord(body, b"EDID") {
                    out.voice_types.insert(form_id, name);
                }
            }

            b"GMST" => match parse_game_setting(body) {
                Some((name, SettingValue::Number(value))) => {
                    out.settings.insert(name, value);
                }
                Some((name, SettingValue::Text(text))) => {
                    out.texts.insert(name, text);
                }
                None => {}
            },

            // Un écran de chargement : une image de fond et le texte qui l'accompagne. Le plugin
            // en contient plus de deux cents, déjà traduits dans la langue de l'installation.
            b"LSCR" => {
                let texture = string_subrecord(body, b"ICON").unwrap_or_default();
                let text = string_subrecord(body, b"DESC").unwrap_or_default();
                if !texture.is_empty() || !text.is_empty() {
                    let editor_id = string_subrecord(body, b"EDID").unwrap_or_default();
                    out.load_screens.push(LoadScreen { editor_id, texture, text });
                }
            }

            // Les caractéristiques et compétences du personnage. `FULL` porte le nom, `DESC` et
            // `ICON` le texte et l'illustration de sa page « Stats » dans le Pip-Boy.
            b"AVIF" => {
                if let Some(editor_id) = string_subrecord(body, b"EDID") {
                    let name = string_subrecord(body, b"FULL").unwrap_or_default();
                    let description = string_subrecord(body, b"DESC").unwrap_or_default();
                    let icon = string_subrecord(body, b"ICON").unwrap_or_default();
                    let short = string_subrecord(body, b"ANAM").unwrap_or_default().trim().to_string();
                    if !name.is_empty() || !short.is_empty() {
                        out.actor_values.insert(editor_id.to_lowercase(), ActorValue { name, description, icon, short });
                    }
                }
            }

            // Les aptitudes et les traits, tels qu'ils se lisent. Ce qu'ils font (`PRKE` et ce qui
            // suit) est dans `magic`.
            b"PERK" => {
                let data = subrecord(body, b"DATA").unwrap_or_default();
                let byte = |i: usize| data.get(i).copied().unwrap_or(0);
                out.perks.insert(
                    form_id,
                    Perk {
                        editor_id: string_subrecord(body, b"EDID").unwrap_or_default(),
                        name: string_subrecord(body, b"FULL").unwrap_or_default(),
                        description: string_subrecord(body, b"DESC").unwrap_or_default(),
                        icon: string_subrecord(body, b"ICON").unwrap_or_default(),
                        is_trait: byte(0) != 0,
                        min_level: byte(1),
                        ranks: byte(2),
                        playable: byte(3) != 0,
                        hidden: byte(4) != 0,
                    },
                );
            }

            // Tout record qui porte un `MODL` est un objet de base plaçable. Indexer par ce
            // critère plutôt que par une liste de signatures couvre d'un coup les STAT, DOOR,
            // CONT, FURN, TREE, MSTT, ACTI, WEAP, MISC... sans rien oublier.
            _ => {
                if let Some(item) = parse_item(sig, body) {
                    out.items.insert(form_id, item);
                    if let Some(icon) = string_subrecord(body, b"ICON").filter(|path| !path.is_empty()) {
                        out.icons.insert(form_id, icon);
                    }
                }
                if is_concealed(sig, body) {
                    out.concealed.insert(form_id);
                }
                // Le bit de poids fort de `MNAM` dit que l'on s'y couche, le suivant que l'on s'y assoit.
                if sig == b"FURN" && u32_subrecord(body, b"MNAM").is_some_and(|flags| flags >> 31 == 1) {
                    out.beds.insert(form_id);
                }
                if !matches!(sig, b"PROJ" | b"WEAP") {
                    wreck::read(&mut out, form_id, body);
                }
                if sig == b"NOTE" && let Some(note) = parse_note(body) {
                    out.notes.insert(form_id, note);
                }
                if sig == b"TERM" && let Some(directory) = terminal::parse(body) {
                    out.terminals.insert(form_id, directory);
                }
                if sig == b"CONT" {
                    stores.containers.insert(form_id, stores::contents_of(body));
                }
                if sig == b"NOTE" {
                    stores.notes.insert(form_id);
                }
                if sig == b"PROJ" && let Some(projectile) = parse_projectile(body) {
                    out.projectiles.insert(form_id, projectile);
                }
                if matches!(sig, b"PROJ" | b"EXPL") {
                    explosion::read(&mut out, form_id, sig == b"EXPL", body);
                }
                if sig == b"WEAP" {
                    out.weapons.insert(form_id, parse_weapon(body));
                    if let Some(scope) = string_subrecord(body, b"MOD3").filter(|m| !m.is_empty()) {
                        out.scopes.insert(form_id, scope);
                    }
                }
                // Un interphone est aussi un objet posé, avec son modèle : lu à part, il restait invisible
                // et le réticule ne le trouvait pas.
                if sig == b"TACT" {
                    radio.activator(form_id, flags, body);
                    out.talkers.insert(form_id, u32_subrecord(body, b"VNAM").unwrap_or(0));
                }
                // Un élément du visage garde aussi sa place parmi les objets de base, où le
                // corps des personnages va chercher son maillage.
                if sig == b"HDPT" {
                    out.head_parts.insert(form_id, parse_feature(body));
                }

                if let Some(model) = string_subrecord(body, b"MODL") {
                    if !model.is_empty() {
                        outfits.insert((form_id, 0), swaps_of(body, b"MODS"));
                        let kind = [sig[0], sig[1], sig[2], sig[3]];
                        if sig == b"TREE" && model.rsplit_once('.').is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("spt"))
                            && let Some(size) = tree_size(body)
                        {
                            let leaves = string_subrecord(body, b"ICON").filter(|icon| !icon.is_empty());
                            let dimming = subrecord(body, b"CNAM").filter(|data| data.len() >= 20).map_or(0.0, |data| f32_at(data, 16));
                            out.trees.insert(model.clone(), Tree { size, leaves, dimming: dimming.clamp(0.0, 1.0) });
                        }
                        if let Some(centre) = door_centre(body).filter(|_| sig == b"DOOR") {
                            out.door_centres.insert(form_id, centre);
                        }
                        if let Some(bounds) = wide_door(body).filter(|_| sig == b"DOOR") {
                            out.door_boxes.insert(form_id, bounds);
                        }
                        out.base_objects.insert(
                            form_id,
                            BaseObject {
                                kind,
                                model,
                                visible_when_distant: flags & FLAG_VISIBLE_WHEN_DISTANT != 0,
                            },
                        );
                    }
                }

                // Les objets qui font du bruit. `SNAM` ne veut pas dire la même chose partout —
                // c'est un exposant spéculaire dans un `LTEX`, traité plus haut — d'où la liste
                // explicite plutôt qu'une recherche à l'aveugle sur la signature.
                let snam = || u32_subrecord(body, b"SNAM").unwrap_or(0);
                let sounds = match sig {
                    // Une boucle qui dure tant que l'objet est posé : générateur, néon, ventilateur.
                    b"ACTI" | b"LIGH" | b"MSTT" => {
                        ObjectSounds { looping: snam(), ..Default::default() }
                    }
                    // Ce qui s'ouvre et se referme. Les deux familles nomment leur fermeture
                    // différemment — `ANAM` pour une porte, `QNAM` pour un coffre.
                    b"DOOR" => ObjectSounds {
                        open: snam(),
                        close: u32_subrecord(body, b"ANAM").unwrap_or(0),
                        ..Default::default()
                    },
                    b"CONT" => ObjectSounds {
                        open: snam(),
                        close: u32_subrecord(body, b"QNAM").unwrap_or(0),
                        ..Default::default()
                    },
                    _ => ObjectSounds::default(),
                };
                if sounds.looping | sounds.open | sounds.close != 0 {
                    out.object_sounds.insert(form_id, sounds);
                }
            }
        }
    }

    merge.place_lines(&mut out);
    dialogue::lend_lines(&mut out.topics, &out.infos, borrowed);
    if let Some(region) = region {
        terrain::selected(pending, region, &mut out);
    }
    out.water.settle(&out.lands, &mut out.waters);

    // Le chemin issu du `TXST` prime sur l'`ICON` hérité quand les deux existent.
    for (ltex_id, txst_id) in ltex_to_txst {
        if let Some((path, normal)) = txst_images.get(&txst_id) {
            out.land_textures.insert(ltex_id, path.clone());
            if let Some(normal) = normal {
                out.land_normals.insert(ltex_id, normal.clone());
            }
        }
    }

    for ((form, rank), shapes) in outfits {
        let swaps: Vec<Swap> = shapes
            .into_iter()
            .filter_map(|(shape, set)| Some(Swap { shape, textures: texture_sets.get(&set)?.clone() }))
            .collect();
        let model = match rank {
            0 => out.base_objects.get_mut(&form).map(|base| &mut base.model),
            1 => out.armors.get_mut(&form).map(|armor| &mut armor.male_model),
            _ => out.armors.get_mut(&form).map(|armor| &mut armor.female_model),
        };
        if let Some(model) = model.filter(|model| !model.is_empty() && !swaps.is_empty()) {
            *model = swaps::dressed(model, &swaps);
        }
    }

    // Chaque cellule reprend du modèle ce que ses drapeaux lui font emprunter, champ par champ.
    for (cell, template, flags) in inherits {
        if let (Some(model), Some(interior)) =
            (light_templates.get(&template).copied(), out.interiors.get_mut(&cell))
        {
            interior.lighting.inherit(&model, flags);
        }
    }

    // Une boîte laissée vide vaut celle d'une porte du même modèle : la grille du Strip vers Freeside
    // n'en déclare pas, ses trois sœurs si.
    let file = |base: &BaseObject| swaps::split(&base.model).1.to_lowercase();
    let boxes: HashMap<String, [[f32; 3]; 2]> = out
        .door_boxes
        .iter()
        .filter_map(|(door, &bounds)| Some((file(out.base_objects.get(door)?), bounds)))
        .collect();
    for (&door, base) in out.base_objects.iter().filter(|(_, base)| &base.kind == b"DOOR") {
        if !out.door_centres.contains_key(&door)
            && let Some(&bounds) = boxes.get(&file(base))
        {
            out.door_boxes.entry(door).or_insert(bounds);
        }
    }

    // Où se trouve chaque porte d'arrivée. On ne l'établit que pour les portes réellement
    // désignées : les chercher toutes ferait un index de 460 000 entrées pour en servir 1 108.
    let destinations: HashSet<u32> = out
        .references
        .iter()
        .chain(out.interiors.values().flat_map(|c| &c.references))
        .filter_map(|reference| reference.teleport.map(|t| t.door))
        .collect();
    for reference in out.references.iter().chain(out.interiors.values().flat_map(|c| &c.references)) {
        if destinations.contains(&reference.form_id) {
            out.door_cells.insert(reference.form_id, reference.cell_form);
        }
    }

    out.stations = radio.finish(&out);
    out.vistas = Arc::new(lookouts);
    out.territories = Arc::new(territories);
    staged.settle(&mut out);

    // Les coffres posés, et la chance des listes que le plugin confie à une globale.
    let placed = out.references.iter().chain(out.interiors.values().flat_map(|cell| &cell.references));
    stores.placed = placed
        .filter(|r| stores.containers.contains_key(&r.base_id))
        .map(|r| (r.form_id, r.base_id))
        .collect();
    // Un terminal porte sa serrure sur son objet de base, et son mot de passe est une note : à
    // cela près, c'est une serrure comme une autre, et les scripts la traitent ainsi.
    let placed = out.references.iter().chain(out.interiors.values().flat_map(|cell| &cell.references));
    for r in placed {
        if let Some(terminal) = out.terminals.get(&r.base_id)
            && let Some(rank) = terminal.lock
        {
            stores.locks.entry(r.form_id).or_insert(Lock::of_rank(rank, terminal.password));
        }
    }
    let chances: HashMap<u32, f32> = out
        .globals
        .iter()
        .filter_map(|(name, &value)| Some((*out.forms_by_name.get(name)?, value)))
        .collect();
    for list in stores.lists.values_mut() {
        if let Some(chance) = chances.get(&list.chance_global) {
            list.chance_none = chance.clamp(0.0, 100.0) as u8;
        }
    }
    out.stores = Arc::new(stores);
    out.renewal = Arc::new(renewal);
    out.magic = Arc::new(magic);
    out.radiation = Arc::new(irradiated);
    gestures.settle();
    out.gestures = Arc::new(gestures);
    cameras.settle();
    out.cameras = Arc::new(cameras);
    out.image_effects = Arc::new(image_effects);

    // La munition d'une arme (`NAM0`) est le plus souvent une liste de formes : la cartouche
    // ordinaire, puis ses variantes (perforante, à pointe creuse, de fabrication artisanale). Le
    // fusil à vermines nomme ainsi `0x1537EA` et non une `AMMO`. La première de la liste est
    // celle du chargeur d'origine, et c'est elle qu'on charge.
    let lists = &out.form_lists;
    for weapon in out.weapons.values_mut() {
        if let Some(list) = lists.get(&weapon.ammo) {
            weapon.ammo_list = weapon.ammo;
            if let Some(&first) = list.first() {
                weapon.ammo = first;
            }
        }
    }

    out
}

/// Décode les 40 octets d'éclairage d'une cellule (`XCLL`) ou d'un modèle (`LGTM.DATA`).
///
/// Les deux records partagent exactement la même disposition, ce qui est précisément ce qui rend
/// l'héritage possible : un modèle n'est qu'un `XCLL` rangé à part pour être partagé.
fn parse_lighting(d: &[u8]) -> Option<Lighting> {
    (d.len() >= 40).then(|| Lighting {
        ambient: [d[0], d[1], d[2]],
        directional: [d[4], d[5], d[6]],
        fog: [d[8], d[9], d[10]],
        fog_near: f32_at(d, 12),
        fog_far: f32_at(d, 16),
        fog_power: f32_at(d, 36),
    })
}

impl Lighting {
    /// Reprend du modèle les champs que `LNAM` désigne, et garde les siens pour le reste.
    ///
    /// Chaque bit vaut pour un champ : c'est ce qui permet à une cellule d'emprunter l'ambiance
    /// d'un modèle tout en gardant son propre brouillard. Le drapeau le plus fréquent du jeu,
    /// 0x9F, emprunte tout sauf l'exposant.
    fn inherit(&mut self, model: &Lighting, flags: u32) {
        if flags & 0x001 != 0 {
            self.ambient = model.ambient;
        }
        if flags & 0x002 != 0 {
            self.directional = model.directional;
        }
        if flags & 0x004 != 0 {
            self.fog = model.fog;
        }
        if flags & 0x008 != 0 {
            self.fog_near = model.fog_near;
        }
        if flags & 0x010 != 0 {
            self.fog_far = model.fog_far;
        }
        if flags & 0x100 != 0 {
            self.fog_power = model.fog_power;
        }
    }
}

/// La place d'une cellule extérieure dans la grille de son monde (`XCLC`).
fn parse_grid(body: &[u8]) -> Option<(i32, i32)> {
    subrecord(body, b"XCLC").filter(|d| d.len() >= 8).map(|d| (i32_at(d, 0), i32_at(d, 4)))
}

fn parse_reference(
    body: &[u8],
    form_id: u32,
    worldspace: u32,
    cell: Option<(i32, i32)>,
    cell_form: u32,
    record_flags: u32,
) -> Option<Reference> {
    // Les huit champs viennent du même parcours. Garder la première occurrence,
    // même courte, comme pour une recherche isolée par `subrecord`.
    let [mut name, mut data, mut scale, mut door, mut radius, mut link, mut count, mut shape] = [None; 8];
    for (tag, value) in subrecords(body) {
        let field = match tag {
            b"NAME" => &mut name,
            b"DATA" => &mut data,
            b"XSCL" => &mut scale,
            b"XTEL" => &mut door,
            b"XRDS" => &mut radius,
            b"XLKR" => &mut link,
            b"XCNT" => &mut count,
            b"XPRM" => &mut shape,
            _ => continue,
        };
        field.get_or_insert(value);
    }
    let word = |bytes: Option<&[u8]>| bytes.filter(|b| b.len() >= 4).map(|b| u32_at(b, 0));
    let base_id = word(name)?;
    let data = data?;
    if data.len() < 24 {
        return None;
    }

    Some(Reference {
        form_id,
        base_id,
        position: [f32_at(data, 0), f32_at(data, 4), f32_at(data, 8)],
        rotation: [f32_at(data, 12), f32_at(data, 16), f32_at(data, 20)],
        scale: word(scale).map(f32::from_bits).unwrap_or(1.0),
        worldspace,
        cell,
        cell_form,
        // Bit 11 de l'en-tête : « Initially Disabled ». Ces références existent dans le fichier
        // mais ne sont pas visibles au démarrage d'une partie.
        initially_disabled: record_flags & INITIALLY_DISABLED != 0,
        teleport: door.filter(|d| d.len() >= 28).map(|d| Teleport {
            door: u32_at(d, 0),
            position: [f32_at(d, 4), f32_at(d, 8), f32_at(d, 12)],
            rotation: [f32_at(d, 16), f32_at(d, 20), f32_at(d, 24)],
        }),
        radius_delta: word(radius).map(f32::from_bits),
        linked: word(link).unwrap_or(0),
        count: word(count).map_or(1, |n| (n as i32).max(1)),
        primitive: shape.filter(|d| d.len() >= 32).map(|d| Primitive {
            half: [f32_at(d, 0), f32_at(d, 4), f32_at(d, 8)],
            sphere: u32_at(d, 28) == 2,
        }),
    })
}

/// Un message qui attend une réponse (`MESG` à boîte).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MessageBox {
    pub title: String,
    pub buttons: Vec<String>,
}

/// Un volume de déclenchement (`XPRM`).
///
/// Les trois premiers flottants sont les **demi**-dimensions de la boîte, dans son repère : le
/// volume du canapé de Doc Mitchell mesure 151 × 104 × 66 pour un canapé d'environ 140 unités de
/// long posé en son milieu — la boîte le déborde donc de tous côtés, ce qui est le but. Suivent
/// une couleur d'éditeur, un flottant inutilisé, puis le type : 1 boîte, 2 sphère.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Primitive {
    pub half: [f32; 3],
    pub sphere: bool,
}

impl Primitive {
    /// Le point est-il dans le volume posé en `center`, tourné de `yaw` autour de la verticale ?
    pub fn contains(&self, center: [f32; 3], yaw: f32, point: [f32; 3]) -> bool {
        let d = [point[0] - center[0], point[1] - center[1], point[2] - center[2]];
        if self.sphere {
            return d.iter().map(|v| v * v).sum::<f32>() <= self.half[0] * self.half[0];
        }
        // Ramené dans le repère de la boîte : la rotation inverse de la sienne. Le jeu tourne dans
        // le sens des aiguilles d'une montre, comme `shaders::placement_rotation`.
        let (s, c) = yaw.sin_cos();
        let local = [d[0] * c - d[1] * s, d[0] * s + d[1] * c, d[2]];
        (0..3).all(|a| local[a].abs() <= self.half[a])
    }
}

/// Décode un son (`SOUN`).
///
/// Les distances sont rangées sur un octet chacune, avec deux pas différents : cinq unités pour
/// la distance minimale, cent pour la maximale. Ce n'est pas une convention devinée — c'est ce qui
/// rend les valeurs cohérentes entre elles, un feu de camp devenant audible à 4 mètres et
/// inaudible à 19, là où lire les octets bruts le rendrait audible à 87 centimètres.
fn parse_sound(body: &[u8]) -> Option<Sound> {
    let file = string_subrecord(body, b"FNAM").filter(|s| !s.is_empty())?;

    // Forme actuelle : tout dans `SNDD`. Forme héritée de Fallout 3 : les douze premiers octets
    // dans `SNDX`, la courbe seule dans `ANAM`.
    let (head, curve) = match subrecord(body, b"SNDD").filter(|d| d.len() >= 22) {
        Some(d) => (d, &d[12..22]),
        None => {
            let head = subrecord(body, b"SNDX").filter(|d| d.len() >= 12)?;
            (head, subrecord(body, b"ANAM").filter(|d| d.len() >= 10).unwrap_or(&[]))
        }
    };

    let mut sound = Sound {
        file,
        min_distance: head[0] as f32 * 5.0,
        max_distance: head[1] as f32 * 100.0,
        flags: u32_at(head, 4),
        attenuation: i16::from_le_bytes([head[8], head[9]]) as f32 / 100.0,
        // Repli : la décroissance de très loin la plus fréquente du plugin.
        curve: [100, 50, 20, 5, 0],
        // De 0 à 255, toute la journée.
        hours: match (head[11], head[10]) {
            (0, 255) => (0.0, 0.0),
            (start, stop) => (soundscape::hour(start), soundscape::hour(stop)),
        },
    };
    for (i, slot) in sound.curve.iter_mut().enumerate() {
        if let Some(pair) = curve.get(i * 2..i * 2 + 2) {
            *slot = i16::from_le_bytes([pair[0], pair[1]]).clamp(0, 100) as u8;
        }
    }
    Some(sound)
}

/// Les matières Havok, telles que `LTEX.HNAM` les numérote.
///
/// Le nom sert à retrouver le son du pas correspondant : la matière `DIRT` mène aux records
/// `FSTDirtWalkL`, `FSTDirtRunR`, `FSTDirtLand`… Le jeu ne range cette correspondance nulle part,
/// il la tient de la convention de nommage de ses propres records.
pub mod havok_material {
    /// Nom employé par les identifiants d'éditeur des sons de pas, pour chaque numéro de matière.
    ///
    /// Les cases vides sont des matières qui existent dans le format mais qu'aucune texture de
    /// sol du jeu ne porte — un fusil ou une canette ne sont pas des choses sur lesquelles on
    /// marche.
    ///
    /// Ce sont les familles qui existent parmi les records `FST…` : le plugin n'a ni `FSTHeavyMetal`
    /// ni `FSTSheetMetal`, et son unique `FSTStone` n'a pas d'allure. Prendre les noms de Havok au mot
    /// faisait sonner toute pierre et tout métal comme de la terre.
    const NAMES: [&str; 32] = [
        "ConcSolid", "Dirt", "Dirt", "ConcSolid", "Grass", "MetalSolid", "Dirt", "Dirt", "Water", "Wood",
        "ConcSolid", "MetalSolid", "Wood", "MetalSheet", "Snow", "MetalSolid", "MetalHollow",
        "MetalSheet", "Sand", "ConcBroken", "", "", "", "", "", "", "", "", "", "", "", "",
    ];

    /// Nom de la matière, ou `"Dirt"` faute de mieux : c'est le sol du Mojave.
    pub fn name(material: u8) -> &'static str {
        NAMES.get(material as usize).copied().filter(|n| !n.is_empty()).unwrap_or("Dirt")
    }
}

/// Décode une source de lumière (`LIGH`).
///
/// `DATA` fait 32 octets : une durée de vie (toujours -1 hors inventaire, c'est-à-dire
/// « permanente »), le rayon, la couleur, les drapeaux, l'atténuation, un champ de vision inutilisé,
/// puis la valeur et le poids de l'objet ramassable — car une lumière peut aussi être une torche
/// qu'on emporte. Le multiplicateur d'intensité vit à part, dans `FNAM`.
fn parse_light(body: &[u8]) -> Option<Light> {
    /// Portée maximale retenue. Le format en autorise davantage, mais aucune lumière du jeu ne
    /// dépasse 3 000 unités et une valeur aberrante rendrait la sélection par distance inutile.
    const MAX_RADIUS: f32 = 8192.0;

    let data = subrecord(body, b"DATA")?;
    if data.len() < 32 {
        return None;
    }

    let radius = u32::from_le_bytes(data[4..8].try_into().ok()?) as f32;
    let falloff = f32_at(data, 16);
    Some(Light {
        radius: radius.clamp(0.0, MAX_RADIUS),
        color: [data[8], data[9], data[10]],
        flags: u32::from_le_bytes(data[12..16].try_into().ok()?),
        // Un exposant nul éclairerait à pleine intensité jusqu'au bord du rayon, puis couperait
        // net ; le jeu n'en contient pas, mais un mod pourrait.
        falloff: match falloff.is_finite() && falloff > 0.0 {
            true => falloff.min(16.0),
            false => 1.0,
        },
        fade: f32_subrecord(body, b"FNAM").filter(|f| f.is_finite() && *f > 0.0).unwrap_or(1.0),
    })
}

/// Décode une météo (`WTHR`).
///
/// `NAM0` est un bloc plat de 240 octets : dix familles de couleurs, chacune donnée aux six
/// moments de la journée, en RGBA sur un octet. Rien dans le fichier ne nomme les familles — leur
/// ordre est celui du module `sky_color`, déduit de ce que les valeurs décrivent (la première est
/// noire la nuit, la cinquième orange à l'aube).
fn parse_weather(body: &[u8]) -> Option<Weather> {
    /// Une couleur par famille et par moment, sur quatre octets (le canal alpha est inutilisé).
    const STRIDE: usize = 4;

    let nam0 = subrecord(body, b"NAM0")?;
    if nam0.len() < sky_color::FAMILIES * sky_time::COUNT * STRIDE {
        return None;
    }

    let mut colors = [[[0.0f32; 3]; sky_time::COUNT]; sky_color::FAMILIES];
    for (family, times) in colors.iter_mut().enumerate() {
        for (time, color) in times.iter_mut().enumerate() {
            let at = (family * sky_time::COUNT + time) * STRIDE;
            *color = [
                nam0[at] as f32 / 255.0,
                nam0[at + 1] as f32 / 255.0,
                nam0[at + 2] as f32 / 255.0,
            ];
        }
    }

    // `FNAM` : proche et lointain de jour, puis de nuit, puis les deux exposants.
    let fog = subrecord(body, b"FNAM").filter(|d| d.len() >= 24);
    let distance = |at: usize| fog.map(|d| f32_at(d, at));

    // Un moment est réputé renseigné quand au moins la moitié de ses familles porte une couleur.
    // Les quatre moments d'origine le sont toujours ; ceux que New Vegas a ajoutés, rarement.
    let time_used = std::array::from_fn(|time| {
        let filled = colors.iter().filter(|family| family[time] != [0.0; 3]).count();
        filled * 2 >= sky_color::FAMILIES
    });

    Some(Weather {
        editor_id: string_subrecord(body, b"EDID").unwrap_or_default(),
        colors,
        time_used,
        fog_day: (distance(0).unwrap_or(0.0), distance(4).unwrap_or(0.0)),
        fog_night: (distance(8).unwrap_or(0.0), distance(12).unwrap_or(0.0)),
        fog_power: (distance(16).unwrap_or(1.0), distance(20).unwrap_or(1.0)),
        // `DATA[4]` : le halo du soleil, gradué de 0 à 255 comme tout le reste du sous-record.
        sun_glare: subrecord(body, b"DATA")
            .and_then(|d| d.get(4))
            .map_or(0.5, |&v| v as f32 / 255.0),
        wind_speed: subrecord(body, b"DATA")
            .and_then(|d| d.first())
            .map_or(0.0, |&v| v as f32 / 255.0),
        class: subrecord(body, b"DATA").and_then(|d| d.get(11)).map_or(0, |&v| v & 0xF),
        sounds: subrecords(body)
            .filter(|(sub, data)| *sub == b"SNAM" && data.len() >= 4)
            .map(|(_, data)| u32_at(data, 0))
            .filter(|&sound| sound != 0)
            .collect(),
        clouds: parse_cloud_layers(body),
    })
}

/// Décode les quatre couches de nuages d'un `WTHR`.
///
/// Trois sous-records se partagent le travail. Les textures viennent chacune du leur — `DNAM`,
/// `CNAM`, `ANAM`, `BNAM`, dans cet ordre de dessin. `PNAM` fait 96 octets : quatre couches de six
/// moments de RGBA, rangés comme `NAM0`. `ONAM` donne une vitesse par couche, sur un octet.
///
/// L'octet alpha de `PNAM` ne sert à rien : il vaut zéro pour les **1320** entrées du jeu, sans
/// une exception. L'opacité d'une couche ne vient donc pas du plugin mais du canal alpha de sa
/// texture, qui est justement pour cela toujours en DXT5.
///
/// La vitesse se lit comme une magnitude, pas comme un écart à une valeur neutre : 202 des 392
/// octets du jeu valent exactement zéro, et ils se concentrent sur les deux anneaux d'horizon
/// (`CNAM` 62 fois sur 63, `ANAM` 63 fois sur 63) — des bandeaux posés sur l'horizon, qui ne
/// dérivent effectivement pas. Les deux plafonds, eux, portent des valeurs de 22 à 107.
fn parse_cloud_layers(body: &[u8]) -> [CloudLayer; cloud_layer::COUNT] {
    /// Une couleur par couche et par moment, sur quatre octets dont le dernier est toujours nul.
    const STRIDE: usize = 4;
    /// Vitesse la plus rapide qu'un `ONAM` puisse coder.
    const FULL_SPEED: f32 = 255.0;

    let tags: [&[u8; 4]; cloud_layer::COUNT] = [b"DNAM", b"CNAM", b"ANAM", b"BNAM"];
    let palette = subrecord(body, b"PNAM")
        .filter(|d| d.len() >= cloud_layer::COUNT * sky_time::COUNT * STRIDE);
    let speeds = subrecord(body, b"ONAM").filter(|d| d.len() >= cloud_layer::COUNT);

    std::array::from_fn(|layer| CloudLayer {
        texture: string_subrecord(body, tags[layer]).unwrap_or_default(),
        colors: std::array::from_fn(|time| {
            let Some(p) = palette else { return [1.0; 3] };
            let at = (layer * sky_time::COUNT + time) * STRIDE;
            [
                p[at] as f32 / 255.0,
                p[at + 1] as f32 / 255.0,
                p[at + 2] as f32 / 255.0,
            ]
        }),
        speed: speeds.map_or(0.0, |s| s[layer] as f32 / FULL_SPEED),
    })
}

/// Décode une herbe (`GRAS`).
///
/// `DATA` fait 32 octets : la densité, les deux pentes limites et un octet de bourrage, puis la
/// distance à l'eau et son type, quatre flottants — dispersion, taille, teinte, houle — et un
/// octet de drapeaux. Les octets inutilisés valent `0xCD` dans tout le jeu, la marque du tas non
/// initialisé de l'éditeur, ce qui confirme le découpage : ce sont exactement ceux que la
/// structure laisse vides.
fn parse_grass(body: &[u8]) -> Option<Grass> {
    let data = subrecord(body, b"DATA").filter(|d| d.len() >= 32)?;
    let model = string_subrecord(body, b"MODL").filter(|s| !s.is_empty())?;

    Some(Grass {
        model,
        density: data[0],
        slope: (f32::from(data[1]), f32::from(data[2])),
        position_range: f32_at(data, 12),
        height_range: f32_at(data, 16),
        color_range: f32_at(data, 20),
    })
}

/// Décode un climat (`CLMT`).
///
/// `TNAM` code ses quatre heures sur un octet chacune, **par pas de dix minutes** : la valeur 36
/// vaut six heures du matin. C'est ce qui donne au ciel du jeu ses fenêtres de lever et de
/// coucher, et donc les instants où les couleurs de la météo basculent de l'une à l'autre.
fn parse_climate(body: &[u8]) -> Climate {
    /// Chaque entrée de `WLST` : la météo, sa chance, et la variable globale qui la conditionne.
    const WEATHER_ENTRY: usize = 12;
    /// Un pas de `TNAM` vaut dix minutes, soit un sixième d'heure.
    const STEP_HOURS: f32 = 1.0 / 6.0;

    let mut climate = Climate {
        editor_id: string_subrecord(body, b"EDID").unwrap_or_default(),
        ..Climate::default()
    };

    if let Some(list) = subrecord(body, b"WLST") {
        climate.weathers = list
            .chunks_exact(WEATHER_ENTRY)
            .map(|entry| WeatherChance {
                weather: u32_at(entry, 0),
                chance: u32_at(entry, 4),
                global: u32_at(entry, 8),
            })
            .collect();
    }

    if let Some(times) = subrecord(body, b"TNAM").filter(|d| d.len() >= 4) {
        let hour = |at: usize| times[at] as f32 * STEP_HOURS;
        climate.sunrise = (hour(0), hour(1));
        climate.sunset = (hour(2), hour(3));
    }

    // Le sixième octet de `TNAM` empile deux réglages sans rapport : les six bits de poids faible
    // comptent les jours que dure une phase de lune, les deux bits de poids fort disent quelles
    // lunes sont au ciel. New Vegas ne livre les textures que d'une seule, Masser, et le climat
    // par défaut porte 131 — soit trois jours par phase.
    if let Some(&packed) = subrecord(body, b"TNAM").and_then(|d| d.get(5)) {
        climate.moon_phase_days = u32::from(packed & 0x3F).max(1);
    }

    climate.sun_texture = string_subrecord(body, b"FNAM").unwrap_or_default();
    climate.glare_texture = string_subrecord(body, b"GNAM").unwrap_or_default();

    climate
}

/// Décode une race (`RACE`) : les maillages qui composent un corps.
///
/// Le record est une suite d'états plutôt qu'une structure : `NAM0` ouvre la section de la tête,
/// `NAM1` celle du corps, `MNAM` et `FNAM` le sexe courant, et `INDX` numérote le morceau dont
/// parlent les sous-records suivants. On le lit donc dans l'ordre, en tenant ces trois curseurs.
///
/// Les deux sections ne rangent même pas leurs sous-records pareil — la tête donne `MODL` avant
/// `ICON`, le corps l'inverse — ce qui est sans importance tant qu'on retient le dernier `INDX`
/// vu et qu'on réagit au `MODL` où qu'il tombe.
/// Le nom, les drapeaux et les éléments d'un `EYES` ou d'un `HDPT`.
fn parse_feature(body: &[u8]) -> Feature {
    Feature {
        name: string_subrecord(body, b"FULL").unwrap_or_default(),
        flags: subrecord(body, b"DATA").and_then(|d| d.first().copied()).unwrap_or(0),
        parts: subrecords(body).filter(|&(sig, data)| sig == b"HNAM" && data.len() >= 4).map(|(_, d)| u32_at(d, 0)).collect(),
        model: string_subrecord(body, b"MODL").unwrap_or_default(),
    }
}

fn parse_race(body: &[u8]) -> Race {
    /// Numéro du morceau de tête qui porte le visage.
    const HEAD: u32 = 0;
    /// Numéros des yeux parmi les morceaux de tête.
    const LEFT_EYE: u32 = 6;
    const RIGHT_EYE: u32 = 7;
    /// Numéros des morceaux de corps.
    const UPPER_BODY: u32 = 0;
    const LEFT_HAND: u32 = 1;
    const RIGHT_HAND: u32 = 2;
    /// Le « morceau » 3 n'en est pas un : son `MODL` désigne la teinte du corps, un `.egt`.
    const BODY_TINT: u32 = 3;

    let mut race = Race::default();

    let mut in_body = false;
    let mut female = false;
    let mut index = u32::MAX;

    for (sig, data) in subrecords(body) {
        match sig {
            b"NAM0" => {
                in_body = false;
                index = u32::MAX;
            }
            b"NAM1" => {
                in_body = true;
                index = u32::MAX;
            }
            b"MNAM" => female = false,
            b"FNAM" => female = true,
            // Le visage moyen, rangé après les deux sections de morceaux, sous ses propres
            // `MNAM` puis `FNAM`.
            b"FGGS" => race.face[usize::from(female)].shape = floats(data),
            b"FGGA" => race.face[usize::from(female)].asymmetry = floats(data),
            b"FGTS" => race.face[usize::from(female)].tint = floats(data),
            b"DNAM" if data.len() >= 8 => {
                race.default_hair = [u32_at(data, 0), u32_at(data, 4)];
            }
            b"INDX" if data.len() >= 4 => index = u32_at(data, 0),
            b"FULL" if race.name.is_empty() => race.name = decode_string(data),
            // Les bonus de compétences, les tailles et les poids, puis les drapeaux.
            b"DATA" if data.len() >= 36 => race.playable = u32_at(data, 32) & 1 != 0,
            b"HNAM" => race.hairs = (0..data.len() / 4).map(|i| u32_at(data, i * 4)).collect(),
            b"ENAM" => race.eyes = (0..data.len() / 4).map(|i| u32_at(data, i * 4)).collect(),
            b"MODL" => {
                let path = decode_string(data);
                if path.is_empty() {
                    continue;
                }
                let parts = if female { &mut race.female } else { &mut race.male };
                let slot = match (in_body, index) {
                    (false, HEAD) => &mut parts.head,
                    (false, 2..=5) => &mut parts.mouth[index as usize - 2],
                    (false, LEFT_EYE) => &mut parts.eyes[0],
                    (false, RIGHT_EYE) => &mut parts.eyes[1],
                    (true, UPPER_BODY) => &mut parts.upper_body,
                    (true, LEFT_HAND) => &mut parts.left_hand,
                    (true, RIGHT_HAND) => &mut parts.right_hand,
                    (true, BODY_TINT) => &mut parts.body_tint,
                    _ => continue,
                };
                *slot = Some(path);
            }
            // La peau : celle du visage, du corps, et des mains — la même pour les deux.
            b"ICON" => {
                let path = decode_string(data);
                let parts = if female { &mut race.female } else { &mut race.male };
                let slot = match (in_body, index) {
                    (false, HEAD) => &mut parts.head_texture,
                    (true, UPPER_BODY) => &mut parts.body_texture,
                    (true, LEFT_HAND) => &mut parts.hand_texture,
                    _ => continue,
                };
                if !path.is_empty() {
                    *slot = Some(path);
                }
            }
            _ => {}
        }
    }

    race
}

/// Décode un personnage (`NPC_`) ou une créature (`CREA`).
fn parse_actor(body: &[u8], creature: bool) -> Actor {
    /// Bit 0 de `ACBS` : le personnage est une femme.
    const ACBS_FEMALE: u32 = 0x0000_0001;

    // Formats vérifiés sur FalloutNV.esm et dans les définitions NPC_/CREA de xEdit.
    let acbs = subrecord(body, b"ACBS").unwrap_or_default();
    let flags = if acbs.len() >= 4 { u32_at(acbs, 0) } else { 0 };
    let word = |at| if acbs.len() >= at + 2 { u16_at(acbs, at) } else { 0 };
    let stats = subrecord(body, b"DATA").and_then(|d| {
        let (base_health, endurance) = match (creature, d.len()) {
            (true, 6..) => (i32::from(u16_at(d, 4) as i16), 0),
            (false, 7..) => (u32_at(d, 0) as i32, d[6]),
            _ => return None,
        };
        let strength = d.get(if creature { 10 } else { 4 }).copied().unwrap_or(0);
        let attack_damage = match (creature, d.len()) {
            (true, 10..) => u16_at(d, 8) as i16,
            _ => 0,
        };
        let known = subrecord(body, b"DNAM").filter(|_| !creature).unwrap_or_default();
        let skills = std::array::from_fn(|rank| known.get(rank).copied().unwrap_or(0));
        Some(ActorStats {
            skills, base_health, endurance, strength, level: word(8), attack_damage,
            auto_calc: flags & 0x10 != 0, player_mult: flags & 0x80 != 0,
            min_level: word(10), max_level: word(12),
        })
    });
    Actor {
        stats, creature, essential: flags & 2 != 0,
        allow_pc_dialogue: creature && flags & (1 << 21) != 0,
        aggression: subrecord(body, b"AIDT").and_then(|d| d.first()).copied().unwrap_or(0),
        name: string_subrecord(body, b"FULL").unwrap_or_default(),
        race: u32_subrecord(body, b"RNAM").unwrap_or(0),
        hair: u32_subrecord(body, b"HNAM").unwrap_or(0),
        body_data: if creature { u32_subrecord(body, b"PNAM").unwrap_or(0) } else { vats::HUMANOID },
        head_parts: subrecords(body)
            .filter(|&(sig, data)| !creature && sig == b"PNAM" && data.len() == 4)
            .map(|(_, data)| u32_at(data, 0))
            .collect(),
        face: subrecord(body, b"FGGS").map(|shape| FaceGen {
            shape: floats(shape),
            asymmetry: subrecord(body, b"FGGA").map(floats).unwrap_or_default(),
            tint: subrecord(body, b"FGTS").map(floats).unwrap_or_default(),
        }),
        hair_color: subrecord(body, b"HCLR").filter(|d| d.len() >= 3).map(|d| [d[0], d[1], d[2]]),
        eyes: u32_subrecord(body, b"ENAM").unwrap_or(0),
        face_owner: 0,
        female: !creature && flags & ACBS_FEMALE != 0,
        preset: !creature && flags & 4 != 0,
        template: u32_subrecord(body, b"TPLT").unwrap_or(0),
        // `CNTO` se répète, une fois par sorte d'objet : le FormID d'abord, la quantité ensuite.
        inventory: subrecords(body)
            .filter(|&(sig, data)| sig == b"CNTO" && data.len() >= 4)
            .map(|(_, data)| u32_at(data, 0))
            .collect(),
        stock: stores::contents_of(body),
        // Une créature ne range pas son modèle dans un `MODL` mais dans un `NIFZ`, qui en
        // contient une liste : les variantes d'un même monstre. La première suffit.
        model: string_subrecord(body, b"MODL")
            .filter(|m| !m.is_empty())
            .or_else(|| string_subrecord(body, b"NIFZ"))
            .unwrap_or_default(),
        parts: match creature {
            true => creature_parts(body),
            false => Vec::new(),
        },
        // `PKID` se répète, un par paquet, dans l'ordre de priorité décroissante.
        packages: subrecords(body)
            .filter(|&(sig, data)| sig == b"PKID" && data.len() >= 4)
            .map(|(_, data)| u32_at(data, 0))
            .collect(),
        template_flags: word(22),
        voice: u32_subrecord(body, b"VTCK").unwrap_or(0),
        factions: subrecords(body)
            .filter(|&(sig, data)| sig == b"SNAM" && data.len() >= 5)
            .map(|(_, data)| (u32_at(data, 0), data[4] as i8))
            .collect(),
        class: u32_subrecord(body, b"CNAM").unwrap_or(0),
        karma: subrecord(body, b"ACBS").filter(|d| d.len() >= 20).map_or(0.0, |d| f32_at(d, 16)),
        assistance: subrecord(body, b"AIDT").and_then(|d| d.get(14)).copied().unwrap_or(0),
        confidence: subrecord(body, b"AIDT").and_then(|d| d.get(1)).copied().unwrap_or(2),
        combat_style: u32_subrecord(body, b"ZNAM").unwrap_or(0),
        services: subrecord(body, b"AIDT").filter(|d| d.len() >= 12).map_or(0, |d| u32_at(d, 8)),
    }
}

/// Les pièces du corps d'une créature : la liste `NIFZ` (noms séparés par des zéros), rangés dans
/// le dossier de son squelette `MODL`.
fn creature_parts(body: &[u8]) -> Vec<String> {
    let skeleton = string_subrecord(body, b"MODL").unwrap_or_default();
    let folder = match skeleton.rfind(['\\', '/']) {
        Some(end) => &skeleton[..=end],
        None => "",
    };
    subrecord(body, b"NIFZ")
        .map(|list| {
            list.split(|&b| b == 0)
                .filter(|name| !name.is_empty())
                .map(|name| format!("{folder}{}", decode_string(name)))
                .collect()
        })
        .unwrap_or_default()
}

/// Décode un script (`SCPT`).
///
/// On prend le source (`SCTX`) et on laisse le bytecode (`SCDA`) : le jeu range les deux côte à
/// côte, et le premier se lit.
fn parse_script(body: &[u8]) -> Script {
    // `SCHR` : 4 octets inutilisés, puis nombre de références, taille compilée, nombre de
    // variables, et enfin le type sur 16 bits — 0 objet, 1 quête, 0x100 effet.
    let kind = match subrecord(body, b"SCHR").filter(|d| d.len() >= 18).map_or(0, |d| u16_at(d, 16))
    {
        1 => ScriptKind::Quest,
        0x100 => ScriptKind::Effect,
        _ => ScriptKind::Object,
    };

    Script {
        editor_id: string_subrecord(body, b"EDID").unwrap_or_default(),
        kind,
        source: string_subrecord(body, b"SCTX").unwrap_or_default(),
        // `SCVR` porte le nom, `SCLS`/`SLSD` qui le précède porte l'index. On ne garde que les
        // noms : les index ne servent qu'à décoder le bytecode, dont on n'a que faire.
        variables: subrecords(body)
            .filter(|&(sig, _)| sig == b"SCVR")
            .map(|(_, data)| decode_string(data))
            .collect(),
        // Chaque `SCVR` suit le `SLSD` de sa variable, qui commence par l'index.
        indices: {
            let mut index = 0;
            let mut out = Vec::new();
            for (sig, data) in subrecords(body) {
                match sig {
                    b"SLSD" if data.len() >= 4 => index = u32_at(data, 0),
                    b"SCVR" => out.push(index),
                    _ => {}
                }
            }
            out
        },
    }
}

/// Décode une quête (`QUST`).
///
/// Les sous-records ne sont pas rangés par famille mais en séquence, sur trois niveaux emboîtés :
/// `INDX` ouvre une étape, `QSDT` une entrée de journal à l'intérieur, et une fois passé le premier
/// `QOBJ` tout ce qui suit décrit des objectifs. D'où la lecture en machine à états plutôt que par
/// recherches ciblées.
fn parse_quest(body: &[u8]) -> Quest {
    /// Bit 0 de `DATA` : la quête tourne dès le début de la partie.
    const DATA_START_ENABLED: u8 = 0x01;
    /// Bit 3 : ses étapes se franchissent autant de fois qu'on le demande.
    const DATA_REPEATS: u8 = 0x08;
    /// Bits de `QSDT` : l'étape achève la quête, ou la fait échouer.
    const QSDT_COMPLETE: u8 = 0x01;
    const QSDT_FAIL: u8 = 0x02;

    let mut quest = Quest {
        editor_id: String::new(),
        name: String::new(),
        script: 0,
        start_enabled: false,
        repeats: false,
        priority: 0,
        delay: 5.0,
        stages: Vec::new(),
        objectives: Vec::new(),
    };
    // Une fois le premier `QOBJ` passé, on ne reverra plus d'étape : c'est ce qui lève l'ambiguïté
    // du `SCTX`, qui appartient à une étape avant et à rien après.
    let mut in_objectives = false;

    for (sig, data) in subrecords(body) {
        match sig {
            b"EDID" => quest.editor_id = decode_string(data),
            b"FULL" => quest.name = decode_string(data),
            b"SCRI" if data.len() >= 4 => quest.script = u32_at(data, 0),
            b"DATA" if data.len() >= 2 => {
                quest.start_enabled = data[0] & DATA_START_ENABLED != 0;
                quest.repeats = data[0] & DATA_REPEATS != 0;
                quest.priority = data[1];
                // Le délai n'existe que depuis Fallout 3 ; sur un record plus court, on garde les
                // cinq secondes que le moteur applique par défaut.
                if data.len() >= 8 {
                    quest.delay = f32_at(data, 4);
                }
            }
            b"INDX" if data.len() >= 2 => {
                quest.stages.push(QuestStage { index: u16_at(data, 0), entries: Vec::new() });
            }
            b"QSDT" if !data.is_empty() => {
                if let Some(stage) = quest.stages.last_mut() {
                    stage.entries.push(QuestLogEntry {
                        text: String::new(),
                        result: String::new(),
                        completes: data[0] & QSDT_COMPLETE != 0,
                        fails: data[0] & QSDT_FAIL != 0,
                        conditions: Vec::new(),
                    });
                }
            }
            // Avant la première étape, ce sont les conditions de la quête ; après le premier objectif,
            // celles de ses cibles.
            b"CTDA" if !in_objectives => {
                let entry = quest.stages.last_mut().and_then(|stage| stage.entries.last_mut());
                if let (Some(entry), Some(condition)) = (entry, dialogue::parse_condition(data)) {
                    entry.conditions.push(condition);
                }
            }
            b"CTDA" => {
                let target = quest.objectives.last_mut().and_then(|objective| objective.targets.last_mut());
                if let (Some(target), Some(condition)) = (target, dialogue::parse_condition(data)) {
                    target.conditions.push(condition);
                }
            }
            b"CNAM" => {
                if let Some(entry) = open_entry(&mut quest) {
                    entry.text = decode_string(data);
                }
            }
            b"SCTX" if !in_objectives => {
                if let Some(entry) = open_entry(&mut quest) {
                    entry.result = decode_string(data);
                }
            }
            b"QOBJ" if data.len() >= 4 => {
                in_objectives = true;
                quest.objectives.push(QuestObjective {
                    index: i32_at(data, 0),
                    text: String::new(),
                    targets: Vec::new(),
                });
            }
            b"NNAM" => {
                if let Some(objective) = quest.objectives.last_mut() {
                    objective.text = decode_string(data);
                }
            }
            b"QSTA" if data.len() >= 4 => {
                if let Some(objective) = quest.objectives.last_mut() {
                    objective.targets.push(QuestTarget { form: u32_at(data, 0), conditions: Vec::new() });
                }
            }
            _ => {}
        }
    }

    quest
}

/// L'entrée de journal en cours d'écriture : la dernière de la dernière étape.
///
/// En ouvre une si l'étape n'en a pas encore. Le fichier réel place toujours un `QSDT` avant le
/// `CNAM` et le `SCTX` qu'il gouverne, mais s'en remettre à cette régularité ferait perdre en
/// silence le texte d'un plugin qui ne l'aurait pas.
fn open_entry(quest: &mut Quest) -> Option<&mut QuestLogEntry> {
    let stage = quest.stages.last_mut()?;
    if stage.entries.is_empty() {
        stage.entries.push(QuestLogEntry {
            text: String::new(),
            result: String::new(),
            completes: false,
            fails: false,
            conditions: Vec::new(),
        });
    }
    stage.entries.last_mut()
}

/// Décode un paquet d'IA (`PACK`).
///
/// Trois sous-records suffisent : `PKDT` dit quoi faire, `PLDT` où, `PSDT` quand. Les autres —
/// les conditions, les scripts d'entrée et de sortie, les poses jouées sur place — demandent une
/// partie en cours pour vouloir dire quelque chose.
fn parse_package(body: &[u8]) -> Package {
    let kind = subrecord(body, b"PKDT").filter(|d| d.len() >= 5).map_or(255, |d| d[4]);

    let (place, radius) = match subrecord(body, b"PLDT").filter(|d| d.len() >= 12) {
        Some(d) => {
            let target = u32_at(d, 4);
            let place = match i32_at(d, 0) {
                0 => Place::Reference(target),
                1 => Place::Cell(target),
                2 => Place::Current,
                3 => Place::Mark,
                4 | 5 => Place::Nearest(target),
                6 => Place::Linked,
                _ => Place::Anywhere,
            };
            (place, i32_at(d, 8).max(0) as f32)
        }
        None => (Place::Anywhere, 0.0),
    };

    // `PSDT` : mois, jour de la semaine, date, heure, puis la durée sur quatre octets. Les trois
    // premiers valent -1 dans tout le jeu de base — personne n'a de rendez-vous un mardi de mars.
    // L'heure vaut -1 pour « à toute heure », et la durée se compte en heures : 172 des 390 paquets
    // de sommeil durent 8, et 186 des 317 repas durent 2.
    let schedule = subrecord(body, b"PSDT").filter(|d| d.len() >= 8);
    let hour = schedule.map(|d| d[3] as i8).filter(|&h| (0..24).contains(&h)).map(f32::from);
    let duration = schedule.map_or(0.0, |d| i32_at(d, 4).max(0) as f32);

    // Le second mot de `PKDT` coche ce que l'on peut faire en suivant le paquet, et le drapeau général
    // 0x1000 dit qu'il faut le lire : 2 478 paquets ne le portent pas, dont 241 où ce mot est resté à
    // 0xCDCD, jamais écrit. Un nom le
    // confirme : `DefaultSandboxLinkedMarker512NoSleepNoWanderNoChat` a tout coché sauf le bit 1.
    let sociable = subrecord(body, b"PKDT")
        .filter(|d| d.len() >= 8 && u32_at(d, 0) & 0x1000 != 0)
        .is_none_or(|d| d[6] & 0x02 != 0);
    let address = (kind == package::DIALOGUE)
        .then(|| subrecord(body, b"PTDT").filter(|d| d.len() >= 8 && i32_at(d, 0) == 0))
        .flatten()
        .map(|d| Address {
            to: u32_at(d, 4),
            topic: subrecord(body, b"PKDD").filter(|d| d.len() >= 8).map_or(0, |d| u32_at(d, 4)),
        });

    let leader = matches!(kind, package::FOLLOW | package::ACCOMPANY)
        .then(|| subrecord(body, b"PTDT").filter(|d| d.len() >= 8 && i32_at(d, 0) == 0))
        .flatten();
    let distance = leader.filter(|d| d.len() >= 12).map_or(0.0, |d| i32_at(d, 8).max(0) as f32);
    let leader = leader.map_or(0, |d| u32_at(d, 4));

    Package { kind, place, radius, hour, duration, sociable, address, leader, distance }
}

/// Décode un maillage de navigation (`NAVM`).
///
/// `DATA` annonce les comptes, `NVVX` porte les sommets par douze octets et `NVTR` les triangles
/// par seize : trois rangs de sommet, trois rangs de triangle voisin, puis quatre octets de
/// drapeaux (couvert, eau, porte) dont seul le couvert sert, voir [`cover`]. Les comptes annoncés sont vérifiés
/// contre la taille réelle des tableaux plutôt que crus sur parole.
fn parse_nav_mesh(body: &[u8], worldspace: u32, grid: Option<(i32, i32)>) -> Option<NavMesh> {
    const VERTEX: usize = 12;
    const TRIANGLE: usize = 16;

    let data = subrecord(body, b"DATA").filter(|d| d.len() >= 12)?;
    let cell = u32_at(data, 0);

    let raw = subrecord(body, b"NVVX")?;
    let vertices: Vec<[f32; 3]> = (0..raw.len() / VERTEX)
        .map(|v| std::array::from_fn(|a| f32_at(raw, v * VERTEX + a * 4)))
        .collect();

    let raw = subrecord(body, b"NVTR")?;
    let count = raw.len() / TRIANGLE;
    let mut triangles: Vec<NavTriangle> = Vec::with_capacity(count);
    for t in 0..count {
        let at = |field: usize| u16_at(raw, t * TRIANGLE + field * 2);
        let corners: [u16; 3] = std::array::from_fn(|c| at(c));
        // Un rang de sommet hors du tableau enverrait le personnage n'importe où. Le jeu de base
        // n'en a aucun — vérifié — mais on rejette le maillage entier plutôt que le triangle
        // fautif : écarter un triangle décalerait tous les rangs que ses voisins citent.
        if corners.iter().any(|&c| (c as usize) >= vertices.len()) {
            return None;
        }
        triangles.push(NavTriangle {
            corners,
            // Un voisin hors bornes se lit comme « pas de voisin » : c'est la couture avec la
            // cellule d'à côté, que le raccord retrouvera par la géométrie.
            neighbours: std::array::from_fn(|c| match at(3 + c) as i16 {
                n if n >= 0 && (n as usize) < count => n,
                _ => -1,
            }),
        });
    }

    (!triangles.is_empty()).then_some(NavMesh { cell, worldspace, grid, vertices, triangles })
}

/// Décode une liste de niveau (`LVLI`) : ses entrées `LVLO`, dans l'ordre du fichier.
///
/// Chaque entrée fait douze octets : le niveau requis, deux de bourrage, le FormID de l'objet,
/// puis la quantité et deux octets de plus. Un `COED` peut suivre n'importe laquelle d'entre elles
/// pour dire à qui l'objet appartient — on l'ignore, `subrecords` passant simplement dessus.
fn parse_leveled_list(body: &[u8]) -> Vec<LeveledEntry> {
    subrecords(body)
        .filter(|&(sig, data)| sig == b"LVLO" && data.len() >= 8)
        .map(|(_, data)| LeveledEntry { level: u16_at(data, 0), item: u32_at(data, 4) })
        .collect()
}

/// Les textures de rechange d'un modèle : la forme visée, puis son `TXST`. Le rang de la forme, qui
/// suit, redit son nom.
fn swaps_of(body: &[u8], sig: &[u8; 4]) -> Vec<(String, u32)> {
    let Some(data) = subrecord(body, sig).filter(|data| data.len() >= 4) else { return Vec::new() };
    let mut at = 4;
    let mut swaps = Vec::new();
    for _ in 0..u32_at(data, 0) {
        let Some(length) = data.get(at..at + 4).map(|l| u32_at(l, 0) as usize) else { break };
        let Some(rest) = data.get(at + 4..).filter(|rest| rest.len() >= length.saturating_add(8)) else { break };
        swaps.push((decode_string(&rest[..length]), u32_at(rest, length)));
        at += 4 + length + 8;
    }
    swaps
}

/// Décode un vêtement (`ARMO`, `ARMA`).
fn parse_armor(body: &[u8]) -> Armor {
    Armor {
        // `BMDT` : les emplacements couverts sur les quatre premiers octets, le reste décrit la
        // catégorie et ne se voit pas.
        slots: subrecord(body, b"BMDT")
            .filter(|d| d.len() >= 4)
            .map_or(0, |d| u32_at(d, 0)),
        male_model: string_subrecord(body, b"MODL").unwrap_or_default(),
        female_model: string_subrecord(body, b"MOD3").unwrap_or_default(),
        threshold: subrecord(body, b"DNAM")
            .filter(|d| d.len() >= 8)
            .map_or(0.0, |d| f32::from_le_bytes([d[4], d[5], d[6], d[7]])),
        powered: subrecord(body, b"BMDT").is_some_and(|d| d.len() >= 5 && d[4] & 0x20 != 0),
    }
}

/// La valeur d'un `GMST`, dans le type que son nom annonce.
enum SettingValue {
    Number(f32),
    Text(String),
}

/// Décode un réglage de jeu (`GMST`).
///
/// Le record ne dit nulle part de quel type est sa valeur : c'est la **première lettre du nom
/// d'éditeur** qui le donne, par convention de l'éditeur — `f` flottant, `i` entier, `s` chaîne,
/// `b` booléen. Les quatre octets de `DATA` se lisent donc différemment selon le nom, et pour un
/// `s` ce ne sont pas quatre octets mais une chaîne complète.
fn parse_game_setting(body: &[u8]) -> Option<(String, SettingValue)> {
    let name = string_subrecord(body, b"EDID")?;
    let data = subrecord(body, b"DATA")?;
    let value = match name.as_bytes().first()? {
        b's' => SettingValue::Text(decode_string(data)),
        b'f' if data.len() >= 4 => SettingValue::Number(f32_at(data, 0)),
        b'i' | b'b' if data.len() >= 4 => SettingValue::Number(i32_at(data, 0) as f32),
        _ => return None,
    };
    Some((name.to_lowercase(), value))
}

/// Reconstruit la hauteur de base et les deltas d'un sous-record `VHGT`.
fn parse_land_heights(body: &[u8]) -> Option<(f32, Vec<i8>)> {
    let vhgt = subrecord(body, b"VHGT")?;
    let needed = 4 + LAND_GRID * LAND_GRID;
    if vhgt.len() < needed {
        return None;
    }
    let base_height = f32_at(vhgt, 0);
    let heights = vhgt[4..needed].iter().map(|&b| b as i8).collect();
    Some((base_height, heights))
}

/// Décompresse un record zlib dans `out`. Les 4 premiers octets donnent la taille attendue.
fn decompress(raw: &[u8], out: &mut Vec<u8>) -> Option<()> {
    if raw.len() < 4 {
        return None;
    }
    let expected = u32_at(raw, 0) as usize;
    out.clear();
    // La taille annoncée n'est qu'un indice. Un en-tête abîmé ne doit pas
    // réserver jusqu'à 4 Gio avant même d'avoir lu le premier octet. Les
    // grands records valides grandissent ensuite au fil de la lecture.
    out.try_reserve(expected.min(64 * 1024)).ok()?;
    // `read_to_end` plutôt que `read_exact` : quelques records de FalloutNV.esm annoncent une
    // taille légèrement différente de ce que produit réellement le flux. Tant qu'on obtient des
    // données exploitables, autant les garder.
    //
    if matches!(ZlibDecoder::new(&raw[4..]).read_to_end(out), Ok(_) if !out.is_empty()) {
        return Some(());
    }

    // Un record au moins (le LAND 00150FC0 de FalloutNV.esm) porte une somme Adler-32 fausse
    // alors que son flux deflate est intact et complet. Le jeu ne vérifie pas cette somme ; on
    // fait de même en relisant le flux deflate brut, sans l'en-tête zlib de deux octets ni la
    // somme qui le suit, et on le garde s'il livre toute la taille annoncée. Sans ça, une
    // cellule de terrain disparaît du monde.
    out.clear();
    let deflate = raw.get(6..)?;
    match DeflateDecoder::new(deflate).read_to_end(out) {
        Ok(_) if expected > 0 && out.len() >= expected => Some(()),
        _ => None,
    }
}

// --- Accès aux sous-records ----------------------------------------------------------------

/// Parcourt les sous-records d'un record, dans l'ordre du fichier.
///
/// Gère le cas `XXXX` : quand une donnée dépasse 65 535 octets, elle est précédée d'un
/// sous-record `XXXX` contenant sa vraie taille sur 32 bits, et le sous-record suivant déclare
/// une taille de 0.
struct Subrecords<'a> {
    body: &'a [u8],
    pos: usize,
    override_size: Option<usize>,
}

impl Subrecords<'_> {
    fn complete(&self) -> bool {
        self.pos == self.body.len() && self.override_size.is_none()
    }
}

impl<'a> Iterator for Subrecords<'a> {
    /// (signature, données)
    type Item = (&'a [u8], &'a [u8]);

    fn next(&mut self) -> Option<Self::Item> {
        while self.pos + 6 <= self.body.len() {
            let sig = &self.body[self.pos..self.pos + 4];
            let declared = u16::from_le_bytes([self.body[self.pos + 4], self.body[self.pos + 5]]) as usize;
            if sig == b"XXXX" {
                self.pos += 6;
                if declared == 4 && self.pos + 4 <= self.body.len() {
                    self.override_size = Some(u32_at(self.body, self.pos) as usize);
                }
                self.pos += declared;
                continue;
            }

            let size = self.override_size.take().unwrap_or(declared);
            // Ne consommer l'en-tête qu'avec toutes ses données. Sinon
            // le dernier champ tronqué passerait pour une fin normale.
            let start = self.pos + 6;
            let end = start.checked_add(size)?;
            let data = self.body.get(start..end)?;
            self.pos = end;
            return Some((sig, data));
        }
        None
    }
}

fn subrecords(body: &[u8]) -> Subrecords<'_> {
    Subrecords { body, pos: 0, override_size: None }
}

/// Les quatre relevés partagent ces lignes en minuscules, sans commentaires.
/// Seule la copie de travail change, le script conserve son texte original.
fn script_lines(source: &mut str) -> Vec<&str> {
    source.make_ascii_lowercase();
    source
        .lines()
        .map(|line| line.split(';').next().unwrap_or_default())
        .filter(|line| !line.is_empty())
        .collect()
}

/// Relève les `Untel.AddScriptPackage Paquet` d'un source de script.
fn note_orders(lines: &[&str], orders: &mut HashSet<(String, String)>) {
    for &line in lines {
        let Some((who, package)) = line.split_once(".addscriptpackage") else { continue };
        let word = |c: char| c.is_alphanumeric() || c == '_';
        let who = who.rsplit(|c| !word(c)).next().unwrap_or_default();
        let package = package.trim_start_matches(|c| !word(c)).split(|c| !word(c)).next().unwrap_or_default();
        if !who.is_empty() && !package.is_empty() {
            orders.insert((who.to_string(), package.to_string()));
        }
    }
}

/// Relève les `Untel.MoveTo Repère` d'un source de script.
fn note_moves(lines: &[&str], moves: &mut HashSet<(String, String)>) {
    for &line in lines {
        if !line.contains("moveto") {
            continue;
        }
        let words: Vec<&str> = line
            .split(|c: char| c.is_whitespace() || matches!(c, '.' | ',' | '"' | '(' | ')'))
            .filter(|word| !word.is_empty())
            .collect();
        for three in words.windows(3) {
            if matches!(three[1], "moveto" | "movetomarkerwithfade" | "movetofade") {
                moves.insert((three[0].to_string(), three[2].to_string()));
            }
        }
    }
}

/// Cherche le premier sous-record portant cette signature.
fn subrecord<'a>(body: &'a [u8], target: &[u8; 4]) -> Option<&'a [u8]> {
    subrecords(body).find(|(sig, _)| *sig == target).map(|(_, data)| data)
}

/// Relève les `BTXT` d'un `LAND` : la texture de base de chacun des quatre quadrants.
///
/// Chaque `BTXT` fait 8 octets : FormID du `LTEX` (u32), numéro de quadrant (u8), un octet
/// inutilisé, puis le numéro de couche (i16).
fn parse_land_base_textures(body: &[u8]) -> [Option<u32>; 4] {
    let mut out = [None; 4];
    for (sig, data) in subrecords(body) {
        if sig == b"BTXT" && data.len() >= 6 {
            let texture_id = u32_at(data, 0);
            let quadrant = data[4] as usize;
            if quadrant < 4 {
                out[quadrant] = Some(texture_id);
            }
        }
    }
    out
}

/// Relève les couches peintes d'un `LAND`.
///
/// Le format alterne `ATXT` (quelle texture, sur quel quadrant, à quel rang) et `VTXT` (où, et
/// avec quelle opacité) : chaque `VTXT` appartient à l'`ATXT` qui le précède immédiatement.
///
/// `ATXT` fait 8 octets : FormID du `LTEX` (u32), quadrant (u8), un octet inutilisé, rang (i16).
/// `VTXT` est un tableau d'entrées de 8 octets : position dans la grille du quadrant (u16),
/// deux octets inutilisés, opacité (f32). Seuls les points effectivement peints y figurent —
/// souvent une poignée sur les 289 d'un quadrant, d'où le stockage épars.
fn parse_land_layers(body: &[u8]) -> Vec<LandLayer> {
    const POINTS: usize = QUADRANT_GRID * QUADRANT_GRID;

    let mut out: Vec<LandLayer> = Vec::new();
    let mut pending: Option<(u32, usize, i16)> = None;

    for (sig, data) in subrecords(body) {
        match sig {
            b"ATXT" if data.len() >= 8 => {
                let quadrant = data[4] as usize;
                let layer = i16::from_le_bytes([data[6], data[7]]);
                pending = (quadrant < 4).then(|| (u32_at(data, 0), quadrant, layer));
            }
            b"VTXT" => {
                let Some((texture, quadrant, layer)) = pending.take() else { continue };
                let mut alphas = vec![0.0f32; POINTS];
                let mut painted = false;
                for entry in data.chunks_exact(8) {
                    let position = u16::from_le_bytes([entry[0], entry[1]]) as usize;
                    if position >= POINTS {
                        continue; // donnée incohérente : on ignore le point, pas la couche
                    }
                    alphas[position] = f32_at(entry, 4).clamp(0.0, 1.0);
                    painted = true;
                }
                if painted {
                    out.push(LandLayer { texture, quadrant, layer, alphas });
                }
            }
            _ => {}
        }
    }

    out
}

fn string_subrecord(body: &[u8], sig: &[u8; 4]) -> Option<String> {
    subrecord(body, sig).map(decode_string)
}

/// Convertit une chaîne du format en `String`.
///
/// Les plugins ne stockent pas d'UTF-8 : ils sont encodés dans la page de code Windows de la
/// langue de publication — Windows-1252 pour les versions occidentales. Tant qu'on ne lisait que
/// des chemins de fichiers, tous en ASCII, la distinction ne se voyait pas. Elle devient visible
/// dès qu'on lit du texte destiné au joueur : sur une version française, `from_utf8_lossy`
/// transforme chaque lettre accentuée en caractère de remplacement.
fn decode_string(bytes: &[u8]) -> String {
    let bytes = std::ffi::CStr::from_bytes_until_nul(bytes).map_or(bytes, |s| s.to_bytes());
    // Un préfixe qui ressemble à une signature UTF ne change pas la page de code du plugin.
    encoding_rs::WINDOWS_1252.decode_without_bom_handling(bytes).0.into_owned()
}

fn u32_subrecord(body: &[u8], sig: &[u8; 4]) -> Option<u32> {
    subrecord(body, sig).filter(|b| b.len() >= 4).map(|b| u32_at(b, 0))
}

fn f32_subrecord(body: &[u8], sig: &[u8; 4]) -> Option<f32> {
    subrecord(body, sig).filter(|b| b.len() >= 4).map(|b| f32_at(b, 0))
}

fn u32_at(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(data[offset..offset + 4].try_into().unwrap())
}

fn i32_at(data: &[u8], offset: usize) -> i32 {
    u32_at(data, offset) as i32
}

fn u16_at(data: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(data[offset..offset + 2].try_into().unwrap())
}

/// Un sous-record fait de flottants à la suite, comme les coefficients FaceGen.
fn floats(data: &[u8]) -> Vec<f32> {
    data.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
}

fn f32_at(data: &[u8], offset: usize) -> f32 {
    f32::from_le_bytes(data[offset..offset + 4].try_into().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weapon_critical_damage_and_chance_are_separate() {
        let read = |record: &[u8]| {
            let mut body = Vec::new();
            push_subrecord(&mut body, b"CRDT", record);
            let w = parse_weapon(&body);
            (w.critical_damage, w.critical_multiplier)
        };
        let mut record = [0xff; 16];
        record[..2].copy_from_slice(&40000u16.to_le_bytes());
        record[4..8].copy_from_slice(&2.5f32.to_le_bytes());
        assert_eq!(read(&record), (40000, 2.5));
        for len in 0..8 {
            assert_eq!(read(&record[..len]), (0, 0.));
        }
        for invalid in [0., -1., f32::INFINITY, f32::NAN] {
            record[4..8].copy_from_slice(&invalid.to_le_bytes());
            assert_eq!(read(&record), (40000, 0.));
        }
        assert_eq!(parse_weapon(&[]).critical_multiplier, 0.);
    }

    #[test]
    #[ignore = "nécessite FalloutNV.esm"]
    fn installed_nine_mm_has_its_own_critical_damage() {
        let esm = load(&crate::vfs::installed_data().join("FalloutNV.esm")).unwrap();
        let pistol = &esm.weapons[&esm.forms_by_name["weapnv9mmpistol"]];
        assert_eq!((pistol.critical_damage, pistol.critical_multiplier), (16, 1.));
    }

    #[test]
    fn a_terminal_reads_its_choices_their_code_and_their_conditions() {
        use terminal::Target;
        let mut body = Vec::new();
        push_subrecord(&mut body, b"DESC", b"Premi\xe8re\r\npage\0");
        push_subrecord(&mut body, b"DNAM", &[0, 2, 5, 0]);
        for i in 0usize..8 {
            push_subrecord(&mut body, b"ITXT", b"Entr\xe9e\0");
            push_subrecord(&mut body, b"RNAM", if i == 7 { b"\0" } else { b"R\xe9ponse\0" });
            push_subrecord(&mut body, b"ANAM", &[match i { 1 => 2, 2 => 4, _ => 0 }]);
            if i < 6 {
                push_subrecord(&mut body, if i == 1 { b"TNAM" } else { b"INAM" }, &7u32.to_le_bytes());
            }
            let mut header = [0; 20];
            header[8] = u8::from(i == 3 || i == 7);
            push_subrecord(&mut body, b"SCHR", if i == 4 { &header[..12] } else { &header });
            match i {
                5 => push_subrecord(&mut body, b"CTDA", &[1]),
                7 => push_subrecord(&mut body, b"SCTX", b"CoffreRef.Unlock\0"),
                _ => {}
            }
        }
        let dir = terminal::parse(&body).unwrap();
        assert_eq!((dir.welcome.as_str(), dir.server, dir.lock), ("Première\npage", 5, None));
        assert_eq!(dir.entries[0].label, "Entrée");
        assert_eq!(dir.entries[2].reply, "Réponse");
        // Écartées : un drapeau inconnu, du code sans source, un en-tête tronqué, une condition
        // illisible.
        let actions: Vec<_> = dir.entries.iter().map(|e| (e.target, e.script.as_str())).collect();
        assert_eq!(
            actions,
            [(Target::Note(7), ""), (Target::Menu(7), ""), (Target::Reply, ""), (Target::Reply, "CoffreRef.Unlock")]
        );

        // Une condition dont l'en-tête seul subsiste ne doit pas rendre l'entrée libre.
        body.extend_from_slice(b"CTDA\x1C\0");
        assert!(terminal::parse(&body).is_none());
    }

    #[test]
    fn a_lock_can_belong_to_the_directory_or_a_single_placement() {
        let mut file = Vec::new();
        for flags in [&[][..], &[0, 2][..]] {
            let mut bad = Vec::new();
            push_subrecord(&mut bad, b"DNAM", flags);
            assert!(terminal::parse(&bad).is_none());
        }
        for (i, flags) in [0, 2, 2, 2].into_iter().enumerate() {
            let mut record = Vec::new();
            push_subrecord(&mut record, b"DNAM", &[0, flags, 0, 0]);
            if i >= 2 {
                push_subrecord(&mut record, if i == 2 { b"SCRI" } else { b"PNAM" }, &[1, 0, 0, 0]);
            }
            push_record(&mut file, b"TERM", 1 + i as u32, 0, &record);
        }
        let mut placed = Vec::new();
        push_subrecord(&mut placed, b"NAME", &2u32.to_le_bytes());
        push_record(&mut file, b"REFR", 5, 0, &placed);
        push_subrecord(&mut placed, b"XLOC", &[0; 20]);
        push_record(&mut file, b"REFR", 6, 0, &placed);
        placed.truncate(placed.len() - 20);
        push_record(&mut file, b"REFR", 7, 0, &placed);
        let esm = parse_groups(&file, None);
        let locks: Vec<_> = (1..=4).map(|id| (esm.terminals[&id].lock, esm.terminals[&id].password)).collect();
        assert_eq!(locks, [(Some(0), 0), (None, 0), (None, 0), (None, 1)]);
        assert_eq!(esm.stores.locks.keys().copied().collect::<HashSet<_>>(), HashSet::from([6, 7]));
        assert!(esm.stores.locks[&7].needs_key(), "une référence tronquée reste fermée");
    }

    #[test]
    fn a_note_has_a_title_and_a_separate_body_even_without_a_model() {
        let mut file = Vec::new();
        for (id, kind, key, value) in [
            (1, 1, b"TNAM", &b"Cl\xe9\r\n\r\nEtage\n2\0"[..]),
            (2, 2, b"XNAM", b"plan.dds\0"),
            (3, 3, b"TNAM", b"ABCD"),
            (4, 1, b"TNAM", b" \0"),
            (5, 2, b"TNAM", b"autre\0"),
        ] {
            let mut body = Vec::new();
            push_subrecord(&mut body, b"FULL", b"Indice\0");
            push_subrecord(&mut body, key, value);
            push_subrecord(&mut body, b"DATA", &[kind]);
            push_record(&mut file, b"NOTE", id, 0, &body);
        }
        let esm = parse_groups(&file, None);
        assert_eq!(esm.items.len(), 5);
        assert_eq!(esm.names[&1], "Indice");
        assert_eq!(esm.notes.len(), 2);
        assert_eq!(esm.notes[&1], Note::Text("Clé\n\nEtage\n2".into()));
        assert_eq!(esm.notes[&2], Note::Image("plan.dds".into()));
    }

    fn push_record(out: &mut Vec<u8>, sig: &[u8; 4], form_id: u32, flags: u32, body: &[u8]) {
        out.extend_from_slice(sig);
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(&flags.to_le_bytes());
        out.extend_from_slice(&form_id.to_le_bytes());
        out.extend_from_slice(&[0u8; 8]); // VCS + version
        out.extend_from_slice(body);
    }

    #[test]
    fn weapons_with_the_same_default_round_can_have_different_choices() {
        let mut file = Vec::new();
        for (id, ammo) in [(1, 7u32), (2, 9)] {
            let mut gun = Vec::new();
            push_subrecord(&mut gun, b"DNAM", &[3]);
            push_subrecord(&mut gun, b"NAM0", &ammo.to_le_bytes());
            push_record(&mut file, b"WEAP", id, 0, &gun);
        }
        let mut list = Vec::new();
        for id in [7u32, 8, 7, 0, 5, 6, 12] {
            push_subrecord(&mut list, b"LNAM", &id.to_le_bytes());
        }
        push_record(&mut file, b"FLST", 9, 0, &list);
        for id in [7, 8, 10] {
            push_record(&mut file, b"AMMO", id, 0, &[]);
        }
        let mut hidden = Vec::new();
        push_subrecord(&mut hidden, b"DATA", &[0, 0, 0, 0, 2]);
        push_record(&mut file, b"AMMO", 6, 0, &hidden);
        push_record(&mut file, b"MISC", 5, 0, &[]);
        let esm = parse_groups(&file, None);
        let (single, multiple) = (&esm.weapons[&1], &esm.weapons[&2]);
        assert_eq!((single.ammo, multiple.ammo), (7, 7));
        assert_eq!((single.ammo_list, multiple.ammo_list), (0, 9));
        assert_eq!(esm.ammo_options(multiple, &[]), [7, 8]);
        let added = [8, 10, 5, 6, 10];
        assert_eq!(esm.ammo_options(single, &added), [7]);
        assert_eq!(esm.ammo_options(multiple, &added), [7, 8, 10]);
    }

    #[test]
    fn only_a_known_list_can_receive_more_rounds() {
        let mut esm = EsmContents::default();
        esm.items.insert(7, Item { kind: ItemKind::Ammo, weight: 0., value: 1 });
        let mut weapon = Weapon { anim_type: 4, ammo: 9, ammo_list: 9, ..Weapon::default() };
        assert!(esm.ammo_options(&weapon, &[7]).is_empty());
        esm.form_lists.insert(9, Vec::new());
        assert!(esm.ammo_options(&weapon, &[]).is_empty());
        assert_eq!(esm.ammo_options(&weapon, &[7]), [7]);
        weapon.anim_type = 10;
        assert!(esm.ammo_options(&weapon, &[7]).is_empty());
    }

    #[test]
    fn a_weapon_names_its_projectile_even_if_it_comes_later() {
        let mut file = Vec::new();
        let mut gun = Vec::new();
        let mut dnam = [0u8; 43];
        dnam[0] = 13;
        dnam[36..40].copy_from_slice(&9u32.to_le_bytes());
        dnam[42] = 2;
        push_subrecord(&mut gun, b"DNAM", &dnam);
        push_record(&mut file, b"WEAP", 7, 0, &gun);
        let mut body = Vec::new();
        let mut data = [0u8; 16];
        data[4..8].copy_from_slice(&0.5f32.to_le_bytes());
        data[8..12].copy_from_slice(&1200f32.to_le_bytes());
        data[12..].copy_from_slice(&8000f32.to_le_bytes());
        push_subrecord(&mut body, b"DATA", &data);
        push_record(&mut file, b"PROJ", 9, 0, &body);
        let esm = parse_groups(&file, None);
        let w = &esm.weapons[&7];
        assert_eq!((w.projectile, w.projectiles), (9, 2));
        assert_eq!(esm.projectiles[&w.projectile], Projectile { gravity: 0.5, speed: 1200., range: 8000. });

        for bad in [&data[..15], &[0u8; 16][..]] {
            let mut body = Vec::new();
            push_subrecord(&mut body, b"DATA", bad);
            assert_eq!(parse_projectile(&body), None);
        }
        data[8..12].copy_from_slice(&f32::NAN.to_le_bytes());
        let mut body = Vec::new();
        push_subrecord(&mut body, b"DATA", &data);
        assert_eq!(parse_projectile(&body), None);
    }

    #[test]
    fn a_slug_replaces_the_pellets_without_changing_the_weapon() {
        use ammo::Adjust::{Add, Keep, Scale};
        let mut file = Vec::new();
        let mut round = Vec::new();
        push_subrecord(&mut round, b"DAT2", &[1, 0, 0, 0, 9, 0, 0, 0, 0, 0, 0, 0]);
        for id in [3u32, 4] {
            push_subrecord(&mut round, b"RCIL", &id.to_le_bytes());
        }
        push_record(&mut file, b"AMMO", 1, 0, &round);
        push_record(&mut file, b"AMMO", 2, 0, &[]);
        let mut projectile = Vec::new();
        let data = [0f32, 0., 1200., 8000.].map(f32::to_le_bytes).concat();
        push_subrecord(&mut projectile, b"DATA", &data);
        push_record(&mut file, b"PROJ", 9, 0, &projectile);
        for (id, kind, op, value) in [(3, 0u32, 1u32, 1.5f32), (4, 2, 2, 10.)] {
            let mut effect = Vec::new();
            let data = [kind.to_le_bytes(), op.to_le_bytes(), value.to_le_bytes()].concat();
            push_subrecord(&mut effect, b"DATA", &data);
            push_record(&mut file, b"AMEF", id, 0, &effect);
        }
        let esm = parse_groups(&file, None);
        let gun = Weapon { projectile: 8, projectiles: 7, ..Weapon::default() };
        let slug = esm.shot(&gun, 1).unwrap();
        assert_eq!((slug.projectile, slug.projectiles), (9, 1));
        assert_eq!((slug.damage, slug.threshold), (Scale(1.5), Add(-10.)));
        let plain = esm.shot(&gun, 2).unwrap();
        assert_eq!((plain.projectile, plain.projectiles, plain.damage), (8, 7, Keep));
    }

    #[test]
    fn incomplete_or_conflicting_ammo_effects_do_not_make_a_partial_profile() {
        let mut file = Vec::new();
        let mut effect = Vec::new();
        push_subrecord(&mut effect, b"DATA", &[0; 12]);
        push_record(&mut file, b"AMEF", 7, 0, &effect);
        for (id, other) in [(1, 7u32), (2, 8)] {
            let mut round = Vec::new();
            for entry in [7, other] {
                push_subrecord(&mut round, b"RCIL", &entry.to_le_bytes());
            }
            push_record(&mut file, b"AMMO", id, 0, &round);
        }
        let esm = parse_groups(&file, None);
        for id in [1, 2] {
            assert!(esm.shot(&Weapon::default(), id).is_none());
        }
    }

    /// Un GRUP dont on fournit déjà le contenu sérialisé.
    fn push_group(out: &mut Vec<u8>, kind: i32, label: u32, contents: &[u8]) {
        out.extend_from_slice(b"GRUP");
        out.extend_from_slice(&((contents.len() + HEADER_SIZE) as u32).to_le_bytes());
        out.extend_from_slice(&label.to_le_bytes());
        out.extend_from_slice(&kind.to_le_bytes());
        out.extend_from_slice(&[0u8; 8]);
        out.extend_from_slice(contents);
    }

    #[test]
    fn stations_follow_the_antenna_and_ignore_private_broadcasts() {
        let mut file = Vec::new();
        let mut antenna = Vec::new();
        let mut xyz = [0; 24];
        xyz[..4].copy_from_slice(&90f32.to_le_bytes());
        push_subrecord(&mut antenna, b"DATA", &xyz);
        push_subrecord(&mut antenna, b"NAME", &2u32.to_le_bytes());
        let mut world = Vec::new();
        push_record(&mut world, b"REFR", 19, 0, &antenna);
        push_group(&mut file, GRUP_WORLD_CHILDREN, 7, &world);

        let mut signal = [0; 16];
        signal[..4].copy_from_slice(&5f32.to_le_bytes());
        signal[12..].copy_from_slice(&19u32.to_le_bytes());
        for (id, base) in [(20, 1u32), (21, 2), (22, 3)] {
            let mut source = Vec::new();
            push_subrecord(&mut source, b"NAME", &base.to_le_bytes());
            push_subrecord(&mut source, b"DATA", &[0; 24]);
            push_subrecord(&mut source, b"XRDO", &signal);
            push_record(&mut file, b"REFR", id, INITIALLY_DISABLED, &source);
        }
        let mut body = Vec::new();
        push_subrecord(&mut body, b"FULL", b"Ondes\0");
        push_record(&mut file, b"TACT", 1, 0x4002_0000, &body);
        push_record(&mut file, b"TACT", 2, 0x5002_0000, &body);
        push_record(&mut file, b"TACT", 3, 0, &body);
        let esm = parse_groups(&file, None);
        assert_eq!(esm.stations.len(), 1);
        let s = &esm.stations[0];
        assert_eq!(s.form, 20);
        assert!(s.disabled);
        assert!(s.reaches(7, 0, [90., 3., 4.]));
        assert!(!s.reaches(7, 0, [90., 4., 4.]));
        assert!(!s.reaches(7, 0, [0.; 3]));
        assert!(!s.reaches(8, 0, [90., 0., 0.]));
        assert!(!s.reaches(7, 6, [90., 0., 0.]));
    }

    #[test]
    fn infos_are_filed_under_their_topic_in_file_order() {
        let mut file = Vec::new();
        let mut topic = Vec::new();
        push_subrecord(&mut topic, b"EDID", b"VCG01Intro\0");
        push_subrecord(&mut topic, b"DATA", &[1, 0]);
        push_record(&mut file, b"DIAL", 42, 0, &topic);
        let mut response = Vec::new();
        let mut trdt = [0u8; 24];
        trdt[12] = 1;
        push_subrecord(&mut response, b"TRDT", &trdt);
        push_subrecord(&mut response, b"NAM1", b"R\xe9veil\0");
        let mut infos = Vec::new();
        for id in [143, 142] {
            push_record(&mut infos, b"INFO", id, 0, &response);
        }
        push_group(&mut file, GRUP_TOPIC_CHILDREN, 42, &infos);
        let esm = parse_groups(&file, None);
        assert_eq!(esm.topics[&42].editor_id, "VCG01Intro");
        assert_eq!(esm.topics[&42].kind, dialogue::topic_kind::CONVERSATION);
        assert_eq!(esm.topics[&42].infos, vec![143, 142], "l'ordre du fichier est l'ordre d'essai");
        assert_eq!(esm.infos[&142].responses[0].text, "Réveil");
        assert_eq!(esm.infos[&142].topic, 42);
    }

    fn push_subrecord(out: &mut Vec<u8>, sig: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(sig);
        out.extend_from_slice(&(data.len() as u16).to_le_bytes());
        out.extend_from_slice(data);
    }

    /// Un corps de record compressé tel que le plugin le stocke : taille attendue, puis zlib.
    fn compressed(data: &[u8]) -> Vec<u8> {
        use std::io::Write;
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(data).unwrap();
        let mut raw = (data.len() as u32).to_le_bytes().to_vec();
        raw.extend(encoder.finish().unwrap());
        raw
    }

    #[test]
    fn compressed_settings_survive_a_wrong_length_and_a_broken_neighbour() {
        let mut file = Vec::new();
        for (id, key) in ["sFirst", "sSize", "sSum", "sBroken", "sLast"].into_iter().enumerate() {
            let mut raw = compressed(&gmst_body(key, format!("{id}\0")));
            match id {
                1 => raw[..4].copy_from_slice(&1u32.to_le_bytes()),
                2 => *raw.last_mut().unwrap() ^= 1,
                3 => raw.truncate(3),
                _ => {}
            }
            push_record(&mut file, b"GMST", 100 + id as u32, FLAG_COMPRESSED, &raw);
        }
        let esm = parse_groups(&file, None);
        assert_eq!(esm.stats.decompression_failures, 1);
        for (key, value) in [("sFirst", "0"), ("sSize", "1"), ("sSum", "2"), ("sBroken", "?"), ("sLast", "4")] {
            assert_eq!(esm.text(key, "?"), value);
        }
    }

    #[test]
    fn a_record_grows_with_its_contents_not_with_a_bad_size_hint() {
        let mut raw = compressed(b"court");
        raw[..4].copy_from_slice(&u32::MAX.to_le_bytes());
        let mut out = Vec::new();
        assert!(decompress(&raw, &mut out).is_some());
        assert_eq!(out, b"court");
        assert!(out.capacity() < 1024 * 1024);

        // La limite ne porte que sur la réservation initiale.
        let data = vec![7; 128 * 1024];
        assert!(decompress(&compressed(&data), &mut out).is_some());
        assert_eq!(out, data);
    }

    #[test]
    fn a_wrong_checksum_does_not_lose_a_complete_record() {
        let data: Vec<u8> = (0..4385u32).map(|i| (i * 7 % 251) as u8).collect();
        let mut raw = compressed(&data);
        // L'Adler-32 occupe les quatre derniers octets du flux zlib.
        let len = raw.len();
        raw[len - 1] ^= 0xFF;

        let mut out = Vec::new();
        assert!(decompress(&raw, &mut out).is_some());
        assert_eq!(out, data);
    }

    #[test]
    fn a_truncated_record_is_still_refused() {
        let data: Vec<u8> = (0..4385u32).map(|i| (i * 7 % 251) as u8).collect();
        let raw = compressed(&data);
        let mut out = Vec::new();
        assert!(decompress(&raw[..raw.len() / 2], &mut out).is_none() || out.len() < data.len());
    }

    /// Fabrique un `WTHR` : chaque famille reçoit la même couleur à chaque moment, sauf ceux
    /// dont on veut vérifier le repli.
    fn wthr_body(filled: &[usize]) -> Vec<u8> {
        let mut nam0 = vec![0u8; sky_color::FAMILIES * sky_time::COUNT * 4];
        for family in 0..sky_color::FAMILIES {
            for &time in filled {
                let at = (family * sky_time::COUNT + time) * 4;
                // Une teinte reconnaissable par moment : le canal rouge porte son numéro.
                nam0[at] = (time as u8 + 1) * 20;
                nam0[at + 1] = 255;
                nam0[at + 2] = 128;
            }
        }
        let mut body = Vec::new();
        push_subrecord(&mut body, b"EDID", b"MeteoTest\0");
        push_subrecord(&mut body, b"NAM0", &nam0);
        let fnam: Vec<u8> = [1000.0f32, 50_000.0, 200.0, 9_000.0, 0.4, 0.7]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        push_subrecord(&mut body, b"FNAM", &fnam);
        push_subrecord(&mut body, b"DATA", &[0, 0, 0, 0, 51, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0]);
        body
    }

    #[test]
    fn reads_the_weather_colours_and_fog() {
        let mut f = Vec::new();
        push_record(&mut f, b"WTHR", 0x77, 0, &wthr_body(&[sky_time::DAY, sky_time::NIGHT]));
        let weather = &parse_groups(&f, None).weathers[&0x77];

        assert_eq!(weather.editor_id, "MeteoTest");
        assert_eq!(weather.color(sky_color::SKY_UPPER, sky_time::DAY), [40.0 / 255.0, 1.0, 128.0 / 255.0]);
        assert_eq!(weather.fog_day, (1000.0, 50_000.0));
        assert_eq!(weather.fog_night, (200.0, 9_000.0));
        assert_eq!(weather.fog_power, (0.4, 0.7));
        assert!((weather.sun_glare - 51.0 / 255.0).abs() < 1e-6);
    }

    /// La colonne « minuit » de presque toutes les météos du jeu est vide, à un reliquat près :
    /// celle de `NVWastelandClearNight` porte un turquoise isolé sur sa seule ligne d'horizon.
    /// Traitée case par case, cette valeur peignait un liseré cyan sur tout l'horizon nocturne.
    /// Une colonne presque vide doit être considérée comme absente **en bloc**.
    #[test]
    fn a_sparsely_filled_time_falls_back_to_its_neighbour() {
        let mut nam0 = vec![0u8; sky_color::FAMILIES * sky_time::COUNT * 4];
        // La nuit est renseignée partout...
        for family in 0..sky_color::FAMILIES {
            nam0[(family * sky_time::COUNT + sky_time::NIGHT) * 4] = 90;
        }
        // ...et minuit ne l'est que pour une famille, par accident.
        nam0[(sky_color::HORIZON * sky_time::COUNT + sky_time::MIDNIGHT) * 4 + 1] = 200;

        let mut body = Vec::new();
        push_subrecord(&mut body, b"EDID", b"Reliquat\0");
        push_subrecord(&mut body, b"NAM0", &nam0);
        let mut f = Vec::new();
        push_record(&mut f, b"WTHR", 0x78, 0, &body);
        let weather = &parse_groups(&f, None).weathers[&0x78];

        assert_eq!(
            weather.color(sky_color::HORIZON, sky_time::MIDNIGHT),
            weather.color(sky_color::HORIZON, sky_time::NIGHT),
            "le reliquat isolé ne doit pas l'emporter sur la couleur de nuit"
        );
    }

    #[test]
    fn reads_the_climate_hours_and_weather_list() {
        let mut body = Vec::new();
        push_subrecord(&mut body, b"EDID", b"ClimatTest\0");
        let mut wlst = Vec::new();
        for (weather, chance, global) in [(0x77u32, 100u32, 0x51u32), (0x78, 60, 0)] {
            wlst.extend_from_slice(&weather.to_le_bytes());
            wlst.extend_from_slice(&chance.to_le_bytes());
            wlst.extend_from_slice(&global.to_le_bytes());
        }
        push_subrecord(&mut body, b"WLST", &wlst);
        // Les heures sont codées par pas de dix minutes : 36 = 6 h, 48 = 8 h, 108 = 18 h, 120 = 20 h.
        push_subrecord(&mut body, b"TNAM", &[36, 48, 108, 120, 0, 131]);

        let mut f = Vec::new();
        push_record(&mut f, b"CLMT", 0x90, 0, &body);
        let climate = &parse_groups(&f, None).climates[&0x90];

        assert_eq!(
            climate.weathers,
            vec![
                WeatherChance { weather: 0x77, chance: 100, global: 0x51 },
                WeatherChance { weather: 0x78, chance: 60, global: 0 },
            ]
        );
        assert_eq!(climate.sunrise, (6.0, 8.0));
        assert_eq!(climate.sunset, (18.0, 20.0));
        // Le sixième octet de `TNAM` : 131 = 0b1000_0011, soit trois jours par phase de lune.
        assert_eq!(climate.moon_phase_days, 3);
    }

    /// Les quatre couches de nuages, et le repli des moments vides sur leurs voisins.
    #[test]
    fn reads_the_four_cloud_layers() {
        let mut pnam = vec![0u8; cloud_layer::COUNT * sky_time::COUNT * 4];
        // La couche basse est rouge de jour ; l'alpha reste nul, comme partout dans le jeu.
        let day = (cloud_layer::LOWER * sky_time::COUNT + sky_time::DAY) * 4;
        pnam[day] = 255;

        let mut body = wthr_body(&[sky_time::DAY, sky_time::NIGHT]);
        push_subrecord(&mut body, b"DNAM", b"sky\\alpha.dds\0");
        push_subrecord(&mut body, b"BNAM", b"sky\\NVCloudlight.dds\0");
        push_subrecord(&mut body, b"PNAM", &pnam);
        push_subrecord(&mut body, b"ONAM", &[52, 0, 0, 65]);

        let mut f = Vec::new();
        push_record(&mut f, b"WTHR", 0x79, 0, &body);
        let weather = &parse_groups(&f, None).weathers[&0x79];

        assert_eq!(weather.clouds[cloud_layer::UPPER].texture, "sky\\alpha.dds");
        assert_eq!(weather.clouds[cloud_layer::LOWER].texture, "sky\\NVCloudlight.dds");
        assert_eq!(weather.cloud_color(cloud_layer::LOWER, sky_time::DAY), [1.0, 0.0, 0.0]);
        // Midi n'est pas renseigné dans ce corps de test : il retombe sur le jour, en bloc.
        assert_eq!(weather.cloud_color(cloud_layer::LOWER, sky_time::NOON), [1.0, 0.0, 0.0]);
        // Les anneaux d'horizon ne dérivent pas, les plafonds si.
        assert_eq!(weather.clouds[cloud_layer::HORIZON_NEAR].speed, 0.0);
        assert!(weather.clouds[cloud_layer::LOWER].speed > 0.0);
    }

    /// Un figurant qui ne déclare ni race ni inventaire hérite des deux de son modèle : sans ce
    /// lien, l'immense majorité des habitants de la Mojave n'aurait pas de corps.
    /// La porte du Passage nord et l'un des volumes qui la flanquent, pour ramener au dehors qui
    /// se coince dans la roche. Tourné à l'envers, il englobe la porte.
    #[test]
    fn a_shaft_is_aimed_at_by_its_whole_box() {
        let door = |bounds: [i16; 6]| {
            let mut body = b"OBND\x0c\x00".to_vec();
            body.extend(bounds.iter().flat_map(|side| side.to_le_bytes()));
            wide_door(&body)
        };
        let sewer = Some([[-80., -80., -199.], [80., 80., 0.]]);
        assert_eq!(door([-80, -80, -199, 80, 80, 0]), sewer);
        assert_eq!(door([-60, -10, 0, 60, 10, 199]), None, "une porte ordinaire");
        assert_eq!(door([-15, 127, -124, 16, 127, -74]), None, "la porte à enseigne");
    }

    #[test]
    fn a_trigger_turns_with_its_reference() {
        let half = [289.3, 698.9, 285.2];
        let volume = Primitive { half, sphere: false };
        let (center, yaw) = ([-21597.8, 132582.5, 5373.5], 5.59);
        assert!(!volume.contains(center, yaw, [-21940.3, 132341.8, 5233.0]), "la porte est dehors");
        let turn = crate::render::shaders::placement_rotation([0.0, 0.0, yaw]);
        let corner = |x: f32, y: f32| std::array::from_fn(|a| center[a] + turn[a][0] * x + turn[a][1] * y);
        assert!(volume.contains(center, yaw, corner(half[0] - 1.0, half[1] - 1.0)));
        assert!(!volume.contains(center, yaw, corner(half[0] + 1.0, 0.0)));
    }

    #[test]
    fn an_actor_inherits_from_its_template() {
        let mut modele = Vec::new();
        push_subrecord(&mut modele, b"EDID", b"Modele\0");
        push_subrecord(&mut modele, b"RNAM", &0x19u32.to_le_bytes());
        push_subrecord(&mut modele, b"ACBS", &1u32.to_le_bytes()); // femme
        push_subrecord(&mut modele, b"HNAM", &0x72u32.to_le_bytes());
        push_subrecord(&mut modele, b"CNTO", &[0xAA, 0, 0, 0, 1, 0, 0, 0]);

        let mut figurant = Vec::new();
        push_subrecord(&mut figurant, b"EDID", b"Figurant\0");
        push_subrecord(&mut figurant, b"TPLT", &0x50u32.to_le_bytes());

        let mut f = Vec::new();
        push_record(&mut f, b"NPC_", 0x50, 0, &modele);
        push_record(&mut f, b"NPC_", 0x51, 0, &figurant);
        let contents = parse_groups(&f, None);

        let resolved = contents.resolved_actor(0x51).expect("le figurant existe");
        assert_eq!(resolved.race, 0x19, "la race vient du modèle");
        assert!(resolved.female, "le sexe suit la race héritée");
        assert_eq!(resolved.inventory, vec![0xAA], "l'inventaire aussi");
        assert_eq!(resolved.hair, 0x72, "et la coiffure");
    }

    /// `ACBS` complet : les drapeaux d'abord, les vingt-deux octets de milieu, puis ce que le
    /// personnage reprend de son patron.
    fn acbs(flags: u32, template_flags: u16) -> Vec<u8> {
        let mut d = flags.to_le_bytes().to_vec();
        d.resize(22, 0);
        d.extend_from_slice(&template_flags.to_le_bytes());
        d
    }

    #[test]
    fn creature_dialogue_follows_base_data_only() {
        let mut esm = EsmContents::default();
        for (id, flags, inherit) in [(1, 1 << 21, 0), (2, 0, 0x80), (3, 0, 1), (4, 1 << 20, 0)] {
            let mut body = Vec::new();
            push_subrecord(&mut body, b"ACBS", &acbs(flags, inherit));
            if inherit != 0 {
                push_subrecord(&mut body, b"TPLT", &1u32.to_le_bytes());
            }
            esm.actors.insert(id, parse_actor(&body, true));
        }
        assert!(esm.resolved_actor(2).unwrap().allow_pc_dialogue);
        assert!(!esm.resolved_actor(3).unwrap().allow_pc_dialogue);
        assert!(!esm.resolved_actor(4).unwrap().allow_pc_dialogue);
        assert!(!parse_actor(&[], true).allow_pc_dialogue);
    }

    /// Les paquets ne s'héritent pas comme le reste : ce n'est pas leur absence qui déclenche la
    /// reprise, c'est une case cochée. Un figurant a le droit de n'en avoir aucun.
    #[test]
    fn les_paquets_se_reprennent_du_patron_sur_une_case_cochee() {
        let mut patron = Vec::new();
        push_subrecord(&mut patron, b"ACBS", &acbs(0, 0));
        push_subrecord(&mut patron, b"PKID", &0xA1u32.to_le_bytes());
        push_subrecord(&mut patron, b"PKID", &0xA2u32.to_le_bytes());

        let mut heritier = Vec::new();
        push_subrecord(&mut heritier, b"ACBS", &acbs(0, 0x0020));
        push_subrecord(&mut heritier, b"TPLT", &0x50u32.to_le_bytes());

        let mut solitaire = Vec::new();
        push_subrecord(&mut solitaire, b"ACBS", &acbs(0, 0));
        push_subrecord(&mut solitaire, b"TPLT", &0x50u32.to_le_bytes());

        let mut f = Vec::new();
        push_record(&mut f, b"NPC_", 0x50, 0, &patron);
        push_record(&mut f, b"NPC_", 0x51, 0, &heritier);
        push_record(&mut f, b"NPC_", 0x52, 0, &solitaire);
        let contents = parse_groups(&f, None);

        let heritier = contents.resolved_actor(0x51).expect("l'héritier existe");
        assert_eq!(heritier.packages, vec![0xA1, 0xA2], "et dans l'ordre de priorité");

        let solitaire = contents.resolved_actor(0x52).expect("le solitaire existe");
        assert!(solitaire.packages.is_empty(), "la case n'est pas cochée : il n'hérite de rien");
    }

    #[test]
    fn un_paquet_dit_quoi_ou_et_quand() {
        let mut body = Vec::new();
        let mut pkdt = 0u32.to_le_bytes().to_vec();
        pkdt.extend_from_slice(&[package::SANDBOX, 0]);
        pkdt.resize(12, 0);
        push_subrecord(&mut body, b"PKDT", &pkdt);
        // Lieu : près de la marque d'éditeur, dans un rayon de 512 unités.
        let mut pldt = 3i32.to_le_bytes().to_vec();
        pldt.extend_from_slice(&0u32.to_le_bytes());
        pldt.extend_from_slice(&512i32.to_le_bytes());
        push_subrecord(&mut body, b"PLDT", &pldt);
        // Horaire : à partir de 8 h, pour quatre heures.
        let mut psdt = vec![0xFF, 0xFF, 0, 8];
        psdt.extend_from_slice(&4i32.to_le_bytes());
        push_subrecord(&mut body, b"PSDT", &psdt);

        let mut f = Vec::new();
        push_record(&mut f, b"PACK", 0xA1, 0, &body);
        let contents = parse_groups(&f, None);

        let pack = contents.packages.get(&0xA1).copied().expect("le paquet est lu");
        assert_eq!(pack.kind, package::SANDBOX);
        assert_eq!(pack.place, Place::Mark);
        assert_eq!(pack.radius, 512.0);
        assert_eq!(pack.hour, Some(8.0));
        assert_eq!(pack.duration, 4.0);

        assert!(pack.on_duty(10.0), "en plein milieu de sa plage");
        assert!(!pack.on_duty(13.0), "après sa plage");
    }

    /// Une heure de -1 veut dire « à toute heure ». C'est le cas de 2 813 des 4 163 paquets du
    /// jeu : les lire comme un rendez-vous à 23 h les éteindrait presque tous.
    #[test]
    fn un_paquet_sans_heure_vaut_a_toute_heure() {
        let mut body = Vec::new();
        push_subrecord(&mut body, b"PKDT", &[0, 0, 0, 0, package::PATROL, 0, 0, 0, 0, 0, 0, 0]);
        push_subrecord(&mut body, b"PSDT", &[0xFF, 0xFF, 0, 0xFF, 0, 0, 0, 0]);

        let mut f = Vec::new();
        push_record(&mut f, b"PACK", 0xA2, 0, &body);
        let pack = parse_groups(&f, None).packages[&0xA2];

        assert_eq!(pack.hour, None);
        assert_eq!(pack.place, Place::Anywhere, "et sans `PLDT`, il ne dit pas où");
        for hour in 0..24 {
            assert!(pack.on_duty(hour as f32), "il est de service à {hour} h");
        }
    }

    /// Un paquet de nuit part à 22 h pour dix heures : il doit valoir encore à 3 h du matin.
    #[test]
    fn un_paquet_de_nuit_passe_minuit() {
        let pack = Package {
            kind: package::SLEEP,
            place: Place::Mark,
            radius: 0.0,
            hour: Some(22.0),
            duration: 10.0,
            sociable: true,
            address: None,
            leader: 0,
            distance: 0.0,
        };
        assert!(pack.on_duty(23.0));
        assert!(pack.on_duty(3.0), "l'intervalle passe minuit");
        assert!(!pack.on_duty(12.0));
    }

    /// Le mot des comportements ne compte que si le paquet dit de le lire.
    #[test]
    fn a_package_forbids_chatting_only_when_it_says_so() {
        let pack = |general: u32, behavior: u16, kind: u8| {
            let mut body = Vec::new();
            let mut put = |sig: &[u8; 4], data: &[u8]| {
                body.extend_from_slice(sig);
                body.extend_from_slice(&(data.len() as u16).to_le_bytes());
                body.extend_from_slice(data);
            };
            let mut head = general.to_le_bytes().to_vec();
            head.extend_from_slice(&[kind, 0]);
            head.extend_from_slice(&behavior.to_le_bytes());
            put(b"PKDT", &head);
            put(b"PTDT", &[[0u8; 4], 0x14u32.to_le_bytes(), [0; 4]].concat());
            put(b"PKDD", &[45f32.to_le_bytes(), 0xD2u32.to_le_bytes()].concat());
            parse_package(&body)
        };
        assert!(pack(0, 0, package::SANDBOX).sociable && pack(0, 0xCDCD, package::SANDBOX).sociable);
        assert!(!pack(0x1000, 0x1F5, package::SANDBOX).sociable);
        assert!(pack(0x1000, 0x1F7, package::SANDBOX).sociable);
        // Un paquet de garde peut porter une cible sans avoir rien à lui dire.
        assert_eq!(pack(0, 0, package::GUARD).address, None);
        assert_eq!(pack(0, 0, package::DIALOGUE).address, Some(Address { to: 0x14, topic: 0xD2 }));
    }

    /// Une entrée `LVLO` d'une liste de niveau, dans son format de douze octets.
    fn lvlo(level: u16, item: u32) -> Vec<u8> {
        let mut data = level.to_le_bytes().to_vec();
        data.extend_from_slice(&[0, 0]); // bourrage
        data.extend_from_slice(&item.to_le_bytes());
        data.extend_from_slice(&[1, 0, 0, 0]); // quantité
        data
    }

    fn leveled_list(out: &mut Vec<u8>, form_id: u32, entries: &[(u16, u32)]) {
        let mut body = Vec::new();
        push_subrecord(&mut body, b"EDID", b"Liste\0");
        for &(level, item) in entries {
            push_subrecord(&mut body, b"LVLO", &lvlo(level, item));
        }
        push_record(out, b"LVLI", form_id, 0, &body);
    }

    /// Un inventaire ne cite presque jamais un vêtement : il cite une liste de niveau, qui en cite
    /// d'autres. Sans ce déroulé, toute la Mojave se promène en sous-vêtements.
    #[test]
    fn a_leveled_list_unrolls_down_to_a_real_item() {
        let mut f = Vec::new();
        // La liste extérieure propose une tenue dès le niveau 1, et une autre réservée au niveau 10.
        leveled_list(&mut f, 0x100, &[(1, 0x200), (10, 0x999)]);
        // Celle du niveau 1 laisse le choix entre deux tenues également accessibles.
        leveled_list(&mut f, 0x200, &[(1, 0xAA), (1, 0xBB)]);
        let contents = parse_groups(&f, None);

        assert_eq!(contents.leveled_items[&0x100].len(), 2);

        let worn: Vec<Vec<u32>> = (0..16).map(|seed| contents.unroll_item(0x100, seed)).collect();
        for (seed, tenue) in worn.iter().enumerate() {
            assert!(
                matches!(tenue[..], [0xAA] | [0xBB]),
                "le tirage {seed} sort de la branche de bas niveau : {tenue:x?}"
            );
        }
        assert_eq!(worn[3], contents.unroll_item(0x100, 3), "un même figurant s'habille pareil");
        assert!(
            worn.iter().any(|t| t == &[0xAA]) && worn.iter().any(|t| t == &[0xBB]),
            "deux figurants différents ne doivent pas porter tous la même chose : {worn:x?}"
        );
    }

    /// Le fusil d'un pillard et ses cartouches sont dans la même liste, qui donne tout.
    #[test]
    fn a_list_that_gives_everything_keeps_the_gun_with_its_rounds() {
        let mut f = Vec::new();
        leveled_list(&mut f, 0x100, &[(1, 0xAA), (1, 0xBB), (1, 0xCC)]);
        let mut contents = parse_groups(&f, None);
        assert_eq!(contents.unroll_item(0x100, 5).len(), 1);
        contents.leveled_sets.insert(0x100);
        assert_eq!(contents.unroll_item(0x100, 5), [0xAA, 0xBB, 0xCC]);
        // Trois fois sur quatre, celle-ci ne donne rien.
        contents.leveled_misses.insert(0x100, 75);
        let given = (0..1000).filter(|&seed| !contents.unroll_item(0x100, seed * 77).is_empty()).count();
        assert!((200..300).contains(&given), "{given}");
    }

    #[test]
    #[ignore = "nécessite les données Steam de Fallout New Vegas"]
    fn installed_fiends_all_carry_their_guns() {
        let esm = load(&crate::vfs::installed_data().join("FalloutNV.esm")).unwrap();
        for seed in 0..100 {
            let found = esm.unroll_item(esm.forms_by_name["fiend2weapongunnv"], seed);
            assert!(found.iter().any(|item| esm.weapons.contains_key(item)), "{seed} : {found:x?}");
        }
    }

    /// Rien n'empêche un plugin de refermer une liste sur elle-même. Le déroulé doit s'arrêter,
    /// pas déborder la pile.
    #[test]
    fn a_leveled_list_that_cites_itself_stops() {
        let mut f = Vec::new();
        leveled_list(&mut f, 0x300, &[(0, 0x300)]);
        assert!(parse_groups(&f, None).unroll_item(0x300, 0).is_empty());
    }

    /// La coiffure suit le même chemin que le reste de l'apparence : le personnage d'abord, son
    /// modèle ensuite, et sa race en dernier recours — ce dernier cas étant celui de tous les
    /// figurants, qui sont légion.
    #[test]
    fn hair_comes_from_the_actor_then_from_its_race() {
        let mut coiffure = Vec::new();
        push_subrecord(&mut coiffure, b"EDID", b"Cheveux\0");
        push_subrecord(&mut coiffure, b"MODL", b"cheveux/court.nif\0");

        let mut race = Vec::new();
        push_subrecord(&mut race, b"EDID", b"Race\0");
        let mut dnam = 0x70u32.to_le_bytes().to_vec();
        dnam.extend_from_slice(&0x71u32.to_le_bytes());
        push_subrecord(&mut race, b"DNAM", &dnam);

        let mut modele = Vec::new();
        push_subrecord(&mut modele, b"EDID", b"Modele\0");
        push_subrecord(&mut modele, b"RNAM", &0x19u32.to_le_bytes());
        push_subrecord(&mut modele, b"HNAM", &0x72u32.to_le_bytes());

        let mut figurant = Vec::new();
        push_subrecord(&mut figurant, b"EDID", b"Figurant\0");
        push_subrecord(&mut figurant, b"RNAM", &0x19u32.to_le_bytes());

        let mut f = Vec::new();
        push_record(&mut f, b"HAIR", 0x70, 0, &coiffure);
        push_record(&mut f, b"RACE", 0x19, 0, &race);
        push_record(&mut f, b"NPC_", 0x50, 0, &modele);
        push_record(&mut f, b"NPC_", 0x51, 0, &figurant);
        let contents = parse_groups(&f, None);

        assert_eq!(contents.hairs[&0x70].model, "cheveux/court.nif");
        assert_eq!(contents.actors[&0x50].hair, 0x72, "le modèle déclare la sienne");
        assert_eq!(contents.actors[&0x51].hair, 0, "le figurant n'en déclare aucune");

        let race = &contents.races[&0x19];
        assert_eq!(race.hair(false), 0x70);
        assert_eq!(race.hair(true), 0x71, "la colonne femme du DNAM");
    }

    /// Le `RACE` n'est pas une structure mais une suite d'états : `NAM0` ouvre la tête, `NAM1` le
    /// corps, `MNAM`/`FNAM` le sexe, `INDX` numérote le morceau.
    #[test]
    fn reads_the_body_parts_of_a_race() {
        let mut body = Vec::new();
        push_subrecord(&mut body, b"EDID", b"Test\0");
        push_subrecord(&mut body, b"NAM0", b"");
        push_subrecord(&mut body, b"MNAM", b"");
        push_subrecord(&mut body, b"INDX", &0u32.to_le_bytes());
        push_subrecord(&mut body, b"MODL", b"tetes/homme.nif\0");
        push_subrecord(&mut body, b"INDX", &3u32.to_le_bytes());
        push_subrecord(&mut body, b"MODL", b"tetes/dents.nif\0");
        push_subrecord(&mut body, b"FNAM", b"");
        push_subrecord(&mut body, b"INDX", &0u32.to_le_bytes());
        push_subrecord(&mut body, b"MODL", b"tetes/femme.nif\0");
        push_subrecord(&mut body, b"INDX", &5u32.to_le_bytes());
        push_subrecord(&mut body, b"MODL", b"tetes/langue.nif\0");
        push_subrecord(&mut body, b"NAM1", b"");
        push_subrecord(&mut body, b"MNAM", b"");
        push_subrecord(&mut body, b"INDX", &0u32.to_le_bytes());
        push_subrecord(&mut body, b"MODL", b"corps/homme.nif\0");
        push_subrecord(&mut body, b"INDX", &1u32.to_le_bytes());
        push_subrecord(&mut body, b"MODL", b"mains/gauche.nif\0");

        let mut f = Vec::new();
        push_record(&mut f, b"RACE", 0x19, 0, &body);
        let race = &parse_groups(&f, None).races[&0x19];

        assert_eq!(race.body(false).head.as_deref(), Some("tetes/homme.nif"));
        assert_eq!(race.body(true).head.as_deref(), Some("tetes/femme.nif"));
        assert_eq!(race.body(false).mouth[1].as_deref(), Some("tetes/dents.nif"));
        assert_eq!(race.body(true).mouth[3].as_deref(), Some("tetes/langue.nif"));
        assert_eq!(race.body(true).mouth[1], None);
        assert_eq!(race.body(false).upper_body.as_deref(), Some("corps/homme.nif"));
        assert_eq!(race.body(false).left_hand.as_deref(), Some("mains/gauche.nif"));
        assert_eq!(race.body(true).upper_body, None, "la section femme du corps est vide");
    }

    fn refr_body(base_id: u32, pos: [f32; 3], scale: Option<f32>) -> Vec<u8> {
        let mut b = Vec::new();
        push_subrecord(&mut b, b"NAME", &base_id.to_le_bytes());
        let mut data = Vec::new();
        for v in pos {
            data.extend_from_slice(&v.to_le_bytes());
        }
        for v in [0.0f32, 0.0, 1.5] {
            data.extend_from_slice(&v.to_le_bytes());
        }
        push_subrecord(&mut b, b"DATA", &data);
        if let Some(s) = scale {
            push_subrecord(&mut b, b"XSCL", &s.to_le_bytes());
        }
        b
    }

    fn modl_body(path: &str) -> Vec<u8> {
        let mut b = Vec::new();
        let mut with_nul = path.as_bytes().to_vec();
        with_nul.push(0);
        push_subrecord(&mut b, b"MODL", &with_nul);
        b
    }

    #[test]
    fn only_speedtree_records_provide_billboard_dimensions() {
        let mut file = Vec::new();
        for (i, (kind, path)) in [
            (b"TREE", r"\Chene.SpT"), (b"STAT", "inutile.spt"), (b"TREE", "autre.nif"),
        ].into_iter().enumerate() {
            let mut body = modl_body(path);
            push_subrecord(&mut body, b"BNAM", &[125f32.to_le_bytes(), 210f32.to_le_bytes()].concat());
            push_subrecord(&mut body, b"ICON", b"Feuille.dds\0");
            push_subrecord(&mut body, b"CNAM", &[2.5f32, 5., 85., 0.2, 0.7, 0., 1., 1.].map(f32::to_le_bytes).concat());
            push_record(&mut file, kind, i as u32 + 1, 0, &body);
        }
        let data = parse_groups(&file, None);
        assert_eq!(data.base_objects.len(), 3);
        assert_eq!(data.trees.len(), 1);
        let tree = Tree { size: [125., 210.], leaves: Some("Feuille.dds".into()), dimming: 0.7 };
        assert_eq!(data.trees[&data.base_objects[&1].model], tree);
    }

    #[test]
    fn a_broken_billboard_cannot_send_non_finite_vertices_to_the_renderer() {
        for side in [0., -1., f32::NAN, f32::INFINITY, f32::MAX] {
            let mut body = Vec::new();
            push_subrecord(&mut body, b"BNAM", &[1f32.to_le_bytes(), side.to_le_bytes()].concat());
            assert_eq!(tree_size(&body), None);
        }
        let mut body = Vec::new();
        push_subrecord(&mut body, b"BNAM", &[1; 7]);
        assert_eq!(tree_size(&body), None);
    }

    #[test]
    fn indexes_any_record_with_a_model() {
        let mut f = Vec::new();
        push_record(&mut f, b"STAT", 0x01, 0, &modl_body("architecture\\mur.nif"));
        push_record(&mut f, b"DOOR", 0x02, 0, &modl_body("architecture\\porte.nif"));
        push_record(&mut f, b"TREE", 0x03, 0, &modl_body("plantes\\arbre.nif"));
        // Un record sans MODL ne doit pas être indexé.
        push_record(&mut f, b"GMST", 0x04, 0, &[]);

        let esm = parse_groups(&f, None);
        assert_eq!(esm.base_objects.len(), 3, "STAT, DOOR et TREE doivent tous être indexés");
        assert_eq!(esm.base_objects[&0x02].model, "architecture\\porte.nif");
        assert_eq!(esm.base_objects[&0x03].kind_str(), "TREE");
    }

    /// Le bit « visible de loin » de l'en-tête distingue les objets qui ont une silhouette
    /// lointaine de ceux qui ont le droit de s'effacer avec la distance.
    #[test]
    fn reads_the_visible_when_distant_flag() {
        let mut f = Vec::new();
        push_record(&mut f, b"STAT", 0x01, 0, &modl_body("rocher.nif"));
        push_record(&mut f, b"STAT", 0x02, FLAG_VISIBLE_WHEN_DISTANT, &modl_body("tour.nif"));

        let esm = parse_groups(&f, None);
        assert!(!esm.base_objects[&0x01].visible_when_distant);
        assert!(esm.base_objects[&0x02].visible_when_distant);
    }

    fn gmst_body(name: &str, data: impl AsRef<[u8]>) -> Vec<u8> {
        gmst_body_bytes(name, data.as_ref())
    }

    fn gmst_body_bytes(name: &str, data: &[u8]) -> Vec<u8> {
        let mut b = Vec::new();
        let mut with_nul = name.as_bytes().to_vec();
        with_nul.push(0);
        push_subrecord(&mut b, b"EDID", &with_nul);
        push_subrecord(&mut b, b"DATA", data);
        b
    }

    // Un réglage distinct par plugin indique lequel le moteur a réellement lu.
    fn plugin_marker(plugins: &[(&str, f32)]) -> io::Result<f32> {
        use std::fs;

        let id = std::thread::current().id();
        let dir = std::env::temp_dir().join(format!("fnv-esm-{}-{id:?}", std::process::id()));
        fs::create_dir(&dir)?;
        for &(name, value) in plugins {
            let mut record = Vec::new();
            push_record(&mut record, b"GMST", 1, 0, &gmst_body("fMarker", value.to_le_bytes()));
            let mut plugin = Vec::new();
            push_group(&mut plugin, 0, u32::from_le_bytes(*b"GMST"), &record);
            fs::write(dir.join(name), plugin)?;
        }
        let result = load_groups(&dir.join("FalloutNV.esm"), Some(INTERFACE_GROUPS));
        fs::remove_dir_all(dir)?;
        result.map(|esm| esm.setting("fMarker", 0.0))
    }

    #[test]
    fn loads_plugin_with_different_case() {
        assert_eq!(plugin_marker(&[("falloutnv.ESM", 1.0)]).unwrap(), 1.0);
    }

    #[test]
    fn prefers_exact_plugin_name_then_first_variant() {
        // Écrire le gagnant en dernier pour les disques insensibles à la casse.
        let names = [("falloutnv.esm", 1.0), ("FALLOUTNV.ESM", 2.0), ("FalloutNV.esm", 3.0)];
        assert_eq!(plugin_marker(&names[..2]).unwrap(), 2.0);
        assert_eq!(plugin_marker(&names).unwrap(), 3.0);
    }

    #[test]
    fn missing_plugin_stays_missing() {
        let err = plugin_marker(&[("FalloutNV.esp", 1.0)]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    /// Le préfixe du nom décide de la lecture des quatre octets : les mêmes bits valent 3.0 sous
    /// un nom en `f` et 1 077 936 128 sous un nom en `i`.
    #[test]
    fn game_settings_are_typed_by_their_name() {
        let mut f = Vec::new();
        push_record(&mut f, b"GMST", 0x01, 0, &gmst_body("fMoveRunMult", 3.0f32.to_le_bytes()));
        push_record(&mut f, b"GMST", 0x02, 0, &gmst_body("iMaxCharacters", 42i32.to_le_bytes()));
        push_record(&mut f, b"GMST", 0x03, 0, &gmst_body("sIntroText", *b"abc\0"));

        let esm = parse_groups(&f, None);
        assert_eq!(esm.setting("fMoveRunMult", 0.0), 3.0);
        assert_eq!(esm.setting("iMaxCharacters", 0.0), 42.0);
        assert!(!esm.settings.contains_key("sintrotext"), "une chaîne n'est pas un nombre");
        assert_eq!(esm.text("sIntroText", ""), "abc");
    }

    /// Les plugins sont encodés dans la page de code Windows de leur langue, pas en UTF-8 : sur
    /// une installation française, tout le texte de l'interface en dépend.
    #[test]
    fn text_is_decoded_from_windows_1252() {
        let mut f = Vec::new();
        // « Réputation » et « Œuvre » tels qu'ils sont écrits dans le fichier.
        push_record(&mut f, b"GMST", 0x01, 0, &gmst_body("sTitre", *b"R\xE9putation\0"));
        push_record(&mut f, b"GMST", 0x02, 0, &gmst_body("sOeuvre", *b"\x8Cuvre\0"));

        let esm = parse_groups(&f, None);
        assert_eq!(esm.text("sTitre", ""), "Réputation");
        assert_eq!(esm.text("sOeuvre", ""), "Œuvre");
        assert_eq!(esm.text("sAbsent", "défaut"), "défaut");
    }

    #[test]
    fn plugins_keep_windows_bytes_even_after_a_utf8_marker() {
        assert_eq!(decode_string(b"\xEF\xBB\xBF\xC3\xA9\0suite"), "ï»¿Ã©");
        assert_eq!(decode_string(b"\xFF\xFE\x80\x81\x9C"), "ÿþ€\u{81}œ");
        assert_eq!(decode_string(b"\0\xE9"), "");
    }

    /// Les écrans de chargement portent leur image et leur texte, déjà traduits.
    #[test]
    fn reads_the_load_screens() {
        let mut f = Vec::new();
        let mut body = Vec::new();
        push_subrecord(&mut body, b"ICON", b"interface\\loading\\loading_billboard01.dds\0");
        push_subrecord(&mut body, b"DESC", b"Le King ne jure que par l'ind\xE9pendance.\0");
        push_record(&mut f, b"LSCR", 0x01, 0, &body);

        let esm = parse_groups(&f, None);
        assert_eq!(esm.load_screens.len(), 1);
        assert_eq!(esm.load_screens[0].texture, "interface\\loading\\loading_billboard01.dds");
        assert!(esm.load_screens[0].text.ends_with("indépendance."));
    }

    #[test]
    fn visitors_use_a_local_marker_and_keep_the_order_of_their_jobs() {
        let mut esm = EsmContents::default();
        let home = esm.interiors.entry(10).or_default();
        home.actors.push(Reference { form_id: 7, ..Default::default() });
        esm.forms_by_name.insert("who".into(), 7);
        for (target, x) in [(90, 2.0), (60, 1.0)] {
            let name = format!("mark{x}");
            esm.references.push(Reference {
                form_id: target, worldspace: 1, position: [x, 0.0, 0.0], ..Default::default()
            });
            esm.forms_by_name.insert(name.clone(), target);
            esm.moves.insert(("who".into(), name));
        }
        esm.references.push(Reference {
            form_id: 20, worldspace: 1, position: [2.5, 0.0, 0.0], ..Default::default()
        });
        esm.forms_by_name.insert("order".into(), 80);
        esm.packages.insert(80, Package { place: Place::Reference(20), ..parse_package(&[]) });
        esm.orders.insert(("who".into(), "order".into()));
        let at = |x| Standing { place: 0, position: [x, 0.0, 0.0], yaw: 0.0 };
        esm.commuters.push(commute::Commuter {
            form: 7, home: Standing { place: 10, ..at(0.0) },
            jobs: vec![(8, Some(at(4.0))), (3, Some(at(3.0)))],
        });
        let mut visit = |low: f32, high: f32| {
            esm.plan_moves(1, &|p| (low..=high).contains(&p[0]));
            let people = &esm.travellers[&0];
            assert_eq!(people.len(), 1);
            assert!(people[0].initially_disabled);
            people[0].position[0]
        };
        assert_eq!(visit(0.0, 4.0), 1.0);
        assert_eq!(visit(2.0, 4.0), 2.0);
        assert_eq!(visit(2.5, 4.0), 2.5);
        assert_eq!(visit(3.0, 4.0), 4.0);
        assert_eq!(visit(5.0, 6.0), 1.0);
    }

    #[test]
    fn a_script_names_who_moves_and_where() {
        let mut moves = HashSet::new();
        let mut text = "Benny.MoveTo TopsMarker ; Autre.MoveTo Rien\nif x\n  player.movetofade Fort 64".to_owned();
        note_moves(&script_lines(&mut text), &mut moves);
        let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(moves, [pair("benny", "topsmarker"), pair("player", "fort")].into());
    }

    #[test]
    fn moving_places_out_keeps_both_objects_and_actors_in_file_order() {
        let mut file = Vec::new();
        let (main, other) = (1, 0x01000801);
        push_record(&mut file, b"WRLD", main, 0, &[]);
        push_record(&mut file, b"WRLD", other, 0, &[]);
        for (world, id) in [(main, 10), (other, 20), (main, 30), (other, 40)] {
            let mut group = Vec::new();
            push_record(&mut group, b"REFR", id, 0, &refr_body(2, [0.; 3], None));
            push_record(&mut group, b"ACHR", id + 1, 0, &refr_body(3, [0.; 3], None));
            push_group(&mut file, GRUP_WORLD_CHILDREN, world, &group);
        }
        let mut esm = parse_groups(&file, None);
        esm.open_worlds(main);
        let ids = |list: &[Reference]| list.iter().map(|r| r.form_id).collect::<Vec<_>>();
        assert_eq!(ids(&esm.references), [10, 30]);
        assert_eq!(ids(&esm.actor_refs), [11, 31]);
        assert_eq!(ids(&esm.interiors[&other].references), [20, 40]);
        assert_eq!(ids(&esm.interiors[&other].actors), [21, 41]);
    }

    #[test]
    fn positions_keep_all_link_targets_inside_the_open_worlds() {
        let mut esm = EsmContents::default();
        let at = |form_id, linked, worldspace| Reference { form_id, linked, worldspace, ..Default::default() };
        esm.references = vec![at(1, 2, 5), at(1, 3, 5), at(2, 0, 5), at(4, 0, 5), at(7, 4, 8), at(0, 0, 5)];
        esm.interiors.insert(6, Interior { open: true, references: vec![at(3, 0, 6)], ..Default::default() });
        esm.plan_moves(5, &|_| true);
        assert_eq!(esm.links.len(), 1);
        assert_eq!(esm.links[&1], 3);
        assert_eq!(esm.places[&2].place, 0);
        assert_eq!(esm.places[&3].place, 6);
        assert_eq!(esm.places[&0].place, 0);
        assert!(!esm.places.contains_key(&4));
    }

    #[test]
    fn a_missing_world_does_not_block_other_dlc_destinations() {
        let mut file = Vec::new();
        let (absent, valid) = (0x01000800, 0x01000801);
        push_record(&mut file, b"WRLD", valid, 0, &[]);
        for world in [absent, valid] {
            let mut group = Vec::new();
            push_record(&mut group, b"REFR", world + 2, 0, &refr_body(1, [0.; 3], None));
            push_record(&mut group, b"ACHR", world + 4, 0, &refr_body(2, [0.; 3], None));
            push_group(&mut file, GRUP_WORLD_CHILDREN, world, &group);
        }
        let mut esm = parse_groups(&file, None);
        esm.open_worlds(1);
        assert!(!esm.interiors.contains_key(&absent));
        assert_eq!(esm.references[0].worldspace, absent);
        assert_eq!(esm.actor_refs[0].worldspace, absent);
        assert_eq!(esm.interiors[&valid].references[0].form_id, valid + 2);
        assert_eq!(esm.interiors[&valid].actors[0].form_id, valid + 4);
    }

    /// Le Strip, Freeside et le Fort s'ouvrent comme des lieux ; la Mojave reste le dehors.
    #[test]
    #[ignore]
    fn the_small_worlds_of_the_game_become_places() {
        let path = crate::vfs::installed_data().join(crate::DEFAULT_ESM);
        let mut esm = load(&path).unwrap();
        let main = esm.worldspace_by_editor_id("WastelandNV").unwrap().form_id;
        let before = esm.references.len() + esm.interiors.values().map(|c| c.references.len()).sum::<usize>();
        esm.open_worlds(main);
        // Les doublures de ce que les scripts feront apparaître s'y ajoutent, et ne comptent pas.
        let own = |all: &[Reference]| all.iter().filter(|r| r.form_id < summon::BORN).count();
        let after = own(&esm.references) + esm.interiors.values().map(|c| own(&c.references)).sum::<usize>();
        assert_eq!(before, after, "aucune référence ne se perd en route");
        for (name, least) in [("TheStripWorldNew", 80), ("FreesideNorthWorld", 40), ("TheFortWorld", 10), ("BoulderCityWorld", 5)] {
            let world = esm.worldspace_by_editor_id(name).unwrap().form_id;
            let place = &esm.interiors[&world];
            println!("{name} : {} références, {} habitants", place.references.len(), place.actors.len());
            assert!(place.open && place.actors.len() >= least, "{name}");
            assert!(esm.door_cells.values().any(|&to| to == world), "aucune porte ne mène à {name}");
            assert!(LoadOrder::single(&path).declares_place(world).unwrap());
        }
        assert!(!esm.interiors.contains_key(&main) && !LoadOrder::single(&path).declares_place(0x14).unwrap());
        let travellers: usize = esm.travellers.values().map(Vec::len).sum();
        println!("{travellers} venues prévues");
        assert!(travellers > 250);
    }

    /// Un parcours filtré saute les groupes de premier niveau non demandés, sans les lire.
    #[test]
    fn a_filtered_pass_skips_whole_groups() {
        let mut gmst = Vec::new();
        push_record(&mut gmst, b"GMST", 0x01, 0, &gmst_body("sTitre", *b"Menu\0"));
        let mut stat = Vec::new();
        push_record(&mut stat, b"STAT", 0x02, 0, &modl_body("architecture\\mur.nif"));

        let mut f = Vec::new();
        push_group(&mut f, 0, u32::from_le_bytes(*b"GMST"), &gmst);
        push_group(&mut f, 0, u32::from_le_bytes(*b"STAT"), &stat);

        // Sans filtre, les deux groupes sont décodés.
        let everything = parse_groups(&f, None);
        assert_eq!(everything.text("sTitre", ""), "Menu");
        assert_eq!(everything.base_objects.len(), 1);

        // Avec filtre, le groupe des objets est franchi d'un bond.
        let texts = parse_groups(&f, Some(&[b"GMST"]));
        assert_eq!(texts.text("sTitre", ""), "Menu");
        assert!(texts.base_objects.is_empty(), "le groupe STAT ne devait pas être lu");
    }

    /// Les noms des caractéristiques viennent du plugin, avec le texte et l'illustration de leur
    /// page dans le Pip-Boy.
    #[test]
    fn reads_the_actor_value_names() {
        let mut f = Vec::new();
        let mut body = Vec::new();
        push_subrecord(&mut body, b"EDID", b"AVAgility\0");
        push_subrecord(&mut body, b"FULL", b"Agilit\xE9\0");
        push_subrecord(&mut body, b"DESC", b"Souplesse et r\xE9flexes.\0");
        push_subrecord(&mut body, b"ICON", b"Interface\\Icons\\agility.dds\0");
        push_record(&mut f, b"AVIF", 0x01, 0, &body);

        let esm = parse_groups(&f, None);
        assert_eq!(esm.actor_value("AVAgility", ""), "Agilité");
        let agility = &esm.actor_values["avagility"];
        assert_eq!(agility.description, "Souplesse et réflexes.");
        assert_eq!(agility.icon, "Interface\\Icons\\agility.dds");
        // Une caractéristique inconnue retombe sur le libellé fourni par l'appelant.
        assert_eq!(esm.actor_value("AVInconnue", "???"), "???");
    }

    #[test]
    fn missing_game_settings_fall_back() {
        let esm = parse_groups(&[], None);
        assert_eq!(esm.setting("fMoveCharWalkBase", 77.0), 77.0);
    }

    /// Les noms se cherchent sans se soucier de la casse : le plugin écrit `fMoveRunMult`, un
    /// appelant peut écrire autrement.
    #[test]
    fn game_setting_lookup_ignores_case() {
        let mut f = Vec::new();
        push_record(&mut f, b"GMST", 0x01, 0, &gmst_body("fMoveRunMult", 3.0f32.to_le_bytes()));
        assert_eq!(parse_groups(&f, None).setting("FMOVERUNMULT", 0.0), 3.0);
    }

    #[test]
    fn a_placement_keeps_the_first_occurrence_even_for_a_short_field() {
        let mut body = refr_body(7, [1.0, 2.0, 3.0], Some(0.5));
        push_subrecord(&mut body, b"XCNT", &[9]);
        push_subrecord(&mut body, b"XCNT", &21u32.to_le_bytes());
        push_subrecord(&mut body, b"XLKR", &83u32.to_le_bytes());
        push_subrecord(&mut body, b"XRDS", &(-4.5f32).to_le_bytes());
        body.extend(refr_body(8, [5.0; 3], Some(2.0)));
        let r = parse_reference(&body, 0x10, 0, None, 0, 0).unwrap();
        assert_eq!((r.base_id, r.position, r.scale), (7, [1.0, 2.0, 3.0], 0.5));
        assert_eq!((r.count, r.linked, r.radius_delta), (1, 83, Some(-4.5)));
        let mut cut = Vec::new();
        push_subrecord(&mut cut, b"DATA", &[0; 23]);
        cut.extend(body);
        assert!(parse_reference(&cut, 0x10, 0, None, 0, 0).is_none());
    }

    #[test]
    fn reads_reference_transform() {
        let mut f = Vec::new();
        push_record(&mut f, b"REFR", 0x10, 0, &refr_body(0x01, [100.0, -200.0, 30.0], Some(2.5)));

        let esm = parse_groups(&f, None);
        assert_eq!(esm.references.len(), 1);
        let r = &esm.references[0];
        assert_eq!(r.base_id, 0x01);
        assert_eq!(r.position, [100.0, -200.0, 30.0]);
        assert_eq!(r.rotation[2], 1.5);
        assert_eq!(r.scale, 2.5);
        assert_eq!(r.linked, 0, "sans `XLKR`, la référence ne mène nulle part");
    }

    /// Un maillage de navigation minimal : deux triangles se tenant par une arête.
    fn navm_body(cell: u32, vertices: &[[f32; 3]], triangles: &[([u16; 3], [i16; 3])]) -> Vec<u8> {
        let mut body = Vec::new();
        let mut data = cell.to_le_bytes().to_vec();
        data.extend_from_slice(&(vertices.len() as u32).to_le_bytes());
        data.extend_from_slice(&(triangles.len() as u32).to_le_bytes());
        data.resize(24, 0);
        push_subrecord(&mut body, b"DATA", &data);

        let mut raw = Vec::new();
        for v in vertices {
            for a in v {
                raw.extend_from_slice(&a.to_le_bytes());
            }
        }
        push_subrecord(&mut body, b"NVVX", &raw);

        let mut raw = Vec::new();
        for (corners, neighbours) in triangles {
            for c in corners {
                raw.extend_from_slice(&c.to_le_bytes());
            }
            for n in neighbours {
                raw.extend_from_slice(&n.to_le_bytes());
            }
            raw.extend_from_slice(&0u32.to_le_bytes());
        }
        push_subrecord(&mut body, b"NVTR", &raw);
        body
    }

    #[test]
    fn interior_walkable_surfaces_keep_their_cell() {
        let body = navm_body(
            0x40,
            &[[0., 0., 2.], [8., 0., 2.], [0., 8., 2.]],
            &[([0, 1, 2], [-1; 3])],
        );
        let mut inner = Vec::new();
        push_record(&mut inner, b"NAVM", 17, 0, &body);
        let mut file = Vec::new();
        push_group(&mut file, GRUP_INTERIOR_CELL_BLOCK, 0, &inner);
        let esm = parse_groups(&file, None);
        assert_eq!(esm.nav_meshes.len(), 1);
        let mesh = &esm.nav_meshes[0];
        assert_eq!((mesh.worldspace, mesh.cell, mesh.grid), (0, 0x40, None));
    }

    #[test]
    fn un_maillage_de_navigation_se_lit_avec_ses_voisinages() {
        let vertices = [[0.0, 0.0, 10.0], [100.0, 0.0, 10.0], [0.0, 100.0, 12.0], [100.0, 100.0, 12.0]];
        // Le second voisinage du premier triangle sort des bornes : c'est une couture de cellule.
        let body = navm_body(0x40, &vertices, &[([0, 1, 2], [-1, 1, 99]), ([1, 3, 2], [-1, -1, 0])]);

        let mut inner = Vec::new();
        let mut cell = Vec::new();
        push_subrecord(&mut cell, b"XCLC", &[3i32.to_le_bytes(), 7i32.to_le_bytes()].concat());
        push_record(&mut inner, b"CELL", 0x40, 0, &cell);
        push_record(&mut inner, b"NAVM", 0x41, 0, &body);

        let mut world = Vec::new();
        push_group(&mut world, GRUP_WORLD_CHILDREN, 0x30, &inner);
        let mut f = Vec::new();
        push_record(&mut f, b"WRLD", 0x30, 0, b"");
        f.extend_from_slice(&world);

        let esm = parse_groups(&f, None);
        assert_eq!(esm.nav_meshes.len(), 1, "un maillage lu");
        let mesh = &esm.nav_meshes[0];
        assert_eq!(mesh.cell, 0x40);
        assert_eq!(mesh.worldspace, 0x30);
        assert_eq!(mesh.grid, Some((3, 7)), "il hérite de la grille de sa cellule");
        assert_eq!(mesh.vertices.len(), 4);
        assert_eq!(mesh.triangles[0].corners, [0, 1, 2]);
        assert_eq!(mesh.triangles[0].neighbours, [-1, 1, -1], "le voisin hors bornes devient -1");
        assert_eq!(mesh.triangles[1].neighbours, [-1, -1, 0]);
    }

    /// Un rang de sommet hors du tableau ne se rattrape pas : écarter le triangle fautif
    /// décalerait tous les rangs que ses voisins citent.
    #[test]
    fn un_maillage_de_navigation_incoherent_est_ecarte() {
        let body = navm_body(0x40, &[[0.0; 3], [1.0; 3], [2.0; 3]], &[([0, 1, 9], [-1, -1, -1])]);
        let mut inner = Vec::new();
        push_record(&mut inner, b"NAVM", 0x41, 0, &body);
        let mut world = Vec::new();
        push_group(&mut world, GRUP_WORLD_CHILDREN, 0x30, &inner);

        assert!(parse_groups(&world, None).nav_meshes.is_empty());
    }

    /// Une route de patrouille n'est écrite nulle part en entier : elle se lit de proche en
    /// proche, chaque marqueur ne connaissant que le suivant.
    #[test]
    fn les_marqueurs_lies_forment_une_route() {
        let mut f = Vec::new();
        for (form_id, next) in [(0x10u32, 0x11u32), (0x11, 0x12), (0x12, 0x10)] {
            let mut body = refr_body(0x01, [form_id as f32 * 100.0, 0.0, 0.0], None);
            push_subrecord(&mut body, b"XLKR", &next.to_le_bytes());
            push_record(&mut f, b"REFR", form_id, 0, &body);
        }

        let esm = parse_groups(&f, None);
        let link = |from: u32| esm.references.iter().find(|r| r.form_id == from).unwrap().linked;
        assert_eq!(link(0x10), 0x11);
        assert_eq!(link(0x11), 0x12);
        assert_eq!(link(0x12), 0x10, "et la boucle se referme");
    }

    #[test]
    fn scale_defaults_to_one_without_xscl() {
        let mut f = Vec::new();
        push_record(&mut f, b"REFR", 0x10, 0, &refr_body(0x01, [0.0; 3], None));
        assert_eq!(parse_groups(&f, None).references[0].scale, 1.0);
    }

    #[test]
    fn drops_interior_references() {
        let mut inner = Vec::new();
        push_record(&mut inner, b"REFR", 0x20, 0, &refr_body(0x01, [0.0; 3], None));

        let mut f = Vec::new();
        push_group(&mut f, GRUP_INTERIOR_CELL_BLOCK, 0, &inner);
        // Une référence extérieure, hors du GRUP intérieur, doit passer.
        push_record(&mut f, b"REFR", 0x21, 0, &refr_body(0x01, [10.0; 3], None));

        let esm = parse_groups(&f, None);
        assert_eq!(esm.references.len(), 1, "seule la référence extérieure est gardée");
        assert_eq!(esm.references[0].form_id, 0x21);
        assert_eq!(esm.stats.references_interior, 1);
    }

    /// Quarante octets d'éclairage : ambiance, directionnelle, brouillard, bornes, exposant.
    fn lighting_body(ambient: [u8; 3], fog_far: f32, power: f32) -> Vec<u8> {
        let mut d = vec![0u8; 40];
        d[0..3].copy_from_slice(&ambient);
        d[16..20].copy_from_slice(&fog_far.to_le_bytes());
        d[36..40].copy_from_slice(&power.to_le_bytes());
        d
    }

    /// Une cellule close garde ses références au lieu de les jeter, et les range chez elle et non
    /// dans la Mojave — c'est ce qui empêche 388 repères distincts de se mêler à un seul.
    #[test]
    fn keeps_interior_cells_and_their_contents() {
        let mut cell = Vec::new();
        push_subrecord(&mut cell, b"EDID", b"GSProspectorSaloonInterior\0");
        push_subrecord(&mut cell, b"FULL", "Prospector Saloon\0".as_bytes());
        push_subrecord(&mut cell, b"XCLL", &lighting_body([30, 41, 77], 3750.0, 1.25));

        let mut inner = Vec::new();
        push_record(&mut inner, b"CELL", 0x106185, 0, &cell);
        push_record(&mut inner, b"REFR", 0x20, 0, &refr_body(0x01, [10.0, 20.0, 3456.0], None));
        push_record(&mut inner, b"ACHR", 0x21, 0, &refr_body(0x02, [0.0, 0.0, 3456.0], None));

        let mut f = Vec::new();
        push_group(&mut f, GRUP_INTERIOR_CELL_BLOCK, 0, &inner);
        push_record(&mut f, b"REFR", 0x22, 0, &refr_body(0x01, [10.0; 3], None));

        let esm = parse_groups(&f, None);
        assert_eq!(esm.references.len(), 1, "l'extérieur ne reçoit que ce qui est dehors");
        assert_eq!(esm.references[0].form_id, 0x22);

        let saloon = esm.interiors.get(&0x106185).expect("la cellule close est gardée");
        assert_eq!(saloon.name, "Prospector Saloon");
        assert_eq!(saloon.references.len(), 1);
        assert_eq!(saloon.actors.len(), 1, "un habitant ne se range pas avec le décor");
        assert_eq!(saloon.references[0].cell_form, 0x106185);
        assert_eq!(saloon.lighting.ambient, [30, 41, 77]);
        assert_eq!(saloon.lighting.fog_far, 3750.0);
    }

    /// 273 des 388 cellules du jeu empruntent leur ambiance à un modèle partagé, champ par champ :
    /// `LNAM` dit lesquels. Le modèle peut être lu après la cellule, d'où la résolution différée.
    #[test]
    fn an_interior_inherits_only_the_fields_its_flags_name() {
        let mut cell = Vec::new();
        push_subrecord(&mut cell, b"EDID", b"Cave\0");
        push_subrecord(&mut cell, b"XCLL", &lighting_body([10, 10, 10], 1000.0, 1.0));
        push_subrecord(&mut cell, b"LTMP", &0x900u32.to_le_bytes());
        // Emprunte l'ambiance (0x01), pas la portée du brouillard (0x10).
        push_subrecord(&mut cell, b"LNAM", &0x01u32.to_le_bytes());

        let mut inner = Vec::new();
        push_record(&mut inner, b"CELL", 0x60, 0, &cell);

        let mut f = Vec::new();
        push_group(&mut f, GRUP_INTERIOR_CELL_BLOCK, 0, &inner);
        // Le modèle vient après : c'est le cas dans le plugin, et il doit quand même s'appliquer.
        let mut template = Vec::new();
        push_subrecord(&mut template, b"DATA", &lighting_body([200, 180, 160], 9000.0, 2.0));
        push_record(&mut f, b"LGTM", 0x900, 0, &template);

        let cave = &parse_groups(&f, None).interiors[&0x60];
        assert_eq!(cave.lighting.ambient, [200, 180, 160], "l'ambiance vient du modèle");
        assert_eq!(cave.lighting.fog_far, 1000.0, "le brouillard reste celui de la cellule");
    }

    /// Une porte ne dit pas où elle mène : elle nomme la porte d'en face. Savoir dans quelle
    /// cellule *celle-là* se trouve est tout ce qui transforme « ouvrir » en « charger ».
    #[test]
    fn a_teleport_target_knows_which_cell_holds_it() {
        let mut door = refr_body(0x01, [0.0; 3], None);
        let mut xtel = 0x20u32.to_le_bytes().to_vec();
        xtel.extend(std::iter::repeat_n(0u8, 28));
        push_subrecord(&mut door, b"XTEL", &xtel);

        let mut inner = Vec::new();
        push_record(&mut inner, b"CELL", 0x106185, 0, &[]);
        push_record(&mut inner, b"REFR", 0x20, 0, &refr_body(0x02, [0.0, 0.0, 3456.0], None));

        let mut f = Vec::new();
        push_record(&mut f, b"REFR", 0x10, 0, &door);
        push_group(&mut f, GRUP_INTERIOR_CELL_BLOCK, 0, &inner);

        let esm = parse_groups(&f, None);
        assert_eq!(esm.door_cells.get(&0x20), Some(&0x106185));
        assert!(!esm.door_cells.contains_key(&0x10), "seules les destinations sont indexées");
    }

    /// Les références doivent porter le worldspace du GRUP qui les contient, et le quitter
    /// une fois ce GRUP refermé.
    #[test]
    fn tracks_worldspace_scope() {
        let mut children = Vec::new();
        push_record(&mut children, b"REFR", 0x30, 0, &refr_body(0x01, [0.0; 3], None));

        let mut wrld = Vec::new();
        let mut edid = b"WastelandNV".to_vec();
        edid.push(0);
        push_subrecord(&mut wrld, b"EDID", &edid);

        let mut f = Vec::new();
        push_record(&mut f, b"WRLD", 0xDA726, 0, &wrld);
        push_group(&mut f, GRUP_WORLD_CHILDREN, 0xDA726, &children);
        // Hors de tout worldspace.
        push_record(&mut f, b"REFR", 0x31, 0, &refr_body(0x01, [0.0; 3], None));

        let esm = parse_groups(&f, None);
        assert_eq!(esm.worldspaces.len(), 1);
        assert_eq!(esm.worldspace_by_editor_id("wastelandnv").unwrap().form_id, 0xDA726);
        assert_eq!(esm.references[0].worldspace, 0xDA726);
        assert_eq!(esm.references[1].worldspace, 0, "le worldspace est quitté à la fin du GRUP");
    }

    #[test]
    fn map_markers_keep_world_scope_and_signed_cell_bounds() {
        let mut world = Vec::new();
        push_subrecord(&mut world, b"ICON", b"map.dds\0");
        let mut dims = [800i32, 600].into_iter().flat_map(i32::to_le_bytes).collect::<Vec<_>>();
        dims.extend([-3i16, 2, 5, -2].into_iter().flat_map(i16::to_le_bytes));
        push_subrecord(&mut world, b"MNAM", &dims);
        let mut body = refr_body(77, [0.0, -4096.0, 3.0], None);
        let mut refs = Vec::new();
        push_record(&mut refs, b"REFR", 8, 0, &body);
        push_subrecord(&mut body, b"XMRK", &[]);
        push_subrecord(&mut body, b"FNAM", &[1]);
        push_subrecord(&mut body, b"XRDS", &900f32.to_le_bytes());
        push_record(&mut refs, b"REFR", 9, INITIALLY_DISABLED, &body);
        let mut file = Vec::new();
        push_record(&mut file, b"WRLD", 7, 0, &world);
        push_group(&mut file, GRUP_WORLD_CHILDREN, 7, &refs);
        let esm = parse_groups(&file, None);
        let [marker] = esm.markers.as_slice() else { panic!("un seul XMRK") };
        assert_eq!((marker.form, marker.world, marker.radius), (9, 7, Some(900.0)));
        assert!(marker.visible && marker.disabled);
        let map = esm.worldspaces[0].map.as_ref().unwrap();
        assert_eq!(map.size, [800.0, 600.0]);
        assert_eq!(map.project(marker.position), Some([0.375, 0.75]));
        assert_eq!(map.project([-5.0 * CELL_SIZE, 0.0]), Some([-0.25, 0.5]));
        assert_eq!(map.project([f32::NAN, 0.0]), None);
    }

    #[test]
    fn malformed_map_data_cannot_place_a_marker_at_the_origin() {
        let mut body = Vec::new();
        push_subrecord(&mut body, b"ICON", b"map.dds\0");
        push_subrecord(&mut body, b"MNAM", &[0; 16]);
        push_subrecord(&mut body, b"DATA", &[0; 8]);
        assert!(map::world_map(&body).is_none());
        assert!(map::marker(&body, 1, 1, 0).is_none());
    }

    #[test]
    fn associates_land_with_its_cell_grid() {
        let mut cell = Vec::new();
        let mut xclc = Vec::new();
        xclc.extend_from_slice(&(-13i32).to_le_bytes());
        xclc.extend_from_slice(&2i32.to_le_bytes());
        push_subrecord(&mut cell, b"XCLC", &xclc);

        let mut land = Vec::new();
        let mut vhgt = Vec::new();
        vhgt.extend_from_slice(&512.0f32.to_le_bytes());
        vhgt.extend(std::iter::repeat_n(1u8, LAND_GRID * LAND_GRID));
        vhgt.extend_from_slice(&[0, 0, 0]); // padding de fin
        push_subrecord(&mut land, b"VHGT", &vhgt);

        let mut f = Vec::new();
        push_record(&mut f, b"CELL", 0x40, 0, &cell);
        push_record(&mut f, b"LAND", 0x41, 0, &land);

        let esm = parse_groups(&f, None);
        assert_eq!(esm.lands.len(), 1);
        assert_eq!(esm.lands[0].grid, (-13, 2));
        assert_eq!(esm.lands[0].base_height, 512.0);
        assert_eq!(esm.lands[0].heights.len(), LAND_GRID * LAND_GRID);
    }

    #[test]
    fn region_skips_remote_land_before_inflating_and_keeps_the_next_cell() {
        let mut records = Vec::new();
        let mut body = Vec::new();
        push_subrecord(&mut body, b"VHGT", &[0; 4 + LAND_GRID * LAND_GRID]);
        let mut raw = compressed(&body);
        // Même repli que la lecture complète si la somme du flux est fausse.
        *raw.last_mut().unwrap() ^= 1;
        for (i, x) in [-5i32, 4, -4, -3].into_iter().enumerate() {
            let id = 10 + 2 * i as u32;
            let mut cell = Vec::new();
            push_subrecord(&mut cell, b"XCLC", &[x.to_le_bytes(), 0i32.to_le_bytes()].concat());
            push_record(&mut records, b"CELL", id, 0, &cell);
            let bytes: &[u8] = if x == 4 { &[1] } else { &raw };
            push_record(&mut records, b"LAND", id + 1, FLAG_COMPRESSED, bytes);
        }
        let mut file = Vec::new();
        push_group(&mut file, GRUP_WORLD_CHILDREN, 1, &records);
        let mut world = Vec::new();
        push_subrecord(&mut world, b"EDID", b"Carte\0");
        push_record(&mut file, b"WRLD", 1, 0, &world);
        let sources = [load_order::Source::alone(&file)];
        let region = TerrainRegion { worldspace: "carte", center: (-4, 0), radius: Some(1) };
        let kept = parse_sources(&sources, None, Some(region));
        assert_eq!(kept.stats.decompression_failures, 0);
        assert_eq!(kept.lands.iter().map(|l| l.grid.0).collect::<Vec<_>>(), [-5, -4, -3]);
        assert_eq!(parse_groups(&file, None).stats.decompression_failures, 1);
    }

    #[test]
    fn land_prefetch_declines_excessive_sizes_without_losing_the_next_record() {
        let mut file = Vec::new();
        let mut offsets = Vec::new();
        for n in 0..8u8 {
            let mut raw = compressed(&[n; 32]);
            match n {
                1 => raw[..4].copy_from_slice(&u32::MAX.to_le_bytes()),
                2 => raw = compressed(&vec![0; 65_536]),
                3 => raw[..4].copy_from_slice(&1u32.to_le_bytes()),
                _ => {}
            }
            offsets.push(file.len());
            push_record(&mut file, b"LAND", n.into(), FLAG_COMPRESSED, &raw);
        }
        rayon::ThreadPoolBuilder::new().num_threads(2).build().unwrap().install(|| {
            let mut batch = terrain::Batch::default();
            for (n, pos) in offsets.into_iter().enumerate() {
                let expected = (!(1..=3).contains(&n)).then(|| vec![n as u8; 32]);
                assert_eq!(batch.take(&file, pos), expected);
            }
        });
    }

    /// Un seul lot sur une petite pile reproduit le coût des lots imbriqués
    /// par Rayon quand plusieurs tests lisent le même plugin en parallèle.
    #[test]
    fn a_full_land_batch_fits_on_a_small_worker_stack() {
        let raw = compressed(&[42; 4096]);
        let mut file = Vec::new();
        for id in 0..256 {
            push_record(&mut file, b"LAND", id, FLAG_COMPRESSED, &raw);
        }
        let mut pool = rayon::ThreadPoolBuilder::new().num_threads(4);
        if !cfg!(debug_assertions) {
            pool = pool.stack_size(256 * 1024);
        }
        pool.build().unwrap().install(|| {
            let mut batch = terrain::Batch::default();
            for pos in (0..file.len()).step_by(HEADER_SIZE + raw.len()) {
                assert_eq!(batch.take(&file, pos).unwrap(), [42; 4096]);
            }
        });
    }

    #[test]
    fn prefetched_land_keeps_order_cell_and_world_across_batches() {
        let mut worlds = Vec::new();
        for world in 1..=2u32 {
            let mut records = Vec::new();
            for x in 0..134i32 {
                let id = world * 1000 + 2 * x as u32;
                let mut cell = Vec::new();
                let mut grid = [0; 8];
                grid[..4].copy_from_slice(&x.to_le_bytes());
                push_subrecord(&mut cell, b"XCLC", &grid);
                push_record(&mut records, b"CELL", id, 0, &cell);

                let mut land = Vec::new();
                let mut heights = vec![0; 4 + LAND_GRID * LAND_GRID];
                heights[..4].copy_from_slice(&(id as f32).to_le_bytes());
                push_subrecord(&mut land, b"VHGT", &heights);
                if x == 3 {
                    push_record(&mut records, b"LAND", id + 1, 0, &land);
                    continue;
                }
                let mut raw = compressed(&land);
                match x {
                    4 => *raw.last_mut().unwrap() ^= 1, // somme erronée, données intactes
                    5 => raw[0] ^= 1,                   // taille annoncée inexacte
                    6 => raw.truncate(3),               // même la taille est incomplète
                    _ => {}
                }
                push_record(&mut records, b"LAND", id + 1, FLAG_COMPRESSED, &raw);
            }
            push_group(&mut worlds, GRUP_WORLD_CHILDREN, world, &records);
        }
        let mut file = Vec::new();
        push_group(&mut file, GRUP_TOP, u32::from_le_bytes(*b"WRLD"), &worlds);
        // La lecture filtrée garde le chemin séquentiel et sert ici de témoin.
        let serial = parse_groups(&file, Some(&[b"WRLD"]));
        let pool = rayon::ThreadPoolBuilder::new().num_threads(2).build().unwrap();
        let full = pool.install(|| parse_groups(&file, None));
        assert_eq!(full.stats.decompression_failures, 2);
        assert_eq!(full.lands.len(), 266);
        assert_eq!(full.lands.len(), serial.lands.len());
        for (a, b) in full.lands.iter().zip(&serial.lands) {
            assert_eq!((a.worldspace, a.grid, a.base_height), (b.worldspace, b.grid, b.base_height));
        }
    }

    /// Une cellule intérieure n'a pas de XCLC : les coordonnées de la cellule extérieure
    /// précédente ne doivent pas lui être attribuées.
    #[test]
    fn interior_cell_clears_grid_coords() {
        let mut exterior = Vec::new();
        let mut xclc = Vec::new();
        xclc.extend_from_slice(&5i32.to_le_bytes());
        xclc.extend_from_slice(&5i32.to_le_bytes());
        push_subrecord(&mut exterior, b"XCLC", &xclc);

        let mut land = Vec::new();
        let mut vhgt = Vec::new();
        vhgt.extend_from_slice(&0.0f32.to_le_bytes());
        vhgt.extend(std::iter::repeat_n(0u8, LAND_GRID * LAND_GRID));
        push_subrecord(&mut land, b"VHGT", &vhgt);

        let mut f = Vec::new();
        push_record(&mut f, b"CELL", 0x50, 0, &exterior);
        push_record(&mut f, b"CELL", 0x51, 0, &[]); // intérieur : pas de XCLC
        push_record(&mut f, b"LAND", 0x52, 0, &land);

        assert!(parse_groups(&f, None).lands.is_empty(), "pas de grille connue -> pas de terrain");
    }

    /// Une couche peinte : chaque `VTXT` doit être rattaché à l'`ATXT` qui le précède, et les
    /// points non listés rester à zéro.
    #[test]
    fn reads_painted_land_layers() {
        let mut body = Vec::new();

        let mut atxt = Vec::new();
        atxt.extend_from_slice(&0xABCDu32.to_le_bytes()); // FormID du LTEX
        atxt.push(2); // quadrant nord-ouest
        atxt.push(0); // inutilisé
        atxt.extend_from_slice(&1i16.to_le_bytes()); // rang de la couche
        push_subrecord(&mut body, b"ATXT", &atxt);

        let mut vtxt = Vec::new();
        for (position, opacity) in [(0u16, 1.0f32), (5, 0.5)] {
            vtxt.extend_from_slice(&position.to_le_bytes());
            vtxt.extend_from_slice(&[0, 0]);
            vtxt.extend_from_slice(&opacity.to_le_bytes());
        }
        push_subrecord(&mut body, b"VTXT", &vtxt);

        let layers = parse_land_layers(&body);
        assert_eq!(layers.len(), 1);
        assert_eq!(layers[0].texture, 0xABCD);
        assert_eq!(layers[0].quadrant, 2);
        assert_eq!(layers[0].layer, 1);
        assert_eq!(layers[0].alphas.len(), QUADRANT_GRID * QUADRANT_GRID);
        assert_eq!(layers[0].alphas[0], 1.0);
        assert_eq!(layers[0].alphas[5], 0.5);
        assert_eq!(layers[0].alphas[1], 0.0, "un point non peint reste transparent");
    }

    /// Plusieurs couches se suivent dans un même `LAND` : il ne faut pas qu'un `VTXT` soit
    /// attribué à l'`ATXT` de la couche précédente.
    #[test]
    fn pairs_each_vtxt_with_its_own_atxt() {
        let mut body = Vec::new();
        for (texture, quadrant, layer, position) in [(1u32, 0usize, 0i16, 3u16), (2, 1, 1, 7)] {
            let mut atxt = Vec::new();
            atxt.extend_from_slice(&texture.to_le_bytes());
            atxt.push(quadrant as u8);
            atxt.push(0);
            atxt.extend_from_slice(&layer.to_le_bytes());
            push_subrecord(&mut body, b"ATXT", &atxt);

            let mut vtxt = Vec::new();
            vtxt.extend_from_slice(&position.to_le_bytes());
            vtxt.extend_from_slice(&[0, 0]);
            vtxt.extend_from_slice(&1.0f32.to_le_bytes());
            push_subrecord(&mut body, b"VTXT", &vtxt);
        }

        let layers = parse_land_layers(&body);
        assert_eq!(layers.len(), 2);
        assert_eq!((layers[0].texture, layers[0].quadrant), (1, 0));
        assert_eq!(layers[0].alphas[3], 1.0);
        assert_eq!((layers[1].texture, layers[1].quadrant), (2, 1));
        assert_eq!(layers[1].alphas[7], 1.0);
        assert_eq!(layers[1].alphas[3], 0.0);
    }

    #[test]
    fn handles_xxxx_oversized_subrecord() {
        let mut body = Vec::new();
        let big = vec![7u8; 70_000];
        push_subrecord(&mut body, b"XXXX", &(big.len() as u32).to_le_bytes());
        body.extend_from_slice(b"XCLC");
        body.extend_from_slice(&0u16.to_le_bytes()); // taille annoncée nulle
        body.extend_from_slice(&big);
        // Le sous-record qu'on veut vraiment atteindre, après le gros bloc.
        let mut edid = b"apres".to_vec();
        edid.push(0);
        push_subrecord(&mut body, b"EDID", &edid);

        assert_eq!(string_subrecord(&body, b"EDID").as_deref(), Some("apres"));
    }

    /// `SCHR` : 8 octets inutilisés ici, taille compilée, nombre de variables, type, drapeaux.
    fn schr(kind: u16) -> Vec<u8> {
        let mut d = vec![0u8; 16];
        d.extend_from_slice(&kind.to_le_bytes());
        d.extend_from_slice(&1u16.to_le_bytes());
        d
    }

    #[test]
    fn preparing_the_scene_preserves_the_original_script() {
        let text = "Bob.MoveTo Porte ; Bob.MoveTo Ailleurs\r\n;PlaceAtMe Nul\r\nBob.AddScriptPackage Garde\nPlaceAtMe Chat";
        let mut body = Vec::new();
        push_subrecord(&mut body, b"SCTX", text.as_bytes());
        let mut file = Vec::new();
        push_record(&mut file, b"SCPT", 7, 0, &body);

        let esm = parse_groups(&file, None);
        assert_eq!(esm.scripts[&7].source, text);
        assert_eq!(esm.moves, [("bob".into(), "porte".into())].into());
        assert_eq!(esm.orders, [("bob".into(), "garde".into())].into());
        assert_eq!(esm.calls.len(), 1);
    }

    #[test]
    fn reads_a_script_with_its_source_and_variables() {
        let source = "scn TestScript\n\nshort DoOnce\n\nbegin OnActivate\n\tActivate\nend\n";
        let mut body = Vec::new();
        push_subrecord(&mut body, b"EDID", b"TestScript\0");
        push_subrecord(&mut body, b"SCHR", &schr(1));
        // Le bytecode est présent dans le fichier réel, et doit rester ignoré.
        push_subrecord(&mut body, b"SCDA", &[0xDE, 0xAD, 0xBE, 0xEF]);
        push_subrecord(&mut body, b"SCTX", source.as_bytes());
        push_subrecord(&mut body, b"SLSD", &[0u8; 24]);
        push_subrecord(&mut body, b"SCVR", b"DoOnce\0");

        let script = parse_script(&body);
        assert_eq!(script.editor_id, "TestScript");
        assert_eq!(script.kind, ScriptKind::Quest);
        assert_eq!(script.source, source);
        assert_eq!(script.variables, ["DoOnce"]);
    }

    /// Un `SCTX` qui n'est pas terminé par un nul — le cas courant dans le fichier réel — doit se
    /// lire en entier, sans avaler le dernier caractère.
    #[test]
    fn reads_a_source_without_a_trailing_nul() {
        let mut body = Vec::new();
        push_subrecord(&mut body, b"SCHR", &schr(0));
        push_subrecord(&mut body, b"SCTX", b"set x to 1");
        assert_eq!(parse_script(&body).source, "set x to 1");
        assert_eq!(parse_script(&body).kind, ScriptKind::Object);
    }

    /// La quête se lit en séquence : chaque sous-record se rattache au dernier `INDX` ou `QOBJ`
    /// ouvert. Un `SCTX` avant le premier objectif appartient à une étape ; après, à personne.
    #[test]
    fn reads_quest_stages_and_objectives_in_sequence() {
        let mut body = Vec::new();
        push_subrecord(&mut body, b"EDID", b"MaQuete\0");
        push_subrecord(&mut body, b"SCRI", &0x1234u32.to_le_bytes());
        push_subrecord(&mut body, b"FULL", b"Une aventure\0");
        let mut data = vec![0x01, 42, 0, 0];
        data.extend_from_slice(&2.5f32.to_le_bytes());
        push_subrecord(&mut body, b"DATA", &data);

        push_subrecord(&mut body, b"INDX", &10u16.to_le_bytes());
        push_subrecord(&mut body, b"QSDT", &[0x00]);
        push_subrecord(&mut body, b"CNAM", b"On m'a demande d'aller voir.\0");
        push_subrecord(&mut body, b"SCTX", b"SetObjectiveDisplayed MaQuete 10 1");
        push_subrecord(&mut body, b"INDX", &100u16.to_le_bytes());
        push_subrecord(&mut body, b"QSDT", &[0x01]);
        push_subrecord(&mut body, b"INDX", &110u16.to_le_bytes());
        push_subrecord(&mut body, b"QSDT", &[0x02]);

        push_subrecord(&mut body, b"QOBJ", &10i32.to_le_bytes());
        push_subrecord(&mut body, b"NNAM", b"Aller voir.\0");
        push_subrecord(&mut body, b"QSTA", &0xAAAAu32.to_le_bytes());
        push_subrecord(&mut body, b"QSTA", &0xBBBBu32.to_le_bytes());
        push_subrecord(&mut body, b"CTDA", &[0u8; 28]);

        let quest = parse_quest(&body);
        assert_eq!(quest.editor_id, "MaQuete");
        assert_eq!(quest.name, "Une aventure");
        assert_eq!(quest.script, 0x1234);
        assert!(quest.start_enabled);
        assert_eq!(quest.priority, 42);
        assert_eq!(quest.delay, 2.5);

        assert_eq!(quest.stages.len(), 3);
        assert_eq!(quest.stages[0].index, 10);
        assert_eq!(quest.stages[0].entries[0].text, "On m'a demande d'aller voir.");
        assert_eq!(quest.stages[0].entries[0].result, "SetObjectiveDisplayed MaQuete 10 1");
        assert!(!quest.stages[0].entries[0].completes && !quest.stages[0].entries[0].fails);
        assert!(quest.stages[1].entries[0].completes, "l'étape 100 achève la quête");
        assert!(quest.stages[2].entries[0].fails, "l'étape 110 la fait échouer");
        assert!(
            quest.stages[1].entries[0].result.is_empty(),
            "aucun script ne déborde d'une étape à l'autre"
        );

        assert_eq!(quest.objectives.len(), 1);
        assert_eq!(quest.objectives[0].index, 10);
        assert_eq!(quest.objectives[0].text, "Aller voir.");
        let targets: Vec<_> = quest.objectives[0].targets.iter().map(|t| (t.form, t.conditions.len())).collect();
        assert_eq!(targets, [(0xAAAA, 0), (0xBBBB, 1)]);
    }

    /// Huit étapes du jeu portent plusieurs entrées de journal : la même étape se raconte
    /// autrement selon la façon dont on y est arrivé. Chacune garde son texte et son script.
    #[test]
    fn a_stage_keeps_every_one_of_its_log_entries() {
        let mut body = Vec::new();
        push_subrecord(&mut body, b"INDX", &20u16.to_le_bytes());
        push_subrecord(&mut body, b"QSDT", &[0x00]);
        push_subrecord(&mut body, b"CNAM", b"J'ai paye.\0");
        push_subrecord(&mut body, b"SCTX", b"set bPaye to 1");
        push_subrecord(&mut body, b"CTDA", &[0u8; 28]);
        push_subrecord(&mut body, b"QSDT", &[0x00]);
        push_subrecord(&mut body, b"CNAM", b"Je suis entre de force.\0");
        push_subrecord(&mut body, b"SCTX", b"set bForce to 1");

        let quest = parse_quest(&body);
        assert_eq!(quest.stages.len(), 1);
        let entries = &quest.stages[0].entries;
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].text, "J'ai paye.");
        assert_eq!(entries[0].result, "set bPaye to 1");
        assert_eq!(entries[1].text, "Je suis entre de force.");
        assert_eq!(entries[1].result, "set bForce to 1");
    }

    /// Une étape muette — 74 dans le jeu — ne porte aucune entrée. Mais si un texte arrive malgré
    /// tout sans `QSDT` pour l'annoncer, il ne doit pas se perdre.
    #[test]
    fn a_log_entry_opens_itself_when_no_qsdt_announced_it() {
        let mut body = Vec::new();
        push_subrecord(&mut body, b"INDX", &10u16.to_le_bytes());
        let quest = parse_quest(&body);
        assert!(quest.stages[0].entries.is_empty(), "une étape muette reste muette");

        push_subrecord(&mut body, b"SCTX", b"set x to 1");
        let quest = parse_quest(&body);
        assert_eq!(quest.stages[0].entries.len(), 1);
        assert_eq!(quest.stages[0].entries[0].result, "set x to 1");
    }

    /// Un `DATA` d'avant Fallout 3 n'a pas de champ de délai : le moteur retombe sur cinq secondes.
    #[test]
    fn a_quest_without_a_delay_field_keeps_the_default() {
        let mut body = Vec::new();
        push_subrecord(&mut body, b"DATA", &[0x00, 0]);
        let quest = parse_quest(&body);
        assert_eq!(quest.delay, 5.0);
        assert!(!quest.start_enabled);
    }

    /// N'importe quel record peut porter un nom et un script : les deux relevés se font hors du
    /// `match` des signatures, donc ils doivent marcher sur une signature qui n'a aucun bras.
    #[test]
    fn indexes_names_and_attached_scripts_of_any_record() {
        let mut activator = Vec::new();
        push_subrecord(&mut activator, b"EDID", b"GSGoodspringsSign\0");
        push_subrecord(&mut activator, b"MODL", b"panneau.nif\0");
        push_subrecord(&mut activator, b"SCRI", &0x00BEEFu32.to_le_bytes());

        let mut sans_script = Vec::new();
        push_subrecord(&mut sans_script, b"EDID", b"UnCaillou\0");

        let mut f = Vec::new();
        push_record(&mut f, b"ACTI", 0x42, 0, &activator);
        push_record(&mut f, b"TERM", 0x43, 0, &sans_script);

        let esm = parse_groups(&f, None);
        assert_eq!(esm.forms_by_name.get("gsgoodspringssign"), Some(&0x42));
        assert_eq!(esm.forms_by_name.get("uncaillou"), Some(&0x43));
        assert_eq!(esm.object_scripts.get(&0x42), Some(&0x00BEEF));
        assert!(!esm.object_scripts.contains_key(&0x43), "un SCRI absent n'entre pas dans la table");
    }

    #[test]
    fn stops_cleanly_on_truncated_file() {
        let mut f = Vec::new();
        push_record(&mut f, b"STAT", 0x01, 0, &modl_body("a.nif"));
        push_record(&mut f, b"STAT", 0x02, 0, &modl_body("b.nif"));
        f.truncate(f.len() - 10);

        let esm = parse_groups(&f, None);
        assert_eq!(esm.base_objects.len(), 1, "le record complet reste lisible");
    }
}

#[cfg(test)]
mod armor_on_data {
    /// Sunny Smiles porte son armure de cuir, seuil 6 ; Doc Mitchell, sa tenue de médecin.
    #[test]
    #[ignore = "nécessite les données Steam de Fallout New Vegas"]
    fn installed_residents_are_protected_by_what_they_wear() {
        let data = crate::vfs::installed_data();
        let contents = super::load(&data.join(crate::DEFAULT_ESM)).unwrap();
        let threshold = |name: &str| {
            contents.actors.keys().find_map(|&base| {
                let actor = contents.resolved_actor(base).filter(|a| a.name == name)?;
                Some(contents.worn_threshold(&actor, base))
            })
        };
        assert_eq!(threshold("Sunny Smiles"), Some(6.0));
        assert_eq!(threshold("Doc Mitchell"), Some(2.0));
    }
}
