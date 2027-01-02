//! Chargement d'une zone du monde : lit un `.esm`, résout chaque référence vers son maillage,
//! charge chaque modèle unique une seule fois et l'instancie sur le renderer.
//!
//! Le travail se fait en trois étapes, séparées pour que tout ce qui est parallélisable le soit
//! réellement :
//!
//! 1. **Parsing du plugin** (mono-thread, mais sur un fichier mappé en mémoire).
//! 2. **Préparation** (parallèle, `rayon`) : extraction BSA, décompression zlib, parsing NIF,
//!    décodage des en-têtes DDS. C'est là que passe l'essentiel du temps de chargement, et rien
//!    n'y touche au GPU.
//! 3. **Upload** (séquentiel) : création des buffers et des textures. `wgpu::Device` et `Queue`
//!    sont partageables entre threads, mais l'état du `Renderer` (lots, cache de textures) vit
//!    derrière un `&mut self`.
//!
//! Les textures sont dédupliquées **globalement** avant l'upload : sur une ville entière, une
//! poignée de textures de béton et de sable est référencée par des centaines de modèles.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use rayon::prelude::*;

#[path = "ground.rs"]
pub(in crate::render) mod ground;
#[path = "acting.rs"]
pub(super) mod acting;
pub(crate) use acting::Idler;
#[path = "guests.rs"]
mod guests;
#[path = "restyle.rs"]
mod restyle;
#[path = "auras.rs"]
mod auras;
#[path = "arsenal.rs"]
pub(crate) mod arsenal;
#[path = "corpse.rs"]
pub(super) mod corpse;
#[path = "maim.rs"]
pub mod maim;
#[path = "footwork.rs"]
mod footwork;
#[path = "lively.rs"]
mod lively;
#[path = "grass.rs"]
pub(super) mod grass;
use grass::{grass_fade_range, sow_grass};

use crate::formats::esm::{self, CELL_SIZE, LAND_GRID};
use crate::audio::Emitter;
use crate::formats::ini;
use crate::formats::nif::{self, NifSubMesh, SubMeshAnimation};
use crate::game::poise::{ARMED, Anatomy, GUARDED, Poise, RELAXED};
use crate::game::activate::{Activatable, Leaf, Reachables};
use crate::game::outline::Outline;
use crate::game::{animation, animator};
use crate::game::navigation;
use crate::game::people::{self, Crowd, Person};
use crate::game::player::Movement;
use crate::game::script::{self, Limp};
use crate::game::sky::Sky;
use crate::game::collision::CollisionWorld;
use crate::game::physics::{PhysicsWorld, Stuff};
use crate::game::terrain::HeightField;
use crate::render::particles;
use crate::render::texture::{self, PreparedTexture};
use crate::vfs::VirtualFileSystem;

use super::fixtures::{self, Fixtures};
use super::props::{self, Props};
use super::{face, rocks, trees};
use super::shaders::{self, ModelVertex};
use super::{GroupUpload, Renderer};

/// Matière retenue pour un quadrant de terrain qui n'en déclare pas : de la terre battue, ce dont
/// le Mojave est fait presque partout.
const DEFAULT_MATERIAL: u8 = 2;

/// Pourquoi un modèle est écarté de la scène.
///
/// Les maillages d'effets figuraient ici : ils sont désormais rendus (non éclairés, en mélange
/// additif quand leur `NiAlphaProperty` le demande), ce qui était la vraie correction. Les
/// écarter n'était qu'un pansement sur un pipeline qui les affichait en dômes blancs opaques.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SkipReason {
    /// Marqueur d'éditeur (sonore, de carte, de patrouille) : présent dans le plugin, jamais
    /// affiché par le jeu. Sans ce filtre, des cubes et des croix flottent en plein paysage.
    EditorMarker,
    /// Volume technique : boîte de déclenchement, collision explicite.
    TriggerVolume,
    /// Cône ou halo peint : deux triangles non éclairés, en mélange additif, sur lesquels une
    /// texture de dégradé imite la lumière d'une lampe. Voir `PAINTED_LIGHT`.
    PaintedLight,
    /// Sosie grossier d'un bâtiment que nous dessinons déjà. Voir `skip_reason`.
    Imposter,
}

/// Ce qu'un nom de fichier doit contenir pour être un cône ou un halo peint.
///
/// Le moteur de 2010 n'éclairait pas une pièce, alors ses artistes ont peint la lumière : sous
/// chaque lampe pend un plan additif portant `FXSoftGlowBeamMulti.dds`, et ce qu'il montre ne
/// dépend ni de l'heure, ni de ce qu'il y a dessous. Le cône traverse le mur sans l'éclaircir
/// d'un pixel, et reste allumé quand la lampe ne l'est pas.
///
/// Ces six racines attrapent les **6 093** plans posés dans le jeu, répartis sur cinquante
/// modèles, et rien d'autre : la géométrie qui porte les mêmes mots — `StreetLight01`,
/// `HospitalLight`, `FloodLight01`, `WoodBeam01`, `IndBeamRegMid01` — passe intacte, car c'est
/// une vraie lampe et non son halo. Le critère est le nom de fichier seul : le dossier
/// `Effects\Ambient\` mêle les cônes à la fumée, au brouillard et aux vautours, et ne peut donc
/// pas trancher.
///
/// Les retirer ne laisse pas de trou : **95 %** de ces cônes ont un vrai `LIGH` à moins de 512
/// unités, 81 % à moins de 256 — c'est le même point lumineux, décrit deux fois. Celui du perron
/// de Goodsprings a le sien, un `ExtLightWarm` de portée 238, à **39 unités** ; il éclaire
/// maintenant la porte pour de bon.
const PAINTED_LIGHT: [&str; 6] =
    ["lightbeam", "lightray", "lightcone", "glowsimp", "brightspot", "basicglow"];

/// Où brille chaque lumière à modèle, lu une fois par modèle.
pub(super) struct LampMounts<'a> {
    vfs: &'a VirtualFileSystem,
    contents: &'a esm::EsmContents,
    known: HashMap<&'a str, Option<[f32; 3]>>,
}

impl<'a> LampMounts<'a> {
    pub(super) fn new(vfs: &'a VirtualFileSystem, contents: &'a esm::EsmContents) -> Self {
        Self { vfs, contents, known: HashMap::new() }
    }

    fn place(&mut self, reference: &esm::Reference) -> [f32; 3] {
        let Some(base) = self.contents.base_objects.get(&reference.base_id) else { return reference.position };
        let vfs = self.vfs;
        let mount = *self.known.entry(&base.model).or_insert_with(|| {
            let bytes = vfs.read_mesh(&base.model).ok()?;
            nif::parse(&bytes).ok()?.light
        });
        let rotation = shaders::placement_rotation(reference.rotation);
        let placed = nif::NifTransform { rotation, translation: reference.position, scale: reference.scale };
        mount.map_or(reference.position, |mount| placed.apply_point(mount))
    }
}

/// Traduit un record `LIGH` et la référence qui le pose en lumière prête à éclairer.
///
/// Trois choses viennent d'ailleurs que du record lui-même :
///
/// - la **portée** est corrigée par le `XRDS` de la référence, qui s'y ajoute. C'est ce qui fait
///   qu'un même `Barrel02Fire512` éclaire un campement large ou un recoin selon l'endroit ;
/// - l'**intensité** est le `FNAM` du record, entre 0,8 et 4,0 dans le jeu. L'ignorer aplatit
///   toutes les lumières au même éclat, et un feu de camp brille alors autant qu'un néon ;
/// - la **phase** du vacillement est tirée de la position. Cinquante-huit `FireBrightOrange` sont
///   posés dans la Mojave ; les faire vaciller ensemble se verrait immédiatement.
///
/// Et quand la lumière a un modèle, il dit d'où elle brille (`mounts`) : 102 unités au-dessus du
/// sol pour un baril. Laissée au pied, elle serait enfermée dans la tôle.
pub(super) fn scene_light(
    light: &esm::Light,
    reference: &esm::Reference,
    mounts: &mut LampMounts,
) -> super::camera::SceneLight {
    use esm::light_flag;

    /// Amplitude du vacillement, en fraction de l'intensité nominale.
    const FLICKER_AMOUNT: f32 = 0.22;
    /// Cycles par seconde d'un vacillement rapide, puis lent.
    const FLICKER_FAST: f32 = 3.1;
    const FLICKER_SLOW: f32 = 0.8;

    let radius = (light.radius + reference.radius_delta.unwrap_or(0.0)).max(1.0);
    let (flicker, speed) = match light.flags {
        f if f & light_flag::FLICKER != 0 => (FLICKER_AMOUNT, FLICKER_FAST),
        f if f & light_flag::FLICKER_SLOW != 0 => (FLICKER_AMOUNT, FLICKER_SLOW),
        // Un pulsement est une respiration régulière, pas un crépitement : moins ample, et sur
        // une seule onde puisque l'irrégularité n'est pas recherchée.
        f if f & light_flag::PULSE != 0 => (FLICKER_AMOUNT * 0.5, 0.5),
        f if f & light_flag::PULSE_SLOW != 0 => (FLICKER_AMOUNT * 0.5, 0.2),
        _ => (0.0, 0.0),
    };

    super::camera::SceneLight {
        position: mounts.place(reference),
        radius,
        // La couleur du plugin est en espace gamma, comme celles du soleil et de l'ambiance
        // auxquelles elle s'ajoute : la linéariser saturerait chaque feu de camp d'orange pur.
        color: std::array::from_fn(|c| f32::from(light.color[c]) / 255.0 * light.fade),
        falloff: light.falloff,
        flicker,
        flicker_speed: speed,
        phase: hash_position(reference.position),
        form: reference.form_id,
    }
}

/// Le seuil d'une découpe que le fichier ne donne pas.
pub(super) const CUTOUT: f32 = 0.5;

/// Une surface que le jeu mélange alors que sa texture est pleine, à quelques trous francs près.
///
/// La citerne de Goodsprings est de celles-là : 97 % de tôle pleine, 2 % de trous. Mélangée, elle
/// n'écrit pas sa profondeur, et l'arbre mort derrière elle se dessinait par-dessus. Découpée, elle
/// donne la même image et cache ce qu'elle cache. Un décalque reste mélangé : il est posé à même un mur.
pub(super) fn as_cutout(sub: &nif::NifSubMesh, pierced: &HashSet<String>) -> bool {
    /// `Decal_Single_Pass` et `Dynamic_Decal_Single_Pass`.
    const DECAL: u32 = 1 << 26 | 1 << 27;
    let material = &sub.material;
    material.blend == nif::BlendMode::Alpha
        && material.alpha >= 1.0
        && material.alpha_threshold.is_none()
        && material.shader_flags & DECAL == 0
        && !material.unlit
        && sub.colors.iter().all(|c| c[3] >= 250)
        && material.diffuse.as_ref().is_some_and(|path| pierced.contains(path))
}

/// Décide si un modèle doit être écarté, et pourquoi. `None` = à afficher normalement.
pub(super) fn skip_reason(model_path: &str) -> Option<SkipReason> {
    let lower = nif::swaps::split(model_path).1.to_lowercase().replace('/', "\\");
    let file_name = lower.rsplit('\\').next().unwrap_or(&lower);

    if lower.contains("\\markers\\") || lower.starts_with("markers\\") || file_name.starts_with("marker") {
        return Some(SkipReason::EditorMarker);
    }
    if lower.starts_with("triggers\\") || lower.contains("\\triggers\\") {
        return Some(SkipReason::TriggerVolume);
    }
    // Le jeu double les murs, les ponts et les immeubles de Vegas d'un sosie grossier, au même endroit,
    // pour les montrer de loin quand il n'affiche plus les vrais : 210 références de la Mojave. Nous
    // dessinons les vrais à toute distance, et de près les deux se mêlaient.
    if lower.contains("\\imposter\\") {
        return Some(SkipReason::Imposter);
    }
    if PAINTED_LIGHT.iter().any(|mark| file_name.contains(mark)) {
        return Some(SkipReason::PaintedLight);
    }
    None
}

/// Le lot d'un système de particules posé dans le lieu `location`. L'effet s'éteint avec `bearer`,
/// l'objet qui le porte.
pub(super) fn particle_group(
    system: &nif::NifParticleSystem,
    simulation: particles::ParticleSystem,
    texture: std::sync::Arc<wgpu::BindGroup>,
    bearer: Option<u32>,
    visible_to: f32,
    location: u16,
) -> GroupUpload {
    let (vertices, indices) = particles::quad_mesh();
    let capacity = simulation.capacity();
    GroupUpload {
        vertices,
        indices,
        texture,
        // Les particules sont presque toujours additives ; sinon un nuage de fumée dense
        // masquerait complètement ce qu'il y a derrière.
        blend: if system.additive { nif::BlendMode::Additive } else { nif::BlendMode::Alpha },
        layer: super::Layer::Translucent,
        // Un quad orienté face caméra n'a pas d'orientation propre fiable : on désactive le
        // culling plutôt que de dépendre du sens des sommets.
        two_sided: true,
        instances: vec![shaders::identity_instance(0.0, particles::particle_flags(system)); capacity],
        instance_spheres: vec![simulation.bounds(system); capacity],
        mobile: bearer.into_iter().collect(),
        particles: Some(simulation),
        animation: SubMeshAnimation::default(),
        visible_from: 0.0,
        visible_to,
        fade_band: super::LOD_FADE_BAND,
        location,
    }
}

/// Distance par défaut à laquelle la géométrie fine cède la place aux niveaux de détail.
///
/// Le moteur d'origine tenait cinq cellules de décor fin autour du joueur, ce qu'imposait la
/// mémoire de 2008. Rien n'oblige à s'y tenir. Mesuré sur la Mojave entière, vue depuis une
/// hauteur dégagée, en 1280x720 (`--bench 200`) :
///
/// ```text
///  5 cellules   2 911 appels de dessin    ~10 ms/image
/// 12 cellules   4 756 appels de dessin    ~13 ms/image
/// 16 cellules   6 646 appels de dessin    ~17 ms/image
/// 20 cellules   8 547 appels de dessin    ~21 ms/image
/// ```
///
/// Seize cellules — 65 000 unités, soit toute la vallée de Goodsprings d'un bloc — laissent
/// encore soixante images par seconde tout en repoussant la bascule là où le brouillard commence
/// à mordre. Réglable par `--lod`.
pub const DEFAULT_LOD_DISTANCE: f32 = 16.0 * CELL_SIZE;

/// Rayon par défaut du semis d'herbe, en cellules autour du centre chargé : toute la carte.
///
/// Il valait huit, et l'herbe s'arrêtait donc à Goodsprings pour qui y commençait sa partie. Semer partout
/// ne se voit pas dans le temps d'une image : ce qui coûte est ce qu'on dessine. Réglable par `--herbe`.
pub const DEFAULT_GRASS_CELLS: i32 = 1_000;

/// Le squelette humanoïde du jeu.
///
/// Un seul fichier sert à tous les personnages : corps, tête, mains et vêtements viennent de
/// fichiers séparés qui ne se connaissent que par les noms d'os qu'ils citent, et c'est ce
/// squelette-là qui donne à ces noms une position. Les créatures ont chacune le leur, au même
/// nom, dans leur propre dossier.
pub const SKELETON_MESH: &str = r"meshes\characters\_male\skeleton.nif";

/// L'animation que joue un personnage debout qui ne fait rien.
///
/// C'est la pose dans laquelle le jeu montre l'immense majorité de ses habitants : le corps du
/// fichier, lui, est rangé bras écartés, une posture qui n'apparaît jamais en jeu et qui n'existe
/// que pour donner aux poids de la peau un repère commode.
pub const IDLE_ANIMATION: &str = r"meshes\characters\_male\locomotion\mtidle.kf";


/// Côtés, en cellules, des atlas de LOD paysager livrés par le jeu, du plus fin au plus grossier.
///
/// Les images font toutes 256x256 quelle que soit l'échelle : le niveau 4 donne donc 64 pixels
/// par cellule là où le niveau 32 n'en donne que 8. Prendre systématiquement le plus fin qui
/// existe pour une cellule vaut seize fois plus de texels que le niveau 16, pour une trentaine de
/// mégaoctets sur la carte entière — le meilleur rapport qualité/coût de tout le LOD.
const LOD_TEXTURE_LEVELS: [i32; 4] = [4, 8, 16, 32];

/// Portée maximale du plan lointain et du brouillard, en unités du jeu (une dizaine de cellules).
///
/// La Mojave complète fait plus de 500 000 unités de côté. Dimensionner le plan lointain sur
/// cette étendue ruinerait la précision du tampon de profondeur — les faces coplanaires du
/// terrain et de ses couches peintes se mettraient à clignoter — et noierait toute la scène
/// dans le gris du brouillard. On plafonne donc la portée : l'horizon très lointain disparaît,
/// mais tout ce qui est à distance de jeu reste net.
const MAX_VIEW_DISTANCE: f32 = 81_920.0;

/// Texture de sol de repli, quand une cellule ne déclare rien pour un quadrant.
///
/// Le jeu nomme la sienne dans `[Landscape] SDefaultLandDiffuseTexture` : c'est exactement la
/// question posée, autant la lui poser. Les candidats devinés ne servent plus que si le `.ini`
/// manque.
fn fallback_terrain_texture(vfs: &VirtualFileSystem, settings: &ini::Ini) -> Option<String> {
    let declared = settings
        .get("Landscape", "SDefaultLandDiffuseTexture")
        .map(|name| format!(r"textures\landscape\{}", name.to_lowercase()));

    declared
        .into_iter()
        .chain(TERRAIN_TEXTURE_CANDIDATES.iter().map(|s| s.to_string()))
        .find(|path| vfs.exists(path))
}

/// Candidats de repli quand le `.ini` du jeu est introuvable : le nom exact varie selon les
/// archives.
const TERRAIN_TEXTURE_CANDIDATES: &[&str] = &[
    "textures\\landscape\\dirt01.dds",
    "textures\\landscape\\wastelanddirt01.dds",
    "textures\\landscape\\sand01.dds",
    "textures\\landscape\\ground\\dirt01.dds",
];

/// Quoi charger. Par défaut : la Mojave entière, vue depuis Goodsprings.
#[derive(Debug, Clone)]
pub struct WorldConfig {
    /// Identifiant d'éditeur du worldspace (`WastelandNV` pour la carte principale).
    pub worldspace: String,
    /// Cellule au centre de la zone chargée.
    pub center_cell: (i32, i32),
    /// Rayon en cellules autour du centre, ou `None` pour charger le worldspace entier.
    /// Une cellule fait 4096 unités de côté.
    pub radius_cells: Option<i32>,
    pub load_terrain: bool,
    /// Inclure les références marquées « initialement désactivée » dans le plugin.
    pub include_disabled: bool,
    /// Références que la ligne de commande montrera ou cachera. Le décor que rien ne commande est
    /// fondu dans les lots fixes : sans cette liste, un `disable` n'y trouverait plus rien.
    pub switched: Vec<u32>,
    /// Distance de bascule vers les niveaux de détail, en unités du jeu.
    pub lod_distance: f32,
    /// Rayon, en cellules autour du centre, sur lequel l'herbe est semée. 0 = pas d'herbe.
    ///
    /// L'herbe est le seul décor dont le nombre d'instances soit proportionnel à la **surface**
    /// chargée : plusieurs centaines de touffes par cellule, contre quelques dizaines d'objets.
    pub grass_cells: i32,
}

impl Default for WorldConfig {
    fn default() -> Self {
        Self {
            worldspace: "WastelandNV".to_string(),
            center_cell: (-13, -1),
            // La carte entière. Le culling hiérarchique et le fondu par taille rendent la Mojave
            // complète tenable : ce qui coûte, c'est ce qu'on dessine, pas ce qu'on garde en
            // mémoire. `--radius <n>` reste là pour charger vite en développement.
            radius_cells: None,
            load_terrain: true,
            include_disabled: false,
            switched: Vec::new(),
            lod_distance: DEFAULT_LOD_DISTANCE,
            grass_cells: DEFAULT_GRASS_CELLS,
        }
    }
}

/// Bornes de visibilité des deux niveaux de détail, déduites de la distance de bascule.
///
/// Les deux se recouvrent d'une bande complète, sur laquelle le tramage du shader fait glisser
/// l'un vers l'autre. Sans ce recouvrement il resterait un intervalle où la version fine a déjà
/// commencé à s'effacer sans que la lointaine ait commencé à apparaître, et le ciel se verrait au
/// travers.
fn lod_ranges(lod_distance: f32) -> (f32, f32) {
    let half = super::LOD_FADE_BAND * 0.5;
    ((lod_distance + half).max(super::LOD_FADE_BAND), (lod_distance - half).max(0.0))
}

/// Distance à laquelle un objet cesse d'être dessiné, en fonction de sa taille.
///
/// C'est ce qui rend tenable une portée de vue de seize cellules. Le décor de la Mojave, ce sont
/// d'abord des cailloux, des buissons, des débris et des piquets de quelques dizaines d'unités :
/// les soumettre jusqu'à 65 000 unités revient à traiter des centaines de milliers d'instances
/// pour un pixel chacune. Le moteur d'origine ne les dessine pas si loin, et il publie sa règle
/// dans `Fallout_default.ini`, section `[LOD]` :
///
/// ```text
/// distance = rayon englobant x fLODBoundRadiusMult x fLODFadeOutMultObjects
///            (au minimum iFadeNodeMinNearDistance)
/// le fondu commence à fLODFadeOutPercent de cette distance
/// ```
///
/// Avec les valeurs livrées (10 et 5), un caillou de 60 unités de rayon disparaît à 3 000 unités,
/// une carcasse de voiture de 250 à 12 500. Les objets marqués « visibles de loin » dans le
/// plugin y échappent : ce sont eux qui composent les blocs de LOD, et les effacer avant que
/// ceux-ci prennent le relais creuserait un trou dans la silhouette du paysage.
#[derive(Debug, Clone, Copy)]
struct ObjectFade {
    /// Produit `fLODBoundRadiusMult x fLODFadeOutMultObjects`.
    radius_mult: f32,
    /// Plancher : en deçà, même le plus petit objet reste visible.
    minimum: f32,
    /// Fraction de la distance à laquelle le fondu commence.
    start: f32,
}

impl ObjectFade {
    fn from_settings(settings: &ini::Ini) -> Self {
        /// Le multiplicateur du préréglage « ultra » (`VeryHigh.ini`). `Fallout_default.ini` ne donne
        /// que 5 : une clôture de Goodsprings, 69 unités de rayon, s’effaçait dès 30 mètres.
        const ULTRA: f32 = 15.0;
        Self {
            radius_mult: settings.float("LOD", "fLODBoundRadiusMult", 10.0).max(0.0)
                * settings.float("LOD", "fLODFadeOutMultObjects", 5.0).max(ULTRA),
            minimum: settings.float("LOD", "iFadeNodeMinNearDistance", 500.0).max(0.0),
            start: settings.float("LOD", "fLODFadeOutPercent", 0.6).clamp(0.0, 0.95),
        }
    }

    /// Bornes de visibilité d'un objet de ce rayon : `(distance de disparition, largeur du fondu)`.
    ///
    /// `fine_until` borne le tout : au-delà, c'est de toute façon le LOD qui prend le relais, et
    /// la bande de fondu doit alors être celle du LOD pour rester complémentaire de la sienne.
    fn range(&self, radius: f32, fine_until: f32) -> (f32, f32) {
        let distance = (radius * self.radius_mult).max(self.minimum);
        if distance >= fine_until {
            return (fine_until, super::LOD_FADE_BAND);
        }
        (distance, distance * (1.0 - self.start))
    }
}

#[derive(Debug, Default, Clone)]
pub struct WorldStats {
    pub references_in_region: usize,
    pub references_placed: usize,
    pub references_without_model: usize,
    /// Marqueurs d'éditeur et volumes techniques écartés (cf. `skip_reason`).
    pub references_markers: usize,
    /// Cônes et halos peints écartés au profit des vraies lumières (cf. `PAINTED_LIGHT`).
    pub references_painted_lights: usize,
    /// Objets du décor dotés d'une coque de collision.
    pub solid_bodies: usize,
    pub unique_models: usize,
    pub models_loaded: usize,
    pub models_missing: usize,
    pub submeshes: usize,
    /// Sous-maillages écartés faute de texture diffuse résolue.
    pub submeshes_untextured: usize,
    /// Sous-maillages écartés parce qu'ils ne montrent que de la chair de démembrement.
    pub submeshes_gore: usize,
    /// Sous-maillages ramenés à l'opaque parce que leur texture n'a aucune transparence.
    pub submeshes_forced_opaque: usize,
    /// Personnages et créatures placés dans la zone.
    pub actors_placed: usize,
    /// Références d'acteur dont aucun maillage n'a pu être tiré.
    pub actors_without_body: usize,
    /// Sous-maillages animés par un contrôleur (défilement d'UV, fondu d'opacité).
    pub submeshes_animated: usize,
    /// Systèmes de particules simulés dans la zone.
    pub particle_systems: usize,
    /// Systèmes reconnus mais écartés faute de texture.
    pub particle_systems_untextured: usize,
    /// Somme des capacités des systèmes : le nombre de particules simultanées au maximum.
    pub particles_max: usize,
    pub textures_unique: usize,
    pub textures_missing: usize,
    pub terrain_cells: usize,
    /// Couches de sol peintes réellement dessinées (routes, gravier, transitions).
    pub terrain_layers: usize,
    /// Couches dont la texture n'a pas pu être résolue.
    pub terrain_layers_missing: usize,
    /// Cellules dotées d'une version décimée pour le lointain.
    pub terrain_lod_cells: usize,
    /// Blocs de LOD d'objets chargés (bâtiments lointains).
    pub object_lod_blocks: usize,
    /// Touffes d'herbe semées sur le relief.
    pub grass_clumps: usize,
    /// Lumières locales posées dans la zone (`LIGH`).
    pub lights: usize,
    /// Cellules dont la nappe d'eau a été posée.
    pub water_cells: usize,
    /// Sous-maillages qui ploient sous le vent (herbe et feuillage).
    pub swaying_submeshes: usize,
    pub triangles: usize,
}

pub struct Rig {
    /// Le squelette des humanoïdes, et non celui d'une créature : c'est lui seul qui a des
    /// démarches par morphologie et une tête qui suit le joueur du regard.
    pub human: bool,
    /// Le dossier de ses séquences, où se lisent aussi ses gestes d'attaque.
    pub folder: String,
    pub skeleton: nif::Skeleton,
    pub idle: nif::Animation,
    /// Les déplacements mains vides : repos, pivots, pas et course dans les quatre directions,
    /// par morphologie. Voir [`animator`].
    pub moves: animator::Moves,
    /// S'asseoir, rester assis, se lever : vide pour une créature.
    pub sits: animator::Sits,
    /// La place qu'il prend : voir [`people::bulk`].
    pub bulk: people::bulk::Bulk,
    /// Comment ce corps tombe : voir [`crate::game::ragdoll`]. Vide pour trois créatures du jeu.
    pub ragdoll: nif::ragdoll::Ragdoll,
    /// La pose de repos en coordonnées monde, calculée une fois. Elle est relue à chaque coiffure
    /// de chaque habitant et de chaque image : la recalculer y ferait soixante-six compositions
    /// de matrices et une allocation pour rien.
    rest: Vec<nif::NifTransform>,
    /// L'os de la tête et tout ce qui pend dessous — la nuque du crâne, les mèches. Ce sont les os
    /// que le regard entraîne, et ils sont recensés une fois pour ne pas reparcourir le squelette
    /// à chaque habitant et à chaque image.
    head: Vec<usize>,
    /// Le cou et tout ce qu'il porte, tête comprise : il prend sa part du regard.
    neck: Vec<usize>,
    /// Les os que les animations améliorées corrigent. `None` : il ne marche pas sur deux jambes.
    pub(crate) anatomy: Option<Anatomy>,
}

fn bulk_of(skeleton: &[u8]) -> people::bulk::Bulk {
    nif::body_box(skeleton).map(people::bulk::Bulk::of_box).unwrap_or_default()
}

/// Les os d'un corps debout, relevés dans sa pose de repos.
fn anatomy_of(skeleton: &nif::Skeleton, idle: &nif::Animation) -> Option<Anatomy> {
    Anatomy::new(skeleton, &skeleton.to_world(&animation::local_pose(skeleton, idle, idle.start)))
}

/// Où regarde un habitant, d'une image à l'autre.
#[derive(Debug, Clone, Copy, Default)]
struct Gaze {
    /// Ce que sa tête a tourné et levé, en radians. `None` : il entre en scène, et prend d'emblée
    /// la direction qu'il aurait eue.
    at: Option<[f32; 2]>,
    /// Il suit le joueur des yeux.
    following: bool,
}

impl Gaze {
    /// Ce qu'un cou permet, en radians.
    const LIMIT: f32 = 1.05;

    /// D'où un habitant remarque le joueur, en unités : environ huit mètres. Suivre des yeux
    /// quelqu'un à trente mètres faisait d'une salle de casino une assemblée de tournesols.
    const NOTICE: f32 = 560.0;

    /// Avance vers la direction `(lacet, tangage)` de ce qu'il pourrait regarder, à cette distance.
    /// `held` : une conversation ou un script l'y tiennent.
    ///
    /// Passé l'épaule, il lâche. La tête était bornée à soixante degrés et y restait : quand le
    /// joueur passait derrière, elle claquait d'une épaule à l'autre en une image.
    fn follow(&mut self, turn: f32, pitch: f32, far: f32, held: bool, dt: f32) -> [f32; 2] {
        // Un peu plus de champ pour lâcher que pour prendre : il n'hésite pas à la frontière.
        let slack = if self.following { 1.2 } else { 1.0 };
        self.following = turn.abs() < 1.45 * slack && (held || far < Self::NOTICE * slack);
        let goal = match self.following {
            true => [
                turn.clamp(-Self::LIMIT, Self::LIMIT),
                pitch.clamp(-Self::LIMIT * 0.5, Self::LIMIT * 0.5),
            ],
            false => [0.0; 2],
        };
        let from = self.at.unwrap_or(goal);
        // Vif au départ, puis amorti ; jamais plus de cent soixante-dix degrés par seconde.
        let at = std::array::from_fn(|i| {
            from[i] + ((goal[i] - from[i]) * (1.0 - (-6.0 * dt).exp())).clamp(-3.0 * dt, 3.0 * dt)
        });
        self.at = Some(at);
        at
    }
}

/// Les squelettes d'une scène : celui des humanoïdes, au rang 0, puis un par sorte de créature.
#[derive(Clone)]
pub struct Rigs {
    pub list: Vec<Arc<Rig>>,
    /// Le squelette de chaque pièce de créature, par chemin de modèle ; `None` quand il n'a pas
    /// pu être lu. Un modèle absent d'ici est porté par un humanoïde.
    of_model: HashMap<String, Option<usize>>,
    /// Le rang de chaque squelette de créature déjà lu, par chemin.
    by_skeleton: HashMap<String, Option<usize>>,
}

impl Rigs {
    /// Le squelette des humanoïdes, et ceux des créatures dont `skeletons` donne les pièces.
    pub(super) fn load(human: Arc<Rig>, vfs: &VirtualFileSystem, skeletons: &HashMap<String, String>) -> Rigs {
        let started = std::time::Instant::now();
        let mut list = vec![human];
        let mut by_skeleton: HashMap<String, Option<usize>> = HashMap::new();
        let mut of_model = HashMap::new();
        for (model, skeleton) in skeletons {
            let rank = *by_skeleton.entry(skeleton.to_lowercase()).or_insert_with(|| {
                Rig::creature(vfs, skeleton).map(|rig| {
                    list.push(Arc::new(rig));
                    list.len() - 1
                })
            });
            of_model.insert(model.clone(), rank);
        }
        if list.len() > 1 {
            println!(
                "[World] {} squelette(s) de créature lu(s) en {:.0?}, pour {} pièce(s) de corps.",
                list.len() - 1,
                started.elapsed(),
                of_model.len()
            );
        }
        Rigs { list, of_model, by_skeleton }
    }

    /// Le rang du squelette qui porte ce modèle, ou `None` pour une créature sans squelette lisible.
    pub fn rank_of(&self, model: &str) -> Option<usize> {
        self.of_model.get(model).copied().unwrap_or(Some(0))
    }

    /// Le squelette qui porte ce modèle.
    pub fn for_model(&self, model: &str) -> Option<&Arc<Rig>> {
        self.rank_of(model).map(|rank| &self.list[rank])
    }

    pub fn human(&self) -> &Arc<Rig> {
        &self.list[0]
    }
}

impl Rig {
    /// Lit le squelette et l'animation de repos. Renvoie `None` si l'un des deux manque : mieux
    /// vaut des personnages en croix que des personnages disloqués.
    pub fn load(vfs: &VirtualFileSystem) -> Option<Rig> {
        let bones = vfs.read(SKELETON_MESH).ok()?;
        let skeleton = nif::parse_skeleton(&bones)
            .inspect_err(|e| eprintln!("[World] Squelette illisible : {e}"))
            .ok()?;
        let keys = vfs.read(IDLE_ANIMATION).ok()?;
        let idle = nif::parse_animation(&keys)
            .inspect_err(|e| eprintln!("[World] Animation de repos illisible : {e}"))
            .ok()?;
        let head = skeleton.descendants(HEAD_BONE);
        let neck = skeleton.descendants(NECK_BONE);

        // Le pas se lit sur la séquence, il ne se choisit pas : c'est ce qui garantit que les
        // pieds ne patinent pas. Un homme couvre 102 unités par cycle de 1,2 s, soit 85 u/s.
        let moves = animator::Moves::load(vfs, &skeleton);
        eprintln!(
            "[World] {} séquences de déplacement lues, et {} arme en main ; marche à {:.0} u/s, course à {:.0} u/s.",
            moves.len(),
            moves.armed_len(),
            moves.walking_pace(animator::Build::Male),
            moves.get(animator::Build::Male, animator::Group::FastForward).map_or(0.0, |c| c.pace),
        );
        if moves.walking_pace(animator::Build::Male) <= 0.0 {
            eprintln!("[World] Cycle de marche introuvable : les habitants tiendront leur marque.");
        }

        let sits = animator::Sits::load(vfs, &skeleton);
        if sits.len() < people::SeatKind::ALL.len() {
            eprintln!("[World] {} sorte(s) de place sur {} ont leurs séquences d'assise.", sits.len(), people::SeatKind::ALL.len());
        }
        let ragdoll = ragdoll_of(&bones, SKELETON_MESH);
        Some(Rig {
            human: true,
            bulk: bulk_of(&bones),
            ragdoll,
            folder: animator::ACTIONS.to_string(),
            rest: skeleton.rest_pose(),
            head,
            neck,
            anatomy: anatomy_of(&skeleton, &idle),
            skeleton,
            idle,
            moves,
            sits,
        })
    }

    /// Le squelette des bras en vue subjective (`_1stperson\skeleton.nif`) et ses séquences.
    /// Il a ses propres os — les mêmes noms jusqu'aux doigts, plus `Camera1st`, l'œil — et sa
    /// pose de repos est celle des poings levés (`h2haim.kf`). `None` si l'un des deux manque.
    pub fn first_person(vfs: &VirtualFileSystem) -> Option<Rig> {
        let bones = vfs.read(&format!(r"{}\skeleton.nif", animator::FIRST_PERSON)).ok()?;
        let skeleton = nif::parse_skeleton(&bones)
            .inspect_err(|e| eprintln!("[Joueur] Squelette de la vue subjective illisible : {e}"))
            .ok()?;
        let idle = animator::read_clip(vfs, &skeleton, &format!(r"{}\h2haim.kf", animator::FIRST_PERSON))?.animation;
        let moves = animator::Moves::load_first_person(vfs, &skeleton);
        let head = skeleton.descendants(HEAD_BONE);
        Some(Rig {
            human: false,
            bulk: Default::default(),
            ragdoll: Default::default(),
            folder: animator::FIRST_PERSON.to_string(),
            rest: skeleton.rest_pose(),
            head,
            neck: Vec::new(),
            anatomy: None,
            skeleton,
            idle,
            moves,
            sits: Default::default(),
        })
    }

    /// Le squelette d'une créature (`CREA` `MODL`, chemin depuis `Meshes\`), et ses séquences,
    /// rangées à côté de lui. `None` si le squelette ou la séquence de repos manque.
    pub fn creature(vfs: &VirtualFileSystem, skeleton_path: &str) -> Option<Rig> {
        let bones = vfs.read_mesh(skeleton_path).ok()?;
        let skeleton = nif::parse_skeleton(&bones)
            .inspect_err(|e| eprintln!("[World] Squelette de créature illisible ({skeleton_path}) : {e}"))
            .ok()?;
        let folder = match skeleton_path.rfind(['\\', '/']) {
            Some(end) => format!(r"meshes\{}", &skeleton_path[..end]),
            None => "meshes".to_string(),
        };
        let moves = animator::Moves::load_creature(vfs, &skeleton, &folder);
        let Some(idle) = moves.get(animator::Build::Male, animator::Group::Idle).map(|c| c.animation.clone()) else {
            eprintln!("[World] Créature sans séquence de repos : {folder}");
            return None;
        };
        let head = skeleton.descendants(HEAD_BONE);
        let ragdoll = ragdoll_of(&bones, skeleton_path);
        Some(Rig {
            human: false,
            bulk: bulk_of(&bones),
            ragdoll,
            folder,
            rest: skeleton.rest_pose(),
            head,
            neck: Vec::new(),
            anatomy: anatomy_of(&skeleton, &idle),
            skeleton,
            idle,
            moves,
            sits: Default::default(),
        })
    }

    /// L'allure de marche, en unités par seconde, ou 0 si aucun cycle n'a été lu.
    pub fn pace(&self) -> f32 {
        let (male, female) =
            (self.moves.walking_pace(animator::Build::Male), self.moves.walking_pace(animator::Build::Female));
        match (male > 0.0, female > 0.0) {
            (true, true) => (male + female) / 2.0,
            _ => male.max(female),
        }
    }

    /// Met les formes habillées d'un modèle dans la pose de l'animation, et dit combien l'ont été.
    ///
    /// Une pièce rigide ne suit le corps que si quelqu'un la porte (`worn`) : le chargement passe
    /// par ici tous les modèles de la zone, et un rocher n'a rien à faire sur une tête.
    ///
    /// La déformation est appliquée aux sommets eux-mêmes, une fois pour toutes au chargement :
    /// un figurant immobile n'a aucune raison d'être recalculé à chaque image, et la Mojave en
    /// compte plusieurs milliers.
    pub fn pose(&self, model: &mut nif::NifModel, time: f32, worn: bool) -> usize {
        // Cette routine reçoit aussi les murs et les meubles de la zone.
        // Un chapeau rigide, lui, suit la tête même sans poids de peau.
        if !worn && model.submeshes.iter().all(|s| s.skin.is_none()) {
            return 0;
        }
        let world = self.skeleton.to_world(&animation::local_pose(&self.skeleton, &self.idle, time));
        let (mut positions, mut normals) = (Vec::new(), Vec::new());
        let mut posed = 0;
        let carried = self.carry(model.carrier.as_deref()).filter(|_| worn).map(|hold| {
            let frame = self.frame(&world, &hold);
            self.lean(model).map_or(frame, |lean| nif::NifTransform::combine(&frame, &lean))
        });

        for sub in model.submeshes.iter_mut() {
            if sub.animation.fabric.is_some() {
                continue;
            }
            let Some(skin) = &sub.skin else {
                if let Some(frame) = carried {
                    sub.positions.iter_mut().for_each(|p| *p = frame.apply_point(*p));
                    sub.normals.iter_mut().for_each(|n| *n = frame.apply_normal(*n));
                    posed += 1;
                }
                continue;
            };
            let palette = animation::palette(skin, &self.skeleton, &world);
            animation::deform(
                &sub.positions,
                &sub.normals,
                skin,
                &palette,
                &mut positions,
                &mut normals,
            );
            std::mem::swap(&mut sub.positions, &mut positions);
            if !normals.is_empty() {
                std::mem::swap(&mut sub.normals, &mut normals);
            }
            posed += 1;
        }
        posed
    }

    /// Ce qui porte une pièce que rien n'habille : l'os que nomme son fichier (`carrier`), et la
    /// tête pour tout le reste.
    ///
    /// Relevé sur les 510 vêtements du plugin : 78 n'ont pas de peau, quatre Pip-Boy et des
    /// chapeaux, casques, masques et lunettes. Une vingtaine de ces derniers — chapeaux de cow-boy,
    /// casques de la RNC, bérets — ne nomment aucun os, mais sont rangés comme les autres, debout
    /// autour de l'origine à la manière d'une coiffure.
    fn carry(&self, carrier: Option<&str>) -> Option<Hold> {
        match carrier {
            Some(bone) if !bone.eq_ignore_ascii_case(HEAD_BONE) => self.skeleton.find(bone).map(Hold::Rigid),
            _ if self.human => self.skeleton.find(HEAD_BONE).map(Hold::Bone),
            Some(bone) => self.skeleton.find(bone).map(Hold::Rigid),
            None => None,
        }
    }

    /// Ce qui oriente la pièce rigide d'une créature dans le repère de son os : la racine de son fichier.
    ///
    /// Les 58 pièces de ce genre s'y rangent toutes ainsi. Le dôme des protectrons, le chapeau de Primm
    /// Slim et les yeux des chiens y ont leur quart de tour ; les autres, une racine sans rotation.
    fn lean(&self, model: &nif::NifModel) -> Option<nif::NifTransform> {
        model.root.filter(|_| !self.human && model.carrier.is_some())
    }

    /// Le repère où poser une pièce tenue en bloc, la pose du squelette étant résolue dans `world`.
    pub(super) fn frame(&self, world: &[nif::NifTransform], hold: &Hold) -> nif::NifTransform {
        match *hold {
            Hold::Rigid(bone) => world[bone],
            Hold::Bone(bone) => self.attachment(world, bone),
            Hold::Skin(_) | Hold::Cut(..) => nif::NifTransform::identity(),
        }
    }

    /// Pose un maillage **rigide** sur un os, et dit combien de formes ont bougé.
    ///
    /// Une coiffure n'est pas habillée : ses sommets sont rangés autour de l'origine, à l'échelle
    /// d'un crâne, et c'est le moteur qui les accroche au nœud de la tête. La conséquence de ne pas
    /// le faire est visible de loin — un tas de cheveux entre les pieds du personnage, et un crâne
    /// nu au-dessus.
    ///
    /// Attention au repère : un os du squelette suit la convention Biped et pointe selon son axe
    /// **X**, si bien que celui de la tête a son X vers le ciel et son Z vers l'arrière. Une
    /// coiffure, elle, est rangée droite, l'axe Z vers le haut. Ce n'est donc pas le repère de l'os
    /// qu'il faut appliquer mais le **déplacement** qu'il a subi depuis le repos — ce qui, au
    /// repos justement, se réduit à poser la coiffure à la hauteur du crâne sans la tourner.
    pub fn attach(&self, model: &mut nif::NifModel, bone: &str, time: f32) -> usize {
        let Some(number) = self.skeleton.find(bone) else { return 0 };
        let world = self.skeleton.to_world(&animation::local_pose(&self.skeleton, &self.idle, time));
        let attachment = self.attachment(&world, number);

        for sub in model.submeshes.iter_mut() {
            for position in sub.positions.iter_mut() {
                *position = attachment.apply_point(*position);
            }
            for normal in sub.normals.iter_mut() {
                *normal = attachment.apply_normal(*normal);
            }
        }
        model.submeshes.len()
    }

    /// Le repère dans lequel poser un maillage rigide accroché à l'os `bone`, la pose du squelette
    /// étant déjà résolue en coordonnées monde dans `world`.
    ///
    /// Ce n'est pas le repère de l'os : c'est le **déplacement** qu'il a subi depuis le repos,
    /// composé avec sa position de repos. Voir `attach` pour la raison.
    fn attachment(&self, world: &[nif::NifTransform], bone: usize) -> nif::NifTransform {
        let rest = self.rest[bone];
        let moved = nif::NifTransform::combine(&world[bone], &rest.inverse());
        nif::NifTransform::combine(
            &moved,
            &nif::NifTransform { translation: rest.translation, ..nif::NifTransform::identity() },
        )
    }
}

/// L'os auquel s'accroche tout ce qui se porte sur la tête.
pub(crate) const HEAD_BONE: &str = "Bip01 Head";
const NECK_BONE: &str = "Bip01 Neck";

/// Comment un os tire un morceau de corps.
#[derive(Clone)]
pub(super) enum Hold {
    /// Sommet par sommet, chacun réparti entre quatre os : le corps et les vêtements.
    Skin(nif::SkinBinding),
    /// En bloc, sur un seul os : la chevelure, rangée droite autour de l'origine.
    Bone(usize),
    /// En bloc, dans le repère même de l'os : une arme, modelée dans celui du nœud `Weapon` que
    /// le squelette porte au creux de la main droite.
    Rigid(usize),
    /// Comme [`Hold::Skin`], sur un corps à qui il manque un membre : le rang de chaque os dans la
    /// pose, étendue d'un squelette par morceau. Voir [`maim`].
    Cut(nif::SkinBinding, Vec<usize>),
}

/// La géométrie de repos d'une forme animable, mise de côté avant que la pose du chargement ne
/// l'écrase.
///
/// Les sommets d'un maillage habillé sont rangés bras écartés, et c'est *cette* posture-là que les
/// matrices de la peau savent défaire. Une fois le corps mis dans la pose de repos, ils ne le
/// savent plus : rejouer la déformation sur un maillage déjà déformé le disloquerait. La scène
/// animée a donc besoin de l'original, pas de ce qui est parti au GPU.
pub(super) struct RestShape {
    morphs: Option<face::motion::Shapes>,
    /// Rang du sous-maillage dans le modèle, d'où viennent matériau, indices et coordonnées.
    pub(super) sub: usize,
    pub(super) positions: Vec<[f32; 3]>,
    pub(super) normals: Vec<[f32; 3]>,
    pub(super) hold: Hold,
    /// La partie du corps que couvre chaque triangle, et si la forme n'est que la chair d'une coupe.
    sections: Vec<u16>,
    cap: bool,
}

/// Met de côté les formes animables d'un modèle, dans leur posture d'origine.
///
/// À appeler **avant** de le mettre en pose : c'est cette posture-là, et elle seule, que les
/// matrices de la peau savent défaire. `on_head` désigne une coiffure, qui suit l'os de la tête
/// en bloc au lieu d'être habillée sommet par sommet.
pub(super) fn rest_shapes(rig: &Rig, model: &nif::NifModel, on_head: bool, worn: bool) -> Vec<RestShape> {
    let mut rest = all_shapes(rig, model, on_head, worn);
    rest.retain(|shape| !shape.cap);
    rest
}

/// Les mêmes, avec la chair que découvre un membre arraché.
fn all_shapes(rig: &Rig, model: &nif::NifModel, on_head: bool, worn: bool) -> Vec<RestShape> {
    let mut rest = Vec::new();
    for (number, sub) in model.submeshes.iter().enumerate() {
        let hold = match (on_head, &sub.skin) {
            // Ce que le chargement a voulu cacher se dit de la même façon, mais n'a pas de sections.
            _ if sub.dismember_cap && (on_head || sub.sections.is_empty()) => None,
            (true, _) => rig.skeleton.find(HEAD_BONE).map(Hold::Bone),
            (false, Some(skin)) => Some(Hold::Skin(skin.clone())),
            (false, None) => rig.carry(model.carrier.as_deref()).filter(|_| worn),
        };
        let Some(hold) = hold else { continue };
        let (mut positions, mut normals) = (sub.positions.clone(), normals_or_computed(sub));
        if let Some(lean) = rig.lean(model).filter(|_| sub.skin.is_none() && !on_head) {
            positions.iter_mut().for_each(|p| *p = lean.apply_point(*p));
            normals.iter_mut().for_each(|n| *n = lean.apply_normal(*n));
        }
        rest.push(RestShape {
            morphs: None,
            sub: number,
            positions,
            normals,
            hold,
            sections: sub.sections.clone(),
            cap: sub.dismember_cap,
        });
    }
    rest
}

/// Seuls les habitants en scène animent leur visage. Le mannequin du
/// Reflectron et l'avatar gardent la même préparation qu'auparavant.
pub(super) fn living_shapes(
    rig: &Rig, model: &nif::NifModel, on_head: bool, worn: bool, library: &face::motion::Library, path: &str,
) -> Vec<RestShape> {
    let mut rest = all_shapes(rig, model, on_head, worn);
    for shape in &mut rest {
        shape.morphs = library.get(path, shape.sub);
    }
    rest
}

/// Un morceau de corps prêt à être déformé : sa géométrie de repos et son matériau.
pub(super) struct Part {
    /// Rang dans [`Rigs::list`] du squelette qui le porte.
    pub(super) rig: usize,
    pub(super) positions: Vec<[f32; 3]>,
    pub(super) normals: Vec<[f32; 3]>,
    /// Sommets complets au repos. La déformation n'en réécrit que position et normale — l'UV et
    /// la couleur par sommet ne bougent pas, et les recopier à chaque image serait du gâchis.
    pub(super) vertices: Vec<ModelVertex>,
    pub(super) indices: Vec<u32>,
    pub(super) hold: Hold,
    pub(super) texture: Arc<wgpu::BindGroup>,
    pub(super) two_sided: bool,
    pub(super) alpha_threshold: f32,
    pub(super) flags: u32,
    /// Une peau que montre un vêtement partagé : elle prend la teinte de qui le porte.
    pub(super) bare: bool,
    pub(super) opacity: u8,
    pub(super) emissive: f32,
    /// Voir [`RestShape`].
    pub(super) sections: Vec<u16>,
    pub(super) cap: bool,
}

/// Ce qu'un morceau de corps change quand la finesse des modèles change : sa géométrie, et
/// rien de son matériau.
pub(super) struct Shape {
    /// Rang du sous-maillage dans son modèle.
    sub: usize,
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    vertices: Vec<ModelVertex>,
    indices: Vec<u32>,
    hold: Hold,
    morphs: Option<face::motion::Shapes>,
    sections: Vec<u16>,
}

impl Shape {
    /// `sub` est la forme posée, `rest` la même dans sa posture d'origine.
    pub(super) fn new(sub: &NifSubMesh, rest: RestShape) -> Self {
        Self {
            sub: rest.sub,
            positions: rest.positions,
            normals: rest.normals,
            vertices: build_vertices_swaying(sub, Sway::None),
            indices: sub.indices.clone(),
            hold: rest.hold,
            morphs: rest.morphs,
            sections: rest.sections,
        }
    }
}

/// Une tenue : les morceaux qui la composent, et de quoi la borner.
struct Outfit {
    /// Rang dans [`Rigs::list`] de son squelette.
    rig: usize,
    /// Rangs dans `Cast::parts`. Plusieurs tenues partagent les mêmes morceaux — deux gardes en
    /// uniforme portent le même manteau —, donc rien n'est dupliqué ici.
    parts: Vec<usize>,
    /// La chair de ses coupes, qui ne se montre que sur un corps entamé.
    caps: Vec<usize>,
    /// Sphère englobante dans le repère du modèle, élargie de ce que l'animation fait bouger.
    center: [f32; 3],
    radius: f32,
    /// Distance de disparition et largeur du fondu, reprises de la règle du jeu sur la taille des
    /// objets. Elles sont celles de la statue, pour que l'entrée en scène ne se voie pas.
    fade_to: f32,
    fade_band: f32,
}

/// Le petit théâtre des habitants proches : ce qu'il faut pour qu'ils respirent.
///
/// Ceux qui sont sur scène ont chacun leur géométrie, redéformée et téléversée à chaque image ;
/// leur statue instanciée, celle que le chargement a posée, est escamotée le temps qu'ils y
/// restent. Les autres — la quasi-totalité de la Mojave — n'en savent rien et ne coûtent rien.
pub struct Cast {
    /// Partagé avec les cellules closes : chacune a sa propre scène, mais un seul squelette.
    rig: Arc<Rig>,
    /// Le même, et ceux des créatures de la scène.
    rigs: Rigs,
    /// La distribution est à refaire : un habitant a disparu, est revenu, ou est mort.
    dirty: bool,
    /// Les pas entendus depuis la dernière relève : où, et lequel. Voir [`Cast::take_footfalls`].
    footfalls: Vec<([f32; 3], animator::Footfall)>,
    /// [`Cast::sync`] est déjà passé une fois.
    synced: bool,
    /// À qui le tour, parmi les habitants trop loin pour être suivis à chaque image.
    round: usize,
    /// Une entrée par référence, même quand deux habitants portent le même modèle.
    complexions: Vec<super::skin::Complexion>,
    /// Tous les morceaux de corps rencontrés, sans doublon.
    pub(super) parts: Vec<Part>,
    /// D'où viennent les morceaux lus au chargement : rang du modèle dans son lieu, sous-maillage,
    /// et rang dans `parts`.
    origins: Vec<(usize, usize, usize)>,
    faces: face::motion::Stage,
    /// Manteaux, robes et cheveux, que les animations améliorées laissent flotter.
    pub(super) drapery: super::cloth::Drapery,
    /// Les morceaux déjà retaillés pour un corps entamé, et ce qui vient d'être arraché.
    slices: HashMap<maim::Slice, Option<usize>>,
    tears: Vec<maim::Tear>,
    outfits: Vec<Outfit>,
    /// Les modèles de chaque tenue, et les morceaux de chaque modèle, pour en coudre d'autres.
    wardrobe: Vec<Vec<String>>,
    by_model: HashMap<String, Vec<usize>>,
    crowd: Crowd,
    /// Premier numéro de corps réservé aux habitants : celui d'un habitant est ce nombre plus son
    /// rang. Les corps rigides de la physique occupent les numéros d'avant.
    handle_base: u32,
    /// Combien de gens cette scène peut compter, venus d'ailleurs compris : voir [`GUESTS`].
    capacity: usize,
    /// Ce que chaque emplacement de rendu porte : `(rang en scène, morceau)`.
    ///
    /// Le rang, et non le numéro de l'habitant : c'est lui qui indexe les poses de l'image, et
    /// une pose se calcule par habitant quand une déformation se fait par morceau.
    filled: Vec<Option<(usize, usize)>>,
    /// Les habitants à qui on a réellement retiré leur statue, pour la leur rendre.
    hidden: Vec<usize>,
    /// Un tampon de déformation par emplacement.
    ///
    /// Un par emplacement et non un seul réutilisé : les morceaux se déforment en parallèle, ce
    /// qui est le seul moyen de ne pas payer sur le fil du rendu les trente mille sommets d'une
    /// douzaine d'habitants. Ils gardent leur capacité d'une image à l'autre.
    skinned: Vec<Vec<ModelVertex>>,
    /// Ce qui luit sur chaque habitant, et l'emplacement de chaque voile : qui, et lequel des siens.
    auras: HashMap<usize, Vec<auras::Veil>>,
    veiled: Vec<Option<(usize, usize)>>,
    /// Sphère englobante monde de chaque habitant en scène, par rang.
    spheres: Vec<([f32; 3], f32)>,
    /// Position de la tête dans le monde, relevée sur la pose déjà calculée.
    heads: Vec<(u32, [f32; 3])>,
    /// Et vers où elle est tournée, au sol.
    facings: Vec<(u32, [f32; 2])>,
    /// Les armes déjà lues, par rang de squelette et par arme.
    arsenal: HashMap<(usize, u32), Arc<arsenal::Kit>>,
    /// Ce que tiennent ceux qui se battent, par numéro d'habitant.
    drawn: HashMap<usize, arsenal::Drawn>,
    /// Leurs gestes, et l'objet que certains mettent en main.
    repertoire: acting::Repertoire,
    /// Ses morts.
    morgue: corpse::Morgue,
    /// La bouche de leur arme dans le monde, par référence, relevée avec les poses.
    muzzles: Vec<(u32, [f32; 3])>,
    /// Où l'on a le droit de marcher.
    navigation: Arc<navigation::Navigation>,
    /// Ce que joue chaque habitant, par numéro d'habitant, et son cap à l'image précédente :
    /// c'est la différence de cap qui dit s'il pivote sur place.
    animators: Vec<(animator::Animator, f32)>,
    /// Le regard de chacun, et le temps que l'image en cours lui donne pour bouger.
    gazes: Vec<Gaze>,
    /// Ses yeux, que les animations améliorées font vivre.
    sights: Vec<face::look::Sight>,
    /// Celui à qui le joueur parle.
    partner: Option<u32>,
    /// Ce que chacun ajoute de lui-même à ses séquences, si l'option le demande.
    pub(super) poises: Vec<Poise>,
    pub(super) lively: bool,
    tuning: crate::game::poise::Tuning,
    elapsed: f32,
    /// Rang, parmi tous les emplacements du renderer, du premier qui revient à cette scène.
    ///
    /// Le dehors et chaque cellule close ont leurs emplacements à eux, réservés à la suite les
    /// uns des autres : partager les mêmes obligerait à tout réinstaller à chaque porte franchie.
    slot_base: usize,
}

/// La morphologie dont un habitant prend les pas. Les enfants ont aussi les leurs
/// (`locomotion\child`), mais rien ne les distingue encore ici : l'échelle des références ne dit
/// pas leur taille, c'est leur race qui la porte.
fn build_of(who: &people::Person) -> animator::Build {
    match who.female {
        true => animator::Build::Female,
        false => animator::Build::Male,
    }
}

/// Le temps de quitter la pose debout pour celle de la séquence d'entrée, en secondes.
/// Jusqu'où l'on entend le pas d'un habitant : 1 500 unités, une vingtaine de mètres. Le son
/// s'atténue de toute façon avec la distance ; la borne évite seulement de lancer des voix qu'on
/// n'entendrait pas.
const HEARING: f32 = 1500.0;

const SETTLE_FADE: f32 = 0.25;

/// Les places où s'asseoir que portent ces références : chaises, banquettes, tabourets.
///
/// Elles viennent des repères (`BSFurnitureMarker`) du modèle de chaque meuble, posés à la place
/// de la référence. Un repère regarde vers le siège : son cap est en millièmes de radian — 1 571
/// pour le bout gauche d'une banquette, qui regarde vers la droite.
pub(super) fn seats_of<'a>(
    vfs: &VirtualFileSystem,
    contents: &esm::EsmContents,
    references: impl IntoIterator<Item = &'a esm::Reference>,
) -> Vec<people::Seat> {
    let mut spots: HashMap<String, Vec<nif::FurnitureSpot>> = HashMap::new();
    let mut seats = Vec::new();
    for reference in references {
        let Some(base) = contents.base_objects.get(&reference.base_id) else { continue };
        if &base.kind != b"FURN" || reference.initially_disabled {
            continue;
        }
        let list = spots.entry(base.model.to_lowercase()).or_insert_with(|| {
            vfs.read_mesh(&base.model).map(|bytes| nif::furniture_spots(&bytes)).unwrap_or_default()
        });
        let matrix =
            shaders::create_instance_raw(reference.position, reference.rotation, reference.scale, 0.0, 0).model_matrix;
        for spot in list.iter() {
            let Some(kind) = people::SeatKind::of_marker(spot.refs[0]) else { continue };
            let entry = transform_point(&matrix, spot.offset);
            let (sin, cos) = spot.heading.sin_cos();
            let ahead = transform_point(&matrix, [spot.offset[0] + sin, spot.offset[1] + cos, spot.offset[2]]);
            seats.push(people::Seat {
                furniture: reference.form_id,
                entry,
                yaw: (ahead[0] - entry[0]).atan2(ahead[1] - entry[1]),
                kind,
                taken: false,
            });
        }
    }
    seats
}

/// La poupée de chiffon d'un squelette, vide s'il n'en a pas de lisible.
fn ragdoll_of(bytes: &[u8], path: &str) -> nif::ragdoll::Ragdoll {
    nif::ragdoll::Ragdoll::read(bytes)
        .inspect_err(|e| eprintln!("[World] Poupée de chiffon illisible ({path}) : {e}"))
        .unwrap_or_default()
}

/// Combien de temps met un mort pour s'effondrer, en secondes.
const FALL: f32 = 0.6;

/// Ce qu'un mort a fait de sa chute, de 0 (debout) à 1 (au sol).
fn fallen(presence: people::Presence) -> Option<f32> {
    match presence {
        people::Presence::Fallen(since) => Some((since / FALL).clamp(0.0, 1.0)),
        _ => None,
    }
}

/// Couche un corps sur le flanc : une rotation d'un quart de tour autour de l'axe du regard (le
/// +Y du modèle), au ras des pieds, relevée de `lift` pour que le flanc repose sur le sol au lieu
/// de s'y enfoncer. `progress` va de 0 (debout) à 1 (couché). En scène, un mort tombe en poupée de
/// chiffon (voir [`corpse`]) : cette bascule d'un bloc est celle des statues, loin du joueur, et des
/// rares corps sans poupée.
pub(crate) fn topple(matrix: [[f32; 4]; 4], progress: f32, lift: f32) -> [[f32; 4]; 4] {
    // Une chute accélère : lente au départ, rapide à l'arrivée.
    let eased = progress * progress;
    let angle = eased * std::f32::consts::FRAC_PI_2;
    let (sin, cos) = angle.sin_cos();
    // Dans le repère du modèle, colonne par colonne : x' = (cos, 0, -sin), z' = (sin, 0, cos),
    // puis la levée le long du +Z du monde, ramenée dans le repère du modèle.
    let local: [[f32; 4]; 4] = [
        [cos, 0.0, -sin, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [sin, 0.0, cos, 0.0],
        [0.0, 0.0, lift * eased, 1.0],
    ];
    std::array::from_fn(|c| std::array::from_fn(|r| (0..4).map(|k| matrix[k][r] * local[c][k]).sum()))
}

/// Une rotation pure d'angle `angle` autour d'un axe unitaire.
fn turn_about(axis: [f32; 3], angle: f32) -> nif::NifTransform {
    let (sin, cos) = (angle * 0.5).sin_cos();
    nif::NifTransform::from_quaternion(
        [cos, axis[0] * sin, axis[1] * sin, axis[2] * sin],
        [0.0; 3],
        1.0,
    )
}

/// Déforme un morceau de corps dans `out`, selon la pose déjà résolue du squelette.
///
/// Le sommet de repos porte déjà sa coordonnée de texture et sa couleur, que rien ne déforme :
/// seules la position et la normale sont réécrites par-dessus.
pub(super) fn skin_part(source: &Part, rig: &Rig, world: &[nif::NifTransform], out: &mut Vec<ModelVertex>) {
    skin_at(source, (&source.positions, &source.normals), rig, world, out);
}

fn skin_at(source: &Part, (positions, normals): (&[[f32; 3]], &[[f32; 3]]), rig: &Rig, world: &[nif::NifTransform], out: &mut Vec<ModelVertex>) {
    out.clear();
    out.extend_from_slice(&source.vertices);
    match &source.hold {
        Hold::Skin(skin) => {
            let palette = animation::palette(skin, &rig.skeleton, world);
            animation::deform_each(
                positions,
                normals,
                skin,
                &palette,
                |vertex, moved, turned| {
                    if let Some(slot) = out.get_mut(vertex) {
                        slot.position = moved;
                        slot.normal = turned;
                    }
                },
            );
        }
        Hold::Cut(skin, ranks) => {
            let still = nif::NifTransform::identity();
            let bone = |rank: &usize| world.get(*rank).unwrap_or(&still);
            let palette: Vec<_> =
                ranks.iter().zip(&skin.inverse_bind).map(|(rank, bind)| nif::NifTransform::combine(bone(rank), bind)).collect();
            animation::deform_each(positions, normals, skin, &palette, |vertex, moved, turned| {
                if let Some(slot) = out.get_mut(vertex) {
                    slot.position = moved;
                    slot.normal = turned;
                }
            });
        }
        hold => {
            let attachment = rig.frame(world, hold);
            for (vertex, slot) in out.iter_mut().enumerate() {
                slot.position = attachment.apply_point(positions[vertex]);
                if let Some(&normal) = normals.get(vertex) {
                    slot.normal = attachment.apply_normal(normal);
                }
            }
        }
    }
}

/// Matrice qui écrase une instance sur un point : tous ses triangles deviennent dégénérés et elle
/// ne couvre plus aucun pixel.
///
/// C'est ainsi qu'on escamote la statue d'un habitant monté sur scène, et non en l'envoyant au
/// loin : le culling range les instances en grappes dont il tient une sphère englobante commune,
/// et un seul membre expédié à mille kilomètres l'étirerait jusque là — la grappe entière
/// deviendrait alors impossible à écarter, ses voisins immobiles compris.
fn crushed(position: [f32; 3]) -> [[f32; 4]; 4] {
    [
        [0.0; 4],
        [0.0; 4],
        [0.0; 4],
        [position[0], position[1], position[2], 1.0],
    ]
}

impl Cast {
    /// Même en conversation, seule la référence qui parle anime ses lèvres.
    /// `partner` est celui à qui le joueur parle, même quand il se tait.
    pub fn speaking(&mut self, speaker: Option<(u32, crate::game::dialogue::Expression)>, partner: Option<u32>) {
        self.faces.speaker = speaker;
        self.partner = partner;
    }

    /// Combien d'habitants respirent en ce moment.
    /// Le squelette et la pose de repos, lus une fois pour toute la partie.
    ///
    /// Les cellules closes s'en servent pour poser leurs habitants sans relire les fichiers : une
    /// pièce en compte huit, et rouvrir le squelette à chaque porte franchie serait payer trois
    /// fois le prix d'une porte.
    pub fn rig(&self) -> &Arc<Rig> {
        &self.rig
    }

    pub fn on_stage(&self) -> usize {
        self.crowd.on_stage().len()
    }

    pub fn population(&self) -> usize {
        self.crowd.people().len()
    }

    /// Où se tient chaque habitant, dans l'ordre de la population.
    ///
    /// Sert à comparer deux instants : c'est la seule façon de vérifier qu'une foule bouge quand
    /// on ne dispose que d'images fixes.
    pub fn whereabouts(&self) -> Vec<[f32; 3]> {
        self.crowd.people().iter().map(|who| who.position).collect()
    }

    /// Chaque habitant par sa référence, et où il se tient.
    pub fn residents(&self) -> Vec<(u32, [f32; 3])> {
        self.crowd
            .people()
            .iter()
            .enumerate()
            .filter(|(_, who)| who.presence != people::Presence::Absent)
            // Un dormeur est dans son lit, à plus d'un mètre de l'endroit d'où il s'y est couché.
            .map(|(person, who)| (who.reference, if self.crowd.is_asleep(person) { self.placed(person) } else { who.position }))
            .collect()
    }

    /// Les mêmes, avec l'endroit où chacun regarde : le lacet, zéro au nord, dans le sens horaire.
    pub fn onlookers(&self) -> Vec<(u32, [f32; 3], f32)> {
        self.crowd
            .people()
            .iter()
            .enumerate()
            // On ne voit rien en dormant.
            .filter(|&(person, who)| who.presence != people::Presence::Absent && !self.crowd.is_asleep(person))
            .map(|(_, who)| (who.reference, who.position, who.yaw))
            .collect()
    }

    /// Relever les os demandés sur la pose affichée, y compris pour un habitant
    /// assis. On ne garde ni copie des squelettes ni coût par image hors visée.
    pub fn visit_bones(&mut self, eye: [f32; 3], mut visit: impl FnMut(u32, &dyn Fn(&str) -> Option<[f32; 3]>)) {
        let poses = self.poses(eye);
        for (&person, pose) in self.crowd.on_stage().iter().zip(&poses) {
            let who = &self.crowd.people()[person];
            // Seuls les habitants dont la pose a remplacé la statue sont animés.
            if who.presence != people::Presence::Here || !self.hidden.contains(&person) {
                continue;
            }
            let skeleton = &self.rig_of(person).skeleton;
            let (matrix, _) = self.statue(person);
            visit(who.reference, &|name| {
                let bone = pose.get(skeleton.find(name)?)?;
                Some(transform_point(&matrix, bone.translation))
            });
        }
    }

    /// Le masque suit les mêmes emplacements que la pose, vêtements compris.
    /// Les armes portées ne font pas partie du corps.
    pub fn highlight(&self, renderer: &mut Renderer, form: u32, parts: &[esm::vats::Part], kind: u8, color: super::ui::Color) {
        let stage = self.crowd.on_stage();
        let Some(rank) = stage.iter().position(|&i| self.crowd.people()[i].reference == form) else { return };
        let skeleton = &self.rig_of(stage[rank]).skeleton;
        let limb = super::highlight::Limb::new(skeleton, parts, kind);
        let mut mask = super::highlight::Mask::default();
        for (i, &filled) in self.filled.iter().enumerate() {
            let Some((who, index)) = filled else { continue };
            if rank != who { continue; }
            let part = &self.parts[index];
            mask.add(self.slot_base + i, part.vertices.len(), &part.hold, &limb, color);
        }
        renderer.mark_limb(mask);
    }

    pub fn head_position(&self, reference: u32) -> Option<[f32; 3]> {
        self.heads.iter().find(|(id, _)| *id == reference).map(|(_, point)| *point)
    }

    /// Où est la tête de cet habitant et vers où elle regarde, s'il est en scène.
    pub fn portrait(&self, reference: u32) -> Option<([f32; 3], [f32; 2])> {
        let facing = self.facings.iter().find(|(id, _)| *id == reference)?.1;
        Some((self.head_position(reference)?, facing))
    }

    /// Pose un habitant ailleurs, comme `MoveTo`. Rend `false` si ce lieu ne le connaît pas.
    pub fn put(&mut self, renderer: &mut Renderer, reference: u32, at: &esm::Standing) -> bool {
        let Some(person) = self.crowd.put(reference, at.position, at.yaw) else { return false };
        self.morgue.forget(person);
        if !self.hidden.contains(&person) {
            let (matrix, sphere) = self.statue(person);
            renderer.move_body(self.handle_base + person as u32, matrix, sphere);
        }
        self.dirty = true;
        true
    }

    /// Envoie un habitant vers un but, ou le fixe sur place : voir [`Crowd::direct`].
    pub fn direct(&mut self, reference: u32, goal: Option<[f32; 3]>) -> bool {
        self.crowd.direct(reference, goal, &self.navigation)
    }

    /// Lui donne une occupation que ses propres paquets ne prévoient pas.
    pub fn occupy(&mut self, reference: u32, errand: people::Errand) {
        self.crowd.occupy(reference, errand);
    }

    /// Lui fait suivre l'un de ses paquets : voir [`Crowd::follow`].
    pub fn follow_package(&mut self, reference: u32, package: u32) -> bool {
        self.crowd.follow(reference, package, &self.navigation)
    }

    /// Le rend à son emploi du temps : voir [`Crowd::resume`].
    pub fn resume(&mut self, reference: u32) {
        self.crowd.resume(reference);
    }

    /// Le met là où son occupation l'aurait déjà mené : voir [`Crowd::install`].
    pub fn install(&mut self, reference: u32) {
        if let Some(person) = self.resident(reference) {
            self.crowd.install(person);
            self.dirty = true;
        }
    }

    pub fn take_leave(&mut self, reference: u32) {
        if let Some(person) = self.resident(reference) {
            self.crowd.take_leave(person);
        }
    }

    pub fn is_up(&self, reference: u32) -> bool {
        self.resident(reference).is_some_and(|person| self.crowd.is_up(person))
    }

    /// Le plan de marche le mène-t-il jusque-là, une fois debout ?
    pub fn leads(&self, reference: u32, goal: [f32; 3]) -> bool {
        self.resident(reference).is_some_and(|person| self.crowd.leads(person, goal, &self.navigation))
    }

    pub fn wake(&mut self, reference: u32) -> bool {
        self.crowd.wake(reference)
    }

    pub fn is_asleep(&self, reference: u32) -> bool {
        self.resident(reference).is_some_and(|person| self.crowd.is_asleep(person))
    }

    /// Le paquet que suit chacun, quand son emploi du temps le mène.
    pub fn packages(&self) -> impl Iterator<Item = (u32, u32)> + '_ {
        self.crowd.people().iter().map(|who| (who.reference, who.package())).filter(|&(_, package)| package != 0)
    }

    /// Lance un habitant à la poursuite d'un point, à la course, ou l'arrête : voir
    /// [`Crowd::hunt`].
    pub fn hunt(&mut self, reference: u32, goal: Option<[f32; 3]>) -> bool {
        let person = self.crowd.people().iter().position(|p| p.reference == reference);
        let pace = person.map_or(0.0, |person| self.rig_of(person).moves.running_pace(self.build(person)));
        self.crowd.hunt(reference, goal, pace)
    }

    /// Lui fait suivre quelqu'un, au pas ou à la course.
    pub fn tail(&mut self, reference: u32, goal: [f32; 3], run: bool) {
        let Some(person) = self.resident(reference) else { return };
        let (moves, build) = (&self.rig_of(person).moves, self.build(person));
        let pace = if run { moves.running_pace(build) } else { moves.walking_pace(build) };
        self.crowd.hunt(reference, Some(goal), pace.max(self.rig.pace()));
    }

    /// Où reculer depuis `at` pour s'éloigner de `from`, sans quitter le sol : droit derrière, ou de biais.
    pub fn retreat(&self, at: [f32; 3], from: [f32; 3], reach: f32) -> [f32; 3] {
        let away = (at[0] - from[0]).atan2(at[1] - from[1]);
        for reach in [reach, reach * 0.5] {
            for turn in [0.0, 0.6, -0.6, 1.2, -1.2] {
                let (sin, cos) = (away + turn).sin_cos();
                let point = [at[0] + sin * reach, at[1] + cos * reach, at[2]];
                let ground = self.navigation.locate(point).and_then(|t| self.navigation.step(t, point));
                if let Some((_, height)) = ground.filter(|(_, height)| (height - at[2]).abs() < 96.0)
                    && self.navigation.route(at, [point[0], point[1], height]).is_some()
                {
                    return [point[0], point[1], height];
                }
            }
        }
        at
    }

    /// Une place où se tenir près de `at`, derrière qui regarde vers `yaw`, et d'où l'on peut le rejoindre.
    pub fn beside(&self, at: [f32; 3], yaw: f32, rank: usize) -> [f32; 3] {
        let turn = [0.45, -0.45, 1.2, -1.2, 0.0, 2.0, -2.0, 2.8];
        for reach in [120.0, 80.0, 170.0, 45.0] {
            for n in 0..turn.len() {
                let (sin, cos) = (yaw + turn[(n + rank) % turn.len()]).sin_cos();
                let point = [at[0] - sin * reach, at[1] - cos * reach, at[2]];
                let ground = self.navigation.locate(point).and_then(|t| self.navigation.step(t, point));
                let Some((_, height)) = ground.filter(|(_, height)| (height - at[2]).abs() < 96.0) else { continue };
                let point = [point[0], point[1], height];
                let taken = |who: &Person| (who.position[0] - point[0]).hypot(who.position[1] - point[1]) < 40.0;
                if !self.crowd.people().iter().any(|who| who.presence == people::Presence::Here && taken(who))
                    && (self.navigation.locate(at).is_none() || self.navigation.route(point, at).is_some())
                {
                    return point;
                }
            }
        }
        at
    }

    /// Tourne un habitant vers un point : voir [`Crowd::face`].
    pub fn face(&mut self, reference: u32, point: [f32; 3], dt: f32) -> bool {
        self.aim(reference, point);
        self.crowd.face(reference, point, dt)
    }

    /// Arrête un habitant pour qu'il parle à un autre : voir [`Crowd::meet`].
    pub fn meet(&mut self, reference: u32, with: u32, at: [f32; 3], comes: bool) -> bool {
        self.crowd.meet(reference, with, at, comes, &self.navigation)
    }

    /// Le plan de marche le mène-t-il jusque-là ?
    pub fn can_reach(&self, reference: u32, goal: [f32; 3]) -> bool {
        self.resident(reference).is_some_and(|person| self.crowd.can_reach(person, goal, &self.navigation))
    }

    pub fn part(&mut self, reference: u32) {
        self.crowd.part(reference, &self.navigation);
    }

    /// Fait vivre les habitants proches du joueur, et dit combien le sont.
    ///
    /// Deux régimes : la **distribution**, qui réinstalle les géométries et ne se produit que
    /// lorsque le joueur s'est assez déplacé pour changer de voisins, et la **déformation**, qui
    /// a lieu à chaque image et ne réécrit que des sommets.
    /// Les pas entendus depuis le dernier appel, à faire jouer par le son.
    pub fn take_footfalls(&mut self) -> Vec<([f32; 3], animator::Footfall)> {
        std::mem::take(&mut self.footfalls)
    }

    /// Où est le joueur quand il va à pied, pour qu'on ne le traverse pas.
    pub fn set_visitor(&mut self, feet: Option<[f32; 3]>) {
        self.crowd.set_visitor(feet);
    }

    /// Le pas du joueur, arrêté par les corps d'ici : voir [`people::Crowd::hold_off`].
    pub fn hold_off(&mut self, solid: &CollisionWorld, from: [f32; 3], to: [f32; 3], dt: f32) -> [f32; 3] {
        self.crowd.hold_off(&self.navigation, solid, from, to, dt)
    }

    pub fn animate(
        &mut self,
        renderer: &mut Renderer,
        solid: &CollisionWorld,
        eye: [f32; 3],
        hour: f32,
        dt: f32,
    ) -> usize {
        // Relevés image par image ; ceux d'une image que personne n'a relevée sont perdus, ce qui
        // borne la liste quand le son ne tourne pas — les captures, par exemple.
        self.footfalls.clear();
        self.lively = renderer.lively;
        self.tuning = renderer.tuning;
        if self.crowd.is_empty() {
            return 0;
        }
        self.crowd.advance(dt);
        // La peau, le sillage et les pas suivent tous le déplacement après les contacts.
        self.crowd.stir_in(&self.navigation, solid, eye, hour, self.rig.pace(), dt);
        for (person, (who, skin)) in self.crowd.people().iter().zip(&mut self.complexions).enumerate() {
            let dead = matches!(who.presence, people::Presence::Fallen(_));
            if skin.update(dt, who.speed, dead, 0., 0.) {
                renderer.body_skin(self.handle_base + person as u32, *skin);
            }
            // Qui patauge près d'ici laisse un sillage.
            let near: f32 = (0..2).map(|a| (who.position[a] - eye[a]).powi(2)).sum();
            if !dead && who.speed > 0.0 && near < 1000.0 * 1000.0 {
                renderer.wade(who.position, 110.0, 18.0, [who.speed, 0.0, 0.0], dt);
                if matches!(who.presence, people::Presence::Here) && who.sitting.is_none() {
                    // En combat, la direction du pas peut différer de celle du regard.
                    let (x, y) = (who.yaw - who.drift).sin_cos();
                    renderer.brush_grass(who.position, [who.speed * x, who.speed * y, 0.]);
                }
            }
        }
        self.age_auras(dt);
        if self.crowd.restage(eye) || std::mem::take(&mut self.dirty) {
            self.recast(renderer, eye);
        }
        // Ceux qui marchent hors de la scène n'ont que leur statue : il faut la déplacer avec eux,
        // sinon ils resteraient plantés à leur marque et sauteraient en entrant en scène.
        self.follow(renderer);

        // La pose du squelette se calcule une fois par habitant et non une fois par morceau : un
        // corps en compte une quinzaine, et la recalculer pour chacun d'eux coûtait à elle seule
        // les trois quarts du temps de la scène.
        self.step_animators(eye, dt);
        self.elapsed = dt;
        let poses = self.poses(eye);
        self.elapsed = 0.0;

        // Puis la déformation, en parallèle : les emplacements sont indépendants, et trente mille
        // sommets par image sont le poste dominant du coût de la scène animée.
        self.faces.advance(dt, &self.crowd);
        let stage: Vec<usize> = self.crowd.on_stage().to_vec();
        // Un mort endormi garde la peau de l'image d'avant : ni déformation, ni téléversement.
        let still: Vec<bool> = stage.iter().map(|&person| self.morgue.is_still(person)).collect();
        for &(rank, part) in self.filled.iter().flatten() {
            if self.faces.lives(rank) && self.faces.parts.get(part).is_some_and(Option::is_some) {
                let source = &self.parts[part];
                self.faces.folds.entry(part)
                    .or_insert_with(|| face::fold::Fold::new(&source.positions, &source.normals, &source.indices));
            }
        }
        self.flutter(renderer, eye, &poses, &still, dt);
        let references: Vec<u32> = stage.iter().map(|&person| self.crowd.people()[person].reference).collect();
        let Cast { parts, rigs, filled, skinned, faces, auras, veiled, drapery, .. } = self;
        skinned
            .par_iter_mut()
            .zip(filled.par_iter())
            .zip(veiled.par_iter())
            .for_each_init(face::fold::Bench::default, |bench, ((out, filled), veiled)| {
                let Some((rank, part)) = *filled else { return };
                if still[rank] {
                    return;
                }
                let source = &parts[part];
                let (positions, normals) = faces.shape(rank, part, (&source.positions, &source.normals), bench);
                let rig = &rigs.list[source.rig];
                skin_at(source, (positions, normals), rig, &poses[rank], out);
                drapery.drape(references[rank], part, source, rig, &poses[rank], out);
                if let Some(veil) = veiled.and_then(|(person, which)| auras.get(&person)?.get(which)) {
                    veil.drape(out);
                }
            });

        // Le téléversement, lui, reste en série : il passe par la file du GPU. La matrice suit les
        // sommets : un habitant qui marche change de place et de cap dans la même image.
        for (slot, filled) in self.filled.iter().enumerate() {
            let Some((rank, _)) = *filled else { continue };
            let matrix = stage.get(rank).map(|&person| self.statue(person).0);
            if let Some(&person) = stage.get(rank) {
                renderer.cast_skin(self.slot_base + slot, self.complexions[person], self.faces.creases(rank));
            }
            if still[rank] {
                continue;
            }
            renderer.reskin_cast(
                self.slot_base + slot,
                &self.skinned[slot],
                self.spheres[rank],
                matrix,
            );
        }
        let seen = stage
            .iter()
            .zip(poses)
            .map(|(&person, pose)| {
                let scale = self.crowd.people()[person].scale.abs().max(1e-3);
                (person, corpse::frame_of(&self.statue(person).0, scale), pose)
            })
            .collect();
        self.morgue.remember(seen, dt);
        stage.len()
    }

    /// Fait suivre sa statue à chaque habitant qui marche hors de la scène.
    ///
    /// Seulement à ceux-là : réécrire l'instance d'un figurant immobile coûterait, pour rien, le
    /// recalcul de la sphère de la grappe qui l'héberge — et la Mojave en compte sept cents.
    fn follow(&mut self, renderer: &mut Renderer) {
        for person in 0..self.crowd.people().len() {
            let who = &self.crowd.people()[person];
            let falling = fallen(who.presence).is_some_and(|p| p < 1.0);
            if !(who.is_walking() || who.is_settling() || falling) || self.hidden.contains(&person) {
                continue;
            }
            let (matrix, sphere) = self.statue(person);
            renderer.move_body(self.handle_base + person as u32, matrix, sphere);
        }
    }

    /// La pose du squelette de chaque habitant en scène, et sa sphère englobante monde.
    ///
    /// La sphère ne dépend pas de la pose : c'est celle de la tenue entière, posée à la place de
    /// l'habitant. Un bras qui se lève n'en sort pas, la marge de l'assemblage y pourvoit.
    fn poses(&mut self, eye: [f32; 3]) -> Vec<Vec<nif::NifTransform>> {
        self.spheres.clear();
        self.heads.clear();
        self.facings.clear();
        self.muzzles.clear();
        // Sorti le temps de la boucle, qui lit tout le reste de la scène.
        let mut gazes = std::mem::take(&mut self.gazes);
        let mut poises = std::mem::take(&mut self.poises);
        let mut sights = std::mem::take(&mut self.sights);
        let mut lives = Vec::new();
        let poses = self
            .crowd
            .on_stage()
            .to_vec()
            .into_iter()
            .map(|person| {
                let (matrix, sphere) = self.statue(person);
                self.spheres.push(sphere);
                let who = &self.crowd.people()[person];
                let rig = self.rig_of(person);
                let mut world = match self.morgue.pose(person) {
                    Some(pose) => pose.clone(),
                    None => self.standing_pose(person),
                };
                let mut watching = None;
                // Un mort ne suit plus personne du regard, ni quelqu'un qui est en train de s'asseoir.
                let settled = who.sitting.is_none_or(|s| s.stage == people::SitStage::Seated) && !self.crowd.is_asleep(person);
                if rig.human && who.presence == people::Presence::Here && settled && who.limp.is_none() {
                    // Un script d'abord ; sinon, on regarde celui à qui l'on parle.
                    let watched = self.repertoire.gazes.get(&who.reference).copied().or_else(|| who.company());
                    let aim = watched.and_then(|at| self.head_position(at)).or_else(|| poises[person].aim());
                    let held = aim.is_some() || self.partner == Some(who.reference)
                        || self.faces.speaker.is_some_and(|(id, _)| id == who.reference);
                    // Il lève la tête vers qui passe, puis retourne à ce qu'il faisait.
                    let far = super::distance2(who.position, eye).sqrt();
                    let bored = self.lively && !held && !sights[person].curious(far, self.elapsed);
                    if self.lively && far < face::look::SEEN {
                        // L'os de la tête est à la nuque : les yeux de l'autre sont plus haut.
                        let other = watched.and_then(|at| self.head_position(at)).map(|[x, y, z]| [x, y, z + face::look::EYES[2]]);
                        let point = poises[person].aim().or(other).or((!bored).then_some(eye));
                        watching = Some((point, held));
                    }
                    let mut mark = aim.unwrap_or(eye);
                    if self.lively {
                        // Le sol l'a peut-être descendu, et une arme se lève depuis l'épaule, pas depuis
                        // les yeux : c'est de là que se mesure l'angle.
                        let poise = &poises[person];
                        mark[2] += poise.sag();
                        if let Some(point) = poise.aim().filter(|&point| Some(point) == aim)
                            && let Some(anatomy) = rig.anatomy.as_ref()
                        {
                            mark[2] = point[2] + poise.sag() + anatomy.eyes_over_shoulders(&world) * who.scale;
                        }
                    }
                    self.glance(&mut gazes[person], &mut world, person, mark, (held, bored));
                }
                self.enliven(&mut poises[person], person, &matrix, &mut world);
                self.hang(person, &mut world);
                let life = watching.and_then(|(point, held)| {
                    let &head = rig.head.first()?;
                    let turned = nif::NifTransform::combine(world.get(head)?, &rig.rest[head].inverse());
                    // Ce qu'il regarde, dans le repère de sa tête droite, depuis ses yeux.
                    let body = corpse::frame_of(&matrix, who.scale.abs().max(1e-3));
                    let seen = point.map(|at: [f32; 3]| {
                        let at = turned.inverse().apply_point(body.inverse().apply_point(at));
                        let eyes = rig.rest[head].translation;
                        std::array::from_fn(|k| at[k] - eyes[k] - face::look::EYES[k])
                    });
                    let mind = match self.faces.speaker {
                        _ if poises[person].aim().is_some() => face::look::Mind::Aiming,
                        Some((id, _)) if id == who.reference => face::look::Mind::Speaking,
                        _ if held => face::look::Mind::Listening,
                        _ if who.is_walking() => face::look::Mind::Walking,
                        _ => face::look::Mind::Idle,
                    };
                    let hurt = 1.0 - self.complexions[person].health;
                    let feels = match mind {
                        face::look::Mind::Aiming => Some((face::motion::ANGER, 0.55)),
                        _ if hurt > 0.6 => Some((face::motion::PAINED, 0.5 * hurt)),
                        _ => None,
                    };
                    Some(face::motion::Life::new(sights[person].step(seen, mind, self.elapsed), feels))
                });
                lives.push(life);
                if world.len() == rig.skeleton.bones.len() {
                    let prop = self.prop_frame(person, &world);
                    world.push(prop);
                }
                if let Some(head) = rig.head.first().and_then(|&i| world.get(i)) {
                    let at = transform_point(&matrix, head.translation);
                    let front = nif::NifTransform::combine(head, &rig.rest[rig.head[0]].inverse()).apply_normal([0.0, 1.0, 0.0]);
                    let ahead = transform_point(&matrix, std::array::from_fn(|i| head.translation[i] + front[i]));
                    self.heads.push((who.reference, at));
                    self.facings.push((who.reference, [ahead[0] - at[0], ahead[1] - at[1]]));
                }
                self.note_muzzle(person, &matrix, &world);
                world
            })
            .collect();
        (self.gazes, self.poises, self.sights) = (gazes, poises, sights);
        self.faces.lives = lives;
        poses
    }

    /// La pose que joue un habitant, debout ou assis, sans son regard.
    fn standing_pose(&self, person: usize) -> Vec<nif::NifTransform> {
        let who = &self.crowd.people()[person];
        let rig = self.rig_of(person);
        let standing = || match self.animators.get(person) {
            Some((animator, _)) => animator.pose(&rig.moves, self.build(person), &rig.skeleton),
            None => animation::local_pose(&rig.skeleton, &rig.idle, rig.idle.start),
        };
        let seat = who.sitting.and_then(|s| Some((s, self.crowd.seats().get(s.seat)?.kind)));
        let mut pose = match seat.and_then(|(s, kind)| Some((s, rig.sits.pose(kind, s.stage, s.time, &rig.skeleton)?))) {
            // Il quitte la pose debout en s'asseyant, et la retrouve en se levant.
            Some((sitting, seated)) => match sitting.stage {
                people::SitStage::Entering if sitting.time < SETTLE_FADE => {
                    animation::blend(&standing(), &seated, sitting.time / SETTLE_FADE)
                }
                _ => seated,
            },
            None => standing(),
        };
        if let Some((animator, _)) = self.animators.get(person) {
            let frame = seat.and_then(|(_, kind)| rig.sits.frame(kind, &rig.skeleton));
            animator.overlay_gestures(&mut pose, &rig.moves, &rig.skeleton, frame.as_ref());
        }
        rig.skeleton.to_world(&pose)
    }

    /// Fait prendre à tout le monde une émotion du jeu, de 1 (colère) à 7 (douleur), ou rend chacun à la sienne.
    pub fn pose_faces(&mut self, emotion: Option<(u32, f32)>) {
        self.faces.posed = emotion;
    }

    /// Fait jouer un groupe à tous les habitants, sur place, ou les rend à leur allure ; renvoie
    /// combien ils sont. Pour regarder une séquence de près (console `playgroup`).
    pub fn force(&mut self, group: Option<animator::Group>) -> usize {
        for (animator, _) in &mut self.animators {
            animator.force(group);
        }
        self.animators.len()
    }

    /// Fait avancer ce que joue chaque habitant en scène, d'après ce que l'IA vient de lui faire
    /// faire.
    ///
    /// Les habitants marchent droit devant eux — l'IA les tourne vers leur prochain point avant de les
    /// faire avancer —, sauf au combat, où ils gardent l'adversaire en face : le cap du pas est alors
    /// l'écart entre les deux ([`people::Person::drift`]). Le pivot se lit sur la
    /// variation du lacet d'une image à l'autre. Le lacet des références tourne dans le sens des
    /// aiguilles d'une montre vu d'en haut : un lacet qui croît est un tour vers la droite.
    fn step_animators(&mut self, eye: [f32; 3], dt: f32) {
        if dt <= 0.0 {
            return;
        }
        for person in self.crowd.on_stage().to_vec() {
            if self.crowd.people()[person].presence == people::Presence::Here {
                self.step_gestures(person, dt);
            }
            let rig = &self.rigs.list[self.outfits[self.crowd.people()[person].body].rig];
            let build = match rig.human {
                true => build_of(&self.crowd.people()[person]),
                false => animator::Build::Male,
            };
            let (Some(who), Some((animator, last))) =
                (self.crowd.people().get(person), self.animators.get_mut(person))
            else {
                continue;
            };
            // Un mort reste dans la pose où il est tombé.
            if who.presence != people::Presence::Here {
                continue;
            }
            animator.freeze(who.limp.is_some());
            let turned = (who.yaw - *last + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU)
                - std::f32::consts::PI;
            *last = who.yaw;
            let motion = animator::Motion { speed: who.speed, heading: who.drift, turn: -turned / dt };
            let footfall = animator.step(&rig.moves, build, motion, dt);
            let near: f32 = (0..3).map(|a| (who.position[a] - eye[a]).powi(2)).sum();
            if let Some(footfall) = footfall
                && near <= HEARING * HEARING
            {
                self.footfalls.push((who.position, footfall));
            }
        }
        // Une arme vient d'être sortie ou rangée, ou son porteur de s'asseoir : ses pièces changent.
        if self.crowd.on_stage().iter().any(|&person| self.drawn.get(&person).is_some_and(|drawn| drawn.shown != self.bears(person))) {
            self.dirty = true;
        }
    }

    /// Fait suivre le joueur du regard.
    ///
    /// C'est ce qui manque le plus à un figurant par ailleurs bien animé : garder les yeux droit
    /// devant pendant qu'on lui tourne autour le trahit immédiatement comme une figurine. Seule la
    /// tête tourne, et pas au-delà de ce qu'un cou permet — au-delà, ce serait au corps de pivoter,
    /// donc de faire un pas.
    ///
    /// La rotation est appliquée dans le repère du **modèle**, autour du pivot de la tête, et non
    /// dans celui de l'os : un os du squelette suit la convention Biped, dont les axes n'ont rien
    /// à voir avec le haut et le devant du personnage (cf. `Rig::attach`).
    ///
    /// `held` : une conversation l'y tient ; `bored` : il a mieux à faire que de regarder le joueur.
    fn glance(&self, gaze: &mut Gaze, world: &mut [nif::NifTransform], person: usize, eye: [f32; 3], (held, bored): (bool, bool)) {
        let Some(&head) = self.rig.head.first() else { return };
        let who = &self.crowd.people()[person];

        // La direction du joueur, ramenée dans le repère du modèle. Le lacet de la référence
        // tourne le personnage dans le monde ; le regard, lui, se calcule avant ce tour. Il part de
        // l'os de la tête dans la pose du moment : il vaut alors pour un enfant comme pour un
        // super-mutant. Assis, le corps est posé sur le siège et non où se tenaient ses pieds : Doc
        // s'en écarte assez pour regarder à trente degrés à côté du joueur.
        let origin = self.placed(person);
        let head_at = world[head].translation.map(|v| v * who.scale);
        let to =
            [eye[0] - origin[0], eye[1] - origin[1], eye[2] - origin[2] - head_at[2]];
        let (sin, cos) = who.yaw.sin_cos();
        let local = [to[0] * cos - to[1] * sin - head_at[0], to[0] * sin + to[1] * cos - head_at[1]];
        // Quelqu'un d'assis a fait un quart de tour ou un demi-tour sur ses pieds : son bassin dit
        // de combien. Le regard droit devant est celui de ce corps-là.
        let (local, right) = match who.sitting.and(self.rig.skeleton.find("Bip01 Pelvis")) {
            Some(pelvis) => {
                let turned = nif::NifTransform::combine(&world[pelvis], &self.rig.rest[pelvis].inverse());
                let [x, y, _] = turned.apply_normal([0.0, 1.0, 0.0]);
                let length = x.hypot(y).max(1e-4);
                let (x, y) = (x / length, y / length);
                ([local[0] * y - local[1] * x, local[0] * x + local[1] * y], [y, -x, 0.0])
            }
            None => (local, [1.0, 0.0, 0.0]),
        };

        // Le personnage est rangé face au **+Y** de son modèle : l'écart au regard droit devant se
        // mesure donc depuis cet axe-là, et non depuis le +X qu'`atan2` prend d'ordinaire pour
        // origine. Une rotation d'angle positif autour de +Z emmène ce +Y vers les X négatifs, d'où
        // le signe.
        let turn = (-local[0]).atan2(local[1]);
        let flat = local[0].hypot(local[1]);
        let far = if bored { f32::INFINITY } else { flat.hypot(to[2]) };
        let [turn, pitch] = gaze.follow(turn, to[2].atan2(flat), far, held, self.elapsed);
        if turn.abs() < 1e-3 && pitch.abs() < 1e-3 {
            return;
        }

        // Améliorées, les animations font tourner le buste aussi. Arme en main, il garde le cap et ne
        // fait que se lever ou se baisser vers la cible, et l'arme avec lui.
        if let Some(anatomy) = self.rig.anatomy.as_ref().filter(|_| self.lively) {
            let animator = self.animators.get(person).map(|(animator, _)| animator);
            let shares = match (animator, who.sitting) {
                (Some(a), _) if a.points() => ARMED,
                (Some(a), _) if a.holding() => GUARDED,
                (_, None) => RELAXED,
                (_, Some(_)) => [[0.08, 0.22, 0.7], [0.0, 0.3, 0.7]],
            };
            return anatomy.turn_gaze(world, [turn, pitch], right, shares);
        }

        // Le cou en prend un tiers, la tête le reste : à elle seule, elle se dévissait.
        for (bones, share) in [(&self.rig.neck, 0.35), (&self.rig.head, 0.65)] {
            let Some(&first) = bones.first() else { continue };
            // `T(p) . R . T(-p)` : chacun tourne sur son propre pivot, pas sur celui du personnage.
            let pivot = world[first].translation;
            let about = nif::NifTransform::combine(
                &nif::NifTransform { translation: pivot, ..nif::NifTransform::identity() },
                &nif::NifTransform::combine(
                    &turn_about([0.0, 0.0, 1.0], turn * share),
                    &nif::NifTransform::combine(
                        &turn_about(right, pitch * share),
                        &nif::NifTransform {
                            translation: [-pivot[0], -pivot[1], -pivot[2]],
                            ..nif::NifTransform::identity()
                        },
                    ),
                ),
            );
            for &bone in bones {
                world[bone] = nif::NifTransform::combine(&about, &world[bone]);
            }
        }
    }

    /// Réattribue les emplacements de rendu à la nouvelle distribution.
    fn recast(&mut self, renderer: &mut Renderer, eye: [f32; 3]) {
        // On rend d'abord sa statue à tout le monde : ceux qui restent en scène se la verront
        // reprendre juste après, et ceux qui l'ont quittée la retrouvent sans qu'on ait à
        // comparer les deux distributions.
        for &person in &self.hidden {
            let (matrix, sphere) = self.statue(person);
            renderer.move_body(self.handle_base + person as u32, matrix, sphere);
        }
        self.hidden.clear();
        self.filled.iter_mut().for_each(|slot| *slot = None);

        let poses = self.poses(eye);
        let stage: Vec<usize> = self.crowd.on_stage().to_vec();
        let mut slot = 0;

        for (rank, person) in stage.into_iter().enumerate() {
            let outfit = self.crowd.people()[person].body;
            let pieces = self.outfits[outfit].parts.clone();
            let mut pieces = self.carved(person, pieces, outfit);
            let parts = pieces.len();
            let bears = self.bears(person);
            if let Some(drawn) = self.drawn.get_mut(&person) {
                drawn.shown = bears;
            }
            // Un habitant entre en scène tout entier ou pas du tout : à moitié dessiné, il serait
            // à la fois animé et statufié, chaque moitié dans une pose différente. Et une tenue
            // dont aucun morceau n'a de texture ne monte pas du tout, faute de quoi on lui
            // retirerait sa statue sans rien mettre à la place.
            if !maim::replaces_statue(self.outfits[outfit].parts.len(), parts, self.filled.len() - slot) {
                if self.morgue.pose(person).is_some() {
                    let (matrix, sphere) = self.block(person);
                    renderer.move_body(self.handle_base + person as u32, matrix, sphere);
                }
                continue;
            }
            // L'arme en plus, en main ou rangée, s'il reste de la place.
            if let Some(drawn) = self.drawn.get(&person) {
                if drawn.shown && slot + parts + drawn.kit.parts.len() <= self.filled.len() {
                    pieces.extend_from_slice(&drawn.kit.parts);
                }
            }
            // Et ce que son geste lui met dans la main, sur les mêmes emplacements.
            if let Some(prop) = self.repertoire.props.get(&person)
                && slot + pieces.len() + prop.parts.len() <= self.filled.len()
            {
                pieces.extend_from_slice(&prop.parts);
            }
            let who = self.crowd.people()[person].clone();
            let placed = self.statue(person).0;
            for part in pieces {
                let Cast { parts: catalogue, rigs, skinned, drapery, .. } = self;
                let source = &catalogue[part];
                skin_part(source, &rigs.list[source.rig], &poses[rank], &mut skinned[slot]);
                drapery.drape(who.reference, part, source, &rigs.list[source.rig], &poses[rank], &mut skinned[slot]);

                let mut instance = shaders::create_instance_raw(
                    who.position,
                    [0.0, 0.0, who.yaw],
                    who.scale,
                    source.alpha_threshold,
                    source.flags,
                );
                instance.model_matrix = placed;
                instance.tint[3] = source.opacity;
                instance.emissive = source.emissive;
                if source.bare {
                    face::flesh(&mut instance, who.complexion);
                }
                renderer.fill_cast_slot(
                    self.slot_base + slot,
                    Some(super::CastPart {
                        vertices: &self.skinned[slot],
                        indices: &self.parts[part].indices,
                        texture: self.parts[part].texture.clone(),
                        two_sided: self.parts[part].two_sided,
                        instance,
                        sphere: self.spheres[rank],
                        visible_to: self.outfits[outfit].fade_to,
                        fade_band: self.outfits[outfit].fade_band,
                    }),
                );
                self.filled[slot] = Some((rank, part));
                slot += 1;
            }
            self.hidden.push(person);
            // La sphère reste celle de la statue : la grappe qui l'héberge ne bouge donc pas, et
            // l'instance escamotée ne coûte plus qu'un envoi sans un seul pixel.
            renderer.move_body(
                self.handle_base + person as u32,
                crushed(who.position),
                self.spheres[rank],
            );
        }
        let slot = self.drape(renderer, slot);
        for empty in slot..self.filled.len() {
            renderer.fill_cast_slot(self.slot_base + empty, None);
        }
    }

    /// Rassemble ce qu'il faut pour animer les habitants : leurs corps de repos et leurs tenues.
    ///
    /// Rien n'est dupliqué par habitant. Un morceau de corps est gardé une fois par **modèle**, et
    /// une tenue n'est qu'une liste de rangs — c'est ce qui permet de tenir sept cents habitants
    /// dans quelques mégaoctets là où leur donner à chacun sa géométrie en coûterait cent
    /// quatre-vingts.
    ///
    /// `models` donne, pour chaque modèle lu, son chemin, ses sous-maillages et ses formes de
    /// repos ; `fade` la distance de disparition et la largeur du fondu d'une tenue de ce rayon.
    /// Les emplacements de rendu ne sont pas encore réservés : c'est le rôle de [`Cast::reserve`].
    pub(super) fn assemble<'a>(
        rigs: Rigs,
        models: impl IntoIterator<Item = (&'a str, &'a [NifSubMesh], &'a [RestShape])>,
        texture_of: &dyn Fn(&str) -> Option<Arc<wgpu::BindGroup>>,
        without_alpha: &HashSet<String>,
        people: PeopleStats,
        handle_base: u32,
        fade: &dyn Fn(f32) -> (f32, f32),
        navigation: Arc<navigation::Navigation>,
    ) -> Cast {
        let mut parts: Vec<Part> = Vec::new();
        let mut faces = face::motion::Stage::default();
        let mut bounds: Vec<([f32; 3], [f32; 3])> = Vec::new();
        let mut by_path: HashMap<&str, Vec<usize>> = HashMap::new();
        let mut origins = Vec::new();
        // Une pièce sans texture est écartée de la scène animée : l'habitant y perdrait sa tête
        // ou ses mains sans un mot. On le dit.
        let mut bare: Vec<String> = Vec::new();

        for (number, (path, submeshes, rest)) in models.into_iter().enumerate() {
            let mut mine = Vec::new();
            // Une créature dont le squelette n'a pas pu être lu ne monte pas en scène : sa peau ne
            // saurait à quels os se tenir.
            let Some(rig) = rigs.rank_of(path) else { continue };
            for shape in rest {
                let sub = &submeshes[shape.sub];
                let Some(texture) = sub.material.diffuse.as_deref().and_then(texture_of) else {
                    bare.push(format!("{path} ({:?})", sub.material.diffuse));
                    continue;
                };
                // Même règle que pour la géométrie statique : un mélange alpha que rien ne rend
                // translucide coûte du z-fighting pour rien. Voir la boucle d'envoi.
                let solid = sub.material.alpha >= 1.0
                    && sub.material.diffuse.as_ref().is_some_and(|p| without_alpha.contains(p));
                mine.push(parts.len());
                origins.push((number, shape.sub, parts.len()));
                // La sphère se mesure sur le corps **posé**, pas sur la posture d'origine : c'est
                // celle-là qui dit où l'habitant occupe la place, et une chevelure au repos est
                // rangée autour de l'origine, à mille unités de la tête qui la porte.
                bounds.push(submesh_bounds(sub));
                faces.parts.push(shape.morphs.clone());
                parts.push(Part {
                    rig,
                    positions: shape.positions.clone(),
                    normals: shape.normals.clone(),
                    vertices: build_vertices_swaying(sub, Sway::None),
                    indices: sub.indices.clone(),
                    hold: shape.hold.clone(),
                    texture,
                    two_sided: sub.material.two_sided,
                    alpha_threshold: match solid {
                        true => 0.0,
                        // Le casting animé passe en Cutout. Sans seuil, les sourcils
                        // prévus pour un mélange alpha dessinent un bandeau opaque.
                        false if matches!(shape.hold, Hold::Bone(_))
                            && sub.material.blend == nif::BlendMode::Alpha =>
                        {
                            arsenal::cutout(&sub.material, 0.35)
                        }
                        false => sub.material.alpha_threshold.unwrap_or(0.0),
                    },
                    flags: material_flags(&sub.material),
                    bare: face::awaits_complexion(path, &sub.material),
                    opacity: material_opacity(&sub.material),
                    emissive: material_emissive(&sub.material),
                    sections: shape.sections.clone(),
                    cap: shape.cap,
                });
            }
            if !mine.is_empty() {
                by_path.insert(path, mine);
            }
        }

        if !bare.is_empty() {
            bare.sort();
            bare.dedup();
            eprintln!(
                "[World] {} pièce(s) de corps sans texture, absentes de la scène animée : {}",
                bare.len(),
                bare.iter().take(5).cloned().collect::<Vec<_>>().join(", ")
            );
        }

        let catalogue_rig: Vec<usize> = parts.iter().map(|part| part.rig).collect();
        let gory: Vec<bool> = parts.iter().map(|part| part.cap).collect();
        let outfits: Vec<Outfit> = people
            .wardrobe
            .iter()
            .map(|worn| {
                let (caps, parts): (Vec<usize>, Vec<usize>) = worn
                    .iter()
                    .filter_map(|model| by_path.get(model.as_str()))
                    .flatten()
                    .copied()
                    .partition(|&part| gory[part]);
                let (mut min, mut max) = ([0.0f32; 3], [0.0f32; 3]);
                for &part in &parts {
                    for a in 0..3 {
                        min[a] = min[a].min(bounds[part].0[a]);
                        max[a] = max[a].max(bounds[part].1[a]);
                    }
                }
                let center: [f32; 3] = std::array::from_fn(|a| (min[a] + max[a]) * 0.5);
                let radius = (0..3)
                    .map(|a| ((max[a] - min[a]) * 0.5).powi(2))
                    .sum::<f32>()
                    .sqrt()
                    // Marge pour ce que l'animation fait déborder : un bras qui se lève sort de
                    // la boîte du repos, et une sphère ajustée ferait disparaître l'habitant en
                    // bord d'écran au moment précis où il bouge.
                    * 1.25;
                let radius = radius.max(1.0);
                let (fade_to, fade_band) = fade(radius);
                let rig = parts.first().map_or(0, |&part| catalogue_rig[part]);
                Outfit { rig, parts, caps, center, radius, fade_to, fade_band }
            })
            .collect();

        // Assez d'emplacements pour que la tenue la plus fournie tienne pour chaque habitant en
        // scène. La borne haute protège d'un mod dont un personnage porterait cent pièces.
        let per_person = outfits.iter().map(|o| o.parts.len()).max().unwrap_or(0).min(32) + arsenal::WEAPON_SLOTS;

        let crowd = Crowd::new(people.crowd);
        let crowd_size = crowd.people().len();
        // Une cabane d'un seul habitant n'en réserve pas pour vingt-quatre.
        // Et de quoi montrer la chair d'une poignée de corps entamés.
        const GORE_SLOTS: usize = 32;
        let company = GUESTS_ON_STAGE.min(people::STAGE_SIZE.saturating_sub(crowd.people().len())) * per_person.max(GUEST_PARTS);
        let slots = people::STAGE_SIZE.min(crowd.people().len()) * per_person + company + GORE_SLOTS;
        let animators = crowd
            .people()
            .iter()
            .map(|who| {
                let rig = &rigs.list[outfits.get(who.body).map_or(0, |o| o.rig)];
                let build = if rig.human { build_of(who) } else { animator::Build::Male };
                (animator::Animator::new(&rig.moves, build, who.phase), who.yaw)
            })
            .collect();
        Cast {
            rig: rigs.human().clone(),
            rigs,
            dirty: true,
            footfalls: Vec::new(),
            synced: false,
            round: 0,
            morgue: Default::default(),
            complexions: vec![super::skin::Complexion::healthy(); crowd.people().len()],
            parts,
            origins,
            faces,
            slices: HashMap::new(),
            tears: Vec::new(),
            outfits,
            by_model: by_path.into_iter().map(|(path, parts)| (path.to_string(), parts)).collect(),
            wardrobe: people.wardrobe,
            animators,
            gazes: vec![Gaze::default(); crowd.people().len()],
            sights: crowd.people().iter().map(|who| face::look::Sight::new(who.reference)).collect(),
            partner: None,
            poises: vec![Poise::default(); crowd.people().len()],
            lively: false,
            tuning: Default::default(),
            elapsed: 0.0,
            crowd,
            handle_base,
            capacity: crowd_size + GUESTS,
            filled: vec![None; slots],
            hidden: Vec::new(),
            skinned: vec![Vec::new(); slots],
            auras: HashMap::new(),
            veiled: vec![None; slots],
            spheres: Vec::new(),
            heads: Vec::new(),
            facings: Vec::new(),
            arsenal: HashMap::new(),
            drapery: Default::default(),
            drawn: HashMap::new(),
            repertoire: Default::default(),
            muzzles: Vec::new(),
            navigation,
            slot_base: 0,
        }
    }

    /// Les formes de cette scène : modèle, sous-maillage, et nombre d'indices.
    pub(super) fn shapes(&self) -> impl Iterator<Item = (usize, usize, u32)> + '_ {
        self.origins.iter().map(|&(model, sub, part)| (model, sub, self.parts[part].indices.len() as u32))
    }

    /// Remplace la géométrie des morceaux du modèle `model`, et dit s'il y en avait. La scène se
    /// redistribue à la prochaine image, ce qui réinstalle les emplacements à leur nouvelle taille.
    pub(super) fn reshape(&mut self, model: usize, shapes: Vec<Shape>) -> bool {
        let mut changed = false;
        for shape in shapes {
            let known = self.origins.iter().find(|&&(m, sub, _)| (m, sub) == (model, shape.sub));
            let Some(&(_, _, part)) = known else { continue };
            self.faces.parts[part] = shape.morphs;
            self.faces.folds.remove(&part);
            self.drapery.forget(part);
            let part = &mut self.parts[part];
            part.positions = shape.positions;
            part.normals = shape.normals;
            part.vertices = shape.vertices;
            part.indices = shape.indices;
            part.hold = shape.hold;
            part.sections = shape.sections;
            changed = true;
        }
        if changed {
            self.slices.clear();
        }
        self.dirty |= changed;
        changed
    }

    /// Réserve dans le renderer les emplacements de cette scène, rattachés au lieu `location`.
    ///
    /// À appeler avant `finalize_scene`, qui construit l'index des emplacements.
    pub(super) fn reserve(&mut self, renderer: &mut Renderer, location: u16) {
        self.slot_base = renderer.reserve_cast(self.filled.len(), location);
    }

    /// La matrice et la sphère qu'un habitant a quand il n'est pas en scène.
    ///
    /// Un absent est écrasé sur place, un mort couché sur le flanc.
    fn statue(&self, person: usize) -> ([[f32; 4]; 4], ([f32; 3], f32)) {
        let who = &self.crowd.people()[person];
        // Sa poupée est déjà couchée : c'est la pose qui le dit, pas la matrice.
        if self.crowd.on_stage().binary_search(&person).is_ok()
            && who.presence != people::Presence::Absent
            && let Some(sphere) = self.morgue.sphere(person, who.position)
        {
            return (self.standing(person).0, sphere);
        }
        self.block(person)
    }

    /// Sa matrice et sa sphère, debout à sa place.
    fn standing(&self, person: usize) -> ([[f32; 4]; 4], ([f32; 3], f32)) {
        let who = &self.crowd.people()[person];
        let matrix = shaders::create_instance_raw(self.placed(person), [0.0, 0.0, who.yaw], who.scale, 0.0, 0).model_matrix;
        let outfit = &self.outfits[who.body];
        (matrix, (transform_point(&matrix, outfit.center), outfit.radius * who.scale.abs().max(1e-3)))
    }

    /// Les mêmes pour la statue d'un bloc : un mort y est couché sur le flanc.
    fn block(&self, person: usize) -> ([[f32; 4]; 4], ([f32; 3], f32)) {
        let who = &self.crowd.people()[person];
        let (standing, sphere) = self.standing(person);
        let outfit = &self.outfits[who.body];
        let down = self.repertoire.toppled.get(&person).copied();
        let matrix = match (who.presence, fallen(who.presence).or(down)) {
            (people::Presence::Absent, _) => crushed(who.position),
            // La levée : de quoi poser le flanc sur le sol, un sixième de la hauteur du corps.
            (_, Some(progress)) => topple(standing, progress, outfit.center[2] / 3.0),
            _ => standing,
        };
        // Couché, le corps s'étend sur le côté : la sphère grandit d'autant.
        let sphere = match who.presence {
            people::Presence::Fallen(_) => (sphere.0, sphere.1 * 1.5),
            _ => sphere,
        };
        (matrix, sphere)
    }

    /// Où se tient sa racine : sa position, sauf quand il s'assoit, où la séquence l'emmène du
    /// repère du meuble jusqu'au siège.
    fn placed(&self, person: usize) -> [f32; 3] {
        let who = &self.crowd.people()[person];
        let Some(sitting) = who.sitting else { return who.position };
        let Some(seat) = self.crowd.seats().get(sitting.seat) else { return who.position };
        let [right, ahead] = self.rig_of(person).sits.offset(seat.kind, sitting.stage, sitting.time);
        let (sin, cos) = who.yaw.sin_cos();
        let scale = who.scale;
        [
            who.position[0] + (right * cos + ahead * sin) * scale,
            who.position[1] + (-right * sin + ahead * cos) * scale,
            who.position[2],
        ]
    }

    /// Donne à la scène les places où s'asseoir de sa zone : voir [`seats_of`].
    pub(super) fn set_seats(&mut self, seats: Vec<people::Seat>) {
        let settle = self.rig.sits.durations();
        self.crowd.set_seats(seats, settle);
        if !self.crowd.seats().is_empty() {
            println!("[World] {} place(s) où s'asseoir.", self.crowd.seats().len());
        }
    }

    /// Le squelette de cet habitant : celui des humanoïdes, ou celui de sa créature.
    fn rig_of(&self, person: usize) -> &Rig {
        &self.rigs.list[self.outfits[self.crowd.people()[person].body].rig]
    }

    /// La morphologie dont cet habitant prend les pas. Une créature n'en a qu'une.
    fn build(&self, person: usize) -> animator::Build {
        match self.rig_of(person).human {
            true => build_of(&self.crowd.people()[person]),
            false => animator::Build::Male,
        }
    }

    /// Met chaque habitant dans l'état que les scripts lui donnent : là ou absent (`Enable`,
    /// `Disable`, et ceux qui sont désactivés au départ), vivant ou mort. Rend combien ont changé.
    ///
    /// Une statue suit aussitôt ; la scène animée se redistribue à l'image suivante.
    ///
    /// `seated` donne le meuble où les scripts l'ont fait asseoir (`machine.sit`), ou zéro.
    pub fn sync(
        &mut self,
        renderer: &mut Renderer,
        present: impl Fn(u32) -> bool,
        dead: impl Fn(u32) -> bool,
        health: impl Fn(u32) -> f32,
        seated: impl Fn(u32) -> u32,
        mobility: impl Fn(u32) -> (Option<Limp>, f32),
    ) -> usize {
        // Assis ou debout selon les scripts. Ceux qui s'assoient d'eux-mêmes ne sont pas concernés :
        // les scripts ne les ont assis sur rien, et un zéro ne les fait pas lever.
        for person in 0..self.crowd.people().len() {
            let who = &self.crowd.people()[person];
            if who.reference == 0 {
                continue;
            }
            let furniture = seated(who.reference);
            let scripted = who.sitting.is_some_and(|s| s.stay.is_infinite());
            if furniture != 0 || scripted {
                self.crowd.seat(person, furniture);
            }
        }
        let mut changed = 0;
        // La première fois, chaque statue qui n'est pas debout est remise à sa place : celles des
        // désactivés au départ ont été posées au chargement comme les autres.
        let first = !std::mem::replace(&mut self.synced, true);
        let eye = renderer.camera().position;
        self.round = (self.round + 1) % FAR_ROUND;
        for person in 0..self.crowd.people().len() {
            let who = &self.crowd.people()[person];
            let reference = who.reference;
            if reference == 0 {
                continue;
            }
            // Le Mojave a sept cents habitants. Ceux qu'on ne distingue pas passent à tour de rôle.
            if !first && person % FAR_ROUND != self.round && super::distance2(who.position, eye) > FAR_AWAY * FAR_AWAY {
                continue;
            }
            self.complexions[person].health = health(reference);
            let (limp, stride) = mobility(reference);
            self.crowd.set_mobility(person, limp, stride);
            let moved = self.crowd.set_presence(person, present(reference), dead(reference));
            let standing = self.crowd.people()[person].presence == people::Presence::Here;
            if !moved && !(first && !standing) {
                continue;
            }
            changed += 1;
            if !self.hidden.contains(&person) {
                let (matrix, sphere) = self.statue(person);
                renderer.move_body(self.handle_base + person as u32, matrix, sphere);
            }
        }
        if first {
            // Ceux qui l'étaient à l'arrivée n'ont pas à tomber sous nos yeux.
            self.crowd.lay_the_dead();
        }
        if changed > 0 {
            self.dirty = true;
        }
        changed
    }
}

/// Combien de gens peuvent entrer dans un lieu où rien ne les prévoyait : les compagnons du joueur, un
/// humain et un robot ou un chien, et ceux qu'un script emmène. Chacun demande son numéro de corps.
pub(super) const GUESTS: usize = 8;
/// Et combien peuvent s'y montrer ensemble dans une pièce qui ne compte personne d'autre.
const GUESTS_ON_STAGE: usize = 3;
/// Un habitant armé et coiffé fait une vingtaine de morceaux.
const GUEST_PARTS: usize = 24;

/// Un habitant lointain est revu une image sur seize, soit quatre fois par seconde au moins.
const FAR_ROUND: usize = 16;
/// Trois cellules.
const FAR_AWAY: f32 = 3.0 * crate::formats::esm::CELL_SIZE;

/// Où poser une instance d'un modèle : sa position, ses trois angles d'Euler, son échelle.
pub(super) type Placement = ([f32; 3], [f32; 3], f32);

/// Toutes les instances d'un même modèle, regroupées pour n'en lire le fichier qu'une fois.
pub(super) type ModelPlacements = HashMap<String, Vec<Placement>>;

/// Combien d'habitants la zone contient, et ce qu'on a su en faire.
#[derive(Debug, Default)]
pub(super) struct PeopleStats {
    placed: usize,
    /// Personnages dont au moins un vêtement de l'inventaire a fourni un modèle.
    clothed: usize,
    /// Créatures, qui portent leur maillage entier et n'ont donc ni race ni vêtements.
    creatures: usize,
    /// Références d'acteur dont on n'a pu tirer aucun maillage.
    without_body: usize,
    /// Nombre de silhouettes différentes parmi les personnages habillés.
    ///
    /// C'est la mesure du déroulé des listes de niveau : une liste mal tirée rend le même
    /// vêtement à tout le monde, et ce compte tombe alors à un ou deux pour toute une ville.
    distinct: usize,
    /// Les habitants, dans l'ordre où ils ont été posés. `Person::body` désigne une entrée de
    /// `wardrobe`.
    crowd: Vec<Person>,
    /// Le vestiaire : la liste de modèles de chaque tenue distincte.
    wardrobe: Vec<Vec<String>>,
    /// Pour chaque modèle, quel habitant occupe chacune de ses instances, dans l'ordre où elles
    /// ont été versées dans `by_model`.
    ///
    /// C'est le seul lien entre un habitant et sa statue, et il permet de l'escamoter le temps
    /// qu'il est animé — faute de quoi on le verrait deux fois, immobile et vivant.
    wearers: HashMap<String, Vec<usize>>,
    /// Le squelette de chaque pièce de créature, par chemin de modèle.
    pub(super) skeletons: HashMap<String, String>,
}

impl PeopleStats {
    /// Combien d'habitants ont un corps.
    pub(super) fn population(&self) -> usize {
        self.crowd.len()
    }

    /// Combien de références d'acteur n'ont donné aucun maillage.
    pub(super) fn without_body(&self) -> usize {
        self.without_body
    }

    /// Qui porte chaque instance de ce modèle, ou `None` s'il n'habille personne.
    pub(super) fn wearers(&self, model: &str) -> Option<&[usize]> {
        self.wearers.get(model).map(Vec::as_slice)
    }

    /// Donne à chaque statue la teinte de peau de son porteur, si cette surface en attend une.
    pub(super) fn flesh(&self, model: &str, material: &nif::NifMaterial, instances: &mut [shaders::InstanceRaw]) {
        let Some(wearers) = self.wearers(model).filter(|w| w.len() == instances.len()) else { return };
        if face::awaits_complexion(model, material) {
            for (instance, &who) in instances.iter_mut().zip(wearers) {
                face::flesh(instance, self.crowd[who].complexion);
            }
        }
    }
}

/// Ce qu'une référence offre au réticule, si elle offre quelque chose.
///
/// Deux conditions, et la seconde a été trouvée en jeu. **Ce qu'on peut activer** : les portes,
/// activateurs, conteneurs, terminaux et meubles le sont par nature, tout ce qui se ramasse
/// aussi, et tout ce qui porte un script, puisque son bloc `OnActivate` n'aurait sinon aucun
/// moyen d'être atteint.
/// **Ce qu'on peut voir** : un objet sans maillage affichable ne se vise pas.
///
/// Le jeu pose devant ses portes des volumes de déclenchement — des `ACTI` sans modèle, qui se
/// déclenchent au passage et non à la main. Sans la seconde condition, le réticule posé sur la
/// porte du Prospector Saloon annonçait « Activer Déclencheur de Sortie du Prospector Saloon » et
/// la touche E ne faisait rien : le volume, plus proche le long du rayon, prenait la porte de
/// vitesse. On ne vise pas ce qui n'a pas de corps.
pub(crate) fn activatable(contents: &esm::EsmContents, r: &esm::Reference) -> Option<Activatable> {
    let base = contents.base_objects.get(&r.base_id)?;
    if skip_reason(&base.model).is_some() {
        return None;
    }
    let scripted = contents.object_scripts.contains_key(&r.base_id);
    let portable = contents.items.contains_key(&r.base_id);
    if !scripted && !portable && !matches!(&base.kind, b"DOOR" | b"ACTI" | b"CONT" | b"TERM" | b"TACT" | b"FURN") {
        return None;
    }
    // Un activateur sans nom ni script est un décor qu'animent les scripts des autres : 72 dans le
    // jeu, les halos d'enseigne et les pupitres. Le projecteur du satellite d'Old World Blues,
    // posé au même point que lui, le dérobait au réticule.
    if matches!(&base.kind, b"ACTI" | b"TACT") && !scripted && contents.name_of(r).is_none_or(|name| name.trim().is_empty()) {
        return None;
    }
    let rotation = shaders::placement_rotation(r.rotation);
    let placed = nif::NifTransform { rotation, translation: r.position, scale: r.scale };
    let centre = contents.door_centres.get(&r.base_id).map(|&centre| placed.apply_point(centre));
    // Une porte qui mène ailleurs ne s'ouvre jamais sur place : sa boîte ne bouge pas.
    let leaf = r.teleport.and(contents.door_boxes.get(&r.base_id)).map(|&[low, high]| Leaf { placed, low, high });
    Some(Activatable {
        form: r.form_id,
        position: r.position,
        centre,
        leaf,
        name: contents.name_of(r).unwrap_or_default().to_string(),
        kind: base.kind,
        teleport: r.teleport,
        open_sound: contents.object_sounds.get(&r.base_id).map_or(0, |s| s.open),
        close_sound: contents.object_sounds.get(&r.base_id).map_or(0, |s| s.close),
        verb: [r.form_id, r.base_id].iter().find_map(|id| contents.action_texts.get(id)).cloned()
            .or_else(|| contents.beds.contains(&r.base_id).then(|| contents.text("sTargetTypeSleep", "Dormir").to_string())),
        item: if portable { r.base_id } else { 0 },
        count: r.count,
    })
}

/// Donne aux objets qu'on vise la forme de leur modèle, partagée entre toutes ses copies.
pub(super) fn outline<'a>(
    reachables: &mut Reachables,
    contents: &esm::EsmContents,
    references: impl Iterator<Item = &'a esm::Reference>,
    models: &HashMap<&str, &[nif::NifSubMesh]>,
) {
    let mut known: HashMap<&str, Option<Arc<Outline>>> = HashMap::new();
    for r in references {
        let Some(base) = contents.base_objects.get(&r.base_id) else { continue };
        if reachables.get(r.form_id).is_none() {
            continue;
        }
        let shape = known.entry(&base.model).or_insert_with(|| models.get(base.model.as_str()).and_then(|parts| Outline::of(parts)));
        if let Some(shape) = shape {
            let rotation = shaders::placement_rotation(r.rotation);
            reachables.outline(r.form_id, shape.clone(), &nif::NifTransform { rotation, translation: r.position, scale: r.scale });
        }
    }
    let (shaped, bare) = reachables.shapeless();
    if !bare.is_empty() {
        let some: Vec<String> = bare.iter().take(5).map(|i| format!("{:08X} {}", i.form, i.name)).collect();
        println!("[Réticule] {shaped} objet(s) visés sur leur forme, {} sans modèle visible : {}.", bare.len(), some.join(", "));
    }
}

/// Ce qu'un personnage de base donne à dessiner, et comment on y est arrivé.
#[derive(Default, Clone)]
pub(super) struct Dressed {
    pub models: Vec<String>,
    /// Le squelette d'une créature (`MODL`), qui porte ses pièces ; `None` pour un humanoïde.
    pub skeleton: Option<String>,
    pub clothed: bool,
    pub creature: bool,
    /// Nom affiché du personnage, pour dire qui peuple la zone.
    pub name: String,
    pub female: bool,
    /// Sa couleur de peau, que ses vêtements partagés ne connaissent pas.
    pub complexion: Option<face::Complexion>,
    /// Ses paquets d'IA, par priorité décroissante.
    pub packages: Vec<u32>,
}

/// Assemble le corps d'un personnage de base, suivant la règle du jeu.
///
/// La race donne un corps complet, puis chaque vêtement porté **remplace** les morceaux qu'il
/// recouvre. Un manteau qui couvre le torse et les deux mains (`BMDT` = torse | main gauche | main
/// droite) fournit un seul maillage à la place des trois, ce qui est exactement pourquoi les mains
/// nues ne dépassent pas d'une manche.
///
/// `on_head` recueille les modèles **accrochés** à l'os de la tête plutôt que posés : les
/// coiffures. Leurs sommets sont rangés à l'échelle d'un crâne, autour de l'origine ; posés tels
/// quels à la position du personnage, ils lui feraient un tas de cheveux entre les pieds.
pub(super) fn dress(
    vfs: &VirtualFileSystem,
    contents: &esm::EsmContents,
    base_id: u32,
    on_head: &mut HashSet<String>,
) -> Dressed {
    match contents.resolved_actor(base_id) {
        Some(actor) => {
            let mut dressed = dress_actor(contents, &actor, base_id, on_head);
            if dressed.clothed {
                dressed.complexion = face::complexion(vfs, contents, face::face_owner(&actor, base_id));
            }
            dressed
        }
        None => Dressed::default(),
    }
}

/// [`dress`], pour un personnage déjà résolu : celui du plugin, ou le joueur tel que le
/// Reflectron le refait. `base_id` est celui dont il porte le visage.
pub(super) fn dress_actor(
    contents: &esm::EsmContents,
    actor: &esm::Actor,
    base_id: u32,
    on_head: &mut HashSet<String>,
) -> Dressed {
    dress_in(contents, actor, base_id, &contents.worn(actor, base_id), on_head)
}

/// [`dress_actor`], dans une tenue choisie : ses pièces, celles qui comptent le plus d'abord.
pub(super) fn dress_in(
    contents: &esm::EsmContents,
    actor: &esm::Actor,
    base_id: u32,
    worn: &[u32],
    on_head: &mut HashSet<String>,
) -> Dressed {
    use esm::biped;

    // Une créature porte son maillage entier : ni race ni vêtements à composer.
    let Some(race) = contents.races.get(&actor.race) else {
        // Le squelette ne porte aucune géométrie : ce sont les pièces de `NIFZ` qu'on dessine.
        // Sans elles, le modèle tel quel, comme avant qu'on sache les lire.
        let models = match actor.parts.is_empty() {
            false => actor.parts.clone(),
            true => Vec::from_iter((!actor.model.is_empty()).then(|| actor.model.clone())),
        };
        return Dressed {
            skeleton: (!actor.parts.is_empty()).then(|| actor.model.clone()),
            models,
            creature: !actor.model.is_empty(),
            clothed: false,
            name: actor.name.clone(),
            female: actor.female,
            packages: actor.packages.clone(),
            complexion: None,
        };
    };

    let mut models = Vec::new();
    let mut covered = 0u32;
    // Ce qui porte le visage — le crâne, les yeux, la coiffure, la peau — se charge sous une clé
    // propre au personnage : chacun a sa forme et sa teinte. Voir `face`.
    let owner = face::face_owner(actor, base_id);

    // Les vêtements portés, la tenue d'abord : voir `EsmContents::worn`.
    for item in worn {
        let Some(armor) = contents.armors.get(item) else { continue };
        if let Some(model) = armor.model(actor.female) {
            models.push(face::outfit_key(contents, actor, model));
            covered |= armor.slots;
        }
    }
    let clothed = !models.is_empty();

    // Puis la peau, partout où le tissu ne va pas.
    let hat = covered & biped::HAT != 0;
    let own = |path: &str| face::model_key(owner, hat, path);
    let body = race.body(actor.female);
    // Le crâne ne disparaît que sous ce qui couvre la tête entière — casques intégraux et
    // masques, 18 armures du plugin. Un chapeau ou une capuche ne couvre que les cheveux : en
    // masquant le crâne avec eux, comme le faisait la première version, chaque chapeau de la
    // Mojave coiffait un personnage sans tête, dont on voyait les yeux flotter dans le vide.
    for (slot, part) in [
        (biped::HEAD, &body.head),
        (biped::UPPER_BODY, &body.upper_body),
        (biped::LEFT_HAND, &body.left_hand),
        (biped::RIGHT_HAND, &body.right_hand),
    ] {
        if covered & slot == 0 {
            models.extend(part.as_deref().map(own));
        }
    }

    // Les pièces du visage sont centrées sur la tête, comme les coiffures.
    if covered & biped::HEAD == 0 {
        // L'avatar ne parle pas. Ses lèvres closes cachent l'intérieur de la bouche.
        let mouth = body.mouth.iter().filter(|_| owner & 0xFF00_0000 != face::PLAYER_FACES);
        for path in body.eyes.iter().chain(mouth).flatten() {
            let key = own(path);
            on_head.insert(key.clone());
            models.push(key);
        }
        for id in &actor.head_parts {
            if let Some(part) = contents.base_objects.get(id).filter(|p| &p.kind == b"HDPT") {
                let key = own(&part.model);
                if !models.contains(&key) {
                    on_head.insert(key.clone());
                    models.push(key);
                }
            }
        }
    }

    // Enfin la coiffure, si rien ne la couvre. Un personnage n'en déclare presque jamais
    // — c'est la race qui en donne une par défaut, et sans elle toute la Mojave est chauve.
    if covered & biped::HAIR == 0 {
        let hair = match actor.hair {
            0 => race.hair(actor.female),
            own => own,
        };
        if let Some(hair) = contents.hairs.get(&hair) {
            let key = own(&hair.model);
            on_head.insert(key.clone());
            models.push(key);
        }
    }
    Dressed {
        models,
        skeleton: None,
        clothed,
        creature: false,
        name: actor.name.clone(),
        female: actor.female,
        packages: actor.packages.clone(),
        complexion: None,
    }
}

/// Pose un habitant dans `by_model`, l'inscrit dans `people`, et dit s'il avait un corps à montrer.
///
/// Le chemin court, celui des cellules closes : pas de recensement ni de paquets d'IA — une pièce
/// n'a pas de plan de marche lu, et ses habitants respirent à leur place sans la quitter. Mais le
/// même vestiaire partagé que dehors, et le même lien entre un habitant et sa statue : c'est ce
/// qui permet de la lui retirer pendant qu'il est animé.
pub(super) fn enlist(
    vfs: &VirtualFileSystem,
    contents: &esm::EsmContents,
    room: u32,
    actor_ref: &esm::Reference,
    landmarks: &HashMap<u32, ([f32; 3], u32)>,
    by_model: &mut ModelPlacements,
    on_head: &mut HashSet<String>,
    people: &mut PeopleStats,
) -> bool {
    let dressed = dress(vfs, contents, actor_ref.base_id, on_head);
    if dressed.models.is_empty() {
        people.without_body += 1;
        return false;
    }
    people.placed += 1;
    let body = match people.wardrobe.iter().position(|worn| *worn == dressed.models) {
        Some(known) => known,
        None => {
            people.wardrobe.push(dressed.models.clone());
            people.wardrobe.len() - 1
        }
    };
    let person = people.crowd.len();
    let mut who = Person::new(
        actor_ref.position,
        actor_ref.rotation[2],
        actor_ref.scale,
        body,
        actor_ref.base_id,
    );
    who.female = dressed.female;
    who.complexion = dressed.complexion;
    who.reference = actor_ref.form_id;
    who.duties = day_of(contents, actor_ref, &dressed.packages, |form| landmarks.get(&form).copied(), Some(room));
    // Désactivé au départ : absent jusqu'à ce qu'un script le fasse paraître.
    if actor_ref.initially_disabled {
        who.presence = people::Presence::Absent;
    }
    people.crowd.push(who);
    if let Some(skeleton) = &dressed.skeleton {
        for model in &dressed.models {
            people.skeletons.insert(model.clone(), skeleton.clone());
        }
    }

    for model in &dressed.models {
        by_model
            .entry(model.clone())
            .or_default()
            // Un personnage n'est jamais penché : le jeu ne retient de sa référence que le lacet.
            .push((actor_ref.position, [0.0, 0.0, actor_ref.rotation[2]], actor_ref.scale));
        people.wearers.entry(model.clone()).or_default().push(person);
    }
    true
}

/// Les paquets et chaque maillon d'une patrouille ont déjà leurs repères
/// dans l'index des déplacements. Comme pour une pièce, rester dans ce lieu.
fn outdoor_landmark(contents: &esm::EsmContents, form: u32) -> Option<([f32; 3], u32)> {
    let spot = contents.places.get(&form)?;
    (spot.place == 0).then(|| (spot.position, contents.links.get(&form).copied().unwrap_or(0)))
}

/// Résout les références d'acteurs de la zone en maillages, et les verse dans `by_model`.
///
/// L'assemblage suit la règle du jeu : la race donne un corps complet, puis chaque vêtement porté
/// **remplace** les morceaux qu'il recouvre. Un manteau qui couvre le torse et les deux mains
/// (`BMDT` = torse | main gauche | main droite) fournit un seul maillage à la place des trois, ce
/// qui est exactement pourquoi les mains nues ne dépassent pas d'une manche.
///
/// `on_head` recueille les modèles qui ne sont pas habillés mais **accrochés** à l'os de la tête :
/// les coiffures. Leurs sommets sont rangés autour de l'origine, à l'échelle d'un crâne ; posés
/// tels quels à la position du personnage, ils lui feraient un tas de cheveux entre les pieds.
fn place_actors(
    vfs: &VirtualFileSystem,
    contents: &esm::EsmContents,
    worldspace_id: u32,
    config: &WorldConfig,
    in_region: &dyn Fn(&[f32; 3]) -> bool,
    by_model: &mut ModelPlacements,
    on_head: &mut HashSet<String>,
) -> PeopleStats {
    let mut stats = PeopleStats::default();
    // Un même figurant est posé des dizaines de fois sur la carte ; sa tenue ne se résout qu'une
    // fois, et le résultat sert à toutes ses copies.
    let mut outfits: HashMap<u32, Dressed> = HashMap::new();
    // Qui habite la zone. Un recensement dit d'un coup d'œil si les habitants sont ceux qu'on
    // attend — et repère un modèle entier qui manquerait à l'appel.
    let mut census: HashMap<String, usize> = HashMap::new();
    let mut wardrobe: Vec<Vec<String>> = Vec::new();

    // Et ceux qu'un script peut faire venir d'ailleurs.
    for actor_ref in contents.actor_refs.iter().chain(contents.travellers.get(&0).into_iter().flatten()) {
        if actor_ref.worldspace != worldspace_id || !in_region(&actor_ref.position) {
            continue;
        }
        // Les désactivés au départ montent aussi : un script les fera paraître (les geckos du
        // tutoriel de Sunny Smiles, que l'étape 25 de VCG02 active). C'est la machine qui dit
        // ensuite qui est là — voir `Cast::sync`.
        let _ = config.include_disabled;

        let outfit = outfits
            .entry(actor_ref.base_id)
            .or_insert_with(|| dress(vfs, contents, actor_ref.base_id, on_head));

        if outfit.models.is_empty() {
            stats.without_body += 1;
            continue;
        }
        stats.placed += 1;
        stats.clothed += usize::from(outfit.clothed);
        stats.creatures += usize::from(outfit.creature);
        if !outfit.name.is_empty() {
            *census.entry(outfit.name.clone()).or_default() += 1usize;
        }

        // Deux figurants habillés pareil partagent leur entrée de vestiaire : la géométrie de
        // repos ne se garde donc qu'une fois, et la scène animée n'en duplique rien.
        let dressed = match wardrobe.iter().position(|worn| *worn == outfit.models) {
            Some(known) => known,
            None => {
                wardrobe.push(outfit.models.clone());
                wardrobe.len() - 1
            }
        };
        let person = stats.crowd.len();
        let mut who = Person::new(
            actor_ref.position,
            actor_ref.rotation[2],
            actor_ref.scale,
            dressed,
            actor_ref.base_id,
        );
        who.female = outfit.female;
        who.complexion = outfit.complexion;
        who.reference = actor_ref.form_id;
        who.duties = day_of(contents, actor_ref, &outfit.packages, |form| outdoor_landmark(contents, form), None);
        // Absent jusqu'à ce que la machine dise le contraire.
        if actor_ref.initially_disabled {
            who.presence = people::Presence::Absent;
        }
        stats.crowd.push(who);
        if let Some(skeleton) = &outfit.skeleton {
            for model in &outfit.models {
                stats.skeletons.insert(model.clone(), skeleton.clone());
            }
        }

        for model in &outfit.models {
            by_model
                .entry(model.clone())
                .or_default()
                // Un personnage n'est jamais penché : le jeu ne retient de sa référence que le
                // lacet, les deux autres angles étant réservés au ragdoll.
                .push((actor_ref.position, [0.0, 0.0, actor_ref.rotation[2]], actor_ref.scale));
            stats.wearers.entry(model.clone()).or_default().push(person);
        }
    }
    stats.wardrobe = wardrobe;

    stats.distinct = outfits
        .values()
        .filter(|outfit| outfit.clothed)
        .map(|outfit| outfit.models.clone())
        .collect::<HashSet<Vec<String>>>()
        .len();

    let mut ranked: Vec<(String, usize)> = census.into_iter().collect();
    ranked.sort_by_key(|(name, count)| (std::cmp::Reverse(*count), name.clone()));
    if !ranked.is_empty() {
        let listed: Vec<String> = ranked
            .iter()
            .take(6)
            .map(|(name, count)| match count {
                1 => name.clone(),
                n => format!("{name} x{n}"),
            })
            .collect();
        println!("[World] Recensement : {}.", listed.join(", "));
    }

    stats
}

/// Recense les scripts à partir des résultats du chargement de la machine.
fn report_scripts(
    contents: &esm::EsmContents, machine: &script::Machine, reachables: &Reachables, analysis: script::Analysis,
) {
    if contents.scripts.is_empty() {
        return;
    }

    let mut object = 0;
    let mut quest = 0;
    let mut effect = 0;
    let mut sourceless = 0;
    for script in contents.scripts.values() {
        match script.kind {
            esm::ScriptKind::Object => object += 1,
            esm::ScriptKind::Quest => quest += 1,
            esm::ScriptKind::Effect => effect += 1,
        }
        if script.source.trim().is_empty() {
            sourceless += 1;
        }
    }
    let lines: usize = contents.scripts.values().map(|s| s.source.lines().count()).sum();
    println!(
        "[World] {} script(s) : {object} d'objet, {quest} de quête, {effect} d'effet ; \
         {lines} lignes de source, {sourceless} sans source. {} objet(s) en portent un.",
        contents.scripts.len(),
        contents.object_scripts.len(),
    );

    let script::Analysis { blocks, statements, disagreements, fragments, failures, fragment_failures, elapsed } = analysis;
    println!(
        "[World] Analyse : {}/{} script(s) et {}/{fragments} script(s) d'étape lus en {:.2?} — \
         {blocks} blocs, {statements} instructions de premier niveau, {disagreements} table(s) de \
         variables en désaccord avec le bytecode livré.",
        contents.scripts.len() - failures.len(),
        contents.scripts.len(),
        fragments - fragment_failures.len(),
        elapsed,
    );
    for bad in failures.iter().chain(&fragment_failures).take(8) {
        eprintln!("[World]   script illisible : {bad}");
    }
    if failures.len() + fragment_failures.len() > 8 {
        eprintln!("[World]   ... et {} autre(s).", failures.len() + fragment_failures.len() - 8);
    }

    let stages: usize = contents.quests.values().map(|q| q.stages.len()).sum();
    let entries = || contents.quests.values().flat_map(|q| &q.stages).flat_map(|s| &s.entries);
    let with_result = entries().filter(|e| !e.result.is_empty()).count();
    let journalled = entries().filter(|e| !e.text.is_empty()).count();
    let objectives: usize = contents.quests.values().map(|q| q.objectives.len()).sum();
    let running = contents.quests.values().filter(|q| q.start_enabled).count();
    println!(
        "[World] {} quête(s), dont {running} démarrent avec la partie : {stages} étapes portant \
         {} entrée(s) de journal ({with_result} avec un script de résultat, {journalled} avec un \
         texte), {objectives} objectifs. {} nom(s) d'éditeur indexés.",
        contents.quests.len(),
        entries().count(),
        contents.forms_by_name.len(),
    );

    // --- Ce que la machine couvre réellement ---
    //
    // Mesuré sur les appels du jeu, pas sur le nombre de fonctions écrites : implémenter cent
    // fonctions rares couvrirait moins de terrain que les dix-sept qui font la moitié des appels.
    // C'est ce pourcentage-là, et lui seul, qui dit ce qui tourne.
    let report = &machine.report;
    let unknown_calls: u32 = report.unknown.values().sum();
    println!(
        "[World] Liage : {} script(s) liés, {} instance(s) posée(s), {} objet(s) visable(s). \
         Appels résolus : {} tenus, {} reconnus sans effet, {unknown_calls} inconnus — \
         {:.1} % des appels du jeu tombent sur une fonction tenue.",
        machine.routine_count(),
        machine.instance_count(),
        reachables.len(),
        report.kept,
        report.pending,
        report.coverage() * 100.0,
    );

    // Les noms inconnus les plus fréquents : c'est la liste de ce qu'il reste à écrire, classée
    // par ce que ça rapporterait. Un manque appelé trois fois n'a pas le poids d'un manque appelé
    // trois cents fois.
    let mut missing: Vec<(&String, &u32)> = report.unknown.iter().collect();
    missing.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
    if !missing.is_empty() {
        let head: Vec<String> = missing.iter().take(30).map(|(n, c)| format!("{n} ({c})")).collect();
        println!(
            "[World]   {} fonction(s) inconnue(s), les plus appelées : {}.",
            missing.len(),
            head.join(", ")
        );
    }
    if !report.lost_writes.is_empty() {
        // Une écriture sans destination ne fausse rien tant qu'elle reste rare, mais elle ne doit
        // jamais passer inaperçue : c'est une variable que quelqu'un croit avoir posée. On les
        // groupe par destination, parce que cent écritures vers le même nom sont un seul défaut.
        let mut by_name: HashMap<&str, u32> = HashMap::new();
        for write in &report.lost_writes {
            *by_name.entry(write.as_str()).or_default() += 1;
        }
        let mut ranked: Vec<(&&str, &u32)> = by_name.iter().collect();
        ranked.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        println!(
            "[World]   {} affectation(s) sans destination résolue vers {} nom(s) distinct(s) : {}.",
            report.lost_writes.len(),
            by_name.len(),
            ranked.iter().take(8).map(|(n, c)| format!("{n} (x{c})")).collect::<Vec<_>>().join(", ")
        );
    }

    // Les portes. Trois nombres, et l'écart entre eux dit exactement ce qui manque encore.
    //
    // Où mènent les portes. Une porte n'est franchissable que si l'on sait ouvrir la cellule où
    // se trouve sa jumelle : un extérieur déjà chargé, ou une cellule close que le moteur monte à
    // la demande. Ce qui reste, ce sont les portes menant dehors *hors* de la zone chargée.
    let placed: Vec<&esm::Reference> =
        contents.references.iter().filter(|r| r.teleport.is_some()).collect();
    let in_zone = placed.iter().filter(|r| reachables.get(r.form_id).is_some()).count();
    let toward_inside = placed
        .iter()
        .filter(|r| {
            r.teleport
                .and_then(|t| contents.door_cells.get(&t.door))
                .is_some_and(|cell| contents.interiors.contains_key(cell))
        })
        .count();
    let toward_outside = placed
        .iter()
        .filter(|r| r.teleport.is_some_and(|t| reachables.get(t.door).is_some()))
        .count();
    println!(
        "[World] Portes : {} extérieure(s) mènent ailleurs sur les 1 108 du plugin, {in_zone} \
         posée(s) dans la zone chargée. {toward_inside} donnent sur une cellule close, montée à \
         la demande ; {toward_outside} ressortent à un autre endroit du dehors déjà chargé.",
        placed.len(),
    );
    println!(
        "[World] {} cellule(s) close(s) lues, {} référence(s) et {} habitant(s) dedans, \
         {} atteignable(s) par une porte. Aucune n'est montée tant qu'on n'y entre pas.",
        contents.interiors.len(),
        contents.interiors.values().map(|c| c.references.len()).sum::<usize>(),
        contents.interiors.values().map(|c| c.actors.len()).sum::<usize>(),
        contents
            .door_cells
            .values()
            .filter(|cell| contents.interiors.contains_key(cell))
            .collect::<std::collections::HashSet<_>>()
            .len(),
    );
}

/// Rayon en deçà duquel un bac à sable ne vaut pas la peine d'être parcouru, en unités.
///
/// Trois dixièmes des paquets « près de ta marque » du jeu portent un rayon nul : ce sont des
/// gens qui doivent tenir exactement leur place, pas traîner autour.
const IDLE_RADIUS: f32 = 64.0;

/// Distance au-delà de laquelle un voyage n'est pas entrepris, en unités.
///
/// Les paquets de voyage du jeu visent une référence à 4 978 unités en médiane, et jusqu'à l'autre
/// bout de la carte. Un A* sur cette étendue épuiserait son budget sans rien trouver — et surtout,
/// le plan de marche du jeu n'est pas continu d'une cellule à l'autre : voir
/// [`crate::game::navigation`]. Au-delà de cette distance, le personnage tient sa marque.
const TRAVEL_REACH: f32 = 4096.0;

/// Ce que le plugin donne à faire à un personnage, traduit en occupations.
///
/// Les conditions (`CTDA`) des paquets se lisent plus tard, sur l'état de la partie : voir
/// `App::reconsider`, qui dit alors lequel de ceux-ci suivre. Sans condition, l'horaire suffit.
///
/// `room` est la cellule close où il se tient, s'il est dedans : un paquet qui l'envoie dans sa
/// propre pièce (`Cell`) le laisse alors vaquer là où il est — Trudy et Joe Cobb au Prospector
/// Saloon.
fn day_of(
    contents: &esm::EsmContents,
    actor_ref: &esm::Reference,
    packages: &[u32],
    landmark: impl Fn(u32) -> Option<([f32; 3], u32)>,
    room: Option<u32>,
) -> Vec<people::Duty> {
    use esm::package;
    use people::{Duty, Errand, Habit};

    let sandbox = |home: [f32; 3], radius: f32, habit| match radius >= IDLE_RADIUS {
        true => Errand::Sandbox { home, radius, habit },
        false => Errand::Still,
    };
    let at = |form_id: u32| landmark(form_id).map(|(position, _)| position);

    let mut duties = Vec::new();
    for id in packages {
        let Some(pack) = contents.packages.get(id) else { continue };

        // Où le paquet envoie, quand il envoie quelque part.
        let place = match pack.place {
            esm::Place::Mark | esm::Place::Current => Some(actor_ref.position),
            esm::Place::Reference(target) => at(target),
            esm::Place::Linked => at(actor_ref.linked),
            esm::Place::Cell(cell) if Some(cell) == room => Some(actor_ref.position),
            esm::Place::Cell(_) | esm::Place::Nearest(_) | esm::Place::Anywhere => None,
        };

        let errand = match pack.kind {
            // La route n'est pas dans le paquet : le personnage est lié à un premier marqueur,
            // qui est lié au suivant. Le paquet dit seulement « suis ton lien ».
            package::PATROL => {
                let (markers, loops) = esm::route_from(actor_ref.linked, &landmark);
                match markers.len() >= 2 {
                    true => Errand::Patrol { markers, next: 0, forward: true, loops },
                    // Un marqueur seul, c'est une marque où se tenir — le cas de 629 des 1 164
                    // habitants liés du jeu. Si c'est un repère, il va y faire ce que le repère demande.
                    false => match contents.bases.get(&actor_ref.linked) {
                        Some(base) if contents.gestures.markers.contains_key(base) => Errand::Patrol { markers, next: 0, forward: true, loops: false },
                        _ => Errand::Still,
                    },
                }
            }
            package::SANDBOX | package::WANDER | package::EAT | package::SLEEP => {
                let habit = match pack.kind {
                    package::EAT => Habit::Eat,
                    package::SLEEP => Habit::Sleep,
                    _ => Habit::Free,
                };
                place.map_or(Errand::Still, |home| sandbox(home, pack.radius.max(IDLE_RADIUS * 8.0), habit))
            }
            package::TRAVEL | package::FIND | package::USE_ITEM_AT => match place {
                Some(goal) if reach(actor_ref.position, goal) <= TRAVEL_REACH => {
                    Errand::Patrol { markers: vec![goal], next: 0, forward: true, loops: false }
                }
                _ => Errand::Still,
            },
            // Garder, dialoguer, tirer, suivre quelqu'un : rien qui se joue sans le reste du jeu.
            _ => Errand::Still,
        };
        duties.push(Duty { package: *id, hour: pack.hour, duration: pack.duration, errand });
    }
    duties
}

fn reach(from: [f32; 3], to: [f32; 3]) -> f32 {
    ((to[0] - from[0]).powi(2) + (to[1] - from[1]).powi(2)).sqrt()
}

/// Le relais entre les derniers rameaux d'un SpeedTree et sa silhouette.
#[derive(Clone, Copy)]
struct TreeRelay<'a> {
    panel: &'a NifSubMesh,
    end: f32,
    sphere: ([f32; 3], f32),
}

/// Résultat de la préparation parallèle d'un modèle.
struct PreparedModel {
    submeshes: Vec<NifSubMesh>,
    particle_systems: Vec<nif::NifParticleSystem>,
    /// Une entrée par référence.
    placements: Vec<Placement>,
    /// Chemin du .nif, conservé pour les diagnostics.
    path: String,
    /// Rayon englobant local, utile pour repérer les volumes techniques géants — et pour décider
    /// à quelle distance l'objet cesse d'être dessiné (cf. `ObjectFade`).
    radius: f32,
    /// Le modèle a une silhouette dans les blocs de LOD : il ne doit pas s'effacer avant eux.
    visible_when_distant: bool,
    /// La coque Havok du fichier, vide pour la végétation et les décors qu'on traverse.
    collision: nif::CollisionMesh,
    /// Les formes animables du modèle, dans leur posture d'origine. Vide pour le décor.
    rest: Vec<RestShape>,
}

impl PreparedModel {
    /// Boîte englobante du maillage visible, ou `None` s'il n'a aucun sommet.
    fn bounds(&self) -> Option<([f32; 3], [f32; 3])> {
        let mut bounds: Option<([f32; 3], [f32; 3])> = None;
        for p in self.submeshes.iter().flat_map(|s| &s.positions) {
            let (min, max) = bounds.get_or_insert((*p, *p));
            for a in 0..3 {
                min[a] = min[a].min(p[a]);
                max[a] = max[a].max(p[a]);
            }
        }
        bounds
    }
}

/// De quoi est fait un modèle libre de bouger.
pub(super) fn stuff_of(path: &str, submeshes: &[NifSubMesh]) -> Stuff {
    Stuff { model: path.into(), matters: submeshes.iter().fold(0, |all, sub| all | sub.material.matters) }
}

/// Tout ce qu'un chargement de zone produit, au-delà des lots envoyés au renderer.
pub struct LoadedWorld {
    pub stats: WorldStats,
    /// Le relief, conservé côté CPU pour que le personnage puisse marcher dessus.
    pub heights: HeightField,
    /// Le décor solide : ce contre quoi le personnage bute, murs et rochers compris.
    pub collision: CollisionWorld,
    /// Les objets libres de bouger, tous endormis à la pose que le plugin leur a donnée.
    pub physics: PhysicsWorld,
    /// Ce qui s'y brise.
    pub debris: super::debris::Debris,
    /// Ce que le joueur y a jeté.
    pub strays: super::debris::Debris,
    /// Les portes, coffres et interrupteurs, prêts à jouer leurs séquences.
    pub fixtures: Fixtures,
    /// Ce que les scripts font paraître et disparaître.
    pub props: Props,
    /// Les constantes de déplacement lues dans les `GMST` du plugin.
    pub movement: Movement,
    /// Le ciel de la carte : son climat, sa météo, et l'horloge qui les anime.
    pub sky: Sky,
    /// Les sons posés sur la carte : ce qui bourdonne, crépite ou grince à un endroit précis.
    ///
    /// Seulement les positions : le catalogue qui dit à quoi chaque son ressemble est lu bien plus
    /// tôt, au démarrage, parce que le menu principal en a déjà besoin.
    pub emitters: Vec<Emitter>,
    /// Les habitants et de quoi les animer. `None` si le squelette ou l'animation manquent : la
    /// zone se charge quand même, mais tout le monde y reste figé.
    pub cast: Option<Cast>,
    /// Où l'on a le droit de marcher, tel que le plugin le dessine.
    pub navigation: Arc<navigation::Navigation>,
    /// Les scripts du jeu, liés et prêts à tourner.
    pub machine: script::Machine,
    /// Ce que le joueur peut viser et activer.
    pub reachables: Reachables,
    /// Les lumières locales du dehors, gardées pour pouvoir les remettre en ressortant d'une
    /// cellule close — qui installe les siennes à leur place.
    pub lights: Vec<super::camera::SceneLight>,
    /// Le plugin lu, gardé entier.
    ///
    /// Il ne l'était pas jusqu'ici : la zone une fois construite, plus rien n'en avait besoin.
    /// Les cellules closes changent cela — on n'en monte une qu'au moment où le joueur pousse la
    /// porte, et il faut alors relire ses références, ses objets de base et ses scripts. Le
    /// relire depuis le disque coûterait la seconde et demie de l'analyse entière.
    pub contents: std::sync::Arc<esm::EsmContents>,
}

/// Ce que le chargement appelle entre deux étapes pour donner signe de vie : l'avancement entre
/// 0 et 1, et l'étape en cours.
///
/// Le renderer lui est repassé pour qu'elle puisse afficher une image — l'écran de chargement ne
/// peut pas être dessiné depuis la boucle d'événements, qui n'y reviendra qu'une fois la zone
/// entièrement construite.
pub type Progress<'a> = &'a mut dyn FnMut(&mut Renderer, f32, &str);

pub fn load_world(
    renderer: &mut Renderer,
    vfs: &VirtualFileSystem,
    plugins: &esm::LoadOrder,
    config: &WorldConfig,
    progress: Progress,
) -> Result<LoadedWorld, String> {
    let mut stats = WorldStats::default();
    let mut heights = HeightField::default();
    // `fine_until` borne la géométrie détaillée, `lod_from` amorce la version lointaine ; les
    // deux se chevauchent sur la bande de fondu.
    let (fine_until, lod_from) = lod_ranges(config.lod_distance);

    let settings = game_settings(vfs);
    // Le vent se gradue comme dans le moteur d'origine : la météo choisit entre ces deux bornes,
    // qui sont les déplacements d'une pointe d'herbe au calme et dans une bourrasque.
    let wind_range = (
        settings.float("Grass", "fGrassWindMagnitudeMin", 5.0).max(0.0),
        settings.float("Grass", "fGrassWindMagnitudeMax", 125.0).max(0.0),
    );
    let tile_size = ground_tile_size(&settings);
    let object_fade = ObjectFade::from_settings(&settings);

    // --- 1. Plugin ---
    progress(renderer, 0.02, "Lecture du plugin");
    let t_esm = Instant::now();
    let region = esm::TerrainRegion {
        worldspace: &config.worldspace,
        center: config.center_cell,
        radius: config.radius_cells,
    };
    let mut contents = plugins.load_region(region).map_err(|e| format!("lecture des plugins impossible : {e}"))?;
    Arc::make_mut(&mut contents.stage).add_movable(config.switched.iter().copied());
    println!(
        "[World] {} lu en {:.2?} : {} objets de base, {} références extérieures, \
         {} cellules de terrain dont {} en eau.",
        contents.plugins.iter().map(|(_, name)| name.as_str()).collect::<Vec<_>>().join(" + "),
        t_esm.elapsed(),
        contents.base_objects.len(),
        contents.references.len(),
        contents.lands.len(),
        contents.waters.len(),
    );
    if contents.stats.decompression_failures > 0 {
        eprintln!(
            "[World] {} record(s) compressé(s) illisible(s), ignoré(s).",
            contents.stats.decompression_failures
        );
    }

    // --- 2. Sélection de la zone ---
    progress(renderer, 0.30, "Sélection de la zone");
    let worldspace_id = match contents.worldspace_by_editor_id(&config.worldspace) {
        Some(w) => w.form_id,
        None => {
            let known: Vec<&str> = contents.worldspaces.iter().map(|w| w.editor_id.as_str()).take(12).collect();
            return Err(format!(
                "worldspace '{}' introuvable. Quelques-uns disponibles : {}",
                config.worldspace,
                known.join(", ")
            ));
        }
    };

    let (cx, cy) = config.center_cell;
    let r = config.radius_cells.map(|r| r.max(0));
    let (min_x, max_x) = match r {
        Some(r) => ((cx - r) as f32 * CELL_SIZE, (cx + r + 1) as f32 * CELL_SIZE),
        None => (f32::NEG_INFINITY, f32::INFINITY),
    };
    let (min_y, max_y) = match r {
        Some(r) => ((cy - r) as f32 * CELL_SIZE, (cy + r + 1) as f32 * CELL_SIZE),
        None => (f32::NEG_INFINITY, f32::INFINITY),
    };

    let in_region = |position: &[f32; 3]| {
        position[0] >= min_x && position[0] <= max_x && position[1] >= min_y && position[1] <= max_y
    };

    contents.open_worlds_in(worldspace_id, &in_region);

    match r {
        Some(r) => println!(
            "[World] Zone : worldspace '{}' (0x{:08X}), cellules X[{}..{}] Y[{}..{}].",
            config.worldspace, worldspace_id, cx - r, cx + r, cy - r, cy + r
        ),
        None => println!(
            "[World] Zone : worldspace '{}' (0x{:08X}), carte entière.",
            config.worldspace, worldspace_id
        ),
    }

    // Regroupe les références par modèle : c'est la clé de l'instanciation. Sans ça, un même
    // rocher répété 400 fois serait parsé et uploadé 400 fois.
    let t_group = Instant::now();
    let mut by_model: ModelPlacements = HashMap::new();
    // Le chargement parallèle réordonne les modèles, mais pas les poses d'un même modèle.
    // Leur rang identifie la bonne référence même si deux objets sont au même endroit.
    let mut portables = HashMap::new();
    // Ce que le plugin a scellé : un `STAT` ou un `SCOL` ne bouge jamais, quoi que dise la coque de
    // son modèle — c'est pour les objets mobiles qu'existe `MSTT`. Un rang de maïs (`SCOL`) y porte
    // quinze à cinquante et un corps libres, un par tige : fondus en un seul, ils faisaient un champ
    // qu'on poussait d'un bloc. Le jeu et ses extensions placent 1 045 objets dans ce cas.
    let mut anchored: HashSet<(&str, usize)> = HashSet::new();
    // De même pour ce qui peut s'ouvrir, qu'il faudra retrouver par sa référence.
    let mut openables: HashMap<(String, usize), u32> = HashMap::new();
    // Et ce qu'un script montre ou cache. Ceux qui sont éteints au départ y sont, en coulisse.
    let mut staged = props::Slots::new();
    // Modèles dont au moins un objet de base porte le bit « visible de loin » : ceux-là gardent
    // toute la portée du décor fin, les autres s'effacent selon leur taille.
    let mut distant_models: HashSet<String> = HashSet::new();
    // Répartition par type de record, pour voir d'un coup d'œil ce que la zone contient
    // réellement (et repérer un type entier qui manquerait).
    let mut by_kind: HashMap<&str, usize> = HashMap::new();

    let mut lights = Vec::new();
    let mut mounts = LampMounts::new(vfs, &contents);
    let mut emitters: Vec<Emitter> = Vec::new();
    let (mut machine, analysis) = script::Machine::load_with_analysis(&contents);
    let mut reachables = Reachables::new(&contents);

    for r in &contents.references {
        if r.worldspace != worldspace_id || !in_region(&r.position) {
            continue;
        }
        stats.references_in_region += usize::from(!r.initially_disabled);

        // Le script d'une référence vient toujours de son objet de base : sur les 314 133
        // références du plugin, aucune n'en porte un en propre. Une seule table à consulter.
        if let Some(&script_id) = contents.object_scripts.get(&r.base_id) {
            machine.place(r, script_id);
        }

        if let Some(item) = activatable(&contents, r) {
            reachables.add(item);
        }

        // Une lumière rejoint la liste que le renderer consulte à chaque image, et `by_model`
        // seulement si elle a un corps.
        if let Some(light) = contents.lights.get(&r.base_id) {
            lights.push(scene_light(light, r, &mut mounts));
        }

        // Un son se pose comme le reste : une référence, une position. Certaines pointent
        // directement sur un `SOUN` — c'est ainsi que le vent d'un col ou le bourdonnement d'un
        // générateur trouvent leur place — d'autres sur un objet qui en émet un en continu.
        let emitted = contents
            .sounds
            .contains_key(&r.base_id)
            .then_some(r.base_id)
            .or_else(|| contents.object_sounds.get(&r.base_id).map(|s| s.looping).filter(|&s| s != 0));
        if let Some(sound) = emitted {
            emitters.push(Emitter { sound, position: r.position, form: r.form_id });
        }

        if contents.lights.contains_key(&r.base_id) && !contents.base_objects.contains_key(&r.base_id) {
            continue;
        }

        match contents.base_objects.get(&r.base_id) {
            Some(base) => match skip_reason(&base.model) {
                Some(SkipReason::PaintedLight) => stats.references_painted_lights += 1,
                Some(_) => stats.references_markers += 1,
                None => {
                    *by_kind.entry(base.kind_str()).or_default() += 1;
                    if base.visible_when_distant {
                        distant_models.insert(base.model.clone());
                    }
                    let placements = by_model.entry(base.model.clone()).or_default();
                    if contents.items.contains_key(&r.base_id) {
                        portables.insert((base.model.as_str(), placements.len()), r.form_id);
                    }
                    if fixtures::may_move(&contents, r.base_id) {
                        openables.insert((base.model.clone(), placements.len()), r.form_id);
                    }
                    if contents.stage.is_movable(r.form_id) && !config.include_disabled {
                        staged.entry(base.model.clone()).or_default().push((placements.len(), r.form_id));
                    } else if matches!(&base.kind, b"STAT" | b"SCOL") {
                        anchored.insert((base.model.as_str(), placements.len()));
                    }
                    placements.push((r.position, r.rotation, r.scale));
                }
            },
            // Référence pointant sur un objet sans modèle (son, marqueur, activateur nu...).
            None => stats.references_without_model += 1,
        }
    }
    stats.lights = lights.len();

    // Les habitants scriptés. Ils ne passent pas par la boucle ci-dessus — un `ACHR` se résout
    // tout autrement qu'un `REFR`, cf. `esm::EsmContents::actor_refs` — mais leurs scripts sont
    // les mêmes et 1 053 `NPC_` en portent un. Les oublier ferait taire le tiers de la machine.
    for actor_ref in &contents.actor_refs {
        if actor_ref.worldspace != worldspace_id || !in_region(&actor_ref.position) {
            continue;
        }
        if let Some(&script_id) = contents.object_scripts.get(&actor_ref.base_id) {
            machine.place(actor_ref, script_id);
        }
    }

    // --- 2 bis. Les habitants ---
    //
    // Un personnage ne se place pas comme un rocher. Sa référence (`ACHR`) désigne un `NPC_` qui
    // ne porte aucun modèle : son corps s'assemble à partir de sa **race** — qui donne la tête,
    // le torse et les mains, par sexe — et de ce qu'il **porte**, un vêtement de son inventaire
    // remplaçant les morceaux qu'il recouvre.
    //
    // Une fois les chemins résolus, les morceaux rejoignent `by_model` et suivent exactement le
    // même chemin que le décor : lecture parallèle, déduplication des textures, instanciation.
    // Cent gardes en tenue de la RNC ne coûtent donc qu'un maillage et un appel de dessin.
    let mut on_head = HashSet::new();
    let people =
        place_actors(vfs, &contents, worldspace_id, config, &in_region, &mut by_model, &mut on_head);

    // --- 2 ter. L'herbe ---
    //
    // Elle est le seul décor que le plugin ne place pas : c'est le moteur qui la sème, d'après
    // les textures de sol. Le semis a lieu ici pour que les touffes rejoignent `by_model` avant
    // la lecture des maillages, et suivent donc exactement le même chemin que le reste du décor.
    let lands_in_region: Vec<&esm::Land> = if config.load_terrain {
        // Le rayon de la carte principale a déjà été appliqué à la lecture.
        contents.lands.iter().filter(|l| l.worldspace == worldspace_id).collect()
    } else {
        Vec::new()
    };

    let sown_lands: Vec<&esm::Land> = match config.grass_cells > 0 {
        false => Vec::new(),
        true => lands_in_region
            .iter()
            .copied()
            .filter(|l| {
                (l.grid.0 - cx).abs() < config.grass_cells && (l.grid.1 - cy).abs() < config.grass_cells
            })
            .collect(),
    };
    let grass = sow_grass(&contents, &sown_lands, &settings, tile_size, &mut by_model);
    renderer.lawn.origin = grass_fade_range(&settings);
    let grass_fade = renderer.lawn.range();
    stats.grass_clumps = grass.clumps;

    let mut kind_summary: Vec<(&str, usize)> = by_kind.into_iter().collect();
    kind_summary.sort_by_key(|&(_, count)| std::cmp::Reverse(count));
    let kind_line: Vec<String> = kind_summary
        .iter()
        .take(8)
        .map(|(kind, count)| format!("{kind} {count}"))
        .collect();

    stats.unique_models = by_model.len();
    stats.actors_placed = people.placed;
    stats.actors_without_body = people.without_body;
    println!(
        "[World] {} références dans la zone en {:.2?} : {} modèles uniques, {} sans modèle, {} écartées (marqueurs, volumes), {} cône(s) de lumière peint(s) remplacé(s) par les vraies lumières.",
        stats.references_in_region,
        t_group.elapsed(),
        stats.unique_models,
        stats.references_without_model,
        stats.references_markers,
        stats.references_painted_lights
    );
    println!("[World] Types placés : {}.", kind_line.join(", "));
    report_scripts(&contents, &machine, &reachables, analysis);
    if grass.clumps > 0 {
        // Nommer les espèces et leur compte : c'est ce qui dit d'un coup d'œil si une texture de
        // sol sème ce qu'elle doit, et si une espèce entière manque à l'appel.
        let mut sown: Vec<(&str, usize)> = grass
            .models
            .keys()
            .map(|path| (path.as_str(), by_model.get(path).map_or(0, Vec::len)))
            .collect();
        sown.sort_by_key(|&(path, count)| (std::cmp::Reverse(count), path));
        let listed: Vec<String> = sown
            .iter()
            .take(6)
            .map(|(path, count)| format!("{} x{count}", path.rsplit('\\').next().unwrap_or(path)))
            .collect();
        println!(
            "[World] Herbe : {} touffe(s) semées sur {} cellule(s) : {}.",
            grass.clumps,
            grass.cells,
            listed.join(", ")
        );
    }
    if stats.lights > 0 {
        println!(
            "[World] {} lumière(s) locale(s), dont {} au maximum éclairent un même point.",
            stats.lights,
            super::camera::MAX_LIGHTS.min(stats.lights)
        );
    }
    if people.placed + people.without_body > 0 {
        println!(
            "[World] {} habitant(s) : {} vêtu(s) d'une armure du plugin ({} tenue(s) distincte(s)), \
             {} sans corps résoluble{}.",
            people.placed,
            people.clothed,
            people.distinct,
            people.without_body,
            match people.creatures {
                0 => String::new(),
                n => format!(", dont {n} créature(s)"),
            }
        );
    }

    // --- 3. Préparation parallèle des maillages ---
    progress(renderer, 0.38, "Lecture des maillages");
    let t_mesh = Instant::now();
    // Le squelette et l'animation de repos se lisent une fois pour toute la carte, puis servent à
    // chaque corps rencontré. Les mettre en pose ici, dans le travail parallèle, coûte quelques
    // millisecondes ; le faire à chaque image en coûterait autant par personnage.
    // Le squelette des humanoïdes, et celui de chaque sorte de créature de la zone : une pièce de
    // gecko se pose sur le squelette du gecko.
    let rigs = Rig::load(vfs).map(|rig| Rigs::load(Arc::new(rig), vfs, &people.skeletons));
    let posed = std::sync::atomic::AtomicUsize::new(0);
    let tints = face::SkinTints::new(by_model.keys().map(String::as_str));
    // Deux feuilles ou deux surfaces à la même profondeur se départagent par l'ordre du dessin.
    // Comme pour les blocs du sol, ne pas le faire dépendre de l'ordre d'une table de hachage.
    let mut models: Vec<_> = by_model.into_iter().collect();
    models.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let outcomes: Vec<Result<PreparedModel, (String, String)>> = models
        .into_par_iter()
        .map(|(model_path, placements)| {
            let read = face::read_model(vfs, &contents, &model_path, &tints)
                .and_then(|model| match model.is_empty() {
                    true => Err("aucune géométrie affichable".to_string()),
                    false => Ok(model),
                });
            let mut model = match read {
                Ok(model) => model,
                Err(reason) => return Err((model_path, reason)),
            };
            let mut rest = Vec::new();
            if let Some(rig) = rigs.as_ref().and_then(|rigs| rigs.for_model(&model_path)) {
                let on_head = on_head.contains(&model_path);
                let worn = people.wearers(&model_path).is_some();
                // La posture d'origine est mise de côté **avant** la pose, qui l'écrase : c'est
                // elle, et elle seule, que les matrices de la peau savent défaire.
                rest = living_shapes(rig, &model, on_head, worn, &tints.motion, &model_path);
                let count = match on_head {
                    true => rig.attach(&mut model, HEAD_BONE, rig.idle.start),
                    false => rig.pose(&mut model, rig.idle.start, worn),
                };
                posed.fetch_add(count, std::sync::atomic::Ordering::Relaxed);
            }
            let (_, radius) = model.bounding_sphere();
            // Ni simulés ni dessinés tant que rien ne joue l'animation qui les allume.
            model.particle_systems.retain(|system| !system.awaits_trigger);
            Ok(PreparedModel {
                submeshes: model.submeshes,
                particle_systems: model.particle_systems,
                collision: model.collision,
                placements,
                visible_when_distant: distant_models.contains(&model_path),
                path: model_path,
                radius,
                rest,
            })
        })
        .collect();
    // Les poses utiles sont dans les modèles. Libérer les originaux avant les textures.
    drop(tints);

    let mut prepared = Vec::with_capacity(outcomes.len());
    let mut unreadable = Vec::new();
    for outcome in outcomes {
        match outcome {
            Ok(model) => prepared.push(model),
            Err(failure) => unreadable.push(failure),
        }
    }
    // Un modèle absent laisse un trou silencieux dans le décor. Dire *lequel* et *pourquoi*
    // évite de chercher à l'aveugle ce qui manque à l'écran.
    unreadable.sort();
    for (path, reason) in unreadable.iter().take(10) {
        eprintln!("[World]   modèle ignoré ({reason}) : {path}");
    }
    if unreadable.len() > 10 {
        eprintln!("[World]   ... et {} autre(s).", unreadable.len() - 10);
    }
    match (rigs.as_ref().map(Rigs::human), posed.into_inner()) {
        (Some(rig), posed) if posed > 0 => println!(
            "[World] Squelette : {} os, {posed} forme(s) mise(s) dans la pose '{}'.",
            rig.skeleton.bones.len(),
            rig.idle.name,
        ),
        _ => eprintln!("[World] Aucun squelette : les personnages restent bras écartés."),
    }

    let drawn: HashMap<&str, &[nif::NifSubMesh]> = prepared.iter().map(|m| (m.path.as_str(), &m.submeshes[..])).collect();
    let near = contents.references.iter().filter(|r| r.worldspace == worldspace_id && in_region(&r.position));
    outline(&mut reachables, &contents, near, &drawn);

    // --- 3 bis. Le décor solide ---
    //
    // La coque Havok de chaque modèle est enregistrée **une fois**, et chaque référence n'en
    // retient que son numéro et sa pose. C'est la même économie que l'instanciation du rendu, et
    // elle est ici vitale : recopier les triangles dans le repère du monde ferait vingt millions
    // de triangles pour la Mojave.
    let t_solid = Instant::now();
    let mut collision = CollisionWorld::default();
    // Écart entre le centre de la coque et celui du maillage, rapporté à la taille du modèle.
    // C'est le contrôle qui compte : rien dans le format Havok ne dit son facteur d'échelle ni où
    // lire la pose d'un `bhkRigidBodyT`, et les deux ont été trouvés à la mesure. Une erreur sur
    // l'un ou l'autre décalerait les coques, et le joueur buterait à côté des murs.
    let mut drift: Vec<f32> = Vec::new();
    // Quelle coque vient de quel modèle, pour lui donner sa couleur une fois les textures lues.
    let mut shape_of: Vec<(usize, usize)> = Vec::new();
    // Les corps libres et leurs références : un numéro par référence, que les sous-maillages du
    // modèle reprendront tous. Voir `game::physics`.
    let mut physics = PhysicsWorld::new(Movement::from_settings(&contents).gravity);
    let mut mobile_bodies: HashMap<usize, Vec<u32>> = HashMap::new();
    // Ce qui s'ouvre : portes, couvercles, interrupteurs. Leurs corps solides vont un par un, avec
    // le nœud qui les porte, au lieu d'être fondus dans la coque du modèle.
    let openable_models: HashSet<&String> = openables.keys().map(|(path, _)| path).collect();
    let mechanisms = fixtures::load_mechanisms(vfs, openable_models.into_iter(), &fixtures::passages(&contents, contents.references.iter()));
    let mut fixtures = Fixtures::default();
    let mut fixture_shapes: HashMap<usize, Vec<Option<usize>>> = HashMap::new();
    let mut props = Props::default();
    let mut prop_solids: HashMap<usize, Vec<u32>> = HashMap::new();
    for (number, model) in prepared.iter().enumerate() {
        // Ce qui bouge n'est pas du décor. Un objet libre laissé dans le monde solide y
        // abandonnerait sa coque : le joueur buterait sur la boîte de conserve qu'il vient
        // d'envoyer trois mètres plus loin.
        if let (Some(motion), Some(bounds)) = (model.collision.motion, model.bounds()) {
            let held = |slot: usize| anchored.contains(&(model.path.as_str(), slot));
            if motion.dynamic && !(0..model.placements.len()).all(held) {
                let stuff = stuff_of(&model.path, &model.submeshes);
                // Le même modèle peut servir aux deux : le tonneau qui roule et celui d'une pile.
                let shape = (0..model.placements.len())
                    .any(held)
                    .then(|| collision.add_shape(&model.collision.vertices, &model.collision.triangles))
                    .flatten();
                mobile_bodies.insert(
                    number,
                    model
                        .placements
                        .iter()
                        .enumerate()
                        .map(|(slot, &(position, rotation, scale))| {
                            let rotation = shaders::placement_rotation(rotation);
                            if held(slot) {
                                if let Some(shape) = shape {
                                    collision.place(shape, position, rotation, scale);
                                }
                                return props::FIXED;
                            }
                            let body = physics.add(&motion, bounds, position, rotation, scale);
                            physics.describe(body, stuff.clone());
                            if let Some(&form) = portables.get(&(model.path.as_str(), slot)) {
                                reachables.bind_body(body, form);
                            }
                            body
                        })
                        .collect(),
                );
                for &(slot, form) in staged.get(&model.path).into_iter().flatten() {
                    props.loose(form, mobile_bodies[&number][slot]);
                }
                continue;
            }
        }
        if let Some(mechanism) = mechanisms.get(&model.path).filter(|m| m.parts() == model.submeshes.len()) {
            fixture_shapes.insert(number, Fixtures::shapes(mechanism, &mut collision));
            continue;
        }
        let Some(shape) = collision.add_shape(&model.collision.vertices, &model.collision.triangles)
        else {
            continue;
        };
        if let (Some((cmin, cmax)), Some((mmin, mmax))) = (model.collision.bounds(), model.bounds())
        {
            let size = (0..3).map(|a| mmax[a] - mmin[a]).fold(0.0f32, f32::max);
            if size > 1.0 {
                let centre = |lo: [f32; 3], hi: [f32; 3], a: usize| (lo[a] + hi[a]) / 2.0;
                let gap = (0..3)
                    .map(|a| (centre(cmin, cmax, a) - centre(mmin, mmax, a)).abs())
                    .fold(0.0f32, f32::max);
                drift.push(gap / size);
            }
        }
        shape_of.push((shape, number));
        let place = |&(position, rotation, scale): &Placement| {
            collision.place(shape, position, shaders::placement_rotation(rotation), scale)
        };
        let bodies: Vec<u32> = model.placements.iter().map(place).collect();
        if staged.contains_key(&model.path) {
            prop_solids.insert(number, bodies);
        }
    }
    stats.solid_bodies = collision.body_count();
    drift.sort_by(f32::total_cmp);
    println!(
        "[World] Décor solide : {} objet(s) en {:.2?}, {} coque(s) pour {} triangles ; {} modèle(s) se traversent.",
        collision.body_count(),
        t_solid.elapsed(),
        collision.shape_count(),
        collision.triangle_count(),
        prepared.iter().filter(|m| m.collision.is_empty()).count()
    );
    println!(
        "[World] Objets libres de bouger : {} référence(s) sur {} modèle(s), toutes endormies.",
        physics.body_count(),
        mobile_bodies.len()
    );
    if let Some(&median) = drift.get(drift.len() / 2) {
        println!(
            "[World] Coques recalées sur les maillages : écart médian {:.1} % de la taille du modèle, \
             {} coque(s) sur {} sous les 10 %.",
            median * 100.0,
            drift.iter().filter(|&&d| d < 0.10).count(),
            drift.len()
        );
    }

    // Un modèle plus large qu'une cellule entière est presque toujours un volume technique
    // (déclencheur, plan d'occlusion) qui n'a rien à faire à l'écran. On le signale plutôt que
    // de laisser l'utilisateur chercher d'où sort la forme fantôme au milieu du paysage.
    let mut oversized: Vec<&PreparedModel> = prepared.iter().filter(|p| p.radius > CELL_SIZE).collect();
    oversized.sort_by(|a, b| b.radius.partial_cmp(&a.radius).unwrap_or(std::cmp::Ordering::Equal));
    for p in oversized.iter().take(5) {
        println!("[World]   modèle inhabituellement grand : {} (rayon {:.0})", p.path, p.radius);
    }

    // Les maillages d'effets viennent d'entrer dans le rendu : les lister permet d'associer
    // immédiatement un artefact visible au fichier qui le produit.
    let mut effects: Vec<(&str, usize)> = prepared
        .iter()
        .filter(|p| p.path.to_lowercase().replace('/', "\\").contains("effects\\"))
        .map(|p| (p.path.as_str(), p.placements.len()))
        .collect();
    if !effects.is_empty() {
        effects.sort_by_key(|&(path, count)| (std::cmp::Reverse(count), path));
        let listed: Vec<String> = effects
            .iter()
            .take(6)
            .map(|(path, count)| format!("{} x{count}", path.rsplit('\\').next().unwrap_or(path)))
            .collect();
        println!("[World] {} maillage(s) d'effet placé(s) : {}.", effects.len(), listed.join(", "));
    }

    // Combien de modèles la règle de taille écarte avant la portée du décor fin, et à partir de
    // quelle distance : c'est la mesure directe de ce que l'optimisation retire de la scène.
    let mut faded: Vec<f32> = prepared
        .iter()
        .filter(|m| !m.visible_when_distant)
        .map(|m| object_fade.range(m.radius, fine_until).0)
        .filter(|&d| d < fine_until)
        .collect();
    faded.sort_by(|a, b| a.total_cmp(b));
    if let Some(&median) = faded.get(faded.len() / 2) {
        println!(
            "[World] Fondu par taille : {} modèle(s) sur {} s'effacent avant {:.0} unités \
             (médiane {:.0}, minimum {:.0}) ; les autres ont une silhouette de LOD.",
            faded.len(),
            prepared.len(),
            fine_until,
            median,
            faded[0],
        );
    }

    stats.models_loaded = prepared.len();
    stats.models_missing = stats.unique_models - stats.models_loaded;
    stats.submeshes = prepared.iter().map(|p| p.submeshes.len()).sum();
    println!(
        "[World] {} modèles parsés en {:.2?} ({} sous-maillages, {} introuvables ou illisibles).",
        stats.models_loaded,
        t_mesh.elapsed(),
        stats.submeshes,
        stats.models_missing
    );

    // --- 4. Préparation parallèle des textures, dédupliquées ---
    progress(renderer, 0.58, "Décodage des textures");
    let t_tex = Instant::now();
    // Ne pas mêler les silhouettes aux maillages qui déterminent les collisions et la prise au vent.
    let panels: HashMap<_, _> = prepared.iter().enumerate().filter_map(|(i, model)| {
        let tree = contents.trees.get(&model.path)?;
        Some((i, trees::distant(&model.path, tree, &model.submeshes)?))
    }).collect();
    let mut wanted: HashSet<String> = prepared
        .iter()
        .flat_map(|p| p.submeshes.iter())
        .chain(panels.values())
        .filter_map(|s| s.material.diffuse.clone())
        .chain(
            prepared
                .iter()
                .flat_map(|p| p.particle_systems.iter())
                .filter_map(|s| s.texture.clone()),
        )
        .collect();

    // Repli quand une cellule ne déclare pas de texture pour un quadrant.
    let fallback_terrain = fallback_terrain_texture(vfs, &settings);
    let ground_keys = ground::materials(&contents);
    let ground_map = ground::Map::new(&lands_in_region, &ground_keys, fallback_terrain.as_deref());

    // Atlas de LOD retenu pour chaque cellule, avec son côté en cellules : il faut le même des
    // deux côtés, à la collecte des textures et à la construction du maillage.
    let mut lod_atlases: HashMap<(i32, i32), (String, i32)> = HashMap::new();

    for land in &lands_in_region {
        for path in ground_map.paths(land.grid).iter().flatten() {
            wanted.insert(path.clone());
        }
        // Les textures des couches peintes : c'est là que se trouvent les routes.
        for layer in &land.layers {
            if let Some(path) = ground_keys.get(&layer.texture) {
                wanted.insert(path.clone());
            }
        }
        // L'atlas de LOD : une image pour tout un carré de cellules, où le jeu a déjà cuit la
        // texture de base et toutes les couches peintes.
        if let Some((path, level)) = lod_texture(vfs, &config.worldspace, land.grid) {
            wanted.insert(path.clone());
            lod_atlases.insert(land.grid, (path, level));
        }
    }

    // Quelles textures le sol utilise réellement : c'est la vérification la plus directe que
    // les routes sont bien chargées, puisqu'elles n'existent que sous forme de couche peinte.
    let mut layer_use: HashMap<&str, usize> = HashMap::new();
    for land in &lands_in_region {
        for layer in &land.layers {
            if let Some(path) = contents.land_textures.get(&layer.texture) {
                *layer_use.entry(path.as_str()).or_default() += 1;
            }
        }
    }
    if !layer_use.is_empty() {
        let mut ranked: Vec<(&str, usize)> = layer_use.into_iter().collect();
        ranked.sort_by_key(|&(path, count)| (std::cmp::Reverse(count), path));
        let summary: Vec<String> = ranked
            .iter()
            .take(6)
            .map(|(path, count)| format!("{} ({count})", path.rsplit('\\').next().unwrap_or(path)))
            .collect();
        println!(
            "[World] {} texture(s) de sol peintes sur {} cellule(s) : {}.",
            ranked.len(),
            lands_in_region.len(),
            summary.join(", ")
        );
    }

    // Les clés de matériau désignent un couple. Le terrain et les particules
    // conservent leurs chemins simples. Une normale peut servir à plusieurs peaux.
    let materials: HashSet<&str> = prepared.iter()
        .flat_map(|p| &p.submeshes)
        .chain(panels.values())
        .filter(|s| !s.dismember_cap)
        .filter_map(|s| s.material.diffuse.as_deref())
        .collect();
    let (colors, normal_paths) = texture::scene_images(wanted.iter().map(String::as_str));
    stats.textures_unique = colors.len() + normal_paths.len();
    let supports_bc = renderer.textures.supports_bc();
    // La carte entière ne tient pas en 2K, ni sur la carte graphique, ni en mémoire pendant la lecture.
    let base = renderer.textures.plan(stats.textures_unique);
    println!("[Textures] {} images, de {base} points au plus au loin.", stats.textures_unique);
    let normals: Vec<_> = normal_paths.par_iter().map(|path| {
        let mut image = vfs.read_texture(path).ok().and_then(|bytes| texture::prepare(bytes, supports_bc));
        if let Some(image) = &mut image {
            texture::shrink(path, image, base);
        }
        (path, image)
    }).collect();

    // On distingue « absente du VFS » de « présente mais indécodable » : les deux se corrigent
    // très différemment, et un simple compteur ne dit pas laquelle des 297 textures a échoué.
    let skins = face::Skins::new(colors.iter().map(|keys| keys[0]));
    let adjusted = std::sync::atomic::AtomicUsize::new(0);
    let results: Vec<Result<(Vec<&str>, PreparedTexture), (&str, &'static str)>> = colors
        .into_par_iter()
        .map(|keys| {
            let path = keys[0];
            // Une peau de visage se compose : elle n'existe dans aucune archive.
            if path.starts_with(face::TEXTURE_PREFIX) {
                return match skins.read(vfs, &contents, path, supports_bc) {
                    Some(prepared) => Ok((keys, prepared)),
                    None => Err((path, "visage impossible à composer")),
                };
            }
            match vfs.read_texture(texture::material_paths(path).0) {
                Err(_) => Err((path, "absente des archives")),
                Ok(bytes) => match texture::prepare(bytes, supports_bc) {
                    Some(mut prepared) => {
                        // Sur l'image entière : ses petits niveaux doivent garder autant de matière qu'elle.
                        adjusted.fetch_add(texture::adjust_coverage(path, &mut prepared), std::sync::atomic::Ordering::Relaxed);
                        texture::shrink(path, &mut prepared, base);
                        Ok((keys, prepared))
                    }
                    None => Err((path, "format non reconnu")),
                },
            }
        })
        .collect();
    drop(skins);

    let mut decoded = Vec::with_capacity(results.len());
    let mut failures = Vec::new();
    for r in results {
        match r {
            Ok(ok) => decoded.push(ok),
            Err(err) => failures.push(err),
        }
    }

    println!("[Découpe] {} mips corrigés.", adjusted.into_inner());

    stats.textures_missing = failures.len() + normals.iter().filter(|(_, image)| image.is_none()).count();
    println!(
        "[World] {} textures uniques décodées en {:.2?} ({} en échec), dont {} visage(s) composé(s).",
        stats.textures_unique - stats.textures_missing,
        t_tex.elapsed(),
        stats.textures_missing,
        decoded.iter().filter(|(keys, _)| keys[0].starts_with(face::TEXTURE_PREFIX)).count()
    );
    for (path, reason) in failures.iter().take(10) {
        eprintln!("[World]   texture ignorée ({reason}) : {path}");
    }
    if failures.len() > 10 {
        eprintln!("[World]   ... et {} autre(s).", failures.len() - 10);
    }

    // --- 5. Upload GPU (séquentiel) ---
    progress(renderer, 0.72, "Envoi de la géométrie");
    let t_gpu = Instant::now();
    renderer.clear_scene();
    let recipes = prepared.iter().map(|model| super::quality::Recipe {
        path: model.path.clone(),
        on_head: on_head.contains(&model.path),
        worn: people.wearers(&model.path).is_some(),
    });
    renderer.shelve(0, face::detail(), rigs.clone(), recipes.collect());
    // Après le nettoyage, qui vide aussi les lumières de la scène précédente.
    let outdoor_lights = lights.clone();
    renderer.set_lights(lights);

    renderer.textures.plan_hollows(decoded.iter().flat_map(|(keys, _)| keys.iter().copied()));
    for (path, image) in normals {
        renderer.textures.insert_normal(&renderer.device, &renderer.queue, path, image.as_ref(), true);
    }
    let mut texture_groups: HashMap<String, std::sync::Arc<wgpu::BindGroup>> = HashMap::new();
    // Quelles textures portent vraiment une transparence. Voir `DdsImage::has_alpha` : c'est ce
    // qui décide si le mélange alpha d'un matériau a un sens ou non.
    let mut textures_without_alpha: HashSet<String> = HashSet::new();
    let mut pierced: HashSet<String> = HashSet::new();
    let masks: HashSet<_> = panels.values()
        .filter(|s| s.material.alpha_threshold.is_some())
        .filter_map(|s| s.material.diffuse.as_deref())
        .collect();
    let mut invalid = HashSet::new();
    for (keys, prepared) in decoded {
        let opacity = prepared.opacity();
        for key in keys {
            if masks.contains(key) && !texture::silhouette(key, &prepared) {
                invalid.insert(key.to_owned());
            }
            match opacity {
                texture::Opacity::Pierced => { pierced.insert(key.to_owned()); }
                texture::Opacity::Solid => { textures_without_alpha.insert(key.to_owned()); }
                texture::Opacity::Other => {}
            }
            let group = renderer.textures.insert_ready(&renderer.device, &renderer.queue, key, &prepared, opacity);
            texture_groups.insert(key.to_owned(), group);
        }
    }
    let reflected = materials.iter()
        .filter(|key| texture_groups.contains_key(**key) && renderer.textures.has_environment(key))
        .count();
    println!("[Reflets] {reflected} matériaux NIF avec cube chargé.");
    let mut mapped = 0;
    let mut flat = 0;
    for key in materials {
        if texture_groups.contains_key(key) {
            if renderer.textures.has_normal(key) { mapped += 1; } else { flat += 1; }
        }
    }
    println!("[World] Matériaux NIF distincts, {mapped} avec carte de normales, {flat} sans.");
    let default_texture = renderer.textures.default_bind_group();

    let mut world_min = [f32::MAX; 3];
    let mut world_max = [f32::MIN; 3];

    // Les numéros de corps des habitants prolongent ceux de la physique : les deux index vivent
    // dans la même table du renderer, et se recouvrir ferait bouger un tonneau en escamotant un
    // garde. C'est ce numéro qui permet de retirer sa statue à quelqu'un pendant qu'il respire.
    //
    // Les deux plages sont retenues auprès du renderer, qui vient d'être vidé : la physique
    // numérote ses corps depuis zéro, et les cellules closes montées ensuite prendront les
    // numéros d'après, sans jamais pouvoir escamoter un habitant du dehors.
    let physics_base = renderer.claim_bodies(physics.body_count() as u32);
    debug_assert_eq!(physics_base, 0, "la physique numérote ses corps depuis zéro");
    let handle_base = renderer.claim_bodies((people.crowd.len() + GUESTS) as u32);
    let mut actor_bodies: HashMap<usize, Vec<u32>> = HashMap::new();
    for (number, model) in prepared.iter().enumerate() {
        let Some(wearers) = people.wearers.get(&model.path) else { continue };
        // Un modèle que le décor pose *aussi* ailleurs romprait l'alignement entre instances et
        // porteurs. Aucun maillage de corps du jeu de base n'est dans ce cas, mais un mod le
        // pourrait : on renonce alors à l'escamotage plutôt que de cacher le mauvais objet.
        if wearers.len() != model.placements.len() {
            continue;
        }
        actor_bodies
            .insert(number, wearers.iter().map(|&who| handle_base + who as u32).collect());
    }

    // Chaque exemplaire d'un mécanisme prend autant de numéros qu'il a de sous-maillages.
    let mut fixture_base: HashMap<usize, u32> = HashMap::new();
    let mut prop_handles: HashMap<usize, Vec<u32>> = HashMap::new();
    for (number, model) in prepared.iter().enumerate() {
        let slots = staged.get(&model.path).filter(|_| !mobile_bodies.contains_key(&number));
        let Some(shapes) = fixture_shapes.get(&number) else {
            if let Some(slots) = slots {
                let solids = prop_solids.get(&number);
                let handles = props.still(renderer, slots, &model.placements, &model.submeshes, solids);
                prop_handles.insert(number, handles);
            }
            continue;
        };
        for &(_, form) in slots.into_iter().flatten() {
            props.fixture(form);
        }
        let mechanism = &mechanisms[&model.path];
        let parts = mechanism.parts() as u32;
        let base = renderer.claim_bodies(parts * model.placements.len() as u32);
        fixture_base.insert(number, base);
        for (slot, &placement) in model.placements.iter().enumerate() {
            let form = openables.get(&(model.path.clone(), slot)).copied().unwrap_or(0);
            fixtures.install(form, mechanism, shapes, placement, base + parts * slot as u32, &mut collision);
        }
    }
    let hinged = fixture_shapes.iter().flat_map(|(&number, shapes)| shapes.iter().flatten().map(move |&s| (s, number)));
    for (shape, number) in shape_of.into_iter().chain(hinged) {
        collision.paint(shape, renderer.paint_of(prepared[number].submeshes.iter()));
    }
    stats.solid_bodies = collision.body_count();
    println!(
        "[World] Pièces mobiles : {} porte(s), coffre(s) et interrupteur(s) sur {} modèle(s).",
        fixtures.len(),
        fixture_shapes.len()
    );
    println!("[World] Accessoires : {} référence(s) qu'un script peut montrer ou cacher.", props.len());

    let mut rocky = Vec::new();
    let mut carved = rocks::carve_all(prepared.par_iter().map(|m| (m.path.as_str(), &m.submeshes[..])), face::detail());
    for (number, model) in prepared.iter().enumerate() {
        // Les numéros de corps du modèle, s'il est libre de bouger : les mêmes pour tous ses
        // sous-maillages, faute de quoi une moto poussée laisserait son guidon sur place. Les
        // habitants en reçoivent aussi, pour la même raison — un corps escamoté à moitié.
        let bodies = mobile_bodies.get(&number).or_else(|| actor_bodies.get(&number));

        let rock = bodies.is_none() && rocks::is_rock(&model.path);

        // Hauteur du modèle entier, dont se déduit la prise au vent de chacun de ses sommets.
        // Calculée ici et non par sous-maillage : voir `Sway::FromHeight`.
        let plant_height = is_plant(&model.path)
            .then(|| model.bounds())
            .flatten()
            .map(|(min, max)| (min[2], max[2]));
        let scale = model.placements.iter().map(|&(_, _, s)| s.abs()).fold(1.0f32, f32::max);
        let range = if model.visible_when_distant {
            (fine_until, super::LOD_FADE_BAND)
        } else {
            object_fade.range(model.radius * scale, fine_until)
        };
        // Un arbre tout modelé n'a pas de silhouette : il va lui-même aussi loin qu'elles.
        let range = match !model.visible_when_distant && plant_height.is_some() && trees::is_modelled(&model.path) {
            true => trees::horizon(range, fine_until),
            false => range,
        };
        let relay = panels.get(&number).and_then(|panel| {
            if model.visible_when_distant || fixture_base.contains_key(&number) || bodies.is_some() {
                return None;
            }
            for sub in std::iter::once(panel).chain(&model.submeshes) {
                let key = sub.material.diffuse.as_ref()?;
                if !texture_groups.contains_key(key) || invalid.contains(key) {
                    return None;
                }
            }
            let end = trees::handoff(plant_height?.1, scale, range.0 - range.1)?;
            // Toutes les parties des deux versions doivent juger de leur distance à la même sphère.
            let (center, mut radius) = submesh_bounding_sphere(&model.submeshes[0]);
            for &point in &panel.positions {
                radius = radius.max(super::distance2(center, point).sqrt());
            }
            Some(TreeRelay { panel, end, sphere: (center, radius) })
        });

        // Toutes les instances partagent les mêmes transformations ; on les recalcule par
        // sous-maillage car chacun a sa propre sphère englobante et son propre seuil alpha.
        let meshes = model.submeshes.iter().chain(relay.map(|r| r.panel));
        for (part, sub) in meshes.enumerate() {
            // Chair de démembrement : elle ne se montre qu'une fois le membre arraché, ce que le
            // moteur ne simule pas encore. La dessiner met à chaque personnage un anneau sanglant
            // au cou et aux poignets.
            if sub.dismember_cap {
                stats.submeshes_gore += 1;
                continue;
            }
            // Un sous-maillage sans texture diffuse n'a aucune `BSShaderProperty` : le moteur
            // d'origine ne sait pas le dessiner non plus. Le remplacer par du blanc opaque
            // fabriquait des artefacts massifs — c'est ce qui donnait un caisson jaune vif au
            // milieu du ciel à la place du voile de poussière de `FXDustMeshSky01`.
            let Some(texture) = sub.material.diffuse.as_ref().and_then(|p| texture_groups.get(p).cloned()) else {
                stats.submeshes_untextured += 1;
                continue;
            };

            let panel = part >= model.submeshes.len();
            let crown = relay.filter(|_| panel || part == 0);
            let (local_center, local_radius) = crown.map(|r| r.sphere)
                .unwrap_or_else(|| submesh_bounding_sphere(sub));
            // La distance de disparition se calcule sur le **modèle entier**, pas sur ce
            // sous-maillage : sinon la poignée d'une porte s'effacerait avant la porte, et un
            // bâtiment se démonterait pièce par pièce en s'éloignant. L'échelle retenue est la
            // plus grande des références, la seule qui ne fasse jamais disparaître trop tôt.
            //
            // L'herbe échappe à cette règle : le moteur lui réserve sa propre portée, que le
            // `.ini` publie sous `[Grass] fGrassDefaultStartFadeDistance`. Une touffe est bien
            // plus petite que le seuil du fondu par taille, qui l'effacerait à quelques centaines
            // d'unités — le sol serait alors nu partout sauf sous les pieds du joueur.
            let grass_tint = grass.models.get(&model.path).copied();
            let mut foliage = None;
            let (fade_to, fade_band) = if grass_tint.is_some() {
                (grass_fade.0, grass_fade.1)
            } else if let Some(TreeRelay { end, .. }) = crown {
                match panel {
                    true => {
                        foliage = Some(trees::Detail::Panels(end));
                        trees::horizon(range, fine_until)
                    }
                    false => {
                        foliage = Some(trees::Detail::Crown(end));
                        range
                    }
                }
            } else if let Some(end) = trees::reach(sub).filter(|&end| !model.visible_when_distant && end * scale < range.0) {
                foliage = Some(trees::Detail::Branches(end));
                (end * scale, 0.)
            } else {
                range
            };
            // Un matériau qui demande un mélange alpha mais dont rien n'est transparent — ni la
            // texture, ni l'opacité du matériau — donne exactement le même pixel que s'il était
            // opaque. Autant le dire : la passe translucide ne trie pas parfaitement et n'écrit
            // pas la profondeur, donc y laisser un objet plein lui coûte du z-fighting pour rien.
            //
            // Le mélange n'est retiré que quand les deux sources d'alpha sont muettes. Une
            // texture pleine dont le matériau a une opacité de 0,4 reste translucide.
            let solid = sub.material.alpha >= 1.0
                && sub
                    .material
                    .diffuse
                    .as_ref()
                    .is_some_and(|path| textures_without_alpha.contains(path));
            let cut = as_cutout(sub, &pierced);
            let blend = if solid || cut { nif::BlendMode::Opaque } else { sub.material.blend };
            let alpha_threshold = match (solid, cut) {
                (true, _) => 0.0,
                (_, true) => CUTOUT,
                _ => sub.material.alpha_threshold.unwrap_or(0.0),
            };
            stats.submeshes_forced_opaque += usize::from(solid && sub.material.blend != nif::BlendMode::Opaque);

            // Ce qui ploie : l'herbe toujours, le reste de la végétation si elle est découpée.
            let sway = match (sub.material.grass, plant_height) {
                (true, _) => Sway::FromFile,
                // Le bois d'un arbre SpeedTree suit ses rameaux : raide, il les laisserait s'en décoller.
                (false, Some((base, top))) if alpha_threshold > 0.0 || super::trees::is_wood(sub) => Sway::FromHeight(base, top),
                (false, _) => Sway::None,
            };
            let mut flags = material_flags(&sub.material);
            // Une vitre sans aucune transparence n'a rien à montrer, sauf si son verre est peint.
            let see_through = sub.material.diffuse.as_ref().is_some_and(|path| !textures_without_alpha.contains(path));
            let glass = super::windows::glass_flags(sub).filter(|&painted| painted != 0 || see_through);
            flags |= glass.unwrap_or(0);
            let stone = rock && rocks::is_stone(&sub.material) && flags & !super::materials::PACKED == 0 && sub.animation.is_empty()
                && blend == nif::BlendMode::Opaque && alpha_threshold == 0.;
            if stone {
                flags |= rocks::ROCK;
                // Pas de gravier autour d'une roche qu'un script peut retirer.
                if !prop_handles.contains_key(&number) {
                    rocky.push((sub, &model.placements[..], texture.clone()));
                }
            }
            if alpha_threshold > 0. && blend == nif::BlendMode::Opaque && rocks::is_rubble(&sub.material) {
                flags |= rocks::RUBBLE;
            }
            if !matches!(sway, Sway::None) {
                flags |= shaders::MATERIAL_SWAY;
                stats.swaying_submeshes += 1;
            }
            let opacity = material_opacity(&sub.material);
            let (animation, emissive) = placed_glow(sub, fixture_base.contains_key(&number), &mut flags);
            stats.submeshes_animated += usize::from(!animation.is_empty());

            let mut instances = Vec::with_capacity(model.placements.len());
            let mut spheres = Vec::with_capacity(model.placements.len());

            for &(pos, rot, scale) in &model.placements {
                let mut raw = shaders::create_instance_raw(pos, rot, scale, alpha_threshold, flags);
                raw.tint[3] = opacity;
                raw.emissive = emissive;
                if stone && emissive == 0.0 {
                    // Les roches opaques sans émission utilisent cette voie pour la variation minérale.
                    raw.emissive = hash_position(pos);
                }
                // Chaque touffe s'assombrit d'une fraction tirée de sa position : le plugin donne
                // l'amplitude, et sans elle un champ entier a exactement la même couleur, ce qui
                // se voit tout de suite comme un motif répété.
                if let Some(range) = grass_tint {
                    raw.lod_fade = grass::rank(pos, rot);
                    let shade = 1.0 - hash_position(pos) * range.clamp(0.0, 1.0);
                    for channel in raw.tint[..3].iter_mut() {
                        *channel = (f32::from(*channel) * shade) as u8;
                    }
                }
                let center = transform_point(&raw.model_matrix, local_center);
                let radius = local_radius * scale.abs().max(1e-3)
                    // Une plante ployée sort de la sphère de sa pose de repos, et disparaîtrait
                    // en bord d'écran juste au moment où la rafale la couche. La rallonge est
                    // celle de la plus forte bourrasque possible, donc toujours suffisante.
                    + if crown.is_some() || !matches!(sway, Sway::None) { wind_range.1 } else { 0. };

                for i in 0..3 {
                    world_min[i] = world_min[i].min(center[i] - radius);
                    world_max[i] = world_max[i].max(center[i] + radius);
                }

                instances.push(raw);
                let margin = if stone { rocks::SWELL * scale.abs() } else { 0. };
                spheres.push((center, radius + margin));
            }

            people.flesh(&model.path, &sub.material, &mut instances);
            stats.triangles += sub.triangle_count() * instances.len();

            let mut group = GroupUpload {
                vertices: build_vertices_swaying(sub, sway),
                indices: sub.indices.clone(),
                texture,
                blend,
                layer: surface_layer(blend, alpha_threshold),
                two_sided: sub.material.two_sided,
                instances,
                instance_spheres: spheres,
                mobile: match fixture_base.get(&number) {
                    Some(&base) => part_handles(base, model.submeshes.len(), part, model.placements.len()),
                    None => bodies.or_else(|| prop_handles.get(&number)).cloned().unwrap_or_default(),
                },
                particles: None,
                animation,
                // Au-delà, ce sont les blocs de LOD du jeu qui prennent le relais — ou plus rien,
                // pour tout ce qui est trop petit pour avoir une silhouette lointaine.
                visible_from: 0.0,
                visible_to: fade_to,
                fade_band,
                // Le monde extérieur : c'est le lieu 0, celui qu'on dessine tant
                // qu'on n'est entré nulle part.
                location: 0,
            };
            let from = renderer.groups.len();
            if stone {
                rocks::split(renderer, &mut group, carved.remove(&(number, part)), (&model.submeshes, part), face::detail());
            }
            match (glass, super::dust::matter(sub, false)) {
                (Some(_), _) => renderer.add_glass(group, super::windows::triangles(sub)),
                (None, Some(matter)) => renderer.add_dust(group, matter),
                (None, None) if grass_tint.is_some() => renderer.add_grass(group),
                (None, None) => renderer.add_group(group),
            }
            for group in &mut renderer.groups[from..] {
                group.foliage = foliage;
            }
            if !panel {
                renderer.trace_groups(from, number, part, sway);
            }
        }

        // Systèmes de particules : un lot par système et par référence. Contrairement à la
        // géométrie, ils ne peuvent pas être instanciés ensemble — chacun a sa propre
        // simulation, donc ses propres positions.
        for system in &model.particle_systems {
            let Some(texture) = system.texture.as_ref().and_then(|p| texture_groups.get(p).cloned()) else {
                stats.particle_systems_untextured += model.placements.len();
                continue;
            };

            for (slot, &(pos, rot, scale)) in model.placements.iter().enumerate() {
                // L'effet s'éteint avec l'objet qui le porte.
                let bearer = match fixture_base.get(&number) {
                    Some(&base) => Some(base + (slot * model.submeshes.len()) as u32),
                    None => mobile_bodies.get(&number).or_else(|| prop_handles.get(&number)).map(|list| list[slot]),
                };
                let matrix = shaders::create_instance_raw(pos, rot, scale, 0.0, 0).model_matrix;
                let simulation = particles::ParticleSystem::instantiate(system, &matrix);
                let sphere = simulation.bounds(system);
                let capacity = simulation.capacity();

                for i in 0..3 {
                    world_min[i] = world_min[i].min(sphere.0[i] - sphere.1);
                    world_max[i] = world_max[i].max(sphere.0[i] + sphere.1);
                }

                stats.particle_systems += 1;
                stats.particles_max += capacity;
                renderer.add_group(particle_group(system, simulation, texture.clone(), bearer, fine_until, 0));
            }
        }
    }
    stats.references_placed = prepared.iter().map(|p| p.placements.len()).sum();

    progress(renderer, 0.84, "Construction du relief");
    // --- 6. Terrain, par blocs de quatre cellules ---
    //
    // Le terrain était le premier poste d'appels de dessin : une cellule fine en demande un par
    // texture de quadrant plus un par couche peinte, sa version de LOD un de plus, et la Mojave
    // en compte seize mille. Mesuré sur la carte entière, 2 242 des 5 072 appels d'une image ne
    // servaient qu'à dessiner du relief lointain, cellule par cellule.
    //
    // Les cellules sont donc traitées par blocs de 4x4, et tout ce qui partage une texture à
    // l'intérieur d'un bloc devient un seul maillage. Le bloc est aussi l'unité du LOD paysager
    // — un fichier d'atlas de niveau 4 couvre exactement ce carré — ce qui fait tomber juste.
    //
    // Point délicat : **tous** les lots d'un bloc reçoivent la même sphère englobante, celle du
    // bloc entier. C'est ce qui garde la bascule synchrone. Avec une sphère par lot, la couche
    // peinte d'un coin et le relief lointain du bloc ne basculeraient pas à la même distance, et
    // le paysage se déchirerait le long des blocs.
    let mut center_cell_top: Option<f32> = None;
    let mut blocks: HashMap<(i32, i32), Vec<&esm::Land>> = HashMap::new();
    for land in &lands_in_region {
        blocks
            .entry((land.grid.0.div_euclid(TERRAIN_BLOCK), land.grid.1.div_euclid(TERRAIN_BLOCK)))
            .or_default()
            .push(land);
    }
    // Ordre déterministe : deux exécutions doivent produire la même scène, donc le même ordre de
    // dessin des couches peintes.
    let mut blocks: Vec<((i32, i32), Vec<&esm::Land>)> = blocks.into_iter().collect();
    blocks.sort_by_key(|&(block, _)| block);

    for (_, mut lands) in blocks {
        lands.sort_by_key(|land| land.grid);

        // Un maillage par texture, pour chacun des trois étages du bloc.
        let mut base: HashMap<Option<String>, TerrainMesh> = HashMap::new();
        let mut strips = ground::Strips::new();
        let mut painted: Vec<(u32, TerrainMesh)> = Vec::new();
        let mut distant: HashMap<String, TerrainMesh> = HashMap::new();

        for land in lands {
            let paths = ground_map.paths(land.grid);
            let grid = ground_map.grid(land, tile_size);
            ground_map.strips(land.grid, &grid, &mut strips);
            // Le relief part au GPU sous forme de triangles, d'où on ne peut plus l'interroger.
            // On en garde donc ici la seule copie qui serve à la marche.
            heights.insert(land.grid, &grid.heights);
            // Et la matière de chaque quadrant, qui décide du bruit des pas : une texture de sol
            // porte, à côté de son image, le type de surface Havok qu'elle représente.
            heights.set_materials(
                land.grid,
                std::array::from_fn(|q| {
                    land.base_textures[q]
                        .and_then(|id| contents.land_materials.get(&id).copied())
                        .unwrap_or(DEFAULT_MATERIAL)
                }),
            );
            stats.terrain_cells += 1;
            if land.grid == config.center_cell {
                center_cell_top = Some(grid.highest_point());
            }

            // Une cellule se découpe en quadrants, chacun avec sa propre texture de base — sauf
            // quand ils la partagent tous, auquel cas elle ne fait qu'un seul morceau.
            for (quadrant, mesh) in build_terrain_base(&grid, paths) {
                let key = paths[quadrant].clone();
                append_mesh(base.entry(key).or_default(), mesh);
            }

            // Les couches peintes donnent au sol ses transitions, et surtout ses **routes** : le
            // bitume n'est pas un maillage posé dessus mais une texture peinte, avec une opacité
            // par sommet qui s'estompe sur les bas-côtés.
            for layer in build_terrain_layers(land, &grid) {
                let resolved = ground_keys.get(&layer.texture)
                    .is_some_and(|path| texture_groups.contains_key(path));
                if !resolved {
                    stats.terrain_layers_missing += 1;
                    continue;
                }
                stats.terrain_layers += 1;
                let index = painted.iter().position(|(texture, _)| *texture == layer.texture);
                layer.mark(&mut heights, &contents.land_materials, land.grid, index.unwrap_or(painted.len()));
                match index {
                    Some(i) => append_mesh(&mut painted[i].1, layer.mesh),
                    None => painted.push((layer.texture, layer.mesh)),
                }
            }

            if let Some((path, level)) = lod_atlases.get(&land.grid) {
                stats.terrain_lod_cells += 1;
                let patch = grid.lod_patch(lod_uv_rect(land.grid, *level));
                append_mesh(distant.entry(path.clone()).or_default(), patch);
            }
        }

        // La sphère du bloc, commune à tous ses lots (cf. le commentaire ci-dessus).
        let (mut block_min, mut block_max) = ([f32::MAX; 3], [f32::MIN; 3]);
        for mesh in base.values().chain(painted.iter().map(|(_, m)| m)).chain(distant.values()) {
            terrain_bounds(mesh, &mut block_min, &mut block_max);
        }
        let sphere = bounding_sphere_of(block_min, block_max);
        for i in 0..3 {
            world_min[i] = world_min[i].min(block_min[i]);
            world_max[i] = world_max[i].max(block_max[i]);
        }

        // Le relief de proximité, texture par texture.
        let mut base: Vec<(Option<String>, TerrainMesh)> = base.into_iter().collect();
        base.sort_by(|a, b| a.0.cmp(&b.0));
        for (path, mesh) in base {
            let texture = path
                .as_ref()
                .and_then(|p| texture_groups.get(p).cloned())
                .unwrap_or_else(|| default_texture.clone());
            stats.triangles += mesh.indices.len() / 3;
            renderer.add_group(GroupUpload {
                vertices: mesh.vertices,
                indices: mesh.indices,
                texture,
                blend: nif::BlendMode::Opaque,
                layer: super::Layer::Solid,
                two_sided: false,
                // Le terrain est déjà en coordonnées monde : une seule instance à l'identité.
                instances: vec![shaders::identity_instance(0.0, shaders::MATERIAL_GROUND)],
                instance_spheres: vec![sphere],
                mobile: Vec::new(),
                particles: None,
                animation: SubMeshAnimation::default(),
                visible_from: 0.0,
                visible_to: fine_until,
                fade_band: super::LOD_FADE_BAND,
                // Le monde extérieur : c'est le lieu 0, celui qu'on dessine tant
                // qu'on n'est entré nulle part.
                location: 0,
            });
        }

        // Bandes BTXT sous les peintures ATXT, sur la même grille et avec le même fondu de LOD.
        let borders = strips.into_iter().map(|(key, mesh)| (key, mesh, shaders::MATERIAL_BORDER));
        let paint = painted.into_iter().filter_map(|(id, mesh)| {
            Some((ground_keys.get(&id)?.as_str(), mesh, 0))
        });
        for (path, mesh, flags) in borders.chain(paint) {
            let Some(texture) = texture_groups.get(path).cloned() else {
                continue;
            };
            stats.triangles += mesh.indices.len() / 3;
            renderer.add_group(GroupUpload {
                vertices: mesh.vertices,
                indices: mesh.indices,
                texture,
                blend: nif::BlendMode::Alpha,
                layer: super::Layer::GroundDecal,
                two_sided: false,
                instances: vec![shaders::identity_instance(0.0, shaders::MATERIAL_GROUND | flags)],
                instance_spheres: vec![sphere],
                mobile: Vec::new(),
                particles: None,
                animation: SubMeshAnimation::default(),
                visible_from: 0.0,
                visible_to: fine_until,
                fade_band: super::LOD_FADE_BAND,
                // Le monde extérieur : c'est le lieu 0, celui qu'on dessine tant
                // qu'on n'est entré nulle part.
                location: 0,
            });
        }

        // Et la version lointaine du bloc entier : un appel de dessin pour seize cellules.
        let mut distant: Vec<(String, TerrainMesh)> = distant.into_iter().collect();
        distant.sort_by(|a, b| a.0.cmp(&b.0));
        for (path, mesh) in distant {
            let Some(texture) = texture_groups.get(&path).cloned() else { continue };
            stats.triangles += mesh.indices.len() / 3;
            renderer.add_group(GroupUpload {
                vertices: mesh.vertices,
                indices: mesh.indices,
                texture,
                blend: nif::BlendMode::Opaque,
                layer: super::Layer::Solid,
                two_sided: false,
                instances: vec![shaders::identity_instance(0.0, 0)],
                instance_spheres: vec![sphere],
                mobile: Vec::new(),
                particles: None,
                animation: SubMeshAnimation::default(),
                // Prend le relais exactement là où le relief fin du même bloc s'arrête : les deux
                // partagent la sphère qui mesure la distance, donc la bascule est sans trou ni
                // double dessin.
                visible_from: lod_from,
                visible_to: f32::INFINITY,
                fade_band: super::LOD_FADE_BAND,
                // Le monde extérieur : c'est le lieu 0, celui qu'on dessine tant
                // qu'on n'est entré nulle part.
                location: 0,
            });
        }
    }

    rocks::Footprints::gather(&heights, &rocky).mount(renderer, heights.clone());

    stats.water_cells = super::water::mount_world(renderer, vfs, &contents, worldspace_id, 0, [min_x, max_x, min_y, max_y]);

    // Le plan de marche : les maillages de navigation de la zone, recousus en une seule surface.
    let t_nav = Instant::now();
    let walkable: Vec<&esm::NavMesh> = contents
        .nav_meshes
        .iter()
        .filter(|mesh| mesh.worldspace == worldspace_id)
        .filter(|mesh| match (r, mesh.grid) {
            (Some(r), Some((x, y))) => (x - cx).abs() <= r && (y - cy).abs() <= r,
            _ => true,
        })
        .collect();
    let navigation = Arc::new(navigation::Navigation::build(&walkable));
    println!(
        "[World] Plan de marche : {} maillage(s), {} triangle(s), {} passage(s) et {} arête(s) \
         recousus entre cellules, en {:.2?}.",
        walkable.len(),
        navigation.triangle_count(),
        navigation.passages(),
        navigation.welds(),
        t_nav.elapsed(),
    );

    // Le petit théâtre des habitants proches. Ses emplacements se réservent avant le tri des lots,
    // qui est aussi ce qui construit leur index — après, ils seraient introuvables.
    let cast = rigs.map(|rigs| {
        let mut cast = Cast::assemble(
            rigs,
            prepared.iter().map(|m| (m.path.as_str(), &m.submeshes[..], &m.rest[..])),
            &|path| texture_groups.get(path).cloned(),
            &textures_without_alpha,
            people,
            handle_base,
            &|radius| object_fade.range(radius, fine_until),
            navigation.clone(),
        );
        cast.set_seats(seats_of(
            vfs,
            &contents,
            contents.references.iter().filter(|r| r.worldspace == worldspace_id && in_region(&r.position)),
        ));
        cast.set_posts(&contents, contents.references.iter().filter(|r| r.worldspace == worldspace_id && in_region(&r.position)));
        cast.reserve(renderer, 0);
        println!(
            "[World] Scène animée : {} habitant(s), {} tenue(s), {} morceau(x) de corps, \
             {} emplacement(s) pour {} en scène à la fois.",
            cast.population(),
            cast.outfits.len(),
            cast.parts.len(),
            cast.filled.len(),
            people::STAGE_SIZE.min(cast.population()),
        );
        println!(
            "[World] Occupations : {} habitant(s) ont de quoi se déplacer, à {:.0} unités/s — \
             l'allure que leur cycle de marche impose.",
            cast.crowd.busy(),
            cast.rig.pace(),
        );
        cast
    });

    let debris = super::debris::Debris::reserve(renderer, 0, Movement::from_settings(&contents).gravity);
    let strays = super::debris::Debris::reserve_kept(renderer, 0, Movement::from_settings(&contents).gravity);
    renderer.finalize_scene();
    if stats.particle_systems > 0 {
        println!(
            "[World] {} système(s) de particules simulé(s), {} particules au maximum{}.",
            stats.particle_systems,
            stats.particles_max,
            match stats.particle_systems_untextured {
                0 => String::new(),
                n => format!(" ({n} écarté(s) faute de texture)"),
            }
        );
    }
    println!(
        "[World] Upload GPU terminé en {:.2?} : {} lots, {} grappes, {} textures en cache ({:.1} Mo de VRAM).",
        t_gpu.elapsed(),
        renderer.group_count(),
        renderer.cluster_count(),
        renderer.textures.cached_count(),
        renderer.textures.uploaded_bytes() as f64 / (1024.0 * 1024.0)
    );
    if stats.submeshes_untextured > 0 {
        println!(
            "[World] {} sous-maillage(s) sans texture diffuse, non dessiné(s).",
            stats.submeshes_untextured
        );
    }
    if stats.submeshes_forced_opaque > 0 {
        println!(
            "[World] {} sous-maillage(s) ramené(s) à l'opaque : leur texture n'a pas de canal alpha.",
            stats.submeshes_forced_opaque
        );
    }
    if stats.submeshes_gore > 0 {
        println!(
            "[World] {} sous-maillage(s) de démembrement écarté(s).",
            stats.submeshes_gore
        );
    }

    progress(renderer, 0.94, "Niveaux de détail lointains");
    // --- 6 bis. LOD des objets ---
    // Fallout NV livre déjà les bâtiments lointains sous forme de blocs pré-fusionnés : un
    // maillage par carré de quatre cellules, avec une unique texture d'atlas. Reconstruire ça
    // à partir des références coûterait cher et donnerait un résultat moins bon — ces blocs
    // sont des silhouettes simplifiées à la main.
    for block in load_object_lod(vfs, &config.worldspace, [min_x, max_x, min_y, max_y]) {
        // Ces atlas ne sont référencés par aucun modèle ordinaire : ils ne figurent pas dans
        // la collecte globale et se chargent donc à la demande, une poignée de fichiers en tout.
        let Some(texture) = block.texture.as_ref().and_then(|path| {
            renderer.textures.get(path).or_else(|| {
                let bytes = vfs.read_texture(path).ok()?;
                let prepared = texture::prepare(bytes, supports_bc)?;
                Some(renderer.textures.insert(&renderer.device, &renderer.queue, path, prepared))
            })
        }) else {
            continue;
        };

        stats.object_lod_blocks += 1;
        stats.triangles += block.indices.len() / 3;

        renderer.add_distant_block(GroupUpload {
            vertices: block.vertices,
            indices: block.indices,
            texture,
            blend: nif::BlendMode::Opaque,
            layer: super::Layer::Solid,
            two_sided: false,
            instances: vec![shaders::identity_instance(0.0, 0)],
            instance_spheres: vec![block.sphere],
            mobile: Vec::new(),
            particles: None,
            animation: SubMeshAnimation::default(),
            visible_from: lod_from,
            visible_to: f32::INFINITY,
            fade_band: super::LOD_FADE_BAND,
            // Le monde extérieur : c'est le lieu 0, celui qu'on dessine tant
            // qu'on n'est entré nulle part.
            location: 0,
        });
    }

    // --- 7. Caméra ---
    if renderer.is_scene_empty() {
        eprintln!("[World] Aucune géométrie chargée : le triangle de debug reste affiché.");
    } else {
        println!(
            "[World] Étendue chargée : X {:.0}..{:.0}, Y {:.0}..{:.0}, Z {:.0}..{:.0}.",
            world_min[0], world_max[0], world_min[1], world_max[1], world_min[2], world_max[2]
        );

        // On apparaît au-dessus de la cellule demandée, pas au barycentre de la zone chargée :
        // sur la carte entière, ce barycentre tombe au milieu du désert, à des dizaines de
        // milliers d'unités du moindre décor.
        let center = [
            (config.center_cell.0 as f32 + 0.5) * CELL_SIZE,
            (config.center_cell.1 as f32 + 0.5) * CELL_SIZE,
            0.0,
        ];
        let extent = (0..3)
            .map(|i| (world_max[i] - world_min[i]) * 0.5)
            .fold(1.0f32, f32::max);
        // La portée de vue doit au moins couvrir la bascule de niveau de détail : sinon le plan
        // lointain coupe la géométrie fine avant même que la version de LOD ait pris le relais,
        // et il ne reste qu'un trou sur le ciel.
        let view = extent.min(MAX_VIEW_DISTANCE).max(fine_until);
        renderer.place_camera_above(center, center_cell_top.unwrap_or(world_max[2]), view);
    }

    // Après le placement de la caméra, et pas avant : l'amorçage n'anime que les systèmes à
    // portée de vue, ce qui n'a de sens qu'une fois la caméra là où elle doit être.
    progress(renderer, 0.98, "Amorçage des effets");
    renderer.prime_particles();

    let movement = Movement::from_settings(&contents);
    println!(
        "[World] Déplacement : marche {:.0}, course {:.0} unités/s, saut {:.0} unités/s ; \
         relief praticable sur {} cellule(s).",
        movement.walk,
        movement.run,
        movement.jump_speed,
        heights.cell_count()
    );

    // Le ciel se construit en dernier : il n'a besoin que du plugin, mais le déclarer ici le
    // range à côté du reste de ce que la zone lègue au jeu.
    let sky = Sky::new(&contents, worldspace_id, wind_range);
    renderer.load_sky(vfs, &sky);
    renderer.set_atmosphere(sky.atmosphere());


    Ok(LoadedWorld {
        stats,
        heights,
        collision,
        physics,
        debris,
        strays,
        fixtures,
        props,
        movement,
        sky,
        emitters,
        cast,
        navigation,
        machine,
        reachables,
        lights: outdoor_lights,
        contents: std::sync::Arc::new(contents),
    })
}

/// Charge un unique maillage (mode démo) et cadre la caméra dessus.
pub fn load_single_mesh(
    renderer: &mut Renderer,
    vfs: &VirtualFileSystem,
    mesh_path: &str,
    pose: Option<&(Vec<String>, f32)>,
) -> Result<WorldStats, String> {
    let mut stats = WorldStats::default();

    let bytes = vfs.read_mesh(mesh_path).map_err(|e| format!("extraction de '{mesh_path}' impossible : {e}"))?;
    let mut model = match pose {
        None => nif::parse(&bytes).map_err(|e| format!("parsing NIF de '{mesh_path}' impossible : {e}"))?,
        // Un modèle articulé figé à un instant de ses séquences : voir `machine::bake`.
        Some((names, time)) => {
            let mut articulated = nif::parse_articulated(&bytes)
                .map_err(|e| format!("parsing NIF de '{mesh_path}' impossible : {e}"))?;
            let mut local: Vec<nif::NifTransform> =
                articulated.skeleton.bones.iter().map(|b| b.rest).collect();
            for (number, name) in names.iter().enumerate() {
                let Some(sequence) =
                    articulated.sequences.iter().find(|s| s.name.eq_ignore_ascii_case(name))
                else {
                    let known: Vec<&str> = articulated.sequences.iter().map(|s| s.name.as_str()).collect();
                    return Err(format!("séquence '{name}' inconnue ; le fichier a : {}", known.join(", ")));
                };
                let at = match number + 1 == names.len() {
                    true => sequence.start + time,
                    false => sequence.stop,
                };
                crate::game::animation::overlay(&mut local, &articulated.skeleton, sequence, at);
            }
            let shown: Vec<bool> = {
                let mut shown = Vec::new();
                for (number, bone) in articulated.skeleton.bones.iter().enumerate() {
                    let parent = bone.parent.is_none_or(|p: usize| shown[p]);
                    shown.push(parent && !articulated.hidden[number]);
                }
                shown
            };
            super::machine::bake(&mut articulated, &local, &shown);
            // La pose demandée contient déjà le mouvement de ses nœuds.
            for sub in &mut articulated.model.submeshes {
                sub.animation.motion.clear();
                sub.animation.fabric = None;
            }
            println!("[Demo] Pose : {} à {time:.2} s.", names.join(" puis "));
            articulated.model
        }
    };

    texture::key_materials(&mut model);
    if pose.is_none() {
        nif::refine::model(&mut model, mesh_path, face::detail());
    }
    if let Some(rig) = Rig::load(vfs) {
        match rig.pose(&mut model, rig.idle.start, false) {
            0 => {}
            posed => println!("[Demo] Squelette  : {posed} forme(s) mise(s) en pose de repos."),
        }
    }

    if model.is_empty() {
        return Err(format!("'{mesh_path}' ne contient aucune géométrie affichable"));
    }

    println!(
        "[Demo] '{}' : {} sous-maillages, {} sommets, {} triangles, {} système(s) de particules.",
        mesh_path,
        model.submeshes.len(),
        model.vertex_count(),
        model.triangle_count(),
        model.particle_systems.len()
    );

    if let Ok(blocks) = nif::block_type_summary(&bytes) {
        let listed: Vec<String> = blocks.iter().take(12).map(|(t, n)| format!("{t} x{n}")).collect();
        println!("[Demo] Blocs : {}.", listed.join(", "));
    }

    // L'étendue dit dans quel repère le fichier travaille : centré sur son origine pour un objet
    // ordinaire, décalé de dizaines de milliers d'unités pour un bloc de LOD paysager.
    let (center, radius) = model.bounding_sphere();
    println!(
        "[Demo] Étendue : centre {:.0} {:.0} {:.0}, rayon {:.0}.",
        center[0], center[1], center[2], radius
    );

    // La collision se lit dans une partie du fichier qui n'a aucun sommet en commun avec la
    // géométrie visible : afficher les deux étendues côte à côte est le seul moyen de voir d'un
    // coup d'œil si la coque est bien posée sur le maillage, ou décalée de tout un bâtiment.
    match model.collision.bounds() {
        Some((min, max)) => println!(
            "[Demo] Collision : {} triangles, {} sommets, de ({:.0} {:.0} {:.0}) à ({:.0} {:.0} {:.0}).",
            model.collision.triangles.len(),
            model.collision.vertices.len(),
            min[0], min[1], min[2], max[0], max[1], max[2]
        ),
        None => println!("[Demo] Collision : aucune, ce modèle se traverse."),
    }
    match model.collision.motion {
        Some(m) => println!(
            "[Demo] Corps     : régime {}, masse {:.2}, frottement {:.2}, rebond {:.2}{}.",
            m.system,
            m.mass,
            m.friction,
            m.restitution,
            if m.dynamic { ", libre de bouger" } else { "" }
        ),
        None => println!("[Demo] Corps     : illisible ou absent."),
    }
    let (bmin, bmax) = model.bounding_box();
    println!(
        "[Demo] Maillage  : de ({:.0} {:.0} {:.0}) à ({:.0} {:.0} {:.0}).",
        bmin[0], bmin[1], bmin[2], bmax[0], bmax[1], bmax[2]
    );

    renderer.clear_scene();
    let supports_bc = renderer.textures.supports_bc();
    let default_texture = renderer.textures.default_bind_group();

    for (i, sub) in model.submeshes.iter().enumerate() {
        if !sub.animation.is_empty() {
            let mut driven = Vec::new();
            for (axis, track) in ["U", "V"].iter().zip(&sub.animation.uv_translate) {
                if !track.is_empty() {
                    driven.push(format!("défilement {axis} sur {:.1}s", track.duration()));
                }
            }
            for (axis, track) in ["U", "V"].iter().zip(&sub.animation.uv_scale) {
                if !track.is_empty() {
                    driven.push(format!("échelle {axis} sur {:.1}s", track.duration()));
                }
            }
            if !sub.animation.uv_rotate.is_empty() {
                driven.push(format!("rotation sur {:.1}s", sub.animation.uv_rotate.duration()));
            }
            if !sub.animation.alpha.is_empty() {
                driven.push(format!("opacité sur {:.1}s", sub.animation.alpha.duration()));
            }
            if let Some(fabric) = &sub.animation.fabric {
                driven.push(format!("{} os sur {:.1}s", fabric.skin.bones.len(), sub.animation.duration()));
            }
            for stage in &sub.animation.motion {
                if !stage.translate.is_empty() {
                    driven.push(format!(
                        "déplacement de {:.0} unités sur {:.1}s",
                        stage.translate.reach(),
                        stage.translate.duration()
                    ));
                }
                if let Some(duration) = stage.rotation_duration() {
                    driven.push(format!("pivot sur {duration:.1}s"));
                }
                if !stage.scale.is_empty() {
                    driven.push(format!("grossissement sur {:.1}s", stage.scale.duration()));
                }
            }
            println!("[Demo]   sous-maillage {i} animé : {}.", driven.join(", "));
        }
        // Tout ce qui peut rendre un sous-maillage translucide, au même endroit : c'est le premier
        // réflexe quand quelque chose se dessine en fantôme.
        let vertex_alpha = match sub.colors.len() == sub.positions.len() {
            true => sub.colors.iter().map(|c| c[3]).min().map(|a| format!("{:.2}", f32::from(a) / 255.0)),
            false => None,
        };
        println!(
            "[Demo]   sous-maillage {i} : mélange {:?}, opacité {:.2}{}{}{}",
            sub.material.blend,
            sub.material.alpha,
            match sub.material.alpha_threshold {
                Some(t) => format!(", seuil alpha {t:.2}"),
                None => String::new(),
            },
            match &vertex_alpha {
                Some(a) => format!(", alpha par sommet min {a}"),
                None => String::new(),
            },
            if sub.material.two_sided { ", double face" } else { "" },
        );
        let texture = match &sub.material.diffuse {
            Some(path) => {
                println!(
                    "[Demo]   sous-maillage {i} : {} triangles, texture '{path}'{}",
                    sub.triangle_count(),
                    if sub.dismember_cap { " (capuchon de démembrement)" } else { "" }
                );
                renderer
                    .textures
                    .get(path)
                    .or_else(|| {
                        let bytes = vfs.read_texture(texture::material_paths(path).0).ok()?;
                        let prepared = texture::prepare(bytes, supports_bc)?;
                        Some(renderer.textures.insert(&renderer.device, &renderer.queue, path, prepared))
                    })
                    .unwrap_or_else(|| {
                        eprintln!("[Demo]   texture '{path}' introuvable, repli sur le blanc.");
                        default_texture.clone()
                    })
            }
            None => {
                println!("[Demo]   sous-maillage {i} : {} triangles, sans texture", sub.triangle_count());
                default_texture.clone()
            }
        };

        let (center, radius) = submesh_bounding_sphere(sub);
        let mut instance = shaders::identity_instance(
            sub.material.alpha_threshold.unwrap_or(0.0),
            material_flags(&sub.material),
        );
        instance.tint[3] = material_opacity(&sub.material);
        instance.emissive = material_emissive(&sub.material);

        stats.submeshes += 1;
        stats.triangles += sub.triangle_count();

        renderer.add_group(GroupUpload {
            vertices: build_vertices(sub),
            indices: sub.indices.clone(),
            texture,
            blend: sub.material.blend,
            layer: surface_layer(sub.material.blend, sub.material.alpha_threshold.unwrap_or(0.0)),
            two_sided: sub.material.two_sided,
            instances: vec![instance],
            instance_spheres: vec![(center, radius)],
            mobile: Vec::new(),
            particles: None,
            animation: sub.animation.clone(),
            visible_from: 0.0,
            visible_to: f32::INFINITY,
            fade_band: super::LOD_FADE_BAND,
            // Le monde extérieur : c'est le lieu 0, celui qu'on dessine tant
            // qu'on n'est entré nulle part.
            location: 0,
        });
    }

    for system in &model.particle_systems {
        println!(
            "[Demo]   système de particules{} : {} particules, débit {}, rayon {:.0}, vie {:.1}s, vitesse {:.0}, émetteur {}, {}, {} vignette(s), rotation {}, {}, texture {}",
            if system.awaits_trigger { " (éteint, attend une animation)" } else { "" },
            system.max_particles,
            match system.birth_rate {
                Some(rate) => format!("{rate:.1}/s"),
                None => "(non déclaré)".to_string(),
            },
            system.radius,
            system.life_span,
            system.speed,
            match system.emitter_mesh.len() {
                0 => format!("{:?}", system.emitter),
                n => format!("surface de {n} triangle(s)"),
            },
            // Tout ce qui décide de l'opacité d'un effet, au même endroit : c'est ce qu'on veut
            // voir en premier quand une poussière se dessine comme un mur au lieu d'un voile.
            match &system.color_curve {
                Some(curve) => format!(
                    "dégradé alpha {:.2}/{:.2}/{:.2} (fondus {:.2}..{:.2})",
                    curve.colors[0][3],
                    curve.colors[1][3],
                    curve.colors[2][3],
                    curve.fade_in,
                    curve.fade_out,
                ),
                None => format!("sans dégradé, opacité {:.2}", system.color[3]),
            },
            system.atlas.len().max(1),
            match system.spin {
                Some(s) => format!("{:.2}±{:.2} rad/s", s.speed, s.speed_variation),
                None => "aucune".to_string(),
            },
            if system.additive { "additif" } else { "éclairé" },
            system.texture.as_deref().unwrap_or("(aucune)")
        );
        for stage in &system.motion {
            println!(
                "[Demo]     émetteur promené sur {:.0} unités en {:.1}s",
                stage.translate.reach(),
                stage.translate.duration()
            );
        }
        let Some(texture) = system.texture.as_ref().and_then(|path| {
            renderer.textures.get(path).or_else(|| {
                let bytes = vfs.read_texture(path).ok()?;
                let prepared = texture::prepare(bytes, supports_bc)?;
                Some(renderer.textures.insert(&renderer.device, &renderer.queue, path, prepared))
            })
        }) else {
            continue;
        };

        let simulation = particles::ParticleSystem::instantiate(system, &shaders::identity_instance(0.0, 0).model_matrix);
        stats.particle_systems += 1;
        stats.particles_max += simulation.capacity();
        renderer.add_group(particle_group(system, simulation, texture, None, f32::INFINITY, 0));
    }

    renderer.finalize_scene();
    renderer.prime_particles();

    // Le cadrage automatique suit la première pose du tissu. Les positions
    // brutes de la peau peuvent se trouver entièrement à côté du modèle.
    for sub in &mut model.submeshes {
        if let Some(fabric) = &sub.animation.fabric {
            let mut palette = Vec::new();
            fabric.palette(0.0, &mut palette);
            animation::deform(
                &fabric.positions, &fabric.normals, &fabric.skin, &palette,
                &mut sub.positions, &mut sub.normals,
            );
        }
    }
    let (center, radius) = model.bounding_sphere();
    renderer.frame_camera(center, radius);

    stats.models_loaded = 1;
    stats.unique_models = 1;
    Ok(stats)
}

// --- Utilitaires ---------------------------------------------------------------------------

/// Assemble les sommets d'un sous-maillage au format attendu par le GPU, en recalculant les
/// normales si le fichier n'en fournit pas.
fn build_vertices(sub: &NifSubMesh) -> Vec<ModelVertex> {
    build_vertices_swaying(sub, Sway::None)
}

/// D'où vient la prise au vent d'un sommet — ce que l'alpha des couleurs par sommet va porter.
#[derive(Debug, Clone, Copy)]
pub(super) enum Sway {
    /// La surface ne ploie pas : l'alpha garde son sens d'opacité.
    None,
    /// L'herbe du jeu : l'alpha du fichier **est déjà** la prise au vent, nulle au pied du brin
    /// et entière à sa pointe. C'est ce que dit `TallGrassShaderProperty`, et il n'y a qu'à le
    /// lire — le prendre pour une opacité effaçait le pied de chaque touffe, puis la touffe
    /// entière une fois le test alpha appliqué (voir `NifMaterial::grass`).
    FromFile,
    /// Le reste de la végétation, que le jeu d'origine laisse raide : la prise se déduit de la
    /// hauteur entre ces deux cotes, celles du **modèle entier** et non du sous-maillage — sans
    /// quoi le feuillage d'un arbre, qui commence au-dessus du tronc, resterait immobile à sa
    /// propre base.
    FromHeight(f32, f32),
}

/// Idem, en réservant l'alpha des sommets à la prise au vent quand la plante ploie.
///
/// La prise déduite d'une hauteur est mise au carré : un tronc est raide, une pointe de branche
/// est souple, et la réponse d'une tige à la poussée du vent n'est pas proportionnelle à sa
/// hauteur.
pub(super) fn build_vertices_swaying(sub: &NifSubMesh, sway: Sway) -> Vec<ModelVertex> {
    let normals = normals_or_computed(sub);
    // Les couleurs par sommet ne sont utilisées que si le fichier en fournit exactement une par
    // sommet : une liste partielle indiquerait un bloc mal décodé, et teinterait le maillage
    // n'importe comment.
    let colors = (sub.colors.len() == sub.positions.len()).then_some(&sub.colors);

    (0..sub.positions.len())
        .map(|i| {
            let position = sub.positions[i];
            let mut color = colors.map_or(shaders::OPAQUE_WHITE, |c| c[i]);
            // Une coiffure range dans ses couleurs des données du shader de cheveux, pas une
            // teinte : seul son alpha garde le sens d'une opacité.
            if sub.material.hair {
                color = [255, 255, 255, color[3]];
            }
            // La teinte du personnage passe par-dessus ce que le fichier avait cuit dedans.
            if let Some(tint) = sub.material.tint {
                for (channel, &t) in color.iter_mut().zip(&tint) {
                    *channel = ((*channel as u32 * t as u32 + 127) / 255) as u8;
                }
            }
            color[3] = match sway {
                // Hors végétation, l'herbe reste le seul cas où l'alpha du fichier ne veut pas
                // dire ce qu'il semble dire : opaque partout, faute de savoir la faire ployer.
                Sway::None => match sub.material.grass {
                    true => 255,
                    false => color[3],
                },
                Sway::FromFile => color[3],
                Sway::FromHeight(base, top) => {
                    let reach = ((position[2] - base) / (top - base).max(1e-3)).clamp(0.0, 1.0);
                    (reach * reach * 255.0).round() as u8
                }
            };
            ModelVertex {
                position,
                normal: normals[i],
                uv: sub.uvs.get(i).copied().unwrap_or([0.0, 0.0]),
                color,
            }
        })
        .collect()
}

/// À quel étage de dessin appartient une surface de décor.
///
/// Un `NiAlphaProperty` peut armer le mélange **et** le test alpha à la fois — c'est le cas du
/// panneau du Prospector Saloon (0x12ED, test « supérieur à 0,25 »). Ce couple ne décrit pas une
/// vitre : il décrit une découpe, dont les bords sont adoucis par le filtrage de la texture. Le
/// moteur d'origine la dessine avec la profondeur, et il faut faire pareil — sinon tout ce qui
/// est dessiné après elle sans écrire la profondeur non plus, à commencer par les couches peintes
/// du terrain, repasse par-dessus.
pub(super) fn surface_layer(blend: nif::BlendMode, alpha_threshold: f32) -> super::Layer {
    match blend {
        nif::BlendMode::Opaque => super::Layer::Solid,
        _ if alpha_threshold > 0.0 => super::Layer::Cutout,
        _ => super::Layer::Translucent,
    }
}

/// Opacité de base des instances d'un sous-maillage.
///
/// `NiMaterialProperty::Alpha` ne compte que sur un matériau mélangé : sans `NiAlphaProperty`,
/// le moteur d'origine l'ignore aussi. L'appliquer partout effacerait la moitié du décor, car
/// beaucoup de matériaux opaques traînent une opacité résiduelle qui ne sert jamais.
pub(super) fn material_opacity(material: &nif::NifMaterial) -> u8 {
    if material.blend == nif::BlendMode::Opaque {
        return 255;
    }
    (material.alpha.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Dossiers dont le contenu ploie sous le vent.
///
/// **Le jeu ne dit nulle part qu'un modèle est une plante.** Il n'en a pas besoin : son moteur
/// n'anime que l'herbe, par `TallGrassShaderProperty`, et laisse les arbres et les buissons aussi
/// raides que des rochers. Faire ployer le reste est donc un ajout, et il faut bien le décider
/// sur quelque chose.
///
/// Le chemin du maillage est le moins mauvais indice, et le recensement de la Mojave montre qu'il
/// suffit : ces dossiers réunissent **44 004** des 146 212 références du monde extérieur — arbres
/// de Joshua, buissons de créosote, cactus tonneau, figuiers de Barbarie, agaves — et n'en
/// contiennent aucune qui ne soit une plante. Un maillage doit en outre porter une **découpe
/// alpha**, ce qui écarte les souches et les troncs couchés qui traînent dans les mêmes dossiers :
/// une bille de bois posée au sol n'a aucune raison de tanguer.
const PLANT_DIRECTORIES: [&str; 5] = ["\\trees\\", "\\plants\\", "\\grass\\", "creosotebush", "cactus"];

/// Ce modèle-là ploie-t-il ?
fn is_plant(path: &str) -> bool {
    let path = path.to_ascii_lowercase().replace('/', "\\");
    // Le premier segment n'a pas de barre devant lui dans le chemin du plugin : `trees\...` est
    // aussi courant que `landscape\trees\...`.
    let path = format!("\\{path}");
    path.ends_with(".spt") || PLANT_DIRECTORIES.iter().any(|dir| path.contains(dir))
}

/// Traduit le matériau d'un sous-maillage en drapeaux pour le shader.
pub(super) fn material_flags(material: &nif::NifMaterial) -> u32 {
    let mut flags = 0;
    if material.unlit {
        flags |= shaders::MATERIAL_UNLIT;
    }
    if material.blend == nif::BlendMode::Additive {
        flags |= shaders::MATERIAL_ADDITIVE;
    }
    let veil = super::veils::pack(material);
    if veil != 0 && super::veils::is_dust(material) {
        // Éclairée comme une fumée au lieu de porter sa propre lumière.
        flags = flags & !shaders::MATERIAL_UNLIT | shaders::MATERIAL_PARTICLE;
    }
    flags |= veil;
    if material_emissive(material) != 0.0 {
        flags |= shaders::MATERIAL_GLOW;
    }
    if material.eye && !material.skin && material.glow.is_none() && !material.unlit
        && material.blend == nif::BlendMode::Opaque
    {
        flags |= super::eyes::EYE;
    }
    if material.skin && material.blend == nif::BlendMode::Opaque && !material.unlit {
        flags |= super::skin::SKIN;
        if material.face && material.alpha_threshold.is_none() {
            flags |= super::skin::FACE;
        }
    }
    if material.tint.is_some() {
        flags |= shaders::MATERIAL_TINTED;
    }
    flags | super::materials::pack(material)
}

/// La lumière qu'émet un matériau, telle qu'elle part avec chaque instance.
pub(super) fn material_emissive(material: &nif::NifMaterial) -> f32 {
    super::materials::emittance(material)
}

/// L'animation et la lumière d'une pièce posée. Une surface qui s'allumera porte dès le départ le drapeau
/// de celles qui émettent. Sur une pièce mobile, c'est elle qui mène sa lumière, exemplaire par
/// exemplaire : le lot ne doit pas la lui reprendre.
pub(super) fn placed_glow(sub: &NifSubMesh, fixture: bool, flags: &mut u32) -> (nif::SubMeshAnimation, f32) {
    let mut animation = sub.animation.clone();
    let first = animation.glow.as_ref().map(|glow| super::materials::animated(glow, 0.0));
    if fixture {
        animation.glow = None;
    }
    if first.is_some() || fixture && !animation.orders.is_empty() {
        *flags |= shaders::MATERIAL_GLOW;
    }
    let rest = animation.orders.first().filter(|_| fixture).map(|(_, glow)| super::materials::resting(glow));
    animation.orders.clear();
    (animation, first.or(rest).unwrap_or_else(|| material_emissive(&sub.material)))
}

/// Sphère englobante d'un morceau de terrain, en étendant au passage les bornes du monde.
///
/// Calculée sur la géométrie réelle plutôt que déduite de la taille d'un quadrant : les couches
/// peintes sont recadrées sur la zone qu'elles couvrent, et une sphère trop petite les ferait
/// disparaître en bord d'écran.
fn terrain_bounds(mesh: &TerrainMesh, world_min: &mut [f32; 3], world_max: &mut [f32; 3]) {
    for v in &mesh.vertices {
        for i in 0..3 {
            world_min[i] = world_min[i].min(v.position[i]);
            world_max[i] = world_max[i].max(v.position[i]);
        }
    }
}

/// Sphère englobante d'une boîte alignée sur les axes.
fn bounding_sphere_of(min: [f32; 3], max: [f32; 3]) -> ([f32; 3], f32) {
    if (0..3).any(|i| min[i] > max[i]) {
        return ([0.0; 3], 0.0);
    }
    let center = std::array::from_fn(|i| (min[i] + max[i]) * 0.5);
    let radius = (0..3).map(|i| (max[i] - min[i]) * 0.5).map(|h| h * h).sum::<f32>().sqrt();
    (center, radius)
}

/// Ajoute un morceau de terrain à la suite d'un autre, en décalant ses indices.
///
/// C'est toute la mécanique de la fusion par blocs : seize cellules voisines qui partagent une
/// texture deviennent un seul maillage, donc un seul appel de dessin au lieu de seize.
fn append_mesh(destination: &mut TerrainMesh, mut source: TerrainMesh) {
    let offset = destination.vertices.len() as u32;
    destination.vertices.append(&mut source.vertices);
    destination.indices.extend(source.indices.iter().map(|i| i + offset));
}

/// Renvoie les normales du maillage, ou les recalcule en moyennant celles des faces adjacentes.
/// La plupart des meshes statiques de Fallout NV en fournissent, mais un éclairage approximatif
/// vaut mieux qu'un modèle noir.
pub(super) fn normals_or_computed(sub: &NifSubMesh) -> Vec<[f32; 3]> {
    if sub.normals.len() == sub.positions.len() {
        return sub.normals.clone();
    }

    let mut normals = vec![[0.0f32; 3]; sub.positions.len()];
    for tri in sub.indices.chunks_exact(3) {
        let (ia, ib, ic) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
        let (a, b, c) = (sub.positions[ia], sub.positions[ib], sub.positions[ic]);
        let ab = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let ac = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
        let face = [
            ab[1] * ac[2] - ab[2] * ac[1],
            ab[2] * ac[0] - ab[0] * ac[2],
            ab[0] * ac[1] - ab[1] * ac[0],
        ];
        for &i in &[ia, ib, ic] {
            for axis in 0..3 {
                normals[i][axis] += face[axis];
            }
        }
    }

    for n in &mut normals {
        let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        *n = if len > 1e-6 { [n[0] / len, n[1] / len, n[2] / len] } else { [0.0, 0.0, 1.0] };
    }
    normals
}

/// Boîte englobante d'un sous-maillage, dans le repère du modèle.
fn submesh_bounds(sub: &NifSubMesh) -> ([f32; 3], [f32; 3]) {
    let Some(&first) = sub.positions.first() else { return ([0.0; 3], [0.0; 3]) };
    let (mut min, mut max) = (first, first);
    for p in &sub.positions {
        for a in 0..3 {
            min[a] = min[a].min(p[a]);
            max[a] = max[a].max(p[a]);
        }
    }
    (min, max)
}

/// Les numéros de corps d'un même sous-maillage sur tous les exemplaires d'un mécanisme : le
/// `part`-ième de chaque paquet de `parts`.
pub(super) fn part_handles(base: u32, parts: usize, part: usize, copies: usize) -> Vec<u32> {
    (0..copies).map(|slot| base + (slot * parts + part) as u32).collect()
}

pub(super) fn submesh_bounding_sphere(sub: &NifSubMesh) -> ([f32; 3], f32) {
    if sub.positions.is_empty() {
        return ([0.0; 3], 1.0);
    }
    let mut min = sub.positions[0];
    let mut max = sub.positions[0];
    for p in &sub.positions {
        for i in 0..3 {
            min[i] = min[i].min(p[i]);
            max[i] = max[i].max(p[i]);
        }
    }
    let center = [
        (min[0] + max[0]) * 0.5,
        (min[1] + max[1]) * 0.5,
        (min[2] + max[2]) * 0.5,
    ];
    let radius = sub
        .positions
        .iter()
        .map(|p| {
            ((p[0] - center[0]).powi(2) + (p[1] - center[1]).powi(2) + (p[2] - center[2]).powi(2)).sqrt()
        })
        .fold(0.0f32, f32::max);
    // Calculer la marge une seule fois par sous-maillage. Un pivot excentré
    // peut faire sortir la pièce entière de sa sphère de repos.
    (center, (radius + sub.animation.motion_reach(center, radius)).max(0.001))
}

/// Applique une matrice colonne-major 4x4 à un point.
pub(super) fn transform_point(m: &[[f32; 4]; 4], p: [f32; 3]) -> [f32; 3] {
    [
        m[0][0] * p[0] + m[1][0] * p[1] + m[2][0] * p[2] + m[3][0],
        m[0][1] * p[0] + m[1][1] * p[1] + m[2][1] * p[2] + m[3][1],
        m[0][2] * p[0] + m[1][2] * p[1] + m[2][2] * p[2] + m[3][2],
    ]
}

/// Un bloc de LOD d'objets, déjà exprimé en coordonnées monde.
struct ObjectLodBlock {
    sphere: ([f32; 3], f32),
    vertices: Vec<ModelVertex>,
    indices: Vec<u32>,
    texture: Option<String>,
}

/// Charge les blocs de LOD d'objets d'un worldspace.
///
/// Les fichiers sont nommés `<worldspace>.level4.x<X>.y<Y>.nif` et leurs sommets sont déjà en
/// coordonnées monde : rien à placer, il suffit de les dessiner. Les variantes `.high.`, qui
/// doublent quelques blocs en version plus fine, sont écartées — sinon la géométrie est
/// dessinée deux fois au même endroit.
fn load_object_lod(vfs: &VirtualFileSystem, worldspace: &str, bounds: [f32; 4]) -> Vec<ObjectLodBlock> {
    let prefix = format!(r"meshes\landscape\lod\{}\blocks\", worldspace.to_lowercase());
    let paths: Vec<String> = vfs
        .find(&prefix)
        .into_iter()
        .filter(|p| p.ends_with(".nif") && !p.contains(".high."))
        .collect();

    let t_lod = Instant::now();
    let blocks: Vec<ObjectLodBlock> = paths
        .par_iter()
        .filter_map(|path| {
            let (bytes, remember) = vfs.read_lod(path, |p| lod_inside(p, bounds))?;
            let model = nif::parse(&bytes).ok()?;
            let sphere = lod_sphere(&model.submeshes)?;
            let [x, y, _] = sphere.0;
            if remember {
                vfs.remember_lod(path, [x, y]);
            }
            // Au-delà du terrain chargé, le bloc flotterait au-dessus du vide.
            // L'écarter avant de préparer les sommets et de charger l'atlas.
            if !lod_inside([x, y], bounds) {
                return None;
            }
            // Un bloc est une seule forme segmentée : on recolle ses sous-maillages en un lot,
            // en décalant les indices, plutôt que d'en faire autant d'appels de dessin.
            let mut vertices = Vec::new();
            let mut indices = Vec::new();
            let mut texture = None;
            for sub in &model.submeshes {
                let base = vertices.len() as u32;
                vertices.extend(build_vertices(sub));
                indices.extend(sub.indices.iter().map(|i| i + base));
                if texture.is_none() {
                    texture.clone_from(&sub.material.diffuse);
                }
            }
            (!indices.is_empty()).then_some(ObjectLodBlock { sphere, vertices, indices, texture })
        })
        .collect();

    if !blocks.is_empty() {
        println!(
            "[World] {} bloc(s) de LOD d'objets lus en {:.2?}.",
            blocks.len(),
            t_lod.elapsed()
        );
    }
    blocks
}

/// Les positions des pièces sont déjà en coordonnées monde. Le centre du
/// bloc entier décide, même quand une pièce chevauche la limite de la zone.
fn lod_sphere(parts: &[NifSubMesh]) -> Option<([f32; 3], f32)> {
    let mut points = parts.iter().flat_map(|part| &part.positions);
    let first = *points.next()?;
    let (mut min, mut max) = (first, first);
    for p in points {
        for axis in 0..3 {
            min[axis] = min[axis].min(p[axis]);
            max[axis] = max[axis].max(p[axis]);
        }
    }
    let center = std::array::from_fn(|axis| (min[axis] + max[axis]) * 0.5);
    let radius = (0..3)
        .map(|axis| (max[axis] - min[axis]) * 0.5)
        .fold(0.0f32, f32::hypot);
    Some((center, radius))
}

fn lod_inside([x, y]: [f32; 2], [x0, x1, y0, y1]: [f32; 4]) -> bool {
    !(x < x0 || x > x1 || y < y0 || y > y1)
}

/// Chemin de l'atlas de LOD paysager qui couvre une cellule donnée.
fn lod_texture_path(worldspace: &str, grid: (i32, i32), level: i32) -> String {
    let block = |v: i32| v.div_euclid(level) * level;
    let name = worldspace.to_lowercase();
    format!(
        r"textures\landscape\lod\{name}\diffuse\{name}.n.level{level}.x{}.y{}.dds",
        block(grid.0),
        block(grid.1)
    )
}

/// Atlas de LOD le plus fin réellement présent pour une cellule, avec son côté en cellules.
///
/// Les échelles fines ne couvrent pas forcément tout un worldspace — les bords de carte et les
/// mondes secondaires n'en ont souvent que la plus grossière. On descend donc l'échelle jusqu'à
/// trouver, plutôt que de fixer un niveau et de laisser des trous.
fn lod_texture(vfs: &VirtualFileSystem, worldspace: &str, grid: (i32, i32)) -> Option<(String, i32)> {
    LOD_TEXTURE_LEVELS.iter().find_map(|&level| {
        let path = lod_texture_path(worldspace, grid, level);
        vfs.exists(&path).then_some((path, level))
    })
}

/// Portion de l'atlas qui revient à une cellule, sous la forme `(u, v, côté)`.
///
/// L'axe vertical de l'image descend quand Y monte, comme dans n'importe quelle carte vue du
/// dessus. Cette inversion joue **deux fois** : à l'intérieur d'une cellule, où `lod_patch` s'en
/// charge, et sur le rang de la cellule dans son bloc, ici. Ne la faire qu'une fois donne un
/// résultat particulièrement trompeur : chaque cellule affiche le contenu de sa symétrique dans
/// le bloc, donc le paysage reste globalement ressemblant mais se découpe en bandes qui ne se
/// raccordent plus.
fn lod_uv_rect(grid: (i32, i32), level: i32) -> (f32, f32, f32) {
    let side = 1.0 / level as f32;
    let row = level - 1 - grid.1.rem_euclid(level);
    (grid.0.rem_euclid(level) as f32 * side, row as f32 * side, side)
}

/// Un morceau de terrain, prêt à être dessiné avec sa propre texture.
#[derive(Default)]
struct TerrainMesh {
    vertices: Vec<ModelVertex>,
    indices: Vec<u32>,
}

/// Côté, en cellules, d'un bloc de terrain fusionné.
///
/// Quatre : c'est exactement l'étendue d'un fichier d'atlas de LOD paysager de niveau 4, le plus
/// fin que le jeu livre. Le relief lointain d'un bloc entier tient donc dans un seul appel de
/// dessin avec une seule texture, et le relief de proximité du même bloc bascule au même moment
/// puisqu'il partage sa sphère englobante.
const TERRAIN_BLOCK: i32 = 4;

/// Côté d'un quadrant, en nombre de points de la grille (17 points = 16 quads).
const QUADRANT_SIDE: usize = esm::QUADRANT_GRID;

/// Pas de la grille de relief : 4096 unités divisées en 32 carreaux, soit 128 unités.
///
/// C'est la seule longueur que le format définisse pour le sol. Les hauteurs (`VHGT`) comme les
/// masques d'opacité des couches peintes (`VTXT`) sont échantillonnés dessus : c'est la maille
/// naturelle du terrain, et donc l'unité à laquelle rapporter le pavage des textures.
const HEIGHTMAP_STEP: f32 = CELL_SIZE / (LAND_GRID - 1) as f32;

/// Multiplicateur de pavage du sol, tel que le jeu le déclare quand son `.ini` est introuvable.
const DEFAULT_LAND_TILING: f32 = 2.0;

/// Côté, en unités du jeu, d'une répétition de la texture de sol.
///
/// Sans pavage, une texture de sable étirée sur 4096 unités n'est qu'un aplat uniforme. Le
/// facteur ne se trouve dans aucun des formats binaires : c'est un réglage du moteur, et Fallout
/// le publie dans `Fallout_default.ini` sous `[Landscape] fLandTextureTilingMult`. On le lit donc
/// là où il est écrit, rapporté au pas de la grille de relief — ce qui remplace la constante
/// calée à l'œil qui traînait ici, et suit une installation modée sans rien retoucher.
fn ground_tile_size(settings: &ini::Ini) -> f32 {
    let tiling = settings.float("Landscape", "fLandTextureTilingMult", DEFAULT_LAND_TILING);
    HEIGHTMAP_STEP * tiling.max(0.1)
}

/// Réglages du moteur d'origine. `Fallout_default.ini` vit à la racine de l'installation, donc
/// un cran au-dessus du `Data\` que le VFS monte.
pub fn game_settings(vfs: &VirtualFileSystem) -> ini::Ini {
    installation_settings(vfs.data_path())
}

fn installation_settings(data: &std::path::Path) -> ini::Ini {
    let Some(root) = data.parent() else { return ini::Ini::default() };
    // Avec --data . ou un chemin terminé par .., retirer le dernier composant
    // ne remonte pas au-dessus de Data. Pour un lien nommé, garder le côté du lien.
    let path = if data.file_name().is_none() {
        data.join("../Fallout_default.ini")
    } else {
        root.join("Fallout_default.ini")
    };
    ini::Ini::load(path)
}

/// Le relief d'une cellule, reconstitué une fois et partagé par la couche de base et par
/// chaque couche peinte : toutes doivent tomber exactement sur les mêmes sommets, sinon elles
/// se battent en profondeur au lieu de se superposer proprement.
struct TerrainGrid {
    border: ground::Border,
    heights: [[f32; LAND_GRID]; LAND_GRID],
    origin: [f32; 2],
    spacing: f32,
    /// Côté d'une répétition de la texture de sol, en unités du jeu (cf. `ground_tile_size`).
    tile: f32,
}

impl TerrainGrid {
    /// Reconstitue le relief d'une cellule.
    ///
    /// `VHGT` stocke un offset puis 33x33 deltas signés : le premier de chaque ligne est relatif
    /// au début de la ligne précédente, les suivants au point à leur gauche.
    ///
    /// Le facteur 8 s'applique au **total accumulé, offset compris**, et non aux seuls deltas :
    /// `hauteur = (offset + somme des deltas) * 8`. Le mettre au mauvais endroit place le sol à
    /// environ un huitième de sa cote réelle, très loin sous les objets qui le référencent.
    fn new(land: &esm::Land, tile: f32) -> Self {
        const HEIGHT_SCALE: f32 = 8.0;

        let mut heights = [[0.0f32; LAND_GRID]; LAND_GRID];
        let mut row_start = land.base_height;
        for row in 0..LAND_GRID {
            let mut height = row_start;
            for col in 0..LAND_GRID {
                let delta = land.heights[row * LAND_GRID + col] as f32;
                if col == 0 {
                    row_start += delta;
                    height = row_start;
                } else {
                    height += delta;
                }
                heights[row][col] = height * HEIGHT_SCALE;
            }
        }

        Self {
            heights,
            border: ground::Border::default(),
            origin: [land.grid.0 as f32 * CELL_SIZE, land.grid.1 as f32 * CELL_SIZE],
            spacing: HEIGHTMAP_STEP,
            tile,
        }
    }

    /// Version décimée du relief de la cellule : un point sur quatre, et une seule texture au
    /// lieu de la texture de base plus toutes les couches peintes.
    ///
    /// C'est le niveau de détail lointain du terrain. Le gain n'est pas tant sur les triangles
    /// (16 fois moins) que sur les **appels de dessin** : une cellule fine en demande quatre
    /// pour ses quadrants plus un par couche peinte, soit une dizaine ; sa version de LOD n'en
    /// demande qu'un.
    ///
    /// `uv_rect` est la portion de l'atlas de LOD paysager qui couvre cette cellule, sous la
    /// forme `(u, v, côté)`.
    fn lod_patch(&self, uv_rect: (f32, f32, f32)) -> TerrainMesh {
        const STRIDE: usize = 4;
        let side = (LAND_GRID - 1) / STRIDE + 1;

        let mut vertices = Vec::with_capacity(side * side);
        for row in 0..side {
            for col in 0..side {
                let (r, c) = (row * STRIDE, col * STRIDE);
                let (fx, fy) = (c as f32 / (LAND_GRID - 1) as f32, r as f32 / (LAND_GRID - 1) as f32);
                vertices.push(ModelVertex {
                    position: [
                        self.origin[0] + c as f32 * self.spacing,
                        self.origin[1] + r as f32 * self.spacing,
                        self.heights[r][c],
                    ],
                    normal: self.normal_at(r, c),
                    // L'atlas est stocké l'axe vertical vers le bas, comme toute image : le V
                    // remonte donc quand Y descend.
                    uv: [uv_rect.0 + fx * uv_rect.2, uv_rect.1 + (1.0 - fy) * uv_rect.2],
                    color: shaders::OPAQUE_WHITE,
                });
            }
        }

        let mut indices = Vec::with_capacity((side - 1) * (side - 1) * 6);
        for row in 0..side - 1 {
            for col in 0..side - 1 {
                let base = (row * side + col) as u32;
                let next = base + side as u32;
                indices.extend_from_slice(&[base, base + 1, next, base + 1, next + 1, next]);
            }
        }

        TerrainMesh { vertices, indices }
    }

    /// Point le plus haut de la cellule. Sert à choisir une altitude d'apparition.
    fn highest_point(&self) -> f32 {
        self.heights
            .iter()
            .flatten()
            .copied()
            .fold(f32::NEG_INFINITY, f32::max)
    }

    fn normal_at(&self, row: usize, col: usize) -> [f32; 3] {
        let col_left = col.saturating_sub(1);
        let col_right = (col + 1).min(LAND_GRID - 1);
        let row_down = row.saturating_sub(1);
        let row_up = (row + 1).min(LAND_GRID - 1);

        let dz_dx = (self.heights[row][col_right] - self.heights[row][col_left])
            / ((col_right - col_left) as f32 * self.spacing);
        let dz_dy = (self.heights[row_up][col] - self.heights[row_down][col])
            / ((row_up - row_down) as f32 * self.spacing);
        let (dz_dx, dz_dy) = self.border.centered(row, col, dz_dx, dz_dy);
        let len = (dz_dx * dz_dx + dz_dy * dz_dy + 1.0).sqrt();
        [-dz_dx / len, -dz_dy / len, 1.0 / len]
    }

    /// Position d'un point du monde dans la grille de la cellule, sous la forme
    /// `(colonne, ligne, fractions)`, bornée aux limites de la cellule.
    fn locate(&self, x: f32, y: f32) -> (usize, usize, f32, f32) {
        let last = (LAND_GRID - 1) as f32;
        let u = ((x - self.origin[0]) / self.spacing).clamp(0.0, last);
        let v = ((y - self.origin[1]) / self.spacing).clamp(0.0, last);
        // Au bord nord ou est, on atteint le dernier sommet par le carreau précédent.
        // La fraction vaut alors 1, même si la dispersion a poussé la touffe au-delà.
        let col = (u as usize).min(LAND_GRID - 2);
        let row = (v as usize).min(LAND_GRID - 2);
        (col, row, u - col as f32, v - row as f32)
    }

    /// Altitude interpolée en un point quelconque, et pente du terrain en degrés.
    ///
    /// Les deux vont ensemble parce que le semis de l'herbe les demande toujours ensemble : où
    /// poser la touffe, et si la plante accepte cette inclinaison.
    fn height_and_slope(&self, x: f32, y: f32) -> (f32, f32) {
        let (col, row, fx, fy) = self.locate(x, y);
        let h = |r: usize, c: usize| self.heights[r][c];
        // Comme HeightField::surface_at, suivre la diagonale sud-est / nord-ouest
        // du maillage. Une moyenne des quatre hauteurs fait flotter les racines.
        let (se, nw) = (h(row, col + 1), h(row + 1, col));
        let height = if fx + fy <= 1. {
            let sw = h(row, col);
            sw + (se - sw) * fx + (nw - sw) * fy
        } else {
            let ne = h(row + 1, col + 1);
            ne + (nw - ne) * (1. - fx) + (se - ne) * (1. - fy)
        };

        let normal = self.normal_at(row + usize::from(fy > 0.5), col + usize::from(fx > 0.5));
        (height, normal[2].clamp(-1.0, 1.0).acos().to_degrees())
    }

    /// Opacité interpolée d'un masque défini sur la grille de la cellule.
    fn sample_alpha(&self, alphas: &[[f32; LAND_GRID]; LAND_GRID], x: f32, y: f32) -> f32 {
        let (col, row, fx, fy) = self.locate(x, y);
        let bottom = alphas[row][col] + (alphas[row][col + 1] - alphas[row][col]) * fx;
        let top = alphas[row + 1][col] + (alphas[row + 1][col + 1] - alphas[row + 1][col]) * fx;
        bottom + (top - bottom) * fy
    }

    /// Maillage d'un rectangle de la grille. `alpha` donne l'opacité de chaque point, ce qui
    /// permet à une couche peinte de s'estomper au lieu de s'arrêter net.
    fn patch(
        &self,
        rows: std::ops::Range<usize>,
        cols: std::ops::Range<usize>,
        alpha: impl Fn(usize, usize) -> u8,
    ) -> TerrainMesh {
        let (width, height) = (cols.len(), rows.len());
        let mut vertices = Vec::with_capacity(width * height);

        for row in rows.clone() {
            for col in cols.clone() {
                vertices.push(ModelVertex {
                    position: [
                        self.origin[0] + col as f32 * self.spacing,
                        self.origin[1] + row as f32 * self.spacing,
                        self.heights[row][col],
                    ],
                    normal: self.normal_at(row, col),
                    // UV dérivées de la position dans le monde, et non de l'indice dans la
                    // cellule : le motif traverse ainsi les frontières de cellule au lieu de
                    // repartir de zéro tous les 4096 unités, ce qui dessinait une grille
                    // parfaitement visible sur les grandes étendues plates.
                    uv: [
                        (self.origin[0] + col as f32 * self.spacing) / self.tile,
                        (self.origin[1] + row as f32 * self.spacing) / self.tile,
                    ],
                    color: [255, 255, 255, alpha(row, col)],
                });
            }
        }

        // Sens anti-horaire vu du dessus, cohérent avec le culling des modèles.
        let mut indices = Vec::with_capacity(width.saturating_sub(1) * height.saturating_sub(1) * 6);
        for r in 0..height.saturating_sub(1) {
            for c in 0..width.saturating_sub(1) {
                let tl = (r * width + c) as u32;
                let (tr, bl, br) = (tl + 1, tl + width as u32, tl + width as u32 + 1);
                indices.extend_from_slice(&[tl, tr, bl]);
                indices.extend_from_slice(&[tr, br, bl]);
            }
        }

        TerrainMesh { vertices, indices }
    }
}

/// Coin (ligne, colonne) de la grille complète où commence un quadrant.
fn quadrant_origin(quadrant: usize) -> (usize, usize) {
    let col = if quadrant % 2 == 0 { 0 } else { LAND_GRID / 2 };
    let row = if quadrant < 2 { 0 } else { LAND_GRID / 2 };
    (row, col)
}

/// Un nombre de `[0, 1)` tiré d'une position monde : de quoi varier une instance sans lui ajouter
/// de champ, et de façon reproductible d'une exécution à l'autre.
fn hash_position(p: [f32; 3]) -> f32 {
    let mixed = p[0].to_bits() as u64 ^ (p[1].to_bits() as u64) << 21 ^ (p[2].to_bits() as u64) << 42;
    let mut state = mixed | 1;
    state ^= state << 13;
    state ^= state >> 7;
    state ^= state << 17;
    (state >> 40) as f32 / (1u32 << 24) as f32
}

/// Une couche de sol peinte, prête à être dessinée par-dessus la texture de base.
struct TerrainLayer {
    /// FormID du `LTEX`.
    texture: u32,
    mesh: TerrainMesh,
    rect: [usize; 4],
}

impl TerrainLayer {
    /// Les pas et les impacts reprennent les opacités envoyées à la carte graphique.
    fn mark(&self, field: &mut HeightField, materials: &HashMap<u32, u8>, grid: (i32, i32), order: usize) {
        if let Some(&material) = materials.get(&self.texture) {
            let alpha = self.mesh.vertices.iter().map(|v| v.color[3]).collect();
            field.paint(grid, order, material, self.rect, alpha);
        }
    }
}

/// Assemble les couches peintes d'une cellule (`ATXT`/`VTXT`) en maillages dessinables.
///
/// Deux choix pour limiter le nombre d'appels de dessin, qui exploserait sinon (jusqu'à huit
/// couches par quadrant, soit trente-deux morceaux par cellule) :
///
/// 1. **Fusion par texture.** Les couches d'une même texture, quel que soit leur quadrant, sont
///    réunies dans un seul maillage à l'échelle de la cellule, en gardant l'opacité maximale de
///    chaque point. Une route qui traverse quatre quadrants devient un seul morceau continu —
///    et le raccord entre quadrants disparaît par la même occasion.
/// 2. **Recadrage.** Le maillage se limite au rectangle réellement peint, élargi d'un point pour
///    conserver le dégradé de bord. Une route qui longe un côté de la cellule ne coûte donc pas
///    la cellule entière en surface de remplissage.
///
/// L'ordre de dessin suit le rang le plus bas de chaque texture, comme dans l'éditeur.
fn build_terrain_layers(land: &esm::Land, grid: &TerrainGrid) -> Vec<TerrainLayer> {
    if land.layers.is_empty() {
        return Vec::new();
    }

    // Opacité fusionnée sur la grille complète, plus le rang de la couche la plus basse.
    let mut merged: HashMap<u32, ([[f32; LAND_GRID]; LAND_GRID], i16)> = HashMap::new();

    for layer in &land.layers {
        let (row0, col0) = quadrant_origin(layer.quadrant);
        let entry = merged
            .entry(layer.texture)
            .or_insert_with(|| ([[0.0f32; LAND_GRID]; LAND_GRID], layer.layer));
        entry.1 = entry.1.min(layer.layer);

        for qr in 0..QUADRANT_SIDE {
            for qc in 0..QUADRANT_SIDE {
                let alpha = layer.alphas[qr * QUADRANT_SIDE + qc];
                let cell = &mut entry.0[row0 + qr][col0 + qc];
                *cell = cell.max(alpha);
            }
        }
    }

    let mut ordered: Vec<(u32, [[f32; LAND_GRID]; LAND_GRID], i16)> =
        merged.into_iter().map(|(texture, (alphas, layer))| (texture, alphas, layer)).collect();
    // Le rang décide de l'empilement ; le FormID ne sert qu'à rendre l'ordre reproductible
    // entre deux exécutions (le parcours d'une HashMap ne l'est pas).
    ordered.sort_by_key(|&(texture, _, layer)| (layer, texture));

    ordered
        .into_iter()
        .filter_map(|(texture, alphas, _)| {
            let (rows, cols) = painted_bounds(&alphas)?;
            let rect = [cols.start, rows.start, cols.len(), rows.len()];
            let mut mesh = grid.patch(rows, cols, |row, col| (alphas[row][col] * 255.0 + 0.5) as u8);
            keep_painted(&mut mesh);
            Some(TerrainLayer { texture, mesh, rect })
        })
        .collect()
}

/// Retire les triangles dont les trois sommets sont transparents : le shader en rejetait chaque pixel.
fn keep_painted(mesh: &mut TerrainMesh) {
    let painted = |&index: &u32| mesh.vertices[index as usize].color[3] > 0;
    mesh.indices = mesh.indices.chunks_exact(3).filter(|triangle| triangle.iter().any(painted)).flatten().copied().collect();
}

/// Rectangle de la grille réellement peint, élargi d'un point de chaque côté pour garder le
/// dégradé jusqu'à zéro. `None` si la couche est entièrement transparente.
fn painted_bounds(
    alphas: &[[f32; LAND_GRID]; LAND_GRID],
) -> Option<(std::ops::Range<usize>, std::ops::Range<usize>)> {
    let (mut min_row, mut max_row) = (usize::MAX, 0usize);
    let (mut min_col, mut max_col) = (usize::MAX, 0usize);

    for (row, line) in alphas.iter().enumerate() {
        for (col, &a) in line.iter().enumerate() {
            if a > 0.0 {
                min_row = min_row.min(row);
                max_row = max_row.max(row);
                min_col = min_col.min(col);
                max_col = max_col.max(col);
            }
        }
    }

    if min_row == usize::MAX {
        return None;
    }
    Some((
        min_row.saturating_sub(1)..(max_row + 2).min(LAND_GRID),
        min_col.saturating_sub(1)..(max_col + 2).min(LAND_GRID),
    ))
}

/// Résout les textures de base des quatre quadrants d'une cellule, en suivant
/// `LAND.BTXT -> LTEX.TNAM -> TXST.TX00`.
///
/// Un quadrant sans `BTXT` hérite de la texture d'un quadrant voisin de la même cellule : les
/// quatre quarts d'une cellule ont presque toujours le même sol, et c'est bien plus discret
/// qu'un carré au repli générique au milieu du terrain.
fn land_quadrant_textures(land: &esm::Land, land_textures: &HashMap<u32, String>) -> [Option<String>; 4] {
    let resolved: [Option<String>; 4] =
        std::array::from_fn(|q| land.base_textures[q].and_then(|id| land_textures.get(&id)).cloned());

    let neighbour = resolved.iter().flatten().next().cloned();
    resolved.map(|t| t.or_else(|| neighbour.clone()))
}

/// Découpe le relief d'une cellule en morceaux dessinables, avec l'indice du quadrant dont
/// chacun tire sa texture.
///
/// Le format donne une texture de base (`BTXT`) par quadrant, et les quadrants se recouvrent
/// d'une rangée de points : leurs bords coïncident donc exactement, sans fissure.
///
/// Mais dans le Mojave les quatre textures sont presque toujours la même — le désert est vaste et
/// uniforme. Ne découper que lorsqu'elles diffèrent réellement divise par quatre le nombre
/// d'appels de dessin du terrain sur la majorité des cellules, et c'est précisément ce budget qui
/// décide de la distance à laquelle on peut garder le relief fin.
fn build_terrain_base(grid: &TerrainGrid, textures: &[Option<String>; 4]) -> Vec<(usize, TerrainMesh)> {
    if textures[1..].iter().all(|t| *t == textures[0]) {
        return vec![(0, grid.patch(0..LAND_GRID, 0..LAND_GRID, |_, _| 255))];
    }
    (0..4)
        .map(|quadrant| {
            let (row0, col0) = quadrant_origin(quadrant);
            let mesh = grid.patch(row0..row0 + QUADRANT_SIDE, col0..col0 + QUADRANT_SIDE, |_, _| 255);
            (quadrant, mesh)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Le chapeau de Primm Slim est posé à plat au-dessus de sa tête, et le dôme de Rex sur la sienne.
    #[test]
    #[ignore = "lit les archives du jeu"]
    fn installed_creatures_wear_what_goes_on_their_head() {
        let vfs = VirtualFileSystem::mount(crate::vfs::installed_data()).unwrap();
        for (folder, piece) in [("protectron", "cowboyhat"), ("dog", "rex_skullcap")] {
            let rig = Rig::creature(&vfs, &format!(r"creatures\{folder}\skeleton.nif")).unwrap();
            let mut model = nif::parse(&vfs.read_mesh(&format!(r"creatures\{folder}\{piece}.nif")).unwrap()).unwrap();
            assert!(rig.pose(&mut model, 0.0, true) > 0, "{piece} n'est pas porté");
            let world = rig.skeleton.to_world(&animation::local_pose(&rig.skeleton, &rig.idle, 0.0));
            let head = world[rig.skeleton.find(HEAD_BONE).unwrap()].translation;
            let points = &model.submeshes[0].positions;
            let span = |axis: usize| {
                let (low, high) = points.iter().fold((f32::MAX, f32::MIN), |(l, h), p| (l.min(p[axis]), h.max(p[axis])));
                (low - head[axis], high - head[axis])
            };
            let [across, along, up] = [0, 1, 2].map(span);
            println!("{piece} : {across:?} {along:?} {up:?}");
            // Centré d'un côté à l'autre, plus large que haut, et au-dessus de l'os.
            assert!((across.0 + across.1).abs() < 4.0 && across.1 - across.0 > up.1 - up.0, "{piece}");
            assert!(up.1 > 3.0 && up.0 > -6.0, "{piece}");
        }
    }

    #[test]
    fn outdoor_patrol_stops_at_the_door_but_can_target_an_actor() {
        use esm::{Package, Place, Reference, package};
        use people::Errand;

        let mut contents = esm::EsmContents::default();
        let mark = |form_id, linked| Reference {
            form_id, linked, worldspace: 1, position: [form_id as f32, 0., 0.], ..Default::default()
        };
        contents.actor_refs = vec![mark(10, 11), mark(20, 0)];
        contents.references = vec![mark(11, 12), mark(12, 13)];
        contents.interiors.entry(30).or_default().references.push(Reference { worldspace: 0, cell_form: 30, ..mark(13, 0) });
        let job = |kind, place| Package {
            kind, place, radius: 0., hour: None, duration: 0., sociable: false, address: None, leader: 0, distance: 0.,
        };
        contents.packages.insert(40, job(package::PATROL, Place::Linked));
        contents.packages.insert(41, job(package::TRAVEL, Place::Reference(20)));
        contents.packages.insert(42, job(package::TRAVEL, Place::Reference(13)));
        contents.open_worlds(1);

        let duties = day_of(&contents, &contents.actor_refs[0], &[40, 41, 42], |form| outdoor_landmark(&contents, form), None);
        let patrol = |markers| Errand::Patrol { markers, next: 0, forward: true, loops: false };
        assert_eq!(duties[0].errand, patrol(vec![[11., 0., 0.], [12., 0., 0.]]));
        assert_eq!(duties[1].errand, patrol(vec![[20., 0., 0.]]));
        assert_eq!(duties[2].errand, Errand::Still);
    }

    /// Le joueur tourne autour de lui : sa tête le suit, le lâche dans son dos, et ne saute jamais.
    #[test]
    fn a_gaze_lets_go_behind_the_shoulder_and_never_snaps() {
        use std::f32::consts::{PI, TAU};
        let mut gaze = Gaze::default();
        let dt = 1.0 / 60.0;
        let mut last = gaze.follow(0.0, 0.0, 200.0, false, dt);
        let mut widest = 0.0f32;
        for step in 0..600 {
            let turn = (step as f32 / 300.0 * TAU + PI).rem_euclid(TAU) - PI;
            let at = gaze.follow(turn, 0.0, 200.0, false, dt);
            assert!((at[0] - last[0]).abs() <= 3.0 * dt + 1e-5, "saut à {turn}");
            if turn.abs() > 3.0 {
                assert!(at[0].abs() < 0.35, "encore tourné dans son dos : {}", at[0]);
            }
            widest = widest.max(at[0].abs());
            last = at;
        }
        assert!(widest > 0.6 && widest <= Gaze::LIMIT);
        // À trente mètres, il vaque ; si on lui parle, il regarde.
        let far = |held| Gaze::default().follow(0.8, 0.0, 2000.0, held, 0.0)[0];
        assert_eq!((far(false), far(true)), (0.0, 0.8));
    }

    #[test]
    fn motion_follows_the_orientation_and_scale_of_the_instance() {
        let base = shaders::create_instance_raw([9.0, 5.0, 1.0], [0.3, 0.7, -0.4], 2.5, 0.0, 0);
        let pose = nif::NifTransform::from_quaternion([1.0, 1.0, 0.0, 0.0], [2.0, 3.0, 1.0], 0.5);
        let moved = super::super::move_model(&base.model_matrix, pose);
        let point = [4.0, 1.0, -2.0];
        let expected = transform_point(&base.model_matrix, pose.apply_point(point));
        let actual = transform_point(&moved, point);
        assert!((0..3).all(|i| (actual[i] - expected[i]).abs() < 1e-5));
    }

    #[test]
    #[ignore = "lit l'installation du jeu"]
    fn installed_ambient_motions_follow_the_scene() {
        let vfs = VirtualFileSystem::mount(crate::vfs::installed_data()).unwrap();
        let load = |path| nif::parse(&vfs.read(path).unwrap()).unwrap().submeshes;
        let gate = load(r"meshes\clutter\fence\nv_fencepickburntgate01.nif");
        assert!(!gate.is_empty() && gate.iter().all(|s| s.animation.node_motion(1.0).is_none()));
        let sign = load(r"meshes\architecture\goodsprings\nv_gs-saloon-sign.nif");
        assert_eq!(sign.iter().filter(|s| s.animation.node_motion(1.0).is_some()).count(), 3);
        let flag = load(r"meshes\clutter\flags\nv_nevadaflag.nif");
        assert_eq!(flag.len(), 2, "les deux faces du tissu, sans les boîtes du squelette");
        for sub in flag {
            let mut buf = super::super::FabricBuffer { vertices: build_vertices(&sub), palette: Vec::new() };
            let fabric = sub.animation.fabric.as_ref().unwrap();
            buf.pose(fabric, 0.0);
            let first = buf.vertices.clone();
            buf.pose(fabric, 20.0);
            assert!(first.iter().zip(&buf.vertices).any(|(a, b)| (a.position[0] - b.position[0]).abs() > 1.0));
            let (center, radius) = submesh_bounding_sphere(&sub);
            for v in first.iter().chain(&buf.vertices) {
                assert!(super::super::distance2(v.position, center) <= radius * radius);
            }
        }
    }

    #[test]
    fn settings_above_data_survive_a_trailing_parent() -> std::io::Result<()> {
        use std::fs;
        let root = std::env::temp_dir().join(format!("fnv-repere-{}", std::process::id()));
        fs::create_dir(&root)?;
        let data = root.join("Data");
        let inside = data.join("Video");
        fs::create_dir_all(&inside)?;
        fs::write(root.join("fALLOUT_default.INI"), "[General]\nsLanguage=FRENCH\n")?;
        fs::write(inside.join("Fallout_default.ini"), "[General]\nsLanguage=ENGLISH\n")?;
        let ordinary = installation_settings(&data);
        let relative = installation_settings(&inside.join(".."));
        fs::remove_dir_all(root)?;
        assert_eq!(ordinary.get("General", "sLanguage"), Some("FRENCH"));
        assert_eq!(relative.get("General", "sLanguage"), Some("FRENCH"));
        Ok(())
    }

    pub(super) fn flat_land(base: f32) -> esm::Land {
        esm::Land {
            worldspace: 1,
            grid: (0, 0),
            base_height: base,
            heights: vec![0; LAND_GRID * LAND_GRID],
            base_textures: [None; 4],
            layers: Vec::new(),
        }
    }

    /// Quatre textures de base distinctes : le découpage en quadrants est alors obligatoire.
    fn four_textures() -> [Option<String>; 4] {
        std::array::from_fn(|q| Some(format!("texture{q}.dds")))
    }

    fn quadrants_of(land: &esm::Land) -> Vec<TerrainMesh> {
        build_terrain_base(&TerrainGrid::new(land, 256.0), &four_textures())
            .into_iter()
            .map(|(_, mesh)| mesh)
            .collect()
    }

    /// Couche peinte sur un quadrant : opacité `alpha` aux positions données.
    fn layer(texture: u32, quadrant: usize, order: i16, painted: &[(usize, f32)]) -> esm::LandLayer {
        let mut alphas = vec![0.0; QUADRANT_SIDE * QUADRANT_SIDE];
        for &(position, alpha) in painted {
            alphas[position] = alpha;
        }
        esm::LandLayer { texture, quadrant, layer: order, alphas }
    }

    #[test]
    fn painted_matter_follows_the_cropped_mesh_across_quadrants() {
        let mut land = flat_land(0.);
        land.grid = (-1, 1);
        // Le bord est du premier quadrant est le bord ouest du second.
        land.layers.push(layer(42, 0, 0, &[(3 * QUADRANT_SIDE - 1, 0.4)]));
        land.layers.push(layer(42, 1, 0, &[(2 * QUADRANT_SIDE, 0.9)]));
        land.layers.push(layer(43, 1, 1, &[(2 * QUADRANT_SIDE, 1.)]));
        let mut heights = HeightField::default();
        heights.set_materials(land.grid, [2; 4]);
        let materials = HashMap::from([(42, 19)]); // Le second LTEX ne déclare pas de matière.
        let layers = build_terrain_layers(&land, &TerrainGrid::new(&land, 256.));
        for (i, layer) in layers.iter().enumerate() {
            layer.mark(&mut heights, &materials, land.grid, i);
        }
        let (x, y) = (-CELL_SIZE / 2., CELL_SIZE + 2. * HEIGHTMAP_STEP);
        for offset in [-32., 0., 32.] {
            assert_eq!(heights.material_at(x + offset, y), Some(19));
        }
        assert_eq!(heights.material_at(x, y + 96.), Some(2));
    }

    /// Les réglages livrés par le jeu : rayon x 10 x 5, plancher 500, fondu sur les derniers 40 %.
    fn shipped_fade() -> ObjectFade {
        ObjectFade { radius_mult: 50.0, minimum: 500.0, start: 0.6 }
    }

    /// Un caillou disparaît vite, un bâtiment tient toute la portée du décor fin.
    #[test]
    fn object_fade_scales_with_size() {
        let fade = shipped_fade();
        let fine_until = 67_584.0;

        let (pebble, band) = fade.range(60.0, fine_until);
        assert_eq!(pebble, 3000.0);
        assert!((band - 1200.0).abs() < 1e-3, "bande {band}");

        let (tower, band) = fade.range(2000.0, fine_until);
        assert_eq!(tower, fine_until, "au-delà de la portée fine, c'est le LOD qui décide");
        assert_eq!(band, super::super::LOD_FADE_BAND);
    }

    /// Le plancher empêche qu'un objet minuscule s'efface sous le nez du joueur.
    #[test]
    fn object_fade_has_a_floor() {
        assert_eq!(shipped_fade().range(1.0, 67_584.0).0, 500.0);
    }

    /// La fusion de deux morceaux doit décaler les indices du second, sinon il redessine le
    /// premier.
    #[test]
    fn merging_two_pieces_shifts_the_second_indices() {
        let mut merged = TerrainMesh::default();
        let piece = || quadrants_of(&flat_land(0.0)).remove(0);
        let single = piece();
        let (vertices, indices) = (single.vertices.len(), single.indices.len());

        append_mesh(&mut merged, piece());
        append_mesh(&mut merged, piece());

        assert_eq!(merged.vertices.len(), vertices * 2);
        assert_eq!(merged.indices.len(), indices * 2);
        assert!(
            merged.indices[indices..].iter().all(|&i| i as usize >= vertices),
            "le second morceau doit pointer sur ses propres sommets"
        );
        assert!(merged.indices.iter().all(|&i| (i as usize) < merged.vertices.len()));
    }

    #[test]
    fn terrain_quadrants_have_expected_topology() {
        let quadrants = quadrants_of(&flat_land(0.0));
        assert_eq!(quadrants.len(), 4);
        for q in &quadrants {
            assert_eq!(q.vertices.len(), QUADRANT_SIDE * QUADRANT_SIDE);
            assert_eq!(q.indices.len(), (QUADRANT_SIDE - 1) * (QUADRANT_SIDE - 1) * 6);
            assert!(q.indices.iter().all(|&i| (i as usize) < q.vertices.len()));
        }
    }

    #[test]
    fn distant_buildings_keep_the_whole_block_on_the_boundary() {
        let parts = [
            NifSubMesh { positions: vec![[-9., -4., 3.]], ..Default::default() },
            NifSubMesh { positions: vec![[-3., 4., 3.]], ..Default::default() },
        ];
        assert!(lod_sphere(&[]).is_none());
        let ([x, y, z], radius) = lod_sphere(&parts).unwrap();
        assert_eq!(([x, y, z], radius), ([-6., 0., 3.], 5.));
        assert!(lod_inside([x, y], [-6., -4., -2., 0.]));
        assert!(lod_inside([x, y], [-7., -6., 0., 2.]));
        assert!(!lod_inside([x, y], [-5., -1., -5., 5.]));
        assert!(!lod_inside([x, y], [-9., -2., 1., 5.]));
    }

    #[test]
    fn flat_terrain_has_upward_normals() {
        for q in quadrants_of(&flat_land(100.0)) {
            for v in &q.vertices {
                assert!((v.normal[2] - 1.0).abs() < 1e-5, "un sol plat pointe vers le haut");
                // L'offset est lui aussi multiplié par 8 : 100 unités = 800 unités monde.
                assert!((v.position[2] - 800.0).abs() < 1e-5);
            }
        }
    }

    /// L'échelle porte sur le total accumulé, offset compris — pas seulement sur les deltas.
    #[test]
    fn height_scale_applies_to_offset_too() {
        let mut land = flat_land(10.0);
        land.heights[1] = 2; // +2 unités de hauteur sur le deuxième point
        let sw = &quadrants_of(&land)[0];
        assert_eq!(sw.vertices[0].position[2], 80.0, "10 * 8");
        assert_eq!(sw.vertices[1].position[2], 96.0, "(10 + 2) * 8");
    }

    /// Les quatre quadrants doivent couvrir exactement la cellule, sans trou ni débordement.
    #[test]
    fn quadrants_tile_exactly_one_cell() {
        let mut land = flat_land(0.0);
        land.grid = (-13, 2);
        let quadrants = quadrants_of(&land);

        let origin = quadrants[0].vertices.first().unwrap().position;
        assert_eq!(origin[0], -13.0 * CELL_SIZE, "le quadrant sud-ouest part du coin de la cellule");
        assert_eq!(origin[1], 2.0 * CELL_SIZE);

        let far = quadrants[3].vertices.last().unwrap().position;
        assert_eq!(far[0], -12.0 * CELL_SIZE, "le quadrant nord-est finit au coin opposé");
        assert_eq!(far[1], 3.0 * CELL_SIZE);
    }

    /// Deux quadrants voisins partagent leur rangée de bord : les positions doivent coïncider
    /// exactement, sinon une fissure apparaît entre eux.
    #[test]
    fn adjacent_quadrants_share_their_edge() {
        let mut land = flat_land(0.0);
        for (i, h) in land.heights.iter_mut().enumerate() {
            *h = (i % 7) as i8 - 3; // relief quelconque mais non plat
        }
        let q = quadrants_of(&land);

        // Dernière colonne du sud-ouest contre première colonne du sud-est.
        for row in 0..QUADRANT_SIDE {
            let left = q[0].vertices[row * QUADRANT_SIDE + (QUADRANT_SIDE - 1)].position;
            let right = q[1].vertices[row * QUADRANT_SIDE].position;
            assert_eq!(left, right, "bord commun ouest/est, rangée {row}");
        }
    }

    #[test]
    fn grass_samples_the_last_vertex_at_the_north_and_east_edges() {
        let mut land = flat_land(0.);
        land.grid = (-1, -1);
        // Une seule pointe de 64 unités, au coin nord-est de la cellule.
        land.heights[LAND_GRID * LAND_GRID - 1] = 8;
        let grid = TerrainGrid::new(&land, 256.);
        let mut mask = [[0.; LAND_GRID]; LAND_GRID];
        mask[LAND_GRID - 1][LAND_GRID - 1] = 1.;
        let half = HEIGHTMAP_STEP * 0.5;
        for (x, y, height, weight) in [
            (0., 0., 64., 1.), (0., -half, 32., 0.5), (-half, 0., 32., 0.5),
            (-half, -half, 0., 0.25), (12., 3., 64., 1.), (-CELL_SIZE, 0., 0., 0.),
        ] {
            assert_eq!(grid.height_and_slope(x, y).0, height);
            assert_eq!(grid.sample_alpha(&mask, x, y), weight);
        }
    }

    #[test]
    fn grass_roots_follow_both_triangles_and_their_shared_diagonal() {
        let mut land = flat_land(0.);
        land.grid = (-1, -1);
        let mut grid = TerrainGrid::new(&land, 256.);
        let last = LAND_GRID - 1;
        // Dernier carreau, quatre coins non coplanaires, diagonale sud-est / nord-ouest.
        grid.heights[last - 1][last - 1] = 8.;
        grid.heights[last - 1][last] = 24.;
        grid.heights[last][last - 1] = 40.;
        grid.heights[last][last] = 88.;
        let at = |f: f32| (f - 1.) * HEIGHTMAP_STEP;
        for (u, v, expected) in [
            (0.25, 0.25, 20.), (0.75, 0.75, 60.), (0.5, 0.5, 32.), (0.25, 0.75, 36.),
            (0.25, 0., 12.), (0., 0.25, 16.), (1., 0.25, 40.), (0.25, 1., 52.), (1., 1., 88.),
        ] {
            assert_eq!(grid.height_and_slope(at(u), at(v)).0, expected, "u={u}, v={v}");
        }
    }

    /// Les deltas s'accumulent le long d'une ligne ; le premier de chaque ligne fait avancer
    /// le début de la ligne suivante.
    #[test]
    fn height_deltas_accumulate() {
        let mut land = flat_land(0.0);
        // Deuxième point de la première ligne : +1 delta = +8 unités.
        land.heights[1] = 1;
        let sw = &quadrants_of(&land)[0];
        assert_eq!(sw.vertices[0].position[2], 0.0);
        assert_eq!(sw.vertices[1].position[2], 8.0);
        assert_eq!(sw.vertices[2].position[2], 8.0, "le delta reste acquis pour la suite de la ligne");
    }

    #[test]
    fn transform_point_applies_translation_and_scale() {
        let m = shaders::create_instance_raw([10.0, 20.0, 30.0], [0.0; 3], 2.0, 0.0, 0).model_matrix;
        let p = transform_point(&m, [1.0, 0.0, 0.0]);
        assert!((p[0] - 12.0).abs() < 1e-4);
        assert!((p[1] - 20.0).abs() < 1e-4);
        assert!((p[2] - 30.0).abs() < 1e-4);
    }

    /// Le sens de rotation du regard, qui a coûté une capture d'écran de personnage la tête à
    /// l'envers : un angle **positif** autour de +Z emmène le +Y du modèle — le devant d'un
    /// personnage — vers les X négatifs, et c'est de là que vient le signe de `glance`.
    #[test]
    fn un_quart_de_tour_autour_de_z_emmene_le_devant_vers_les_x_negatifs() {
        let quarter = turn_about([0.0, 0.0, 1.0], std::f32::consts::FRAC_PI_2);
        let front = quarter.apply_normal([0.0, 1.0, 0.0]);

        assert!((front[0] + 1.0).abs() < 1e-4, "{front:?}");
        assert!(front[1].abs() < 1e-4, "{front:?}");
    }

    /// Et le tangage : un angle positif autour de +X redresse le regard vers le ciel.
    #[test]
    fn un_tangage_positif_leve_le_regard() {
        let up = turn_about([1.0, 0.0, 0.0], 0.5).apply_normal([0.0, 1.0, 0.0]);

        assert!(up[2] > 0.0, "{up:?}");
        assert!(up[1] > 0.0, "un demi-radian ne renverse pas la tête : {up:?}");
    }

    /// L'escamotage d'une statue ne la déplace pas — il l'écrase sur place. La sphère qui borne sa
    /// grappe reste donc valable, ce qui n'était pas le cas quand on l'envoyait au loin.
    #[test]
    fn une_statue_escamotee_reste_a_sa_place() {
        let matrix = crushed([100.0, -50.0, 7.0]);
        for corner in [[0.0; 3], [1.0, 0.0, 0.0], [0.0, 0.0, 1000.0]] {
            let point = transform_point(&matrix, corner);
            assert_eq!(point, [100.0, -50.0, 7.0], "le sommet {corner:?} doit s'écraser sur le pivot");
        }
    }

    #[test]
    #[ignore = "demande les archives du jeu"]
    fn a_rigid_hat_follows_the_head_only_when_worn() {
        let vfs = VirtualFileSystem::mount(crate::vfs::installed_data()).unwrap();
        let rig = Rig::load(&vfs).unwrap();
        let mut model = nif::NifModel::default();
        model.submeshes.push(nif::NifSubMesh { positions: vec![[0.0; 3]], ..Default::default() });
        assert_eq!(rig.pose(&mut model, rig.idle.start, false), 0);
        assert_eq!(model.submeshes[0].positions, [[0.0; 3]]);
        assert_eq!(rig.pose(&mut model, rig.idle.start, true), 1);
        assert_ne!(model.submeshes[0].positions, [[0.0; 3]]);
    }

    #[test]
    fn skips_markers_and_trigger_volumes() {
        assert_eq!(skip_reason("markers\\MarkerXMarker.nif"), Some(SkipReason::EditorMarker));
        assert_eq!(skip_reason("Clutter\\Markers\\SoundMarker.nif"), Some(SkipReason::EditorMarker));
        assert_eq!(skip_reason("marker_light.nif"), Some(SkipReason::EditorMarker));
        assert_eq!(skip_reason("triggers\\TrigActorBox01.nif"), Some(SkipReason::TriggerVolume));
    }

    /// Le filtre ne doit pas emporter du vrai décor au passage — ni les effets, qui ont
    /// maintenant leur propre rendu.
    #[test]
    fn keeps_ordinary_scenery_and_effects() {
        let twin = "architecture\\Strip\\Imposter\\McCarranWallLong_Imposter.NIF";
        assert_eq!(skip_reason(twin), Some(SkipReason::Imposter));
        assert_eq!(skip_reason("architecture\\signs\\RoadMarkerSign01.nif"), None);
        assert_eq!(skip_reason("landscape\\rocks\\rock01.nif"), None);
        assert_eq!(skip_reason("architecture\\goodsprings\\nv_generalstore.nif"), None);
        assert_eq!(skip_reason("Effects\\Ambient\\FXDustMeshSky01.NIF"), None);
    }

    /// Les cinq familles de cônes et de halos peints, prises dans les chemins que le plugin
    /// écrit réellement — casse et séparateurs compris, puisque le jeu mélange les deux.
    #[test]
    fn skips_painted_light_cones() {
        for path in [
            "Effects\\Ambient\\FXLightBeamBrtW02.NIF",
            "effects\\ambient\\fxlightbeamw01dim.nif",
            "Effects/Ambient/FXGlowSimpFillRndFltHalf.NIF",
            "Effects\\Ambient\\Industrial\\IndFXLightRays01.NIF",
            "Effects\\Ambient\\FXBrightSpotFlat.NIF",
            "Effects\\Ambient\\FXBasicGlowBillboard.NIF",
            "architecture\\Repcon\\RepLightBeams.nif",
            "scol\\FreesideLightBeam.NIF",
        ] {
            assert_eq!(skip_reason(path), Some(SkipReason::PaintedLight), "{path}");
        }
    }

    /// Le piège de la règle : de vraies lampes, et de vraies poutres, portent les mêmes mots.
    /// Les écarter éteindrait le décor au lieu du halo, ou ouvrirait un trou dans un plafond.
    #[test]
    fn keeps_real_lamps_and_beams() {
        for path in [
            "Architecture\\Urban\\StreetDressing\\StreetLight01.NIF",
            "Architecture\\HospitalLight\\HospitalLight.NIF",
            "Clutter\\FloodLight\\FloodLight01.NIF",
            "Dungeons\\Vault\\Lights\\LightCeilingVault01.NIF",
            "architecture\\wasteland\\WoodBeam01.NIF",
            "Dungeons\\Industrial\\Pods\\IndBeamRegMid01.nif",
            "dungeons\\NVHooverDam\\NVHooverDamTurbineShaft.NIF",
            // Les poussières qui dansent dans un rayon sont, elles, de vraies particules.
            "Effects\\Ambient\\FXLightDustParticlesWide02.NIF",
        ] {
            assert_eq!(skip_reason(path), None, "{path}");
        }
    }

    #[test]
    fn computed_normals_replace_missing_ones() {
        let sub = NifSubMesh {
            positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            normals: vec![], // le fichier n'en fournit pas
            uvs: vec![[0.0, 0.0]; 3],
            colors: vec![],
            indices: vec![0, 1, 2],
            material: Default::default(),
            animation: Default::default(),
            dismember_cap: false,
            sections: Vec::new(),
            skin: None,
            name: String::new(),
        };
        let normals = normals_or_computed(&sub);
        assert_eq!(normals.len(), 3);
        for n in normals {
            assert!((n[2] - 1.0).abs() < 1e-5, "triangle dans le plan XY -> normale +Z");
        }
    }

    /// La règle qui décide ce qui ploie ne doit pas déborder sur le reste du décor : un buisson
    /// oui, une maison non — et surtout pas les cellules de terrain ni les rochers, qui pèsent
    /// l'essentiel des références de la Mojave.
    #[test]
    fn only_plants_are_taken_for_plants() {
        for plant in [
            "landscape\\trees\\joshuatree01.nif",
            "Trees\\Barrel_Cactus\\BarrelCactus01.NIF",
            "landscape\\plants\\deadbush01.nif",
            "clutter\\creosotebush\\creosotebush01.nif",
            "landscape/grass/nvdesertgrass01.nif",
        ] {
            assert!(is_plant(plant), "'{plant}' est une plante");
        }
        for other in [
            "landscape\\nv_rocks\\nvrockcluster01.nif",
            "architecture\\wasteland\\wastelandhouse01.nif",
            "clutter\\junk\\tincan01.nif",
            // Le piège : le mot « tree » dans un nom de fichier, pas dans un dossier.
            "architecture\\urban\\streetlight01.nif",
        ] {
            assert!(!is_plant(other), "'{other}' n'est pas une plante");
        }
    }

    /// La prise au vent monte du pied à la pointe, et elle est nulle en bas : sans cela, une
    /// touffe entière glisserait latéralement au lieu de ployer, en se décollant du sol.
    #[test]
    fn the_hold_on_the_wind_grows_from_root_to_tip() {
        let sub = NifSubMesh {
            positions: vec![[0.0, 0.0, 0.0], [0.0, 0.0, 50.0], [0.0, 0.0, 100.0]],
            normals: vec![[0.0, 0.0, 1.0]; 3],
            uvs: vec![[0.0, 0.0]; 3],
            colors: Vec::new(),
            indices: vec![0, 1, 2],
            material: Default::default(),
            animation: Default::default(),
            dismember_cap: false,
            sections: Vec::new(),
            skin: None,
            name: String::new(),
        };
        let hold: Vec<u8> = build_vertices_swaying(&sub, Sway::FromHeight(0.0, 100.0))
            .iter()
            .map(|v| v.color[3])
            .collect();
        assert_eq!(hold[0], 0, "le pied ne bouge pas");
        assert_eq!(hold[2], 255, "la pointe prend tout le vent");
        assert!(hold[1] < 128, "à mi-hauteur, une tige est encore raide : {}", hold[1]);
    }

    /// Les couleurs par sommet ne doivent être reprises que si le fichier en fournit exactement
    /// une par sommet ; sinon le maillage garde une teinte neutre.
    #[test]
    fn vertex_colors_are_used_only_when_complete() {
        let mut sub = NifSubMesh {
            positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            normals: vec![[0.0, 0.0, 1.0]; 3],
            uvs: vec![[0.0, 0.0]; 3],
            colors: vec![[10, 20, 30, 255]; 3],
            indices: vec![0, 1, 2],
            material: Default::default(),
            animation: Default::default(),
            dismember_cap: false,
            sections: Vec::new(),
            skin: None,
            name: String::new(),
        };
        assert_eq!(build_vertices(&sub)[0].color, [10, 20, 30, 255]);

        sub.colors.pop();
        assert_eq!(build_vertices(&sub)[0].color, shaders::OPAQUE_WHITE);
    }

    /// Sur une coiffure, les couleurs par sommet ne teintent pas : `hairbase.nif` y range un
    /// rouge de 10 à 100 et un vert et un bleu pleins, qui la rendaient bleu-vert.
    #[test]
    fn hair_ignores_its_vertex_colors_but_keeps_their_alpha() {
        let mut sub = NifSubMesh {
            positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            normals: vec![[0.0, 0.0, 1.0]; 3],
            uvs: vec![[0.0, 0.0]; 3],
            colors: vec![[55, 252, 255, 200]; 3],
            indices: vec![0, 1, 2],
            material: Default::default(),
            animation: Default::default(),
            dismember_cap: false,
            sections: Vec::new(),
            skin: None,
            name: String::new(),
        };
        sub.material.hair = true;
        assert_eq!(build_vertices(&sub)[0].color, [255, 255, 255, 200]);
    }

    /// Deux couches de la même texture, sur deux quadrants voisins, doivent fusionner en un
    /// seul morceau : c'est ce qui évite un appel de dessin par quadrant et par couche.
    #[test]
    fn layers_sharing_a_texture_merge_into_one_patch() {
        let mut land = flat_land(0.0);
        land.layers = vec![
            layer(0x10, 0, 0, &[(0, 1.0)]),
            layer(0x10, 1, 0, &[(0, 1.0)]),
            layer(0x20, 0, 1, &[(0, 1.0)]),
        ];

        let built = build_terrain_layers(&land, &TerrainGrid::new(&land, 256.0));
        assert_eq!(built.len(), 2, "une couche par texture, pas par quadrant");
        assert_eq!(built[0].texture, 0x10, "le rang le plus bas se dessine en premier");
        assert_eq!(built[1].texture, 0x20);
    }

    /// Une couche entièrement transparente ne doit produire aucune géométrie.
    #[test]
    fn fully_transparent_layer_is_dropped() {
        let mut land = flat_land(0.0);
        land.layers = vec![layer(0x10, 0, 0, &[])];
        assert!(build_terrain_layers(&land, &TerrainGrid::new(&land, 256.0)).is_empty());
    }

    /// Le maillage d'une couche se limite à la zone peinte, élargie d'un point pour garder le
    /// dégradé : peindre un coin ne doit pas coûter la cellule entière en remplissage.
    #[test]
    fn layer_patch_is_cropped_to_the_painted_area() {
        let mut land = flat_land(0.0);
        // Un seul point peint, au coin sud-ouest de la cellule.
        land.layers = vec![layer(0x10, 0, 0, &[(0, 1.0)])];

        let built = build_terrain_layers(&land, &TerrainGrid::new(&land, 256.0));
        let mesh = &built[0].mesh;
        assert_eq!(mesh.vertices.len(), 4, "le point peint plus une bordure d'un point");
        assert_eq!(mesh.vertices[0].color[3], 255, "le point peint est opaque");
        assert_eq!(mesh.vertices[1].color[3], 0, "son voisin retombe à zéro");
    }

    /// Les sommets d'une couche doivent tomber exactement sur ceux du sol qu'elle recouvre :
    /// au moindre écart, elle se battrait en profondeur avec la texture de base.
    #[test]
    fn layer_vertices_match_the_base_terrain_exactly() {
        let mut land = flat_land(0.0);
        for (i, h) in land.heights.iter_mut().enumerate() {
            *h = (i % 5) as i8 - 2;
        }
        land.layers = vec![layer(0x10, 0, 0, &[(0, 1.0), (QUADRANT_SIDE + 1, 0.5)])];

        let grid = TerrainGrid::new(&land, 256.0);
        let base = &build_terrain_base(&grid, &four_textures())[0].1;
        let mesh = &build_terrain_layers(&land, &grid)[0].mesh;

        for v in &mesh.vertices {
            assert!(
                base.vertices.iter().any(|b| b.position == v.position),
                "le sommet {:?} de la couche n'existe pas dans le sol de base",
                v.position
            );
        }
    }

    /// Chaque cellule doit tomber sur sa propre case de l'atlas de LOD, y compris en
    /// coordonnées négatives — c'est là que `%` et la division entière de Rust trahissent, en
    /// arrondissant vers zéro au lieu de vers le bas.
    /// Vegas vu de Black Mountain : le quartier est en partie sous la portée fine, et ses immeubles
    /// du fond, déjà effacés, doivent trouver leur version lointaine.
    #[test]
    fn a_distant_block_covers_what_its_near_edge_hides() {
        let (fine_until, from) = lod_ranges(DEFAULT_LOD_DISTANCE);
        let radius = 3.0 * CELL_SIZE;
        assert_eq!(super::super::piece_fade(from, from - radius - 1.0, radius), None);
        assert_eq!(super::super::piece_fade(from, fine_until, radius), Some(1.0 + from));
        // Le shader finit son fondu là où la version fine finit le sien.
        assert_eq!(from + super::super::LOD_FADE_BAND, fine_until);
        let band = format!("const LOD_FADE_BAND: f32 = {:.1};", super::super::LOD_FADE_BAND);
        assert!(include_str!("shaders.rs").contains(&band));
    }

    #[test]
    fn lod_atlas_tiles_cover_each_cell_once() {
        const BLOCK: i32 = 16;
        let side = 1.0 / BLOCK as f32;

        let (u, v, s) = lod_uv_rect((0, 0), BLOCK);
        assert_eq!((u, s), (0.0, side));
        assert!((v - 15.0 * side).abs() < 1e-6, "la première ligne du bloc est en bas de l'image");

        let (u, _, _) = lod_uv_rect((17, 0), BLOCK);
        assert!((u - side).abs() < 1e-6, "la cellule 17 est la deuxième de son bloc");

        let (u, _, _) = lod_uv_rect((-1, 0), BLOCK);
        assert!((u - 15.0 * side).abs() < 1e-6, "la cellule -1 est la dernière du bloc -16");

        let (_, v, _) = lod_uv_rect((0, -16), BLOCK);
        assert!((v - 15.0 * side).abs() < 1e-6, "la cellule -16 ouvre son propre bloc");

        // Deux cellules voisines en Y doivent occuper deux bandes voisines de l'atlas, et dans le
        // bon sens : c'est exactement ce que ratait la version miroir.
        let (_, low, _) = lod_uv_rect((0, 3), BLOCK);
        let (_, high, _) = lod_uv_rect((0, 4), BLOCK);
        assert!((low - high - side).abs() < 1e-6, "monter d'une cellule remonte d'une bande");

        // L'échelle la plus fine découpe la même cellule en quatre fois moins de bandes.
        let (u, _, s) = lod_uv_rect((6, 0), 4);
        assert_eq!(s, 0.25);
        assert!((u - 0.5).abs() < 1e-6, "la cellule 6 est la troisième de son bloc de quatre");
    }

    /// Le nom de l'atlas se déduit de la cellule ; le bloc est arrondi vers le bas.
    #[test]
    fn lod_texture_path_names_the_containing_block() {
        assert!(lod_texture_path("WastelandNV", (5, 20), 16).ends_with(r"wastelandnv.n.level16.x0.y16.dds"));
        assert!(lod_texture_path("WastelandNV", (-1, -20), 16).ends_with(r"wastelandnv.n.level16.x-16.y-32.dds"));
        assert!(lod_texture_path("WastelandNV", (-1, -20), 4).ends_with(r"wastelandnv.n.level4.x-4.y-20.dds"));
    }

    /// L'opacité d'un `NiMaterialProperty` ne doit s'appliquer qu'aux matériaux mélangés :
    /// beaucoup de matériaux opaques traînent une opacité résiduelle qui les effacerait.
    #[test]
    fn material_opacity_only_applies_to_blended_materials() {
        let mut material = nif::NifMaterial { alpha: 0.25, ..Default::default() };
        assert_eq!(material_opacity(&material), 255, "opaque : l'opacité est ignorée");

        material.blend = nif::BlendMode::Alpha;
        assert_eq!(material_opacity(&material), 64);
    }

    /// La version décimée d'une cellule doit couvrir exactement la même emprise que la version
    /// fine, sinon un trou ou un recouvrement apparaît à la bascule.
    #[test]
    fn lod_patch_spans_the_whole_cell() {
        let mut land = flat_land(100.0);
        land.grid = (2, 3);
        let grid = TerrainGrid::new(&land, 256.0);
        let fine = grid.patch(0..LAND_GRID, 0..LAND_GRID, |_, _| 255);
        let coarse = grid.lod_patch(lod_uv_rect((2, 3), 16));

        assert!(coarse.vertices.len() < fine.vertices.len() / 8, "beaucoup moins de sommets");
        for axis in 0..2 {
            let extent = |mesh: &TerrainMesh| {
                mesh.vertices.iter().fold((f32::MAX, f32::MIN), |(lo, hi), v| {
                    (lo.min(v.position[axis]), hi.max(v.position[axis]))
                })
            };
            let (fine_lo, fine_hi) = extent(&fine);
            let (coarse_lo, coarse_hi) = extent(&coarse);
            assert!((fine_lo - coarse_lo).abs() < 1e-3 && (fine_hi - coarse_hi).abs() < 1e-3);
        }
    }
}
