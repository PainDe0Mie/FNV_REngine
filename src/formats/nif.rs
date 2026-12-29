//! Parseur de fichiers NIF (Gamebryo / NetImmerse) version 20.2.0.7, celle de Fallout 3 et
//! Fallout New Vegas.
//!
//! Le NIF est un graphe de scène sérialisé avec ~150 types de blocs (nœuds, animations, Havok,
//! shaders...). Plutôt que de tous les comprendre, on s'appuie sur la table « Block Size » de
//! l'en-tête (présente depuis la 20.2.0.5) : elle donne la taille exacte de *chaque* bloc, donc
//! on peut se positionner directement sur n'importe lequel et ignorer le reste.
//!
//! # Ce que cette version corrige
//!
//! L'implémentation précédente fusionnait toute la géométrie d'un fichier en un seul maillage
//! avec **une seule texture** — celle du premier `BSShaderTextureSet` rencontré, sans aucun lien
//! avec la géométrie à laquelle elle appartenait. Un bâtiment composé de six `NiTriShape`
//! (murs, fenêtres, toit, panneaux...) se retrouvait donc intégralement peint avec la texture
//! d'un seul d'entre eux, choisie au hasard de l'ordre des blocs.
//!
//! Ici, chaque `NiTriShape`/`NiTriStrips` devient un `NifSubMesh` avec son propre matériau,
//! résolu en suivant la vraie chaîne du format :
//!   `NiTriShape.Properties[] -> BSShaderPPLightingProperty.TextureSet -> BSShaderTextureSet.Textures[0]`
//! et, pour la transparence :
//!   `NiTriShape.Properties[] -> NiAlphaProperty` (mélange / test alpha)
//!   `NiTriShape.Properties[] -> NiStencilProperty` (rendu double face)
//!
//! On ignore aussi la géométrie sous un `RootCollisionNode` : ce sont les volumes de collision,
//! invisibles en jeu, que l'ancienne version affichait comme des blocs opaques par-dessus les
//! vrais murs.
//!
//! Référence du layout binaire : `nif.xml` (projet niftools/nifxml).

use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::fmt;
use std::sync::Arc;

pub mod camera;
pub mod ragdoll;
pub mod refine;
pub mod swaps;

/// Version NIF attendue : 20.2.0.7, encodée « un octet par nombre de version ».
const NIF_VERSION_FO_NV: u32 = 0x1402_0007;
/// User Version Bethesda pour Fallout 3 / New Vegas (Oblivion et Skyrim en utilisent d'autres).
const NIF_USER_VERSION_FALLOUT: u32 = 11;

/// Types de blocs qui se comportent comme un `NiNode` : ils portent une transformation locale
/// et une liste d'enfants. Un type absent de cette liste casse la composition des
/// transformations à cet endroit de la chaîne (ses descendants gardent leur transformation
/// locale mais perdent celle de cet ancêtre).
const NODE_TYPES: &[&str] = &[
    "NiNode",
    "BSFadeNode",
    "NiBillboardNode",
    "NiSwitchNode",
    "BSMultiBoundNode",
    "BSValueNode",
    "BSMasterParticleSystem",
    "BSOrderedNode",
    "BSDamageStage",
    "BSBlastNode",
    "BSDebrisNode",
    "BSLeafAnimNode",
    "BSTreeNode",
    "NiLODNode",
];

/// Nœud dont tout le sous-arbre est de la géométrie de collision : présent dans le fichier,
/// jamais affiché.
const COLLISION_NODE_TYPE: &str = "RootCollisionNode";

/// Types de blocs qui portent de la géométrie affichable.
const SHAPE_TYPES: &[&str] = &["NiTriShape", "NiTriStrips", "BSLODTriShape", "BSSegmentedTriShape"];

/// Types de blocs qui portent un système de particules. Ils dérivent tous de `NiGeometry`,
/// comme les formes, mais leur bloc de données est vide au repos : les particules n'existent
/// qu'à l'exécution, produites par les modificateurs attachés.
const PARTICLE_SYSTEM_TYPES: &[&str] = &["NiParticleSystem", "NiParticles", "BSStripParticleSystem"];

#[derive(Debug)]
pub enum NifError {
    /// Fin des données atteinte avant la fin d'un champ attendu.
    UnexpectedEof,
    /// En-tête Gamebryo absente : ce n'est pas un NIF.
    NotAGamebryoFile,
    /// Version NIF différente de 20.2.0.7.
    UnsupportedVersion(u32),
    /// Version NIF correcte mais User Version étrangère à Fallout 3/NV (Skyrim réutilise
    /// 20.2.0.7 avec un layout différent).
    UnsupportedUserVersion(u32),
    /// Fichier big-endian (jamais vu sur PC).
    UnsupportedEndianness,
    /// Un champ ne correspond pas à ce que prévoit la spec.
    Malformed(&'static str),
}

impl fmt::Display for NifError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NifError::UnexpectedEof => write!(f, "fin de fichier inattendue"),
            NifError::NotAGamebryoFile => write!(f, "en-tête Gamebryo introuvable : ce n'est pas un fichier NIF"),
            NifError::UnsupportedVersion(v) => write!(f, "version NIF non supportée : 0x{v:08X}"),
            NifError::UnsupportedUserVersion(v) => write!(f, "user version {v} non supportée (attendu 11 pour FO3/FNV)"),
            NifError::UnsupportedEndianness => write!(f, "fichier big-endian non supporté"),
            NifError::Malformed(what) => write!(f, "fichier NIF malformé : {what}"),
        }
    }
}

impl Error for NifError {}

/// Comment les fragments d'un matériau se combinent avec ce qui est déjà à l'écran.
///
/// `NiAlphaProperty` encode un couple de facteurs Direct3D quelconque (bits 1-4 pour la source,
/// 5-8 pour la destination). En pratique les meshes de Fallout n'en utilisent que deux :
/// le mélange classique et l'additif. Distinguer les deux est indispensable pour les effets :
/// rendre un halo de lumière en mélange classique le transforme en tache grise opaque, alors
/// qu'en additif il éclaircit simplement ce qu'il y a derrière.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BlendMode {
    #[default]
    Opaque,
    /// `src.a * src + (1 - src.a) * dst`
    Alpha,
    /// `src + dst` (ou `src.a * src + dst`) : flammes, halos, poussière lumineuse.
    Additive,
}

/// Comment un sous-maillage doit être rendu. Extrait des `NiProperty` attachées à sa forme.
#[derive(Debug, Clone, PartialEq)]
pub struct NifMaterial {
    /// Slots 4 et 5 du BSShaderTextureSet. Le masque est facultatif.
    pub environment: Option<String>,
    pub environment_mask: Option<String>,
    /// Chemin de la texture diffuse, relatif à `Data\` (inclut en général déjà `textures\`).
    pub diffuse: Option<String>,
    /// Carte de normales linéaire (slot 1 du `BSShaderTextureSet`), brillance dans l’alpha.
    pub normal: Option<String>,
    /// Mode de mélange (`NiAlphaProperty`). Les sous-maillages translucides sont rendus après
    /// les opaques, sans écriture de profondeur.
    pub blend: BlendMode,
    /// Test alpha activé (`NiAlphaProperty` bit 9) : feuillages, grillages. Le fragment est
    /// simplement rejeté sous le seuil, la profondeur reste écrite.
    pub alpha_threshold: Option<f32>,
    /// Rendu des deux côtés (`NiStencilProperty`, mode DRAW_BOTH) : très courant sur la
    /// végétation et les panneaux fins, invisibles sur une face sans ça.
    pub two_sided: bool,
    /// Matériau auto-illuminé (`BSShaderNoLightingProperty`) : sa texture est le résultat final,
    /// l'éclairage ne s'y applique pas. C'est le cas de presque tous les maillages d'effets.
    pub unlit: bool,
    /// Comment l'opacité d'un effet suit l'angle de vue. Le bit 6 de `shader_flags` dit s'il s'en sert.
    pub falloff: Option<Falloff>,
    /// Surface d'herbe (`TallGrassShaderProperty`).
    ///
    /// Le shader d'origine y donne un autre sens au canal alpha des couleurs par sommet : il n'y
    /// lit pas une opacité mais la prise au vent, nulle au pied du brin et maximale à sa pointe.
    /// Le multiplier à la diffuse, comme sur tout le reste du décor, rendait donc la base de
    /// chaque touffe transparente — et comme l'herbe est découpée au test alpha, à un seuil de
    /// 0,39, c'est la touffe entière qui disparaissait.
    pub grass: bool,
    /// Coiffure (`BSShaderFlags` bit 18, *Hair*) : chevelure, sourcils, barbe.
    ///
    /// Le shader de cheveux d'origine lit dans les couleurs par sommet des **données** et non une
    /// teinte : le rouge porte un dégradé de la racine à la pointe, le vert et le bleu sont pleins.
    /// Les multiplier à la diffuse, comme sur le reste du décor, effaçait le rouge de la texture —
    /// et tous les habitants de la Mojave avaient les cheveux bleu-vert.
    pub hair: bool,
    /// Identification par les pièces de la race après résolution de l’acteur.
    pub skin: bool,
    pub face: bool,
    /// Œil humain identifié par sa pièce de race et la texture d’iris résolue.
    pub eye: bool,
    /// Teinte imposée par le personnage qui porte le maillage, à la moitié de sa valeur : la
    /// couleur `HCLR` d'une chevelure, ou la couleur de peau d'une main.
    ///
    /// Le moteur d'origine module ses textures de personnage au double (`base × teinte × 2`) :
    /// une teinte de 127 laisse la texture telle quelle, et une peau plus claire que la texture
    /// reste ainsi possible. Les couleurs par sommet, elles, ne dépassent pas 255 — d'où la moitié
    /// ici, et le doublement dans le shader.
    pub tint: Option<[u8; 3]>,
    /// Opacité de base (`NiMaterialProperty.Alpha`), entre 0 et 1. N'a d'effet que si le
    /// matériau est mélangé : sans `NiAlphaProperty`, le moteur d'origine l'ignore aussi.
    pub alpha: f32,
    /// Carte de halo (slot 2 du `BSShaderTextureSet`) : les pixels qui s'éclairent d'eux-mêmes.
    ///
    /// Sa présence change deux choses. D'abord le matériau **s'auto-illumine** : c'est ce qui
    /// allume les enseignes du Strip, les terminaux et les lampes. Ensuite, et c'est moins
    /// évident, le **canal alpha de sa diffuse cesse d'être une opacité** — il porte le masque
    /// des zones lumineuses. Le tester comme une transparence perce l'objet : l'enseigne
    /// « OPEN 24 HOURS » de Goodsprings perdait toute sa tôle et ne gardait que ses néons
    /// flottant dans le vide.
    pub glow: Option<String>,
    /// Intensité de l'auto-illumination (`NiMaterialProperty.Emissive Mult`), 1 par défaut.
    pub emissive: f32,
    /// Sa couleur, noire quand la surface n'émet rien.
    pub emissive_color: [f32; 3],
    /// Exposant de brillance (`NiMaterialProperty.Glossiness`).
    pub gloss: f32,
    /// Premier mot de `BSShaderFlags`.
    pub shader_flags: u32,
    /// `Environment Map Scale` du shader.
    pub environment_scale: f32,
    /// Matières Havok des coques du fichier, un bit par numéro : voir `render::materials`.
    pub matters: u32,
}

impl Default for NifMaterial {
    fn default() -> Self {
        Self {
            diffuse: None,
            environment: None,
            environment_mask: None,
            normal: None,
            blend: BlendMode::default(),
            alpha_threshold: None,
            two_sided: false,
            unlit: false,
            falloff: None,
            grass: false,
            hair: false,
            skin: false,
            face: false,
            eye: false,
            tint: None,
            alpha: 1.0,
            glow: None,
            emissive: 1.0,
            emissive_color: [0.0; 3],
            gloss: 10.0,
            shader_flags: 0,
            environment_scale: 1.0,
            matters: 0,
        }
    }
}

/// Une piste d'animation scalaire : des clés `(temps, valeur)` interpolées linéairement.
///
/// Les fichiers stockent aussi des tangentes (clés quadratiques) ou des paramètres TBC. On les
/// lit pour avancer correctement dans le flux, mais on interpole linéairement : sur un
/// défilement de fumée ou un fondu de poussière, l'écart est invisible, et ça évite de dépendre
/// du sens exact de tangentes que rien ne permet de vérifier.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FloatTrack {
    pub(crate) keys: Vec<(f32, f32)>,
}

impl FloatTrack {
    pub fn from_keys(mut keys: Vec<(f32, f32)>) -> Self {
        keys.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        Self { keys }
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// Durée d'un cycle : l'instant de la dernière clé.
    pub fn duration(&self) -> f32 {
        self.keys.last().map_or(0.0, |&(t, _)| t)
    }

    /// Moyenne des valeurs de la piste.
    pub fn mean(&self) -> f32 {
        if self.keys.is_empty() {
            return 0.0;
        }
        self.keys.iter().map(|&(_, v)| v).sum::<f32>() / self.keys.len() as f32
    }

    /// Valeur à l'instant `time`, en bouclant sur la durée de la piste.
    ///
    /// La boucle est la bonne interprétation par défaut : les effets d'ambiance de Fallout
    /// tournent en continu, et leur `NiControllerSequence` est en mode cyclique.
    pub fn sample(&self, time: f32) -> f32 {
        let (Some(&(first_time, first)), Some(&(last_time, last))) =
            (self.keys.first(), self.keys.last())
        else {
            return 0.0;
        };

        let span = last_time - first_time;
        if span <= 0.0 {
            return first;
        }
        let t = first_time + (time - first_time).rem_euclid(span);

        // Les pistes comptent quelques clés au plus : la recherche linéaire coûte moins qu'une
        // dichotomie, et elle est appelée une fois par groupe et par image, pas par sommet.
        for pair in self.keys.windows(2) {
            let ((t0, v0), (t1, v1)) = (pair[0], pair[1]);
            if t <= t1 {
                let k = if t1 > t0 { (t - t0) / (t1 - t0) } else { 0.0 };
                return v0 + (v1 - v0) * k;
            }
        }
        last
    }
}

/// Une piste de position : des clés `(paramètre, position)`, lues éventuellement à travers une
/// courbe qui convertit le temps en paramètre.
///
/// Les deux formes existent dans le jeu. Un `NiTransformInterpolator` range ses positions
/// directement en fonction du temps. Un `NiPathInterpolator` décrit un *chemin* dont les clés
/// sont réparties sur un paramètre de 0 à 1, et une seconde courbe dit où l'on en est de ce
/// paramètre à chaque instant — c'est ainsi que le tourbillon de poussière de la Mojave parcourt
/// ses trois points de contrôle en douze secondes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MotionTrack {
    keys: Vec<(f32, [f32; 3])>,
    /// Temps -> paramètre du chemin. Vide quand les clés sont déjà indexées par le temps.
    parameter: FloatTrack,
}

impl MotionTrack {
    fn new(mut keys: Vec<(f32, [f32; 3])>, parameter: FloatTrack) -> Self {
        keys.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        Self { keys, parameter }
    }

    pub fn is_empty(&self) -> bool {
        self.keys.len() < 2
    }

    /// Durée d'un cycle. Pour un chemin, c'est la courbe de pourcentage qui la porte : ses clés
    /// à lui ne couvrent qu'un paramètre de 0 à 1, sans rapport avec des secondes.
    pub fn duration(&self) -> f32 {
        match self.parameter.is_empty() {
            true => self.keys.last().map_or(0.0, |&(t, _)| t),
            false => self.parameter.duration(),
        }
    }

    /// Position à l'instant `time`, en bouclant sur la durée du cycle.
    pub fn sample(&self, time: f32) -> [f32; 3] {
        let (Some(&(first_time, first)), Some(&(last_time, last))) =
            (self.keys.first(), self.keys.last())
        else {
            return [0.0; 3];
        };
        let span = last_time - first_time;
        if span <= 0.0 {
            return first;
        }

        // Un chemin n'est pas parcouru à vitesse constante : la courbe de pourcentage boucle
        // elle-même, et son résultat désigne un point du paramètre, qu'on borne au lieu de le
        // replier — dépasser la dernière clé signifie « arrivé au bout », pas « reparti du
        // début ».
        let t = match self.parameter.is_empty() {
            true => first_time + (time - first_time).rem_euclid(span),
            false => (first_time + span * self.parameter.sample(time)).clamp(first_time, last_time),
        };

        for pair in self.keys.windows(2) {
            let ((t0, v0), (t1, v1)) = (pair[0], pair[1]);
            if t <= t1 {
                let k = if t1 > t0 { (t - t0) / (t1 - t0) } else { 0.0 };
                return std::array::from_fn(|a| v0[a] + (v1[a] - v0[a]) * k);
            }
        }
        last
    }

    /// Plus grande distance à laquelle la piste écarte le maillage de sa position au repos.
    pub fn reach(&self) -> f32 {
        self.keys
            .iter()
            .map(|&(_, v)| (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt())
            .fold(0.0, f32::max)
    }
}

/// Ce qui change au fil du temps dans un sous-maillage.
///
/// Presque tous les effets de Fallout NV sont de la géométrie fixe animée par des contrôleurs :
/// une nappe de fumée est un simple plan dont la texture défile, une bourrasque de sable un
/// éventail de bandes dont l'opacité monte et redescend. Sans jouer ces contrôleurs, on
/// n'obtient pas « un effet un peu figé » mais un panneau blanc opaque planté dans le décor.
#[derive(Debug, Clone, Default)]
pub struct SubMeshAnimation {
    /// Translation des coordonnées de texture, en U puis en V
    /// (`NiTextureTransformController`, opérations 0 et 1).
    pub uv_translate: [FloatTrack; 2],
    /// Facteur d'échelle des coordonnées, en U puis en V (opérations 3 et 4). Valeur neutre 1.
    pub uv_scale: [FloatTrack; 2],
    /// Rotation des coordonnées autour du centre de la texture, en radians (opération 2).
    pub uv_rotate: FloatTrack,
    /// Opacité (`NiAlphaController`). Remplace `NifMaterial::alpha` quand elle est présente.
    pub alpha: FloatTrack,
    /// La lumière qui varie toute seule : un tube qui grésille, un voyant qui clignote.
    pub glow: Option<Glow>,
    /// Celle que chaque séquence du fichier commande, par son rang : une enseigne a ses séquences
    /// `Left` et `Right`, allumée et éteinte, et c'est un script qui passe de l'une à l'autre.
    pub orders: Vec<(usize, Glow)>,
    /// Nœuds animés qui portent le sous-maillage, du plus proche au plus lointain dans la
    /// hiérarchie du fichier.
    ///
    /// C'est ce qui manquait pour que les effets d'ambiance *bougent* : sans eux, une bourrasque
    /// de sable joue bien son défilement de texture mais reste plantée au même mètre carré, et
    /// un tourbillon de poussière tourne sur place au lieu de traverser la route.
    ///
    /// La chaîne compte, elle n'est pas décorative : dans `SandDust02`, un premier nœud fait
    /// glisser toute la bourrasque de cinq cents unités pendant qu'un second, en dessous, gonfle
    /// chaque nappe d'un facteur 3,7. Ne retenir que le plus proche laisse la bourrasque sur
    /// place ; ne retenir que le plus lointain la laisse au quart de sa taille.
    pub motion: Vec<NodeMotion>,
    /// Une pièce souple suit plusieurs nœuds. La matrice du lot ne suffit plus.
    pub fabric: Option<Arc<Fabric>>,
}

/// Une lumière émise qui change au fil du temps : couleur (`NiMaterialColorController`) et force
/// (`BSMaterialEmittanceMultController`).
///
/// 991 contrôleurs de couleur dans 533 modèles : les enseignes, les guirlandes du Strip, les voyants
/// des consoles. Presque toutes ces surfaces sont noires au repos : sans les jouer, l'École
/// d'imitation des Kings et le Lucky 38 restent éteints à minuit.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Glow {
    color: Vec<(f32, [f32; 3])>,
    force: Vec<(f32, [f32; 1])>,
    /// Couleur et force du matériau, pour ce que les clés ne disent pas.
    pub still: ([f32; 3], f32),
    /// La lumière suit le jour et la nuit du dehors.
    pub outside: bool,
    start: f32,
    stop: f32,
    /// Recommence au bout, ou garde sa dernière valeur.
    pub looping: bool,
}

impl Glow {
    /// Couleur et force `elapsed` secondes après le départ.
    pub fn at(&self, elapsed: f32) -> ([f32; 3], f32) {
        let span = (self.stop - self.start).max(0.0);
        let t = self.start + if self.looping && span > 0.0 { elapsed.rem_euclid(span) } else { elapsed.min(span) };
        (
            held(&self.color, t).unwrap_or(self.still.0).map(|c| c.max(0.0)),
            held(&self.force, t).map_or(self.still.1, |[force]| force.max(0.0)),
        )
    }

    /// N'a plus rien à changer passé ce délai.
    pub fn is_over(&self, elapsed: f32) -> bool {
        !self.looping && elapsed >= self.stop - self.start
    }
}

/// La valeur d'une suite de clés à l'instant `t`, tenue avant la première et après la dernière.
fn held<const N: usize>(keys: &[(f32, [f32; N])], t: f32) -> Option<[f32; N]> {
    let next = keys.partition_point(|&(at, _)| at <= t);
    let Some(&(t1, b)) = keys.get(next) else { return keys.last().map(|&(_, v)| v) };
    let Some(&(t0, a)) = next.checked_sub(1).and_then(|i| keys.get(i)) else { return Some(b) };
    let k = (t - t0) / (t1 - t0);
    Some(std::array::from_fn(|i| a[i] + (b[i] - a[i]) * k))
}

/// Pose de référence du tissu et mouvements relatifs de ses os.
#[derive(Debug)]
pub struct Fabric {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub skin: SkinBinding,
    bones: Vec<(NifTransform, Vec<NodeMotion>)>,
}

impl Fabric {
    pub fn palette(&self, time: f32, out: &mut Vec<NifTransform>) {
        out.clear();
        out.extend(self.bones.iter().map(|(base, chain)| {
            compose_motion(chain, time).map_or(*base, |pose| NifTransform::combine(&pose, base))
        }));
    }

    fn reach(&self, center: [f32; 3], radius: f32) -> f32 {
        // Les poids sont positifs et de somme un. La sphère qui couvre chaque
        // os séparément contient aussi tous les mélanges entre eux.
        self.bones.iter().map(|(base, chain)| {
            let at = base.apply_point(center);
            let size = radius * base.scale.abs();
            let shift = (0..3).map(|i| (at[i] - center[i]).powi(2)).sum::<f32>().sqrt();
            shift + size - radius + motion_reach(chain, at, size)
        }).fold(0.0, f32::max)
    }
}

/// Transformation d'un nœud par rapport à la géométrie déjà figée.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NodeMotion {
    pub translate: MotionTrack,
    pub scale: FloatTrack,
    /// Origine commune du grossissement et de la rotation, dans le repère du fichier.
    pub pivot: [f32; 3],
    rotation: Option<Arc<RotationTrack>>,
}

/// Toutes les pièces sous le même nœud partagent les clés. Certaines pistes
/// dépassent mille poses, même sur un petit modèle comme le drapeau.
#[derive(Debug, PartialEq)]
struct RotationTrack {
    keys: Vec<(f32, [f32; 4])>,
    start: f32,
    duration: f32,
}

impl NodeMotion {
    pub fn rotation_duration(&self) -> Option<f32> {
        self.rotation.as_ref().map(|r| r.duration)
    }

    fn pose(&self, time: f32) -> NifTransform {
        let mut step = NifTransform::identity();
        if let Some(turn) = &self.rotation {
            // Les clés peuvent finir avant la séquence. Garder alors la dernière pose.
            let t = turn.start + time.rem_euclid(turn.duration);
            let i = turn.keys.partition_point(|&(at, _)| at < t);
            let pair = &turn.keys[i.saturating_sub(1)..(i + 1).min(turn.keys.len())];
            step = NifTransform::from_quaternion(sample_keys(pair, t), [0.0; 3], 1.0);
        }
        step.scale = sample_or(&self.scale, time, 1.0);
        let offset = self.translate.sample(time);
        // Le pivot doit rester fixe même si le nœud possède déjà une rotation au repos.
        let rotated = step.apply_point(self.pivot);
        step.translation = std::array::from_fn(|i| offset[i] + (self.pivot[i] - rotated[i]));
        step
    }
}

/// Les étages vont de l'enfant au parent. Le mouvement d'une pale, par exemple,
/// s'applique avant le mouvement de la tête de l'éolienne.
pub fn compose_motion(stages: &[NodeMotion], time: f32) -> Option<NifTransform> {
    let (first, parents) = stages.split_first()?;
    Some(parents.iter().fold(first.pose(time), |child, parent| {
        NifTransform::combine(&parent.pose(time), &child)
    }))
}

/// Marge autour de la sphère au repos. Une rotation peut décaler le centre
/// de deux fois sa distance à l'axe, sans agrandir la sphère elle-même.
pub fn motion_reach(stages: &[NodeMotion], center: [f32; 3], radius: f32) -> f32 {
    stages.iter().fold(0.0, |reach, stage| {
        let distance = (0..3).map(|i| (center[i] - stage.pivot[i]).powi(2)).sum::<f32>().sqrt();
        let growth = stage.scale.keys.iter().map(|&(_, v)| (v - 1.0).abs()).fold(0.0f32, f32::max);
        let turn = if stage.rotation.is_none() { 0.0 } else { 2.0 * distance };
        stage.translate.reach() + turn + reach + growth * (distance + radius + reach)
    })
}

/// Centre autour duquel s'appliquent la rotation et la mise à l'échelle des UV.
///
/// Gamebryo le range dans la `NiTextureTransform` de la propriété de texturage, que les shaders
/// de Fallout n'utilisent plus : les effets passent tous par `BSShaderPPLightingProperty`, qui
/// n'en porte pas. Le milieu de la texture est la valeur par défaut de l'éditeur, et la seule
/// qui laisse une rotation tourner sur place au lieu de balayer autour d'un coin.
const UV_TRANSFORM_CENTER: [f32; 2] = [0.5, 0.5];

impl SubMeshAnimation {
    pub fn is_empty(&self) -> bool {
        self.tracks().all(FloatTrack::is_empty) && self.motion.is_empty() && self.fabric.is_none() && self.glow.is_none()
    }

    fn tracks(&self) -> impl Iterator<Item = &FloatTrack> {
        self.uv_translate
            .iter()
            .chain(self.uv_scale.iter())
            .chain(std::iter::once(&self.uv_rotate))
            .chain(std::iter::once(&self.alpha))
    }

    /// Durée du cycle le plus long : sert à amorcer la simulation à un instant quelconque.
    pub fn duration(&self) -> f32 {
        let bones = self.fabric.iter().flat_map(|f| f.bones.iter().flat_map(|(_, chain)| chain));
        let motion = self.motion.iter().chain(bones)
            .map(|m| m.translate.duration().max(m.scale.duration()).max(m.rotation_duration().unwrap_or(0.0)))
            .fold(0.0, f32::max);
        self.tracks().map(FloatTrack::duration).fold(motion, f32::max)
    }

    /// Déplacement du sous-maillage à l'instant `time`. Voir [`compose_motion`].
    ///
    /// `None` quand rien ne bouge, ce qui est le cas de l'écrasante majorité des lots : la
    /// vérification doit rester en tête de la boucle d'animation.
    pub fn node_motion(&self, time: f32) -> Option<NifTransform> {
        compose_motion(&self.motion, time)
    }

    /// Marge de visibilité autour de la sphère du sous-maillage au repos.
    pub fn motion_reach(&self, center: [f32; 3], radius: f32) -> f32 {
        match &self.fabric {
            Some(fabric) => fabric.reach(center, radius),
            None => motion_reach(&self.motion, center, radius),
        }
    }

    /// Transformation des coordonnées de texture à l'instant `time`, sous la forme
    /// `(matrice 2x2 en colonnes, translation)` : `uv' = M . uv + t`.
    ///
    /// L'ordre est celui de Gamebryo — mise à l'échelle, puis rotation, les deux autour du centre
    /// de la texture, puis translation :
    ///
    /// ```text
    /// uv' = R . S . (uv - centre) + centre + T
    /// ```
    ///
    /// Le recentrage est absorbé dans la translation renvoyée, ce qui laisse au shader une simple
    /// multiplication suivie d'une addition.
    pub fn uv_transform(&self, time: f32) -> ([f32; 4], [f32; 2]) {
        let (sx, sy) = (
            sample_or(&self.uv_scale[0], time, 1.0),
            sample_or(&self.uv_scale[1], time, 1.0),
        );
        let (sin, cos) = sample_or(&self.uv_rotate, time, 0.0).sin_cos();

        // Colonnes de R . S : la première est l'image de (1, 0), la seconde celle de (0, 1).
        let matrix = [cos * sx, sin * sx, -sin * sy, cos * sy];
        let translate = [
            sample_or(&self.uv_translate[0], time, 0.0),
            sample_or(&self.uv_translate[1], time, 0.0),
        ];

        let offset = std::array::from_fn(|axis| {
            let centered = matrix[axis] * UV_TRANSFORM_CENTER[0] + matrix[2 + axis] * UV_TRANSFORM_CENTER[1];
            UV_TRANSFORM_CENTER[axis] - centered + translate[axis]
        });
        (matrix, offset)
    }
}

/// Valeur d'une piste, ou son neutre quand la piste est absente.
fn sample_or(track: &FloatTrack, time: f32, neutral: f32) -> f32 {
    if track.is_empty() {
        neutral
    } else {
        track.sample(time)
    }
}

/// Un morceau de géométrie homogène : une forme du NIF, ramenée dans l'espace du fichier, avec
/// le matériau qui lui correspond vraiment.
#[derive(Debug, Clone, Default)]
pub struct NifSubMesh {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    /// Couleurs par sommet, RGBA 8 bits. Vide quand le fichier n'en fournit pas.
    pub colors: Vec<[u8; 4]>,
    pub indices: Vec<u32>,
    pub material: NifMaterial,
    /// Contrôleurs d'animation qui s'appliquent à ce sous-maillage. Vide dans l'immense majorité
    /// des cas : seuls les effets et quelques machines en portent.
    pub animation: SubMeshAnimation,
    /// Le sous-maillage n'est qu'un **capuchon de démembrement** : la chair et l'os qu'on voit
    /// quand un membre est arraché.
    ///
    /// Ces morceaux vivent dans le même fichier que le corps intact et ne doivent apparaître que
    /// lorsque le membre correspondant a été détaché. Les dessiner sans condition met à chaque
    /// personnage un anneau sanglant au cou, aux poignets et aux genoux — c'est exactement ce que
    /// donnait le premier essai de rendu des PNJ.
    pub dismember_cap: bool,
    /// Par triangle, la partie du corps qu'il habille : de 0 à 13 le numéro du jeu (voir
    /// `esm::vats::Part::kind`), 100 de plus pour le capuchon d'un membre arraché, 200 pour celui du
    /// corps qui l'a perdu. Vide quand le fichier ne le dit pas.
    pub sections: Vec<u16>,
    /// Attache au squelette, pour les corps et les vêtements. `None` pour tout le décor.
    pub skin: Option<SkinBinding>,
    /// Nom de la forme dans le fichier. Une coiffure en porte deux, `NoHat` et `Hat` : la
    /// chevelure entière, et celle qui reste sous un chapeau.
    pub name: String,
}

impl NifMaterial {
    /// Bit 29 de `BSShaderFlags` : la lumière émise suit le jour et la nuit du dehors.
    pub fn follows_outside(&self) -> bool {
        self.shader_flags & 1 << 29 != 0
    }
}

impl NifSubMesh {
    pub fn triangle_count(&self) -> usize {
        self.indices.len() / 3
    }
}

// --- Animation de squelette --------------------------------------------------------------------

/// Degré des B-splines de Gamebryo. Elles sont toutes cubiques.
const SPLINE_DEGREE: usize = 3;

/// Ce que devient une piste d'animation une fois lue, sous l'une des formes que le jeu emploie.
///
/// Les deux cohabitent dans un même fichier : `mtidle.kf` range huit os en clés explicites et
/// cinquante-deux en B-splines compressées. Il n'y a pas de règle apparente — c'est l'outil
/// d'export qui a tranché, piste par piste.
#[derive(Debug, Clone, PartialEq)]
pub enum Curve<const N: usize> {
    /// Rien à dire : l'os garde sa pose de repos.
    Silent,
    /// Une valeur qui ne change pas.
    Fixed([f32; N]),
    /// Des clés datées, à interpoler linéairement.
    Keys(Vec<(f32, [f32; N])>),
    /// Une B-spline cubique : des points de contrôle répartis uniformément entre `start` et
    /// `stop`. Quatre fois moins d'octets qu'un échantillonnage dense, et une courbe plus douce.
    Spline { start: f32, stop: f32, control: Vec<[f32; N]> },
}

impl<const N: usize> Default for Curve<N> {
    fn default() -> Self {
        Self::Silent
    }
}

impl<const N: usize> Curve<N> {
    pub fn is_silent(&self) -> bool {
        matches!(self, Self::Silent)
    }

    /// Valeur à l'instant donné, ou `None` si la piste n'a rien à dire.
    pub fn sample(&self, time: f32) -> Option<[f32; N]> {
        match self {
            Self::Silent => None,
            Self::Fixed(value) => Some(*value),
            Self::Keys(keys) if keys.is_empty() => None,
            Self::Keys(keys) => Some(sample_keys(keys, time)),
            Self::Spline { control, .. } if control.len() <= SPLINE_DEGREE => control.first().copied(),
            Self::Spline { start, stop, control } => {
                // Le domaine d'une B-spline cubique ouverte à `n` points de contrôle va de 0 à
                // `n - 3` ; le temps de la séquence s'y répartit uniformément.
                let span = (stop - start).max(1e-6);
                let last = (control.len() - SPLINE_DEGREE) as f32;
                Some(de_boor(control, ((time - start) / span).clamp(0.0, 1.0) * last))
            }
        }
    }
}

/// Évalue une B-spline cubique ouverte au paramètre `u`, par l'algorithme de de Boor.
///
/// Les nœuds sont ceux, implicites, d'une spline « serrée » aux deux bouts : quatre zéros, puis
/// les entiers, puis quatre fois `n - 3`. Ce qui revient à `nœud(i) = borne(i - 3, 0, n - 3)`, et
/// se passe donc de tableau.
fn de_boor<const N: usize>(control: &[[f32; N]], u: f32) -> [f32; N] {
    let count = control.len();
    let last = count - SPLINE_DEGREE;
    let knot = |i: isize| (i - SPLINE_DEGREE as isize).clamp(0, last as isize) as f32;

    // Intervalle qui contient `u`, borné pour que l'extrémité droite reste dans le dernier.
    let span = (u.floor() as usize + SPLINE_DEGREE).min(count - 1);

    let mut point: [[f32; N]; SPLINE_DEGREE + 1] =
        std::array::from_fn(|i| control[span + i - SPLINE_DEGREE]);
    for round in 1..=SPLINE_DEGREE {
        for i in (round..=SPLINE_DEGREE).rev() {
            let low = knot(span as isize + i as isize - SPLINE_DEGREE as isize);
            let high = knot(span as isize + 1 + i as isize - round as isize);
            let a = match high > low {
                true => (u - low) / (high - low),
                false => 0.0,
            };
            point[i] = std::array::from_fn(|c| point[i - 1][c] * (1.0 - a) + point[i][c] * a);
        }
    }
    point[SPLINE_DEGREE]
}

/// Ce qu'une séquence fait faire à un os.
#[derive(Debug, Clone, Default)]
pub struct BoneTrack {
    /// Nom de l'os visé, tel que la séquence le désigne.
    pub bone: String,
    pub translation: Curve<3>,
    /// Quaternions `(w, x, y, z)`.
    pub rotation: Curve<4>,
    pub scale: Curve<1>,
}

/// Une animation lue dans un `.kf` : une séquence nommée, et ce qu'elle fait à chaque os.
#[derive(Debug, Clone, Default)]
pub struct Animation {
    pub name: String,
    pub start: f32,
    pub stop: f32,
    pub tracks: Vec<BoneTrack>,
    /// L'opacité de ses formes, par leur nom : le maïs cueilli n'est pas ôté, il s'efface.
    pub fades: Vec<(String, FloatTrack)>,
    /// Repères datés de la séquence (`NiTextKeyExtraData`), dans l'ordre du fichier : `start`,
    /// `end`, et ce que le moteur doit faire à cet instant — dans les séquences de marche,
    /// `FootLeft` et `FootRight` à chaque pas.
    pub text_keys: Vec<(f32, String)>,
}

impl Animation {
    pub fn duration(&self) -> f32 {
        (self.stop - self.start).max(0.0)
    }
}

/// Un `NiBSplineCompTransformInterpolator` : les bornes, où lire, et comment déquantifier.
struct SplineInterpolator {
    start: f32,
    stop: f32,
    data: i32,
    basis: i32,
    /// Valeurs de repli quand un canal n'a pas de points de contrôle.
    still: (Vec<[f32; 3]>, Vec<[f32; 4]>, Vec<[f32; 1]>),
    /// Rang du premier point de contrôle de chaque canal, et son couple `(biais, facteur)`.
    channels: [(u32, f32, f32); 3],
}

/// Rangs qui signifient « ce canal n'a pas de points de contrôle ». `nif.xml` donne `0xFFFF` comme
/// valeur par défaut de ces poignées, et les séquences des créatures l'emploient : la queue du gecko
/// (`mtidle.kf`) n'a pas de translation, et aucun os de ses séquences n'a d'échelle. Les
/// séquences humaines écrivent `u32::MAX`.
const NO_CONTROL_POINTS: [u32; 2] = [u32::MAX, 0xFFFF];

/// Décode un `NiBSplineCompTransformInterpolator`.
///
/// Le bloc empile trois niveaux d'héritage : les bornes et les deux références du
/// `NiBSplineInterpolator`, la pose figée et les trois rangs du `NiBSplineTransformInterpolator`,
/// puis les six coefficients de déquantification qui lui sont propres.
fn parse_spline_interpolator(c: &mut Cursor) -> Option<SplineInterpolator> {
    let start = c.read_f32().ok()?;
    let stop = c.read_f32().ok()?;
    let data = c.read_i32().ok()?;
    let basis = c.read_i32().ok()?;

    let translation = c.read_vec3().ok()?;
    let rotation: [f32; 4] =
        [c.read_f32().ok()?, c.read_f32().ok()?, c.read_f32().ok()?, c.read_f32().ok()?];
    let scale = c.read_f32().ok()?;
    let offsets: [u32; 3] = [c.read_u32().ok()?, c.read_u32().ok()?, c.read_u32().ok()?];
    let factors: [(f32, f32); 3] = [
        (c.read_f32().ok()?, c.read_f32().ok()?),
        (c.read_f32().ok()?, c.read_f32().ok()?),
        (c.read_f32().ok()?, c.read_f32().ok()?),
    ];

    // La pose figée du bloc est remplie de `-FLT_MAX` quand elle n'a rien à dire : c'est ainsi
    // que le format écrit « ce canal n'existe pas », et le prendre au mot enverrait l'os à
    // l'infini.
    let usable = |v: &[f32]| v.iter().all(|x| x.is_finite() && x.abs() < 1e30);
    Some(SplineInterpolator {
        start,
        stop,
        data,
        basis,
        still: (
            Vec::from_iter(usable(&translation).then_some(translation)),
            Vec::from_iter(usable(&rotation).then_some(rotation)),
            Vec::from_iter(usable(&[scale]).then_some([scale])),
        ),
        channels: std::array::from_fn(|a| (offsets[a], factors[a].0, factors[a].1)),
    })
}

/// Décode un `NiBSplineData` : un tableau de flottants, puis celui des entiers courts.
///
/// Seul le second sert : la version compressée des interpolateurs range tout dedans, et le
/// premier reste vide dans tous les fichiers du jeu. Il faut malgré tout le lire pour arriver au
/// bon endroit.
fn parse_spline_data(c: &mut Cursor) -> Option<Vec<i16>> {
    /// Une animation de corps entier compte quelques milliers de valeurs ; au-delà, la lecture
    /// est désalignée et allouerait un tableau absurde.
    const MAX_VALUES: u32 = 1 << 22;

    let floats = c.read_u32().ok()?;
    if floats > MAX_VALUES {
        return None;
    }
    c.skip(floats as usize * 4).ok()?;

    let shorts = c.read_u32().ok()?;
    if shorts > MAX_VALUES {
        return None;
    }
    let mut packed = Vec::with_capacity(shorts as usize);
    for _ in 0..shorts {
        packed.push(c.read_u16().ok()? as i16);
    }
    Some(packed)
}

/// Reconstitue les points de contrôle d'un canal à partir des entiers courts du `NiBSplineData`.
///
/// Chaque valeur est rangée sur seize bits signés, à ramener dans son intervalle par le biais et
/// le facteur que porte l'interpolateur : `valeur = court / 32767 * facteur + biais`.
fn spline_channel<const N: usize>(
    packed: &[i16],
    (offset, bias, multiplier): (u32, f32, f32),
    points: usize,
    still: &[[f32; N]],
) -> Curve<N> {
    // Un coefficient qui n'est pas un nombre — `-FLT_MAX` ou pire — dit lui aussi que le canal est
    // vide : le lire donnerait un os envoyé à l'infini.
    let sane = bias.is_finite() && multiplier.is_finite() && bias.abs() < 1e30 && multiplier.abs() < 1e30;
    if NO_CONTROL_POINTS.contains(&offset) || points <= SPLINE_DEGREE || !sane {
        return match still.first() {
            Some(&value) => Curve::Fixed(value),
            None => Curve::Silent,
        };
    }
    let offset = offset as usize;
    let Some(slice) = packed.get(offset..offset + points * N) else { return Curve::Silent };
    let control = slice
        .chunks_exact(N)
        .map(|chunk| std::array::from_fn(|a| chunk[a] as f32 / 32767.0 * multiplier + bias))
        .collect();
    // Les bornes sont posées par l'appelant, qui seul connaît celles de la séquence.
    Curve::Spline { start: 0.0, stop: 1.0, control }
}

/// Lit un fichier d'animation `.kf` et en tire sa première séquence.
///
/// Un `.kf` n'a ni géométrie ni squelette : rien qu'une `NiControllerSequence` qui désigne des os
/// **par leur nom**, et un interpolateur par os. C'est ce nom qui la rend applicable à n'importe
/// quel personnage partageant le squelette humanoïde.
pub fn parse_animation(bytes: &[u8]) -> Result<Animation, NifError> {
    let mut c = Cursor::new(bytes);
    let header = parse_header(&mut c)?;
    let idx = index_blocks(&mut c, &header);

    let Some(sequence) = idx.sequences.first() else {
        return Err(NifError::Malformed("aucune séquence : ce n'est pas une animation"));
    };
    let animation = sequence_animation(&idx, &header, sequence);
    match animation.tracks.is_empty() {
        true => Err(NifError::Malformed("séquence sans piste exploitable")),
        false => Ok(animation),
    }
}

/// Ce qu'une `NiControllerSequence` fait à chaque nœud qu'elle nomme.
fn sequence_animation(idx: &BlockIndex, header: &NifHeader, sequence: &Sequence) -> Animation {
    let mut animation = Animation {
        name: usize::try_from(sequence.name)
            .ok()
            .and_then(|s| header.strings.get(s))
            .cloned()
            .unwrap_or_default(),
        start: sequence.start,
        stop: sequence.stop,
        tracks: Vec::new(),
        fades: Vec::new(),
        text_keys: usize::try_from(sequence.text_keys)
            .ok()
            .and_then(|block| idx.text_keys.get(&block))
            .cloned()
            .unwrap_or_default(),
    };

    for &(controller, interpolator, name) in &sequence.controlled {
        let bone = usize::try_from(name).ok().and_then(|s| header.strings.get(s));
        let (Some(bone), Ok(interpolator)) = (bone, usize::try_from(interpolator)) else {
            continue;
        };
        let mut track = BoneTrack { bone: bone.clone(), ..Default::default() };

        if let Some(&data) = idx.transform_interpolators.get(&interpolator) {
            let keys = usize::try_from(data).ok().and_then(|d| idx.transform_data.get(&d));
            let (translation, rotation) = idx.transform_poses.get(&interpolator).copied().unwrap_or_default();
            track.translation = match (keys.map(|k| &k.translation).filter(|k| !k.is_empty()), translation) {
                (Some(keys), _) => Curve::Keys(keys.clone()),
                (None, Some(fixed)) => Curve::Fixed(fixed),
                (None, None) => Curve::Silent,
            };
            track.rotation = match (keys.map(|k| &k.rotation).filter(|k| !k.is_empty()), rotation) {
                (Some(keys), _) => Curve::Keys(keys.clone()),
                (None, Some(fixed)) => Curve::Fixed(fixed),
                (None, None) => Curve::Silent,
            };
            // Les fruits du yucca rétrécissent jusqu'à rien quand on les cueille.
            if let Some(keys) = keys.map(|k| &k.scale.keys).filter(|k| !k.is_empty()) {
                track.scale = Curve::Keys(keys.iter().map(|&(time, scale)| (time, [scale])).collect());
            }
        } else if let Some(points) = idx.look_at_interpolators.get(&interpolator) {
            let data = usize::try_from(*points).ok().and_then(|p| idx.point_interpolators.get(&p));
            let keys = data.and_then(|&d| usize::try_from(d).ok()).and_then(|d| idx.pos_data.get(&d));
            track.translation = keys.map_or(Curve::Silent, |keys| Curve::Keys(keys.clone()));
        } else if let Some(&(_, data)) = idx.float_interpolators.get(&interpolator) {
            let driver = usize::try_from(controller).ok().and_then(|c| idx.float_controllers.get(&c));
            let keys = usize::try_from(data).ok().and_then(|d| idx.float_data.get(&d));
            if let (Some(FloatController { kind: FloatControllerKind::Alpha, .. }), Some(keys)) = (driver, keys) {
                animation.fades.push((bone.clone(), keys.clone()));
            }
            continue;
        } else if let Some(spline) = idx.spline_interpolators.get(&interpolator) {
            let points = usize::try_from(spline.basis)
                .ok()
                .and_then(|b| idx.spline_basis.get(&b))
                .copied()
                .unwrap_or(0) as usize;
            let empty = Vec::new();
            let packed =
                usize::try_from(spline.data).ok().and_then(|d| idx.spline_data.get(&d)).unwrap_or(&empty);

            track.translation = spline_channel(packed, spline.channels[0], points, &spline.still.0);
            track.rotation = spline_channel(packed, spline.channels[1], points, &spline.still.1);
            track.scale = spline_channel(packed, spline.channels[2], points, &spline.still.2);
            for curve in [&mut track.translation as &mut dyn SplineBounds, &mut track.rotation, &mut track.scale]
            {
                curve.set_bounds(spline.start, spline.stop);
            }
        } else {
            continue;
        }

        align_quaternions(&mut track.rotation);
        if !(track.translation.is_silent() && track.rotation.is_silent() && track.scale.is_silent()) {
            animation.tracks.push(track);
        }
    }
    animation
}

/// Lit un `NiTransformInterpolator` : la pose qu'il porte, puis la référence de ses clés.
///
/// Sans clés (`-1`), c'est cette pose qui fait la séquence : le jeu fige ainsi un os pour toute
/// sa durée. Les séquences de la vue subjective en usent pour le nœud `Weapon`, les clavicules
/// et `Bip01 Spine2` : `2hraim.kf` tient le fusil à l'horizontale de cette façon. Une
/// composante laissée à `-FLT_MAX` ne dit rien, et l'os garde la sienne.
fn fixed_pose(c: &mut Cursor) -> Option<((Option<[f32; 3]>, Option<[f32; 4]>), i32)> {
    let mut values = [0f32; 8];
    for value in values.iter_mut() {
        *value = c.read_f32().ok()?;
    }
    let data = c.read_i32().ok()?;
    let given = |v: &[f32]| v.iter().all(|x| x.is_finite() && *x > -1e30);
    let translation = given(&values[0..3]).then(|| [values[0], values[1], values[2]]);
    let rotation = given(&values[3..7]).then(|| [values[3], values[4], values[5], values[6]]);
    Some(((translation, rotation), data))
}

/// Un modèle articulé : des pièces rigides, chacune portée par un nœud, et les séquences qui
/// font bouger ces nœuds.
///
/// C'est la forme des quelques machines que le jeu anime par son `NiControllerManager` plutôt
/// que par un squelette de personnage — au premier rang, le testeur de VIGUEUR de Doc Mitchell,
/// dont les 229 cartes pivotent sur leur axe au gré de seize séquences. Chaque pièce est
/// rattachée à son nœud comme une peau à un os unique, de poids 1 : faire tourner le nœud
/// revient alors à déformer la pièce par le chemin déjà tracé pour les personnages.
#[derive(Debug, Clone, Default)]
pub struct Articulated {
    pub model: NifModel,
    /// Les nœuds nommés du fichier, parents avant enfants.
    pub skeleton: Skeleton,
    /// Nœud masqué dans le fichier (bit 0 de ses drapeaux), par rang de `skeleton`.
    pub hidden: Vec<bool>,
    /// Les séquences du fichier, dans leur ordre d'apparition.
    pub sequences: Vec<Animation>,
    /// Les corps solides du fichier, chacun avec le nœud qui le porte, dans l'espace du fichier au
    /// repos. Une porte en a deux : le chambranle, fixe, et le battant.
    pub solids: Vec<(Option<usize>, CollisionMesh)>,
}

/// Lit un modèle articulé. Voir [`Articulated`].
pub fn parse_articulated(bytes: &[u8]) -> Result<Articulated, NifError> {
    let (mut model, owners, header, idx) = parse_indexed(bytes)?;
    let (skeleton, rank) = skeleton_of(&idx, &header);
    let world = skeleton.rest_pose();

    for (sub, &shape) in model.submeshes.iter_mut().zip(&owners) {
        if sub.skin.is_some() {
            continue;
        }
        // Le nœud porteur : le plus proche ancêtre nommé. Une forme pend toujours sous un nœud
        // dans les fichiers du jeu ; à défaut, elle reste où elle est.
        let mut at = idx.parents.get(&shape).copied();
        let mut seen = HashSet::new();
        while let Some(block) = at {
            if rank.contains_key(&block) || !seen.insert(block) {
                break;
            }
            at = idx.parents.get(&block).copied();
        }
        let Some(&bone) = at.and_then(|block| rank.get(&block)) else { continue };
        let count = sub.positions.len();
        sub.skin = Some(SkinBinding {
            bones: vec![skeleton.bones[bone].name.clone()],
            inverse_bind: vec![world[bone].inverse()],
            bone_of: vec![[0; BONES_PER_VERTEX]; count],
            weight_of: vec![[1.0, 0.0, 0.0, 0.0]; count],
        });
    }

    let mut hidden = vec![false; skeleton.bones.len()];
    for (&block, &bone) in &rank {
        hidden[bone] = idx.node_flags.get(&block).is_some_and(|flags| flags & 0x0001 != 0);
    }
    let sequences = idx.sequences.iter().map(|s| sequence_animation(&idx, &header, s)).collect();
    let solids = collision_parts(&idx, |_| true)
        .into_iter()
        .filter(|(_, mesh)| !mesh.is_empty())
        .map(|(node, mesh)| (rank.get(&node).copied(), mesh))
        .collect();
    Ok(Articulated { model, skeleton, hidden, sequences, solids })
}

/// Remet tous les quaternions d'une piste dans le même hémisphère.
///
/// `q` et `-q` décrivent la même rotation, et rien n'oblige un fichier à choisir. Mais interpoler
/// entre les deux passe par zéro : le membre fait un tour complet en une image au lieu de ne pas
/// bouger. Il suffit de retourner ceux qui s'opposent à leur prédécesseur.
fn align_quaternions(curve: &mut Curve<4>) {
    let values: &mut dyn Iterator<Item = &mut [f32; 4]> = match curve {
        Curve::Keys(keys) => &mut keys.iter_mut().map(|(_, q)| q),
        Curve::Spline { control, .. } => &mut control.iter_mut(),
        Curve::Silent | Curve::Fixed(_) => return,
    };
    let mut previous = [1.0f32, 0.0, 0.0, 0.0];
    for q in values {
        if (0..4).map(|a| q[a] * previous[a]).sum::<f32>() < 0.0 {
            *q = q.map(|v| -v);
        }
        previous = *q;
    }
}

/// Pose les bornes temporelles d'une spline, quelle que soit sa dimension.
trait SplineBounds {
    fn set_bounds(&mut self, start: f32, stop: f32);
}

impl<const N: usize> SplineBounds for Curve<N> {
    fn set_bounds(&mut self, from: f32, to: f32) {
        if let Self::Spline { start, stop, .. } = self {
            (*start, *stop) = (from, to);
        }
    }
}

// --- Squelette et habillage ------------------------------------------------------------------

/// Nombre d'os qui peuvent tirer sur un même sommet.
///
/// Le format n'impose pas de limite ; les corps du jeu, eux, ne dépassent jamais quatre os, et
/// c'est aussi ce que sait faire le matériel. Au-delà, on garde les quatre poids les plus forts,
/// ce qui déplace un sommet de bien moins que l'épaisseur de la peau.
pub const BONES_PER_VERTEX: usize = 4;

/// Un os : son nom, son parent, et sa pose de repos.
#[derive(Debug, Clone)]
pub struct Bone {
    /// Nom du `NiNode` — `Bip01 L UpperArm` et compagnie. C'est la **seule** chose qui relie un
    /// maillage à un squelette : les deux vivent dans des fichiers séparés, sans références
    /// croisées, et le jeu les rapproche par ce nom.
    pub name: String,
    /// Rang du parent dans `Skeleton::bones`, toujours plus petit que le sien : parcourir le
    /// tableau dans l'ordre suffit donc à composer les poses monde en une seule passe.
    pub parent: Option<usize>,
    /// Position au repos, dans le repère du parent.
    pub rest: NifTransform,
}

/// Le squelette d'un fichier NIF : ses nœuds nommés, mis à plat.
#[derive(Debug, Clone, Default)]
pub struct Skeleton {
    pub bones: Vec<Bone>,
}

impl Skeleton {
    pub fn find(&self, name: &str) -> Option<usize> {
        self.bones.iter().position(|b| b.name.eq_ignore_ascii_case(name))
    }

    /// Compose les poses monde d'une pose locale donnée os par os.
    ///
    /// Une seule passe suffit parce que `parent` pointe toujours vers un rang déjà calculé.
    pub fn to_world(&self, local: &[NifTransform]) -> Vec<NifTransform> {
        let mut world = Vec::with_capacity(self.bones.len());
        for (number, bone) in self.bones.iter().enumerate() {
            let here = local.get(number).copied().unwrap_or(bone.rest);
            world.push(match bone.parent {
                Some(parent) => NifTransform::combine(&world[parent], &here),
                None => here,
            });
        }
        world
    }

    /// La pose de repos elle-même, en coordonnées monde.
    pub fn rest_pose(&self) -> Vec<NifTransform> {
        self.to_world(&self.bones.iter().map(|b| b.rest).collect::<Vec<_>>())
    }

    /// Un os et toute sa descendance, du plus proche de la racine au plus lointain.
    ///
    /// Tourner un membre ne se limite jamais à son os : la tête entraîne le crâne et les mèches,
    /// l'épaule entraîne tout le bras. Comme les os sont rangés parents avant enfants, une seule
    /// passe suffit à les recenser.
    pub fn descendants(&self, name: &str) -> Vec<usize> {
        let Some(root) = self.find(name) else { return Vec::new() };
        let mut found = vec![root];
        for (number, bone) in self.bones.iter().enumerate().skip(root + 1) {
            if bone.parent.is_some_and(|p| found.contains(&p)) {
                found.push(number);
            }
        }
        found
    }
}

/// Comment un maillage se rattache à un squelette.
///
/// Les sommets d'une forme habillée ne sont pas dans le repère de leur nœud, mais dans celui du
/// squelette, en pose de repos — ce que le format appelle l'espace de peau. Les déplacer revient
/// à les ramener dans le repère de chaque os (`inverse_bind`), à les y laisser suivre l'os dans
/// sa pose courante, puis à mélanger les résultats selon les poids.
#[derive(Debug, Clone, Default)]
pub struct SkinBinding {
    /// Nom de chaque os qui tire sur cette forme.
    pub bones: Vec<String>,
    /// Passage de l'espace de peau au repère de l'os, au repos. Même longueur que `bones`.
    pub inverse_bind: Vec<NifTransform>,
    /// Par sommet : les rangs dans `bones` des os qui le tirent.
    pub bone_of: Vec<[u8; BONES_PER_VERTEX]>,
    /// Par sommet : leurs poids, de somme 1.
    pub weight_of: Vec<[f32; BONES_PER_VERTEX]>,
}

/// Volume dans lequel un système de particules fait naître ses particules, dans le repère de
/// son nœud émetteur.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EmitterShape {
    /// Émetteur ponctuel, ou volume non reconnu.
    Point,
    Box { width: f32, height: f32, depth: f32 },
    Sphere { radius: f32 },
    Cylinder { radius: f32, height: f32 },
}

/// Un système de particules du fichier, réduit à ce qu'il faut pour le simuler.
///
/// Le NIF décrit un système comme un `NiParticleSystem` (la géométrie, vide au repos) plus une
/// pile de *modificateurs* : un émetteur, une mort par âge, une gravité, un fondu... On ne
/// retient que les modificateurs qui changent visiblement le résultat.
#[derive(Debug, Clone)]
pub struct NifParticleSystem {
    /// Position de l'émetteur dans l'espace du fichier.
    pub origin: [f32; 3],
    /// Rotation du nœud émetteur : les angles d'émission sont exprimés dans son repère.
    pub rotation: [[f32; 3]; 3],
    /// Nombre maximal de particules vivantes, tel que dimensionné dans le fichier.
    pub max_particles: u32,
    /// Particules émises par seconde (`NiPSysEmitterCtlr`). `None` quand le fichier ne le dit
    /// pas : il faut alors se rabattre sur la capacité, ce qui sature le système.
    pub birth_rate: Option<f32>,
    /// `true` quand l'émetteur attend qu'on joue une animation du modèle : lancement de fusée,
    /// tir de canon, porte d'abri. Au repos, le jeu le laisse éteint (voir [`awaits_trigger`]).
    pub awaits_trigger: bool,
    pub texture: Option<String>,
    pub additive: bool,
    pub emitter: EmitterShape,
    /// Vitesse initiale et son amplitude de variation aléatoire.
    pub speed: f32,
    pub speed_variation: f32,
    /// Angle par rapport à l'axe Z de l'émetteur, et sa variation.
    pub declination: f32,
    pub declination_variation: f32,
    /// Angle autour de l'axe Z de l'émetteur, et sa variation.
    pub planar_angle: f32,
    pub planar_angle_variation: f32,
    pub color: [f32; 4],
    pub radius: f32,
    pub radius_variation: f32,
    pub life_span: f32,
    pub life_span_variation: f32,
    /// Accélération constante, dans l'espace monde (`NiPSysGravityModifier`).
    pub gravity: [f32; 3],
    /// Durées d'apparition et de disparition en fondu (`NiPSysGrowFadeModifier`).
    pub grow_time: f32,
    pub fade_time: f32,
    /// Taille au premier et au dernier instant, en part de la pleine taille. Une fumée de camp naît
    /// à 0,45 : partie de zéro, sa colonne finissait en pointe au-dessus du foyer.
    pub base_scale: f32,
    /// Dégradé de couleur et d'opacité sur la vie de la particule
    /// (`BSPSysSimpleColorModifier`). Absent sur les systèmes qui n'en portent pas.
    pub color_curve: Option<ParticleColorCurve>,
    /// Surface de naissance d'un `NiPSysMeshEmitter`, dans le repère de l'émetteur.
    ///
    /// Vide pour tous les autres émetteurs, qui décrivent leur volume par des dimensions.
    pub emitter_mesh: Vec<[[f32; 3]; 3]>,
    /// Opacité du système au fil du temps (`NiAlphaController` sur son matériau).
    ///
    /// Un système de particules de Fallout n'est pas forcément allumé en permanence, et le
    /// supposer donne des monstruosités : la bourrasque `SandDust02` posée le long des routes de
    /// la Mojave porte une courbe qui plafonne à **5 %** d'opacité pendant trois secondes, puis
    /// reste nulle les trente-neuf autres secondes de son cycle. Jouée, c'est un souffle de
    /// poussière ; ignorée, c'est un mur beige planté en travers de la route en permanence.
    pub alpha: FloatTrack,
    /// Nœuds animés qui portent l'émetteur, du plus proche au plus lointain.
    ///
    /// Un tourbillon de poussière n'a pour ainsi dire pas de géométrie : ce qu'on en voit, ce
    /// sont ses deux systèmes de particules. C'est donc son *émetteur* qu'il faut promener le
    /// long du chemin, et les particules déjà nées restent où elles sont — ce qui donne
    /// exactement la traînée qu'on attend d'un tourbillon traversant la route.
    pub motion: Vec<NodeMotion>,
    /// Vignettes de la texture, `[u, largeur, v, hauteur]` (`NiPSysData`, *Subtexture Offsets*).
    ///
    /// Une particule sur deux ne montre qu'**une case** de sa texture : sur les 1 579 tampons de
    /// particules du jeu, 651 découpent la leur en 2 à 16 vignettes (283 en 4×4, 202 en 2×2,
    /// 142 en 8). Sans elles chaque particule affichait la planche entière — quatre ou seize
    /// volutes collées en paquet, ou un rectangle de flammes juxtaposées. Vide : la texture
    /// entière, comme avant.
    pub atlas: Vec<[f32; 4]>,
    /// Rotation des particules dans le plan de l'écran (`NiPSysRotationModifier`, 343 fichiers
    /// sur 388). `None` : elles restent droites.
    pub spin: Option<ParticleSpin>,
}

/// Angle et vitesse de rotation au départ d'une particule, en radians et radians par seconde.
///
/// Mesuré sur les 1 387 modificateurs du jeu : la vitesse médiane est de 0,17 rad/s (dix degrés
/// par seconde), et la moitié tire leur angle de départ dans ±π — un nuage de volutes toutes
/// orientées pareil se repère au premier coup d'œil.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ParticleSpin {
    pub speed: f32,
    pub speed_variation: f32,
    pub angle: f32,
    pub angle_variation: f32,
    /// La moitié des particules tourne dans l'autre sens.
    pub random_sign: bool,
}

impl NifParticleSystem {
    /// Durée de vie maximale d'une particule : sert à dimensionner le débit d'émission et la
    /// sphère englobante du système.
    pub fn max_life(&self) -> f32 {
        (self.life_span + self.life_span_variation.abs()).max(0.05)
    }

    /// Vitesse maximale atteignable au départ.
    pub fn max_speed(&self) -> f32 {
        self.speed + self.speed_variation.abs()
    }
}

// --- Collision -------------------------------------------------------------------------------

/// Facteur qui ramène les longueurs Havok en unités du jeu.
///
/// Havok travaille en mètres, Gamebryo en unités Bethesda, et le pont entre les deux est une
/// constante du moteur. Mesurée plutôt que reprise : sur les **5 416** axes où la géométrie
/// visible et la coque de collision d'un même fichier sont toutes deux mesurables, le rapport de
/// leurs étendues a pour médiane **7,0023**. Les écarts restants ne sont pas du bruit d'échelle
/// mais des coques volontairement plus simples que le maillage — un rocher dont les aspérités ne
/// sont pas dans la collision.
const HAVOK_SCALE: f32 = 7.0;

/// Où `bhkRigidBody` range sa transformation, en octets depuis le début du bloc.
///
/// Ce qui précède — forme, filtre de collision, type de phase large, propriétés `hkWorldObject`,
/// puis une douzaine de champs que le format ne nomme pas — dépend de la version, et les compter
/// serait un pari. L'offset a donc été trouvé par la mesure : sur les 808 modèles du monde
/// extérieur qui ont un `bhkRigidBodyT` unique et un maillage mesurable, lire la translation ici
/// aligne la coque sur le maillage dans **59,2 %** des cas, contre **37,3 %** sans transformation
/// du tout et au mieux 17,8 % pour n'importe quel autre offset. Aucun autre candidat n'améliore
/// le témoin.
///
/// Suivent seize octets de translation (un `Vector4` dont le `w` est nul) puis seize de rotation
/// (un quaternion `x, y, z, w`).
const RIGID_BODY_TRANSFORM: usize = 52;

/// Régimes de mouvement de Havok (`hkMotionType`) qui nous concernent.
///
/// Les dix valeurs disent comment le moteur physique intègre le corps ; deux seulement nous
/// intéressent, parce qu'elles disent qu'il n'y a rien à intégrer du tout. `FIXED` est le décor
/// — murs, rochers, bâtiments. `KEYFRAMED` est ce que le jeu déplace lui-même par script :
/// portes, ascenseurs, plateformes. Tout le reste tombe et culbute.
const MOTION_KEYFRAMED: u8 = 6;
const MOTION_FIXED: u8 = 7;
/// La dernière valeur valide de l'énumération, qui sert de contrôle de lecture.
const MOTION_CHARACTER: u8 = 9;

/// Un `bhkRigidBody` décodé : sa forme, la transformation qu'il lui applique, et son régime.
#[derive(Debug, Clone, Copy)]
struct RigidBody {
    shape: i32,
    /// La couche de collision du jeu : ce que le corps arrête, ou n'arrête pas.
    layer: u8,
    local: NifTransform,
    /// `None` quand les champs de mouvement n'ont rien donné de plausible — à ne pas confondre
    /// avec un corps fixe, sous peine de mesurer ses propres replis.
    motion: Option<RigidBodyMotion>,
}

/// Ce que le fichier dit du mouvement d'un corps.
#[derive(Debug, Clone, Copy)]
pub struct RigidBodyMotion {
    /// Masse telle que l'éditeur la donne, nulle pour un corps fixe. Les chiffres se lisent comme
    /// des kilogrammes sans en être : la cuillère pèse 2, l'assiette 6, le pneu 85, la moto 600 et
    /// le camion de pompiers 1 000. Les rapports sont justes, l'échelle est celle de Havok.
    pub mass: f32,
    /// Frottement de glissement, sans dimension. Un baril, fait pour rouler, descend à 0,08 là où
    /// la plupart des objets restent à 0,50.
    pub friction: f32,
    /// Part de la vitesse rendue par un rebond, de 0 (mou) à 1 (parfaitement élastique).
    pub restitution: f32,
    /// Le régime que Havok applique au corps : 1 dynamique, 2 et 3 inertie sphérique, 4 et 5
    /// inertie de boîte, 6 piloté par une animation, 7 fixe, 8 boîte plate, 9 personnage.
    ///
    /// La Mojave n'en emploie que cinq : 2 102 corps fixes, 311 en inertie de boîte, 48 pilotés,
    /// 11 en inertie sphérique et 2 en boîte plate.
    pub system: u8,
    /// Le corps est-il libre de bouger ? Faux pour le décor et pour ce que le jeu pilote.
    pub dynamic: bool,
}

impl Default for RigidBodyMotion {
    /// Le repli est le décor : un corps qu'on n'a pas su lire ne doit surtout pas se mettre à
    /// tomber, alors qu'un objet mobile resté fixe ne fait que ce que le moteur faisait déjà.
    fn default() -> Self {
        Self { mass: 0.0, friction: 0.5, restitution: 0.3, system: MOTION_FIXED, dynamic: false }
    }
}

/// Une soupe de collision telle qu'un bloc la range : ses sommets, puis ses faces.
type TriangleSoup = (Vec<[f32; 3]>, Vec<[u32; 3]>);

/// Types de blocs qui rattachent une forme de collision à un nœud du graphe.
const COLLISION_OBJECT_TYPES: &[&str] = &[
    "bhkCollisionObject",
    "bhkNiCollisionObject",
    "bhkBlendCollisionObject",
    "bhkPCollisionObject",
    "bhkSPCollisionObject",
];

/// La forme de collision d'un fichier, réduite à une soupe de triangles.
///
/// Le jeu décrit ses collisions de plusieurs façons — soupe de triangles, boîte, coque convexe,
/// capsule — mais une seule pèse : sur les 119 383 objets posés dans le monde extérieur,
/// **92 258** portent un `bhkPackedNiTriStripsShape`, contre 7 108 pour la coque convexe et 1 158
/// pour la boîte. Et 18 743 n'ont aucune collision du tout : ce sont les buissons de créosote,
/// les cactus et les plants desséchés, que le jeu laisse traverser.
///
/// Tout est ramené à des triangles dans l'espace du fichier : le reste du moteur n'a alors qu'une
/// seule forme à savoir tester, et la même soupe sert au décor fixe comme aux portes.
#[derive(Debug, Clone, Default)]
pub struct CollisionMesh {
    /// Sommets en unités du jeu, dans l'espace du fichier.
    pub vertices: Vec<[f32; 3]>,
    /// Trois indices dans `vertices` par triangle.
    pub triangles: Vec<[u32; 3]>,
    /// Ce que le corps rigide dit de son mouvement, ou `None` si la lecture n'a rien donné de
    /// plausible — auquel cas l'objet reste du décor.
    pub motion: Option<RigidBodyMotion>,
}

impl CollisionMesh {
    pub fn is_empty(&self) -> bool {
        self.triangles.is_empty()
    }

    /// Boîte englobante, ou `None` si la soupe est vide.
    pub fn bounds(&self) -> Option<([f32; 3], [f32; 3])> {
        let first = *self.vertices.first()?;
        let mut min = first;
        let mut max = first;
        for v in &self.vertices {
            for a in 0..3 {
                min[a] = min[a].min(v[a]);
                max[a] = max[a].max(v[a]);
            }
        }
        Some((min, max))
    }

    /// Ajoute une soupe transformée par `t`, en décalant ses indices.
    fn extend(&mut self, vertices: &[[f32; 3]], triangles: &[[u32; 3]], t: &NifTransform) {
        let base = self.vertices.len() as u32;
        self.vertices.extend(vertices.iter().map(|&v| t.apply_point(v)));
        self.triangles
            .extend(triangles.iter().map(|&[a, b, c]| [a + base, b + base, c + base]));
    }
}

/// Le contenu affichable d'un fichier NIF.
#[derive(Debug, Clone, Default)]
pub struct NifModel {
    pub submeshes: Vec<NifSubMesh>,
    /// Systèmes de particules du fichier, déjà ramenés dans l'espace du fichier.
    pub particle_systems: Vec<NifParticleSystem>,
    /// Ce contre quoi le joueur bute. Vide pour la végétation, qui se traverse.
    pub collision: CollisionMesh,
    /// La transformation propre du nœud racine, telle que le fichier la donne. Les sommets ne
    /// la portent pas — une référence posée dans le monde la remplace —, mais une pièce accrochée
    /// à un os, comme les yeux à la tête, la garde : c'est elle qui l'oriente dans le repère de
    /// l'os. `None` quand elle vaut l'identité ou que le fichier n'a pas de nœud.
    pub root: Option<NifTransform>,
    /// L'os qui porte le modèle entier, quand le fichier le nomme (`NiStringExtraData` appelé
    /// `Prn`) : `Bip01 Head` pour un casque, `Bip01 L ForeTwist` pour le Pip-Boy.
    pub carrier: Option<String>,
    /// Les effets que le fichier appelle sans les contenir (`BSValueNode` nommé `AddOnNode…`) : le
    /// numéro d'un record `ADDN`, et l'endroit où le poser. Les flammes d'un baril sont là.
    pub addons: Vec<(i32, NifTransform)>,
    /// Où brille la lumière d'un `LIGH` qui a un modèle (nœud `AttachLight`).
    pub light: Option<[f32; 3]>,
}

impl NifParticleSystem {
    /// Le même système, accroché à un nœud d'un autre modèle.
    pub fn attached(&self, at: &NifTransform) -> Self {
        let scale = at.scale.abs().max(1e-3);
        Self {
            origin: at.apply_point(self.origin),
            rotation: mat3_mul(&at.rotation, &self.rotation),
            gravity: at.apply_normal_unscaled(self.gravity),
            emitter: scale_shape(self.emitter, scale),
            speed: self.speed * scale,
            speed_variation: self.speed_variation * scale,
            radius: self.radius * scale,
            radius_variation: self.radius_variation * scale,
            ..self.clone()
        }
    }
}

impl NifModel {
    pub fn is_empty(&self) -> bool {
        self.submeshes.iter().all(|s| s.positions.is_empty()) && self.particle_systems.is_empty()
    }

    pub fn vertex_count(&self) -> usize {
        self.submeshes.iter().map(|s| s.positions.len()).sum()
    }

    pub fn triangle_count(&self) -> usize {
        self.submeshes.iter().map(|s| s.triangle_count()).sum()
    }

    /// Boîte englobante de tout le modèle, dans l'espace du fichier.
    pub fn bounding_box(&self) -> ([f32; 3], [f32; 3]) {
        let mut min = [f32::MAX; 3];
        let mut max = [f32::MIN; 3];
        let mut any = false;
        for sub in &self.submeshes {
            for p in &sub.positions {
                any = true;
                for i in 0..3 {
                    min[i] = min[i].min(p[i]);
                    max[i] = max[i].max(p[i]);
                }
            }
        }
        if !any {
            return ([0.0; 3], [0.0; 3]);
        }
        (min, max)
    }

    /// Centre et rayon de la sphère englobante (cadrage automatique de la caméra, culling).
    pub fn bounding_sphere(&self) -> ([f32; 3], f32) {
        if self.is_empty() {
            return ([0.0, 0.0, 0.0], 1.0);
        }
        let (min, max) = self.bounding_box();
        let center = [
            (min[0] + max[0]) * 0.5,
            (min[1] + max[1]) * 0.5,
            (min[2] + max[2]) * 0.5,
        ];
        let mut radius: f32 = 0.0;
        for sub in &self.submeshes {
            for p in &sub.positions {
                let d = ((p[0] - center[0]).powi(2) + (p[1] - center[1]).powi(2) + (p[2] - center[2]).powi(2)).sqrt();
                radius = radius.max(d);
            }
        }
        (center, radius.max(0.001))
    }
}

// --- Transformations -----------------------------------------------------------------------

/// Transformation locale Gamebryo : rotation 3x3 (lignes) + translation + échelle **uniforme**
/// (le format ne connaît pas l'échelle non uniforme). Cf. le compound `NiTransform` :
///   monde = rotation * (échelle * local) + translation
#[derive(Debug, Clone, Copy)]
pub struct NifTransform {
    pub rotation: [[f32; 3]; 3],
    pub translation: [f32; 3],
    pub scale: f32,
}

impl NifTransform {
    pub fn identity() -> Self {
        Self {
            rotation: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            translation: [0.0, 0.0, 0.0],
            scale: 1.0,
        }
    }

    /// Vrai si la transformation ne change rien, aux arrondis du fichier près.
    pub fn is_identity(&self) -> bool {
        let identity = Self::identity();
        let near = |a: f32, b: f32| (a - b).abs() < 1e-5;
        (0..3).all(|r| (0..3).all(|c| near(self.rotation[r][c], identity.rotation[r][c])))
            && self.translation.iter().all(|&t| near(t, 0.0))
            && near(self.scale, 1.0)
    }

    /// Compose la transformation d'un enfant (exprimée dans l'espace de son parent) avec celle
    /// du parent :
    ///   R = R_parent * R_enfant
    ///   T = T_parent + R_parent * (S_parent * T_enfant)
    ///   S = S_parent * S_enfant
    pub fn combine(parent: &NifTransform, child: &NifTransform) -> NifTransform {
        let rotation = mat3_mul(&parent.rotation, &child.rotation);
        let scaled = [
            child.translation[0] * parent.scale,
            child.translation[1] * parent.scale,
            child.translation[2] * parent.scale,
        ];
        let rotated = mat3_apply(&parent.rotation, scaled);
        NifTransform {
            rotation,
            translation: [
                parent.translation[0] + rotated[0],
                parent.translation[1] + rotated[1],
                parent.translation[2] + rotated[2],
            ],
            scale: parent.scale * child.scale,
        }
    }

    pub fn apply_point(&self, p: [f32; 3]) -> [f32; 3] {
        let scaled = [p[0] * self.scale, p[1] * self.scale, p[2] * self.scale];
        let r = mat3_apply(&self.rotation, scaled);
        [r[0] + self.translation[0], r[1] + self.translation[1], r[2] + self.translation[2]]
    }

    /// Applique la seule rotation, sans normaliser : pour un vecteur dont la longueur a un sens
    /// physique (une accélération, par exemple).
    fn apply_normal_unscaled(&self, v: [f32; 3]) -> [f32; 3] {
        mat3_apply(&self.rotation, v)
    }

    /// L'opération inverse d'`apply_point`, **sans** défaire l'échelle.
    ///
    /// C'est ce qu'il faut pour ramener une géométrie d'émission dans le repère de son système :
    /// les dimensions des autres émetteurs sont elles aussi laissées à l'échelle du fichier, et
    /// c'est la mise en scène qui applique ensuite celle de la référence.
    fn local_unscaled(&self, p: [f32; 3]) -> [f32; 3] {
        let d = [
            p[0] - self.translation[0],
            p[1] - self.translation[1],
            p[2] - self.translation[2],
        ];
        // La rotation est orthonormale : sa transposée est son inverse.
        std::array::from_fn(|axis| {
            self.rotation[0][axis] * d[0]
                + self.rotation[1][axis] * d[1]
                + self.rotation[2][axis] * d[2]
        })
    }

    /// Les normales ne subissent que la rotation. L'échelle NIF étant uniforme, pas besoin de
    /// la matrice inverse-transposée qu'exigerait une échelle non uniforme.
    pub fn apply_normal(&self, n: [f32; 3]) -> [f32; 3] {
        let r = mat3_apply(&self.rotation, n);
        let len = (r[0] * r[0] + r[1] * r[1] + r[2] * r[2]).sqrt();
        if len > 1e-6 { [r[0] / len, r[1] / len, r[2] / len] } else { r }
    }

    /// `true` si la transformation inverse l'orientation (échelle négative) : dans ce cas les
    /// triangles doivent être retournés pour que le culling reste correct.
    fn flips_winding(&self) -> bool {
        let m = &self.rotation;
        let det = m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
            - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
            + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0]);
        det * self.scale < 0.0
    }

    /// La transformation réciproque.
    ///
    /// La rotation étant orthonormale, son inverse est sa transposée ; le reste suit.
    pub fn inverse(&self) -> Self {
        let mut rotation = [[0.0f32; 3]; 3];
        for i in 0..3 {
            for j in 0..3 {
                rotation[i][j] = self.rotation[j][i];
            }
        }
        let scale = match self.scale.abs() > 1e-9 {
            true => 1.0 / self.scale,
            false => 1.0,
        };
        let back = mat3_apply(&rotation, self.translation);
        Self { rotation, translation: std::array::from_fn(|a| -back[a] * scale), scale }
    }

    /// Reconstruit une transformation à partir d'un quaternion `(w, x, y, z)`, d'une translation
    /// et d'une échelle. C'est sous cette forme que les animations rangent les rotations d'os.
    pub fn from_quaternion(q: [f32; 4], translation: [f32; 3], scale: f32) -> Self {
        // Renormaliser n'est pas un excès de prudence : les quaternions des .kf sont quantifiés,
        // et une norme qui dérive de 1 % se lit comme une échelle de 1 % sur l'os *et sur toute
        // sa descendance*. Sur une chaîne bassin -> épaule -> coude -> poignet, ça se cumule.
        let n = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
        let [w, x, y, z] = match n > 1e-6 {
            true => std::array::from_fn(|a| q[a] / n),
            false => [1.0, 0.0, 0.0, 0.0],
        };
        Self {
            rotation: [
                [1.0 - 2.0 * (y * y + z * z), 2.0 * (x * y - z * w), 2.0 * (x * z + y * w)],
                [2.0 * (x * y + z * w), 1.0 - 2.0 * (x * x + z * z), 2.0 * (y * z - x * w)],
                [2.0 * (x * z - y * w), 2.0 * (y * z + x * w), 1.0 - 2.0 * (x * x + y * y)],
            ],
            translation,
            scale,
        }
    }

    /// Le quaternion `(w, x, y, z)` de la rotation, pour pouvoir l'interpoler.
    ///
    /// Une matrice ne s'interpole pas : la moyenne de deux rotations n'en est pas une, et
    /// mélanger deux poses terme à terme donne un personnage écrasé. Le quaternion, lui, se prête
    /// à la moyenne — d'où ce retour en arrière, la pose venant d'un `from_quaternion`.
    ///
    /// La méthode de Shepperd : on choisit celle des quatre composantes qui est la plus grande,
    /// pour ne jamais diviser par un nombre proche de zéro.
    pub fn to_quaternion(&self) -> [f32; 4] {
        let m = &self.rotation;
        let trace = m[0][0] + m[1][1] + m[2][2];

        if trace > 0.0 {
            let s = (trace + 1.0).sqrt() * 2.0;
            return [
                s / 4.0,
                (m[2][1] - m[1][2]) / s,
                (m[0][2] - m[2][0]) / s,
                (m[1][0] - m[0][1]) / s,
            ];
        }
        // La diagonale dominante désigne l'axe sur lequel s'appuyer.
        let axis = (0..3).max_by(|&a, &b| m[a][a].total_cmp(&m[b][b])).unwrap_or(0);
        let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
        let s = (1.0 + m[axis][axis] - m[u][u] - m[v][v]).max(0.0).sqrt() * 2.0;
        if s < 1e-6 {
            return [1.0, 0.0, 0.0, 0.0];
        }
        let mut q = [(m[v][u] - m[u][v]) / s, 0.0, 0.0, 0.0];
        q[1 + axis] = s / 4.0;
        q[1 + u] = (m[u][axis] + m[axis][u]) / s;
        q[1 + v] = (m[axis][v] + m[v][axis]) / s;
        q
    }
}

fn mat3_mul(a: &[[f32; 3]; 3], b: &[[f32; 3]; 3]) -> [[f32; 3]; 3] {
    let mut out = [[0.0f32; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            out[i][j] = a[i][0] * b[0][j] + a[i][1] * b[1][j] + a[i][2] * b[2][j];
        }
    }
    out
}

fn mat3_apply(m: &[[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

// --- Curseur de lecture --------------------------------------------------------------------

/// Curseur séquentiel sur un buffer en mémoire (les données ont déjà été extraites et
/// décompressées par le VFS : plus aucune IO disque ici).
struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn seek(&mut self, pos: usize) -> Result<(), NifError> {
        if pos > self.data.len() {
            return Err(NifError::UnexpectedEof);
        }
        self.pos = pos;
        Ok(())
    }

    fn skip(&mut self, n: usize) -> Result<(), NifError> {
        self.seek(self.pos.checked_add(n).ok_or(NifError::UnexpectedEof)?)
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], NifError> {
        let end = self.pos.checked_add(n).ok_or(NifError::UnexpectedEof)?;
        if end > self.data.len() {
            return Err(NifError::UnexpectedEof);
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_u8(&mut self) -> Result<u8, NifError> {
        Ok(self.take(1)?[0])
    }

    fn read_bool(&mut self) -> Result<bool, NifError> {
        Ok(self.read_u8()? != 0)
    }

    fn read_u16(&mut self) -> Result<u16, NifError> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn read_u32(&mut self) -> Result<u32, NifError> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_i32(&mut self) -> Result<i32, NifError> {
        Ok(self.read_u32()? as i32)
    }

    fn read_f32(&mut self) -> Result<f32, NifError> {
        let b = self.take(4)?;
        Ok(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_vec3(&mut self) -> Result<[f32; 3], NifError> {
        Ok([self.read_f32()?, self.read_f32()?, self.read_f32()?])
    }

    /// Suite de `Ref` précédée de son compte.
    fn read_ref_list(&mut self) -> Result<Vec<i32>, NifError> {
        let n = self.read_u32()? as usize;
        // Garde-fou : un compte aberrant sur un fichier corrompu ne doit pas réserver des Go.
        if n > self.data.len() / 4 {
            return Err(NifError::Malformed("liste de références plus longue que le fichier"));
        }
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            out.push(self.read_i32()?);
        }
        Ok(out)
    }

    /// HeaderString / LineString : texte brut jusqu'au premier `\n` (non inclus).
    fn read_line(&mut self) -> Result<String, NifError> {
        let start = self.pos;
        while self.pos < self.data.len() {
            if self.data[self.pos] == b'\n' {
                let line = String::from_utf8_lossy(&self.data[start..self.pos]).into_owned();
                self.pos += 1;
                return Ok(line);
            }
            self.pos += 1;
        }
        Err(NifError::UnexpectedEof)
    }

    /// SizedString : un u32 de longueur suivi des octets bruts (pas de terminateur nul).
    fn read_sized_string(&mut self) -> Result<String, NifError> {
        let len = self.read_u32()? as usize;
        Ok(String::from_utf8_lossy(self.take(len)?).into_owned())
    }

    /// ExportString (spécifique Bethesda) : un octet de longueur, terminateur nul inclus.
    fn read_export_string(&mut self) -> Result<String, NifError> {
        let len = self.read_u8()? as usize;
        let bytes = self.take(len)?;
        let bytes = if bytes.last() == Some(&0) { &bytes[..bytes.len() - 1] } else { bytes };
        Ok(String::from_utf8_lossy(bytes).into_owned())
    }
}

// --- En-tête -------------------------------------------------------------------------------

struct NifHeader {
    block_types: Vec<String>,
    block_type_index: Vec<u16>,
    block_offsets: Vec<usize>,
    block_sizes: Vec<u32>,
    strings: Vec<String>,
    bs_version: u32,
}

impl NifHeader {
    fn block_type(&self, index: usize) -> &str {
        self.block_type_index
            .get(index)
            .and_then(|&t| self.block_types.get(t as usize))
            .map(|s| s.as_str())
            .unwrap_or("")
    }

    fn block_count(&self) -> usize {
        self.block_offsets.len()
    }

    /// Position du dernier champ d'un bloc, quand ce champ est une référence sur quatre octets.
    ///
    /// Certains blocs Havok rangent la référence qui nous intéresse **en dernier**, derrière des
    /// champs dont la présence dépend de la version. Compter les octets depuis le début serait
    /// fragile ; compter quatre octets depuis la fin ne l'est pas, la table `Block Size` de
    /// l'en-tête donnant la taille exacte de chaque bloc.
    fn last_ref_offset(&self, index: usize) -> Option<usize> {
        let size = *self.block_sizes.get(index)? as usize;
        let start = *self.block_offsets.get(index)?;
        (size >= 4).then_some(start + size - 4)
    }
}

fn parse_header(c: &mut Cursor) -> Result<NifHeader, NifError> {
    let header_string = c.read_line()?;
    if !header_string.starts_with("Gamebryo File Format") {
        return Err(NifError::NotAGamebryoFile);
    }

    let version = c.read_u32()?;
    if version != NIF_VERSION_FO_NV {
        return Err(NifError::UnsupportedVersion(version));
    }

    if c.read_u8()? != 1 {
        return Err(NifError::UnsupportedEndianness);
    }

    let user_version = c.read_u32()?;
    if user_version != NIF_USER_VERSION_FALLOUT {
        return Err(NifError::UnsupportedUserVersion(user_version));
    }

    let num_blocks = c.read_u32()? as usize;

    // BSStreamHeader : systématique sur les NIF Bethesda de cette version.
    let bs_version = c.read_u32()?;
    let _author = c.read_export_string()?;
    if bs_version > 130 {
        let _unknown = c.read_u32()?;
    }
    if bs_version < 131 {
        let _process_script = c.read_export_string()?;
    }
    let _export_script = c.read_export_string()?;
    if bs_version >= 103 {
        let _max_filepath = c.read_export_string()?;
    }

    let num_block_types = c.read_u16()? as usize;
    let mut block_types = Vec::with_capacity(num_block_types);
    for _ in 0..num_block_types {
        block_types.push(c.read_sized_string()?);
    }

    let mut block_type_index = Vec::with_capacity(num_blocks);
    for _ in 0..num_blocks {
        block_type_index.push(c.read_u16()?);
    }

    // Table « Block Size » : présente depuis la 20.2.0.5, c'est elle qui permet de sauter
    // n'importe quel bloc sans savoir le décoder.
    let mut block_sizes = Vec::with_capacity(num_blocks);
    for _ in 0..num_blocks {
        block_sizes.push(c.read_u32()?);
    }

    let num_strings = c.read_u32()? as usize;
    let _max_string_length = c.read_u32()?;
    if num_strings > c.data.len() / 4 {
        return Err(NifError::Malformed("table de chaînes plus longue que le fichier"));
    }
    let mut strings = Vec::with_capacity(num_strings);
    for _ in 0..num_strings {
        strings.push(c.read_sized_string()?);
    }

    let num_groups = c.read_u32()? as usize;
    c.skip(num_groups * 4)?;

    // Positions absolues de chaque bloc, cumulées à partir des tailles déclarées.
    let mut block_offsets = Vec::with_capacity(num_blocks);
    let mut running = c.pos;
    for i in 0..num_blocks {
        block_offsets.push(running);
        running += block_sizes[i] as usize;
        if running > c.data.len() {
            return Err(NifError::Malformed("table Block Size dépasse la fin du fichier"));
        }
    }

    Ok(NifHeader { block_types, block_type_index, block_offsets, block_sizes, strings, bs_version })
}

// --- Blocs ---------------------------------------------------------------------------------

/// En-tête `NiAVObject`, commune à tout bloc du graphe de scène (nœuds et formes).
struct AvObject {
    /// Index du nom dans la table de chaînes de l'en-tête, ou -1.
    ///
    /// C'est par ce nom, et non par une référence, qu'une `NiControllerSequence` désigne les
    /// nœuds qu'elle anime : sans lui, impossible de savoir lequel des douze nœuds listés par un
    /// `NiMultiTargetTransformController` reçoit quelle piste.
    name: i32,
    flags: u32,
    transform: NifTransform,
    properties: Vec<i32>,
    /// `bhk*CollisionObject` attaché au nœud, ou -1. C'est par là qu'on entre dans la partie
    /// Havok du fichier, qui vit à côté du graphe de scène et n'a aucun sommet en commun avec lui.
    collision: i32,
}

fn parse_avobject(c: &mut Cursor, bs_version: u32) -> Result<AvObject, NifError> {
    // NiObjectNET
    let name = c.read_i32()?;
    let _extra_data = c.read_ref_list()?;
    let _controller = c.read_i32()?;

    // NiAVObject. Attention : depuis la 20.2.0.7 avec BSVersion > 26 — donc pour tout
    // Fallout 3 / New Vegas, qui sont en BSVersion 34 — `Flags` fait 4 octets et non 2.
    // Le lire sur 2 octets décale tout le reste du bloc (translation, rotation, échelle,
    // nombre de propriétés) et rend l'en-tête entière ininterprétable.
    let flags = if bs_version > 26 { c.read_u32()? } else { c.read_u16()? as u32 };
    let translation = c.read_vec3()?;
    let rotation = [c.read_vec3()?, c.read_vec3()?, c.read_vec3()?];
    let scale = c.read_f32()?;
    let properties = c.read_ref_list()?;
    let collision = c.read_i32()?;

    Ok(AvObject {
        name,
        flags,
        transform: NifTransform { rotation, translation, scale },
        properties,
        collision,
    })
}

/// Lit l'en-tête `NiObjectNET` (nom, extra data, contrôleur), commune à tous les objets nommés.
/// Renvoie la référence du premier contrôleur de la chaîne, ou `-1` s'il n'y en a pas.
fn parse_niobjectnet(c: &mut Cursor) -> Result<i32, NifError> {
    let _name = c.read_i32()?;
    let _extra_data = c.read_ref_list()?;
    c.read_i32()
}

/// Idem, quand la chaîne de contrôleurs ne nous intéresse pas.
fn skip_niobjectnet(c: &mut Cursor) -> Result<(), NifError> {
    parse_niobjectnet(c).map(|_| ())
}

/// Ce qu'on retient d'un bloc `NiProperty`, une fois décodé.
#[derive(Debug, Clone)]
enum Property {
    /// `BSShaderPPLightingProperty` : pointe vers un `BSShaderTextureSet`, avec le premier mot de
    /// drapeaux du shader (`BSShaderFlags`).
    ShaderTextureSet(i32, u32, f32),
    /// `BSShaderNoLightingProperty` : porte directement son chemin de texture, et se dessine
    /// sans éclairage.
    ShaderTextureFile(String, Option<Falloff>, u32),
    /// `TallGrassShaderProperty` : même forme de bloc, mais la surface reste éclairée.
    ///
    /// C'est le shader de toute l'herbe du jeu, et la différence n'est pas cosmétique : traitée
    /// comme auto-illuminée, une touffe garde sa couleur de plein jour à minuit.
    GrassTextureFile(String),
    /// `NiTexturingProperty` (meshes anciens) : pointe vers un `NiSourceTexture`.
    TexturingBase(i32),
    /// `NiAlphaProperty` : drapeaux de mélange/test + seuil.
    Alpha { flags: u16, threshold: u8 },
    /// `NiStencilProperty` : mode de dessin (face avant / arrière / les deux).
    Stencil { flags: u16 },
    /// `NiMaterialProperty` : l'opacité, et l'intensité de l'auto-illumination.
    Material { alpha: f32, emissive: f32, color: [f32; 3], gloss: f32 },
}

/// Ce qu'un contrôleur scalaire fait varier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FloatControllerKind {
    /// `NiAlphaController` : opacité du matériau.
    Alpha,
    /// `NiTextureTransformController`, translation : `0` = axe U, `1` = axe V.
    UvTranslate(usize),
    /// Idem, mise à l'échelle des coordonnées.
    UvScale(usize),
    /// Idem, rotation des coordonnées autour du centre de la texture.
    UvRotate,
    /// `NiMaterialColorController` sur la couleur émissive.
    Color,
    /// `BSMaterialEmittanceMultController` : la force de cette lumière.
    Force,
    /// Une couleur ambiante, diffuse ou spéculaire : lue pour ne pas rompre la chaîne.
    Other,
}

/// Un contrôleur qui déplace des nœuds : `NiTransformController` (un seul nœud, avec son propre
/// interpolateur) ou `NiMultiTargetTransformController` (une liste de nœuds, dont les pistes
/// viennent des séquences du `NiControllerManager`).
#[derive(Debug, Clone)]
struct TransformController {
    /// Nœuds pilotés.
    targets: Vec<i32>,
    /// Interpolateur direct, ou `-1` quand ce sont les séquences qui portent les clés.
    interpolator: i32,
    /// Bornes temporelles du contrôleur. Servent à parcourir un chemin quand le fichier ne
    /// fournit pas sa courbe de pourcentage.
    start: f32,
    stop: f32,
    /// Le contrôleur rejoue-t-il indéfiniment ? (bits 1-2 des drapeaux `NiTimeController` :
    /// `0` = boucle, `1` = aller-retour, `2` = une seule fois).
    looping: bool,
}

/// Une `NiControllerSequence` : une animation nommée, jouée par le `NiControllerManager`.
#[derive(Debug, Clone)]
struct Sequence {
    /// Index de son nom dans la table de chaînes de l'en-tête.
    name: i32,
    /// `0` = boucle, `1` = aller-retour, `2` = jouée une seule fois.
    cycle: u32,
    start: f32,
    stop: f32,
    /// Blocs animés : `(contrôleur, interpolateur, nom du nœud visé)`. Le contrôleur vaut `-1`
    /// dans les fichiers d'animation, qui n'en contiennent aucun.
    controlled: Vec<(i32, i32, i32)>,
    /// Le bloc `NiTextKeyExtraData` de ses repères datés, ou `-1`.
    text_keys: i32,
}

/// Un `NiTimeController` à valeur scalaire, réduit à ce qui nous sert.
#[derive(Debug, Clone, Copy)]
struct FloatController {
    kind: FloatControllerKind,
    /// Maillon suivant de la chaîne de contrôleurs de l'objet.
    next: i32,
    /// `NiInterpolator` qui fournit les valeurs. Peut être un interpolateur de mélange vide
    /// quand un `NiControllerManager` pilote l'objet — voir `BlockIndex::sequenced`.
    interpolator: i32,
}

/// Tout ce qu'on a pu extraire des blocs du fichier lors du survol initial.
#[derive(Default)]
struct BlockIndex {
    /// Transformation du premier nœud racine, avant qu'elle ne soit remise à l'identité.
    root: Option<NifTransform>,
    /// L'os nommé par le `Prn` du fichier.
    carrier: Option<String>,
    /// Transformation locale des nœuds et des formes.
    transforms: HashMap<usize, NifTransform>,
    /// La séquence qui se joue sans qu'on la demande : son nom finit par `Idle`, ou elle est seule.
    ambient: Option<usize>,
    /// Propriétés portées par les nœuds. Elles s'appliquent à tout leur sous-arbre : c'est la
    /// règle du format, et c'est là que beaucoup de maillages — les effets en particulier —
    /// rangent leur `NiAlphaProperty` plutôt que sur chaque forme.
    node_properties: HashMap<usize, Vec<i32>>,
    /// Drapeaux `NiAVObject` des nœuds. Le bit 0 masque tout le sous-arbre.
    node_flags: HashMap<usize, u32>,
    /// Enfants de chaque nœud.
    children: HashMap<usize, Vec<i32>>,
    /// Parent de chaque bloc (déduit de `children`).
    parents: HashMap<usize, usize>,
    /// Formes : index -> (référence vers son bloc de données, propriétés, drapeaux).
    shapes: Vec<ShapeRef>,
    /// Propriétés décodées, par index de bloc.
    properties: HashMap<usize, Property>,
    /// `BSShaderTextureSet` : index -> liste des textures (0 = diffuse, 1 = normale...).
    texture_sets: HashMap<usize, Vec<String>>,
    /// `NiSourceTexture` : index -> chemin du fichier.
    source_textures: HashMap<usize, String>,
    /// Sous-arbres de collision, à ne jamais afficher.
    collision_roots: HashSet<usize>,
    /// `BSDismemberSkinInstance` dont **toutes** les parties sont des capuchons de démembrement.
    /// Les formes qui s'y rattachent ne se montrent qu'une fois le membre arraché.
    dismember_caps: HashSet<usize>,
    /// `NiSkinInstance` et `BSDismemberSkinInstance` décodés, par index de bloc.
    skins: HashMap<usize, SkinRef>,
    /// Systèmes de particules repérés.
    particle_systems: Vec<ParticleSystemRef>,
    /// Modificateurs décodés, par index de bloc.
    modifiers: HashMap<usize, Modifier>,
    /// `NiPSysData` : index -> nombre maximal de particules vivantes.
    psys_capacity: HashMap<usize, u32>,
    /// `NiPSysData` : index -> vignettes de la texture, quand il y en a plusieurs.
    psys_atlas: HashMap<usize, Vec<[f32; 4]>>,
    /// `NiPSysEmitterCtlr` : (système visé, bloc du contrôleur, interpolateur qui porte le débit
    /// d'émission). Résolu après le survol : l'interpolateur peut venir plus loin dans le
    /// fichier, et le bloc du contrôleur sert à retrouver ses clés dans la séquence d'animation.
    birth_controllers: Vec<(usize, usize, i32)>,
    /// `NiPSysEmitterCtlr` : bloc du contrôleur -> interpolateur de sa visibilité, l'interrupteur
    /// qui dit si l'émetteur crache ou se tait.
    emitter_visibility: HashMap<usize, i32>,
    /// `NiBoolInterpolator` et `NiBoolTimelineInterpolator` : index -> (valeur figée, données).
    bool_interpolators: HashMap<usize, (bool, i32)>,
    /// `NiBoolData` : index -> clés `(instant, valeur)`.
    bool_data: HashMap<usize, Vec<(f32, bool)>>,
    /// Particules émises par seconde, par index de système.
    birth_rates: HashMap<usize, f32>,
    /// Systèmes dont l'émetteur reste éteint tant qu'aucune séquence n'est déclenchée.
    awaiting_trigger: HashSet<usize>,

    // --- Animation ---
    /// Premier contrôleur de la chaîne attachée à un bloc `NiObjectNET`.
    controller_of: HashMap<usize, i32>,
    /// Contrôleurs scalaires décodés, par index de bloc.
    float_controllers: HashMap<usize, FloatController>,
    /// `NiFloatInterpolator` : index -> (valeur constante, référence vers ses `NiFloatData`).
    /// La valeur constante sert quand l'interpolateur n'a pas de clés, ce qui est le cas
    /// courant pour un débit d'émission.
    float_interpolators: HashMap<usize, (f32, i32)>,
    /// `NiFloatData` : index -> clés de la piste.
    float_data: HashMap<usize, FloatTrack>,
    /// Interpolateurs qu'une `NiControllerSequence` associe à un contrôleur donné.
    ///
    /// Quand un `NiControllerManager` pilote le fichier, le contrôleur ne pointe plus vers ses
    /// clés mais vers un `NiBlendFloatInterpolator` vide : ce sont les séquences qui portent les
    /// vraies pistes. Cette table refait le lien, par référence de contrôleur.
    ///
    /// La liste compte, elle n'est pas décorative : un même contrôleur peut figurer plusieurs
    /// fois dans une séquence, une entrée par grandeur qu'il pilote. Un `NiPSysEmitterCtlr` en a
    /// deux — le débit d'émission et la visibilité — et n'en garder qu'une revient à tirer à pile
    /// ou face.
    sequenced: HashMap<usize, Vec<i32>>,
    /// Les contrôleurs qu'une séquence au moins pilote en boucle : les autres attendent leur heure.
    looping: HashSet<usize>,

    // --- Animation de nœud ---
    /// Nom d'un nœud -> son bloc. Le premier trouvé gagne : les doublons de nom sont des
    /// marqueurs d'éditeur, jamais des nœuds animés.
    node_by_name: HashMap<i32, usize>,
    /// La relation inverse : bloc -> index de son nom dans la table de chaînes. Nécessaire pour
    /// l'habillage, qui désigne ses os par référence de bloc mais doit les retrouver par nom
    /// dans un squelette venu d'un **autre** fichier.
    name_of_node: HashMap<usize, i32>,
    /// Les `BSValueNode` visibles et leur valeur.
    addons: Vec<(usize, i32)>,
    /// Contrôleurs de transformation, par index de bloc.
    transform_controllers: HashMap<usize, TransformController>,
    /// `NiTransformInterpolator` : index -> référence vers ses `NiTransformData`.
    transform_interpolators: HashMap<usize, i32>,
    /// La pose que porte le `NiTransformInterpolator` lui-même : translation, puis rotation
    /// `(w, x, y, z)`, chacune absente quand le jeu l'a laissée à `-FLT_MAX`. Voir
    /// [`fixed_pose`].
    transform_poses: HashMap<usize, (Option<[f32; 3]>, Option<[f32; 4]>)>,
    /// `NiBSplineCompTransformInterpolator` : index -> ses bornes et ses coefficients.
    spline_interpolators: HashMap<usize, SplineInterpolator>,
    /// `NiBSplineBasisData` : index -> nombre de points de contrôle.
    spline_basis: HashMap<usize, u32>,
    /// `NiBSplineData` : index -> les entiers courts où tous les canaux puisent leurs points.
    spline_data: HashMap<usize, Vec<i16>>,
    /// `NiPathInterpolator` : index -> (chemin `NiPosData`, courbe de pourcentage `NiFloatData`).
    path_interpolators: HashMap<usize, (i32, i32)>,
    /// `NiLookAtInterpolator` : index -> le `NiPoint3Interpolator` qui déplace son nœud. Ce que vise
    /// la caméra de la roulette est un autre nœud, qui a sa propre piste.
    look_at_interpolators: HashMap<usize, i32>,
    /// `NiPoint3Interpolator` : index -> ses `NiPosData`.
    point_interpolators: HashMap<usize, i32>,
    /// `NiTransformData` : index -> (clés de translation, piste d'échelle).
    transform_data: HashMap<usize, TransformKeys>,
    /// `NiPosData` : index -> points de contrôle du chemin.
    pos_data: HashMap<usize, Vec<(f32, [f32; 3])>>,
    /// Animations nommées du fichier, dans l'ordre où elles y figurent.
    sequences: Vec<Sequence>,
    /// `NiTextKeyExtraData` : index -> repères `(instant, texte)`.
    text_keys: HashMap<usize, Vec<(f32, String)>>,
    /// Mouvements des nœuds déjà rapportés à leur pose de repos dans le fichier.
    node_motion: HashMap<usize, NodeMotion>,

    // --- Collision ---
    /// Nœuds qui portent un objet de collision : (nœud, référence de l'objet).
    collision_attachments: Vec<(usize, i32)>,
    /// `bhk*CollisionObject` : index -> référence du corps.
    collision_bodies: HashMap<usize, i32>,
    /// `bhkRigidBody(T)` : index -> forme, transformation propre au corps, et régime de mouvement.
    rigid_bodies: HashMap<usize, RigidBody>,
    /// Formes qui n'en enveloppent qu'une autre : `bhkMoppBvTreeShape` et ses semblables.
    /// L'arbre MOPP qu'elles portent n'est qu'un index d'accélération, sans géométrie propre.
    shape_wrappers: HashMap<usize, i32>,
    /// `bhkListShape` : index -> les formes qu'elle réunit.
    shape_lists: HashMap<usize, Vec<i32>>,
    /// `bhkPackedNiTriStripsShape` : index -> référence de ses données.
    packed_shapes: HashMap<usize, i32>,
    /// `hkPackedNiTriStripsData` : index -> (sommets en unités Havok, triangles).
    packed_data: HashMap<usize, TriangleSoup>,
    /// `bhkConvexVerticesShape` et `bhkBoxShape` : index -> leur surface, ramenée à des triangles.
    ///
    /// À part des soupes parce que seuls les [`Articulated`] s'en servent : c'est sous cette forme
    /// que sont rangés les battants de porte et les couvercles (1 408 et 263 des portes posées),
    /// mais aussi les bouteilles et les boîtes de conserve, que le reste du moteur laisse à la
    /// physique ou se laisse traverser.
    convex_shapes: HashMap<usize, TriangleSoup>,
    /// `bhkConvexTransformShape` et `bhkTransformShape` : index -> la forme et où elle la pose.
    placed_shapes: HashMap<usize, (i32, NifTransform)>,
    /// Matières Havok de toutes les coques, un bit par numéro.
    matters: u32,
}

struct ShapeRef {
    index: usize,
    data_ref: i32,
    /// `NiSkinInstance` qui habille la forme, ou -1. Seul son type nous intéresse : un
    /// `BSDismemberSkinInstance` dit quelles parties du corps la forme représente, et donc si
    /// elle n'est qu'un capuchon de démembrement.
    skin_ref: i32,
    properties: Vec<i32>,
    flags: u32,
    /// Nom de la forme dans la table des chaînes, ou -1.
    name: i32,
}

/// Un `NiParticleSystem` repéré dans le fichier, avant résolution de ses modificateurs.
struct ParticleSystemRef {
    index: usize,
    data_ref: i32,
    modifiers: Vec<i32>,
    properties: Vec<i32>,
    flags: u32,
}

/// Ce qu'on retient d'un `NiPSysModifier`.
#[derive(Debug, Clone, Copy)]
enum Modifier {
    Emitter(EmitterParams),
    /// Accélération constante, et le nœud dans le repère duquel elle est écrite (-1 : le système).
    Gravity(i32, [f32; 3]),
    GrowFade { grow_time: f32, fade_time: f32, base_scale: f32 },
    ColorCurve(ParticleColorCurve),
    Spin(ParticleSpin),
}

/// Couleur et opacité d'une particule au fil de sa vie (`BSPSysSimpleColorModifier`).
///
/// C'est ce bloc qui fait la différence entre une volute de poussière et une tache blanche : sans
/// lui, une particule naît, vit et meurt à pleine opacité. Les artistes de Fallout s'en servent
/// systématiquement sur les effets d'ambiance — la particule apparaît transparente, se teinte en
/// traversant trois couleurs, puis s'efface.
///
/// Tous les seuils sont des **fractions de la durée de vie**, entre 0 et 1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ParticleColorCurve {
    /// Fin du fondu d'apparition, et début du fondu de disparition.
    pub fade_in: f32,
    pub fade_out: f32,
    /// Début et fin de la transition de la première couleur vers la deuxième.
    pub color1: (f32, f32),
    /// Idem, de la deuxième vers la troisième.
    pub color2: (f32, f32),
    pub colors: [[f32; 4]; 3],
}

impl ParticleColorCurve {
    /// Garde-fou : un bloc mal aligné donne des flottants aberrants, qu'il vaut mieux ignorer que
    /// laisser teinter tout un effet.
    fn is_plausible(&self) -> bool {
        let bounded = |v: f32| v.is_finite() && (-0.01..=1.01).contains(&v);
        bounded(self.fade_in)
            && bounded(self.fade_out)
            && [self.color1, self.color2].iter().all(|&(a, b)| bounded(a) && bounded(b))
            && self.colors.iter().flatten().all(|&c| c.is_finite() && (-0.01..=8.0).contains(&c))
    }

    /// Couleur à l'âge relatif `t` (0 = naissance, 1 = mort), fondus compris.
    pub fn sample(&self, t: f32) -> [f32; 4] {
        let t = t.clamp(0.0, 1.0);

        // Trois paliers séparés par deux transitions. Hors des transitions, la couleur tient.
        let ramp = |(start, end): (f32, f32)| {
            if t <= start {
                0.0
            } else if t >= end || end <= start {
                1.0
            } else {
                (t - start) / (end - start)
            }
        };
        let mut color = mix4(self.colors[0], self.colors[1], ramp(self.color1));
        color = mix4(color, self.colors[2], ramp(self.color2));

        // Les deux fondus sont indépendants du dégradé de couleur : ils ne touchent que l'alpha.
        let fade_in = if self.fade_in > 0.0 { (t / self.fade_in).min(1.0) } else { 1.0 };
        let fade_out = if self.fade_out < 1.0 {
            ((1.0 - t) / (1.0 - self.fade_out)).min(1.0)
        } else {
            1.0
        };
        color[3] *= fade_in * fade_out;
        color
    }
}

fn mix4(a: [f32; 4], b: [f32; 4], k: f32) -> [f32; 4] {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * k)
}

#[derive(Debug, Clone, Copy)]
struct EmitterParams {
    speed: f32,
    speed_variation: f32,
    declination: f32,
    declination_variation: f32,
    planar_angle: f32,
    planar_angle_variation: f32,
    color: [f32; 4],
    radius: f32,
    radius_variation: f32,
    life_span: f32,
    life_span_variation: f32,
    shape: EmitterShape,
    /// Bloc de la géométrie sur laquelle naissent les particules (`NiPSysMeshEmitter`), ou -1.
    mesh: i32,
}

/// Survol de tous les blocs : on se positionne sur chacun via `block_offsets` et on décode
/// uniquement ceux dont on comprend le début. Un bloc mal décodé est simplement ignoré (on ne
/// dépend jamais de la position du curseur d'un bloc à l'autre).
fn index_blocks(c: &mut Cursor, header: &NifHeader) -> BlockIndex {
    let mut idx = BlockIndex::default();

    for i in 0..header.block_count() {
        let type_name = header.block_type(i);
        if c.seek(header.block_offsets[i]).is_err() {
            continue;
        }

        let is_collision_root = type_name == COLLISION_NODE_TYPE;
        if is_collision_root {
            idx.collision_roots.insert(i);
        }

        if NODE_TYPES.contains(&type_name) || is_collision_root {
            if let Ok(av) = parse_avobject(c, header.bs_version) {
                idx.transforms.insert(i, av.transform);
                idx.node_flags.insert(i, av.flags);
                if av.name >= 0 {
                    idx.node_by_name.entry(av.name).or_insert(i);
                    idx.name_of_node.insert(i, av.name);
                }
                if av.collision >= 0 {
                    idx.collision_attachments.push((i, av.collision));
                }
                if !av.properties.is_empty() {
                    idx.node_properties.insert(i, av.properties);
                }
                if let Ok(children) = c.read_ref_list() {
                    idx.children.insert(i, children);
                }
                if type_name == "BSValueNode"
                    && av.flags & 0x0001 == 0
                    && let Some(value) = value_of_node(c, header, i)
                {
                    idx.addons.push((i, value));
                }
            }
        } else if SHAPE_TYPES.contains(&type_name) {
            if let Ok(av) = parse_avobject(c, header.bs_version) {
                // `NiGeometry` : la donnée d'abord, l'habillage ensuite.
                if let Ok(data_ref) = c.read_i32() {
                    idx.transforms.insert(i, av.transform);
                    if av.name >= 0 {
                        idx.node_by_name.entry(av.name).or_insert(i);
                    }
                    if av.collision >= 0 {
                        idx.collision_attachments.push((i, av.collision));
                    }
                    idx.shapes.push(ShapeRef {
                        index: i,
                        data_ref,
                        skin_ref: c.read_i32().unwrap_or(-1),
                        properties: av.properties,
                        flags: av.flags,
                        name: av.name,
                    });
                }
            }
        } else if type_name == "NiSkinInstance" || type_name == "BSDismemberSkinInstance" {
            if let Some(skin) = parse_skin_instance(c, type_name == "BSDismemberSkinInstance") {
                if skin.all_caps {
                    idx.dismember_caps.insert(i);
                }
                idx.skins.insert(i, skin);
            }
        } else if COLLISION_OBJECT_TYPES.contains(&type_name) {
            if let Some(body) = parse_collision_object(c) {
                idx.collision_bodies.insert(i, body);
            }
        } else if let Some(body) = parse_rigid_body(c, type_name, header.block_offsets[i]) {
            idx.rigid_bodies.insert(i, body);
        } else if type_name == "bhkMoppBvTreeShape" || type_name == "bhkBvTreeShape" {
            // L'arbre MOPP est un index d'accélération, pas une géométrie : la forme réelle est
            // la première référence du bloc, et c'est tout ce qu'on en tire.
            if let Ok(shape) = c.read_i32() {
                idx.shape_wrappers.insert(i, shape);
            }
        } else if type_name == "bhkConvexVerticesShape" {
            idx.matters |= peek_matter(c);
            if let Some(hull) = parse_convex_vertices(c) {
                idx.convex_shapes.insert(i, hull);
            }
        } else if type_name == "bhkSphereShape" || type_name == "bhkCapsuleShape" {
            idx.matters |= peek_matter(c);
        } else if type_name == "bhkBoxShape" {
            idx.matters |= peek_matter(c);
            if let Some(hull) = parse_box_shape(c) {
                idx.convex_shapes.insert(i, hull);
            }
        } else if type_name == "bhkConvexTransformShape" || type_name == "bhkTransformShape" {
            if let Some(placed) = parse_transform_shape(c) {
                idx.placed_shapes.insert(i, placed);
            }
        } else if type_name == "bhkListShape" {
            if let Ok(shapes) = c.read_ref_list() {
                idx.shape_lists.insert(i, shapes);
            }
        } else if type_name == "bhkPackedNiTriStripsShape" {
            // Ce bloc range sa donnée en dernier, derrière des champs dont la présence dépend de
            // la version : on la lit donc depuis la fin. Cf. `NifHeader::last_ref_offset`.
            let data = header.last_ref_offset(i).and_then(|at| {
                c.seek(at).ok()?;
                c.read_i32().ok()
            });
            if let Some(data) = data {
                idx.packed_shapes.insert(i, data);
            }
        } else if type_name == "hkPackedNiTriStripsData" {
            if let Some(soup) = parse_packed_data(c) {
                idx.packed_data.insert(i, soup);
                idx.matters |= packed_matters(c).unwrap_or(0);
            }
        } else if PARTICLE_SYSTEM_TYPES.contains(&type_name) {
            if let Some(system) = parse_particle_system(c, header, i) {
                idx.transforms.insert(i, system.0);
                idx.particle_systems.push(system.1);
            }
        } else if type_name == "NiPSysData" || type_name == "NiParticlesData" {
            // À tester **avant** le préfixe `NiPSys` ci-dessous, dont ce nom fait partie.
            // Seule la capacité nous intéresse : c'est `NiGeometryData::Num Vertices`, qui
            // dimensionne le tampon de particules du fichier.
            if let (Ok(_group_id), Ok(capacity)) = (c.read_i32(), c.read_u16()) {
                idx.psys_capacity.insert(i, capacity as u32);
            }
            if type_name == "NiPSysData"
                && let Some(atlas) = header.block_offsets.get(i).and_then(|&start| parse_atlas(c, start, header.block_sizes[i]))
            {
                idx.psys_atlas.insert(i, atlas);
            }
        } else if matches!(type_name, "NiPSysEmitterCtlr" | "BSPSysMultiTargetEmitterCtlr") {
            // À tester **avant** le préfixe `NiPSys` ci-dessous, qui l'avalerait : c'est un
            // contrôleur, pas un modificateur, et `parse_modifier` le rejetterait en silence.
            // C'est ce bloc qui porte le vrai débit d'émission ; sans lui on retombe sur la
            // capacité du tampon, et chaque effet part saturé. La variante de Bethesda, celle des
            // effets partagés du dossier `MPS`, a les mêmes champs et deux de plus à la fin.
            if let Some((target, interpolator, visibility)) = parse_emitter_ctlr(c) {
                idx.birth_controllers.push((target, i, interpolator));
                idx.emitter_visibility.insert(i, visibility);
            }
        } else if type_name.starts_with("NiPSys") || type_name.starts_with("BSPSys") {
            // Les deux préfixes coexistent : Bethesda a ajouté ses propres modificateurs à côté
            // de ceux de Gamebryo, et le dégradé de couleur — celui qui décide qu'une particule
            // de poussière est translucide — est l'un des siens.
            if let Some(modifier) = parse_modifier(c, type_name) {
                idx.modifiers.insert(i, modifier);
            }
        } else if type_name.ends_with("Property") {
            // `parse_property` lit l'en-tête `NiObjectNET` avant de savoir s'il sait décoder la
            // suite : même quand il renonce, la chaîne de contrôleurs est acquise et vaut d'être
            // gardée, car c'est elle qui anime le sous-maillage.
            match parse_property(c, type_name, header) {
                Some((prop, controller)) => {
                    idx.properties.insert(i, prop);
                    idx.controller_of.insert(i, controller);
                }
                None => {
                    let _ = c.seek(header.block_offsets[i]);
                    if let Ok(controller) = parse_niobjectnet(c) {
                        idx.controller_of.insert(i, controller);
                    }
                }
            }
        } else if let Some(controller) = parse_transform_controller(c, type_name) {
            idx.transform_controllers.insert(i, controller);
        } else if matches!(type_name, "NiTransformInterpolator" | "BSRotAccumTransfInterpolator") {
            // Les mêmes champs. Le second, propre à Bethesda, ajoute sa rotation d'un tour de boucle à
            // l'autre : c'est la roue du Securitron, que `mtforward.kf` laissait immobile.
            if let Some((pose, data)) = fixed_pose(c) {
                idx.transform_poses.insert(i, pose);
                idx.transform_interpolators.insert(i, data);
            }
        } else if type_name == "NiPathInterpolator" {
            // Drapeaux, direction et angle d'inclinaison, lissage, axe suivi : cinq champs de
            // mise en scène de la courbe, dont aucun ne change la trajectoire elle-même.
            if let (Ok(()), Ok(path), Ok(percent)) = (c.skip(16), c.read_i32(), c.read_i32()) {
                idx.path_interpolators.insert(i, (path, percent));
            }
        } else if type_name == "NiLookAtInterpolator" {
            // Drapeaux, cible et son nom, puis une pose de repos.
            if let (Ok(()), Ok(points)) = (c.skip(42), c.read_i32()) {
                idx.look_at_interpolators.insert(i, points);
            }
        } else if type_name == "NiPoint3Interpolator" {
            if let (Ok(()), Ok(data)) = (c.skip(12), c.read_i32()) {
                idx.point_interpolators.insert(i, data);
            }
        } else if type_name == "NiBSplineCompTransformInterpolator" {
            if let Some(spline) = parse_spline_interpolator(c) {
                idx.spline_interpolators.insert(i, spline);
            }
        } else if type_name == "NiBSplineBasisData" {
            if let Ok(points) = c.read_u32() {
                idx.spline_basis.insert(i, points);
            }
        } else if type_name == "NiBSplineData" {
            if let Some(packed) = parse_spline_data(c) {
                idx.spline_data.insert(i, packed);
            }
        } else if type_name == "NiTransformData" {
            if let Some(data) = parse_transform_data(c) {
                idx.transform_data.insert(i, data);
            }
        } else if type_name == "NiPosData" {
            if let Some(keys) = read_key_group::<3>(c) {
                idx.pos_data.insert(i, keys);
            }
        } else if let Some(controller) = parse_float_controller(c, type_name) {
            idx.float_controllers.insert(i, controller);
        } else if type_name == "NiFloatInterpolator" {
            // `Value` (valeur figée quand il n'y a pas de clés) puis la référence aux données.
            if let (Ok(value), Ok(data)) = (c.read_f32(), c.read_i32()) {
                idx.float_interpolators.insert(i, (value, data));
            }
        } else if type_name == "NiBoolInterpolator" || type_name == "NiBoolTimelineInterpolator" {
            if let (Ok(value), Ok(data)) = (c.read_u8(), c.read_i32()) {
                idx.bool_interpolators.insert(i, (value == 1, data));
            }
        } else if type_name == "NiBoolData" {
            if let Some(keys) = parse_bool_data(c) {
                idx.bool_data.insert(i, keys);
            }
        } else if type_name == "NiFloatData" {
            if let Some(track) = parse_float_data(c) {
                idx.float_data.insert(i, track);
            }
        } else if type_name == "NiStringExtraData" {
            // Un nom et une valeur, deux index dans la table de chaînes de l'en-tête.
            if let (Ok(name), Ok(value)) = (c.read_i32(), c.read_i32()) {
                let text = |index: i32| usize::try_from(index).ok().and_then(|i| header.strings.get(i));
                if text(name).is_some_and(|name| name.eq_ignore_ascii_case("prn")) {
                    idx.carrier = text(value).cloned();
                }
            }
        } else if type_name == "NiTextKeyExtraData" {
            if let Some(keys) = parse_text_keys(c, header) {
                idx.text_keys.insert(i, keys);
            }
        } else if type_name == "NiControllerSequence" {
            if let Some(sequence) = parse_controller_sequence(c, header) {
                for &(controller, interpolator, _) in &sequence.controlled {
                    if let Ok(controller) = usize::try_from(controller) {
                        // 2 : jouée une seule fois.
                        if sequence.cycle != 2 {
                            idx.looping.insert(controller);
                        }
                        idx.sequenced.entry(controller).or_default().push(interpolator);
                    }
                }
                idx.sequences.push(sequence);
            }
        } else if type_name == "BSShaderTextureSet" {
            if let Ok(textures) = parse_texture_set(c) {
                idx.texture_sets.insert(i, textures);
            }
        } else if type_name == "NiSourceTexture" {
            if let Ok(Some(path)) = parse_source_texture(c, header) {
                idx.source_textures.insert(i, path);
            }
        }
    }

    for (&node, children) in &idx.children {
        for &child in children {
            if child >= 0 {
                idx.parents.insert(child as usize, node);
            }
        }
    }

    // Second passage : un contrôleur peut précéder son interpolateur dans le fichier.
    for (target, controller, interpolator) in std::mem::take(&mut idx.birth_controllers) {
        // Même détour que pour les contrôleurs de matériau : quand un `NiControllerManager`
        // pilote le fichier, l'interpolateur direct du contrôleur est un interpolateur de
        // mélange sans données, et les vraies clés sont rangées dans la séquence d'animation.
        // Le contrôleur peut figurer plusieurs fois dans la séquence : on retient le premier
        // interpolateur qui soit bien un interpolateur scalaire, et non celui de la visibilité.
        let rate = std::iter::once(interpolator)
            .chain(idx.sequenced.get(&controller).into_iter().flatten().copied())
            .filter_map(|r| usize::try_from(r).ok())
            .filter_map(|r| idx.float_interpolators.get(&r))
            .find_map(|&(value, data)| {
                // Un débit animé (rafales) se résume à sa valeur moyenne : la simulation part du
                // régime permanent, pas de la chronologie exacte de l'effet.
                usize::try_from(data)
                    .ok()
                    .and_then(|data| idx.float_data.get(&data))
                    .filter(|track| !track.is_empty())
                    .map(FloatTrack::mean)
                    .or(Some(value))
            });

        if let Some(rate) = rate.filter(|r| r.is_finite() && *r > 0.0) {
            idx.birth_rates.insert(target, rate);
        }
        if awaits_trigger(&idx, header, controller) {
            idx.awaiting_trigger.insert(target);
        }
    }

    // La transformation propre d'une racine ne compte pas : le moteur l'écrase par celle de la
    // référence posée dans le monde. Vingt-quatre pièces d'intérieur du jeu l'ont pourtant
    // laissée tournée d'un quart de tour — toutes les cloisons « Craftsman » qui font la maison
    // de Doc Mitchell, par exemple —, et l'appliquer en plus de la rotation de la référence
    // retourne leurs murs vers l'extérieur : l'intérieur s'ouvre alors sur le ciel par pans
    // entiers. Les murs voisins, eux, sans rotation dans le fichier, tombaient juste, si bien
    // que les trous suivaient exactement ces pièces-là.
    // Une pièce accrochée à un os, elle, la garde : on la met de côté pour elle (voir
    // `NifModel::root`).
    let roots: Vec<usize> =
        idx.transforms.keys().copied().filter(|i| !idx.parents.contains_key(i)).collect();
    idx.root = roots.iter().min().and_then(|i| idx.transforms.get(i)).copied().filter(|t| !t.is_identity());
    for root in roots {
        idx.transforms.insert(root, NifTransform::identity());
    }

    resolve_node_motion(&mut idx, header);
    let name = |s: &Sequence| usize::try_from(s.name).ok().and_then(|n| header.strings.get(n));
    idx.ambient = idx.sequences.iter().position(|s| name(s).is_some_and(|n| n.to_ascii_lowercase().ends_with("idle")));
    if idx.sequences.len() == 1 {
        idx.ambient = Some(0);
    }
    idx
}

/// Assemble la soupe de collision du fichier, dans son espace et en unités du jeu.
///
/// Le chemin est long mais rectiligne : un nœud du graphe de scène porte un objet de collision,
/// qui désigne un corps rigide, qui désigne une forme, qui peut en envelopper une autre avant de
/// livrer enfin sa soupe de triangles. Trois repères se composent en route — celui du nœud dans
/// le fichier, celui que le corps rigide impose à sa forme, et les longueurs Havok que
/// `HAVOK_SCALE` ramène aux unités du jeu.
///
/// Les formes que l'on ne sait pas lire sont simplement absentes du résultat, sans bruit : ce
/// sont des boîtes, des coques convexes et des capsules, **8 266** placements sur 119 383, et un
/// objet sans collision se traverse au lieu de bloquer à tort.
///
/// Rend un corps par nœud porteur. `convex` y joint les boîtes et les coques convexes, que
/// seules les pièces animées demandent (voir `BlockIndex::convex_shapes`).
fn collision_parts(idx: &BlockIndex, convex: impl Fn(&RigidBody) -> bool) -> Vec<(usize, CollisionMesh)> {
    /// Garde-fou contre un fichier qui se référencerait lui-même en boucle.
    const MAX_DEPTH: usize = 8;

    fn gather(idx: &BlockIndex, shape: i32, at: &NifTransform, depth: usize, convex: bool, out: &mut CollisionMesh) {
        let Ok(shape) = usize::try_from(shape) else {
            return;
        };
        if depth >= MAX_DEPTH {
            return;
        }

        if let Some(&inner) = idx.shape_wrappers.get(&shape) {
            gather(idx, inner, at, depth + 1, convex, out);
        }
        if convex {
            if let Some((vertices, triangles)) = idx.convex_shapes.get(&shape) {
                out.extend(vertices, triangles, at);
            }
            if let Some((inner, placed)) = idx.placed_shapes.get(&shape) {
                gather(idx, *inner, &NifTransform::combine(at, placed), depth + 1, convex, out);
            }
        }
        if let Some(list) = idx.shape_lists.get(&shape) {
            for &inner in list {
                gather(idx, inner, at, depth + 1, convex, out);
            }
        }
        let soup = idx
            .packed_shapes
            .get(&shape)
            .and_then(|&data| usize::try_from(data).ok())
            .and_then(|data| idx.packed_data.get(&data));
        if let Some((vertices, triangles)) = soup {
            out.extend(vertices, triangles, at);
        }
    }

    let mut parts = Vec::new();
    for &(node, object) in &idx.collision_attachments {
        let Some(&body) = usize::try_from(object).ok().and_then(|o| idx.collision_bodies.get(&o))
        else {
            continue;
        };
        let Some(&rigid) = usize::try_from(body).ok().and_then(|b| idx.rigid_bodies.get(&b)) else {
            continue;
        };
        let mut mesh = CollisionMesh { motion: rigid.motion, ..Default::default() };
        let at = NifTransform::combine(&world_transform(idx, node), &rigid.local);
        gather(idx, rigid.shape, &at, 0, convex(&rigid), &mut mesh);
        parts.push((node, mesh));
    }
    parts
}

/// La soupe du fichier entier, tous corps réunis : ce qui suffit à un objet qui ne se déforme pas.
fn resolve_collision(idx: &BlockIndex) -> CollisionMesh {
    /// Les couches du décor qui ne bouge pas : fixe, transparent, arbre, petit et transparent. Les autres sont
    /// animées, libres, ou n'arrêtent personne — les fleurs et les cactus, dont la coque est convexe aussi.
    const STILL: [u8; 4] = [1, 3, 10, 26];
    // 1 192 modèles fixes n'ont que des coques convexes : les colonnes du Gomorrah, les banquettes des
    // restaurants, les pupitres d'abri. On passait au travers.
    let solid = |body: &RigidBody| STILL.contains(&body.layer) && !body.motion.is_some_and(|m| m.dynamic);
    let mut mesh = CollisionMesh::default();
    for (_, part) in collision_parts(idx, solid) {
        mesh.extend(&part.vertices, &part.triangles, &NifTransform::identity());
        // Le régime du **premier** corps fait celui du fichier, qu'il ait apporté de la géométrie
        // ou non. Les objets à plusieurs corps existent, mais aucun ne mélange du décor fixe et
        // des morceaux libres : c'est un seul objet, qui bouge ou ne bouge pas.
        //
        // Ne pas le retenir faute de triangles serait perdre exactement ceux qui nous intéressent :
        // le décor de la Mojave range ses coques en soupes de triangles, mais tout ce qui traîne
        // par terre — canettes, bouteilles, capsules — les range en coques convexes, qu'on ne
        // reconstitue pas encore. Ce sont pourtant les seuls objets libres du jeu.
        if mesh.motion.is_none() {
            mesh.motion = part.motion;
        }
    }
    mesh
}

/// Rattache à chaque nœud du fichier la piste qui le déplace — quand il y a lieu de la jouer.
///
/// Il y a lieu bien plus rarement qu'il n'y paraît. Le format ne distingue pas une animation
/// d'ambiance d'une animation scriptée : la porte d'un baraquement, l'ascenseur d'un silo, le
/// décollage d'un vertibird et la dérive d'un tourbillon de poussière sont tous des pistes de
/// transformation, dans des blocs identiques. Les jouer toutes reviendrait à ouvrir toutes les
/// portes de la Mojave au chargement et à faire décoller les véhicules tout seuls.
///
/// Deux cas, donc, et deux seulement :
///
/// - un `NiTransformController` **autonome** — il porte son propre interpolateur, personne ne le
///   déclenche, il tourne en permanence — à condition que ses drapeaux disent qu'il boucle ;
/// - une séquence `Idle` ou `SpecialIdle` seule et cyclique. C'est le cas de l'enseigne
///   du saloon, mais les portes avec `Open` et `Close` attendent une activation.
fn resolve_node_motion(idx: &mut BlockIndex, header: &NifHeader) {
    /// Valeur de `Cycle Type` qui fait recommencer la séquence indéfiniment.
    const CYCLE_LOOP: u32 = 0;

    let ambient = match idx.sequences.as_slice() {
        [only] if only.cycle == CYCLE_LOOP => usize::try_from(only.name)
            .ok()
            .and_then(|n| header.strings.get(n))
            .filter(|name| name.eq_ignore_ascii_case("Idle") || name.eq_ignore_ascii_case("SpecialIdle"))
            .map(|_| only),
        _ => None,
    };

    // (nœud, interpolateur, bornes temporelles du contrôleur ou de la séquence)
    let mut bound: Vec<(usize, i32, f32, f32)> = Vec::new();
    for (index, controller) in &idx.transform_controllers {
        if controller.interpolator >= 0 {
            if controller.looping {
                let targets = controller.targets.iter().filter_map(|&t| usize::try_from(t).ok());
                bound.extend(targets.map(|t| {
                    (t, controller.interpolator, controller.start, controller.stop)
                }));
            }
            continue;
        }

        let Some(sequence) = ambient else { continue };
        for &(controlled, interpolator, name) in &sequence.controlled {
            // Le nom désigne le nœud ; la liste de cibles du contrôleur sert de contre-épreuve.
            // Les deux doivent concorder, sinon c'est que la séquence parle d'un autre bloc.
            let Some(&node) = idx.node_by_name.get(&name) else { continue };
            if controlled == *index as i32 && controller.targets.contains(&(node as i32)) {
                bound.push((node, interpolator, sequence.start, sequence.stop));
            }
        }
    }

    for (node, interpolator, start, stop) in bound {
        let Ok(interpolator) = usize::try_from(interpolator) else { continue };

        let (translation, scale, rotation) = if let Some(&data) = idx.transform_interpolators.get(&interpolator) {
            let Some(data) = usize::try_from(data).ok().and_then(|d| idx.transform_data.get(&d))
            else {
                continue;
            };
            (
                MotionTrack::new(data.translation.clone(), FloatTrack::default()),
                data.scale.clone(),
                data.rotation.as_slice(),
            )
        } else if let Some(&(path, percent)) = idx.path_interpolators.get(&interpolator) {
            let Some(keys) = usize::try_from(path).ok().and_then(|p| idx.pos_data.get(&p)) else {
                continue;
            };
            // Les clés d'un chemin sont réparties sur un paramètre de 0 à 1 ; c'est la courbe de
            // pourcentage qui les convertit en secondes. Quand elle manque, le contrôleur donne
            // quand même la durée du parcours : un tour complet entre ses deux bornes.
            let fallback = (stop > start && (stop - start).is_finite())
                .then(|| FloatTrack::from_keys(vec![(start, 0.0), (stop, 1.0)]));
            let curve = usize::try_from(percent)
                .ok()
                .and_then(|p| idx.float_data.get(&p))
                .filter(|track| !track.is_empty())
                .cloned()
                .or(fallback);
            match curve.filter(|c| c.duration() > 0.0) {
                Some(curve) => (MotionTrack::new(keys.clone(), curve), FloatTrack::default(), &[][..]),
                None => continue,
            }
        } else {
            continue;
        };

        if let Some(motion) = file_motion(idx, node, translation, scale, rotation, (start, stop)) {
            idx.node_motion.insert(node, motion);
        }
    }
}

/// Décode un `NiParticleSystem` : en-tête `NiAVObject`, puis les champs de `NiGeometry`, puis
/// la liste de ses modificateurs.
///
/// Une ambiguïté du format oblige à un peu de prudence. Entre les données de matériau de
/// `NiGeometry` et le drapeau `World Space` du système se glisse, selon les exports, un booléen
/// `Dirty Flag`. Plutôt que de parier, on tente les deux lectures et on garde celle qui donne
/// une liste de modificateurs cohérente : nombre plausible et références toutes dans les bornes
/// du fichier. Une liste incohérente est le seul symptôme d'un mauvais alignement, et il est
/// fiable — un décalage d'un octet produit presque toujours un compte aberrant.
fn parse_particle_system(
    c: &mut Cursor,
    header: &NifHeader,
    index: usize,
) -> Option<(NifTransform, ParticleSystemRef)> {
    /// Au-delà, c'est que la lecture est désalignée : les systèmes réels en ont 3 à 10.
    const MAX_MODIFIERS: u32 = 32;
    /// Idem pour les matériaux, qui sont presque toujours absents.
    const MAX_MATERIALS: u32 = 8;

    let av = parse_avobject(c, header.bs_version).ok()?;
    let data_ref = c.read_i32().ok()?;
    let _skin_instance = c.read_i32().ok()?;

    let num_materials = c.read_u32().ok()?;
    if num_materials > MAX_MATERIALS {
        return None;
    }
    c.skip(num_materials as usize * 4).ok()?; // noms (index dans la table de chaînes)
    c.skip(num_materials as usize * 4).ok()?; // données supplémentaires
    let _active_material = c.read_i32().ok()?;

    let after_materials = c.pos;
    let block_count = header.block_count() as i32;

    for dirty_flag_bytes in [1usize, 0] {
        c.pos = after_materials;
        if c.skip(dirty_flag_bytes).is_err() {
            continue;
        }
        let (Ok(_world_space), Ok(count)) = (c.read_bool(), c.read_u32()) else { continue };
        if count == 0 || count > MAX_MODIFIERS {
            continue;
        }

        let mut modifiers = Vec::with_capacity(count as usize);
        for _ in 0..count {
            match c.read_i32() {
                Ok(reference) if (-1..block_count).contains(&reference) => modifiers.push(reference),
                _ => break,
            }
        }
        if modifiers.len() == count as usize {
            let system = ParticleSystemRef {
                index,
                data_ref,
                modifiers,
                properties: av.properties,
                flags: av.flags,
            };
            return Some((av.transform, system));
        }
    }

    None
}

/// Décode les modificateurs qui changent visiblement le rendu d'un système.
///
/// Tous partagent la même en-tête `NiPSysModifier` (nom, ordre, cible, actif). Les valeurs sont
/// vérifiées avant d'être acceptées : un émetteur dont la vitesse ou la durée de vie sort des
/// plages physiquement sensées est le signe d'un bloc mal aligné, et il vaut mieux ne rien
/// afficher qu'un nuage de particules aberrant.
fn parse_modifier(c: &mut Cursor, type_name: &str) -> Option<Modifier> {
    // En-tête NiPSysModifier.
    let _name = c.read_u32().ok()?;
    let _order = c.read_u32().ok()?;
    let _target = c.read_i32().ok()?;
    let _active = c.read_bool().ok()?;

    match type_name {
        "NiPSysGravityModifier" => {
            let object = c.read_i32().ok()?;
            let axis = c.read_vec3().ok()?;
            let _decay = c.read_f32().ok()?;
            let strength = c.read_f32().ok()?;
            let force_type = c.read_u32().ok()?;
            // 0 = force planaire, la seule qu'on simule : une accélération constante le long
            // d'un axe. Les forces sphériques (attraction vers un point) sont rares en extérieur.
            if force_type != 0 || !strength.is_finite() || strength.abs() > 100_000.0 {
                return None;
            }
            let length = (axis[0] * axis[0] + axis[1] * axis[1] + axis[2] * axis[2]).sqrt();
            if !(0.001..=10.0).contains(&length) {
                return None;
            }
            Some(Modifier::Gravity(object, [
                axis[0] / length * strength,
                axis[1] / length * strength,
                axis[2] / length * strength,
            ]))
        }

        "BSPSysSimpleColorModifier" => {
            let fade_in = c.read_f32().ok()?;
            let fade_out = c.read_f32().ok()?;
            // Quatre instants qui se suivent. La description courante du format nomme la fin avant
            // le début ; sur les 1 258 dégradés du jeu, 1 237 vont pourtant croissant dans l'ordre
            // du fichier, et aucun dans l'autre. Lus à l'envers, la première couleur, transparente,
            // tenait jusqu'à la fin de sa transition : la fumée de Primm ne se montrait qu'à la
            // moitié de sa vie, dix secondes et 280 unités au-dessus de son foyer.
            let color1_start = c.read_f32().ok()?;
            let color1_end = c.read_f32().ok()?;
            let color2_start = c.read_f32().ok()?;
            let color2_end = c.read_f32().ok()?;
            let mut colors = [[0.0f32; 4]; 3];
            for color in &mut colors {
                for channel in color.iter_mut() {
                    *channel = c.read_f32().ok()?;
                }
            }

            let curve = ParticleColorCurve {
                fade_in,
                fade_out,
                color1: (color1_start, color1_end),
                color2: (color2_start, color2_end),
                colors,
            };
            curve.is_plausible().then_some(Modifier::ColorCurve(curve))
        }

        "NiPSysGrowFadeModifier" => {
            let grow_time = c.read_f32().ok()?;
            let _grow_generation = c.read_u16().ok()?;
            let fade_time = c.read_f32().ok()?;
            let _fade_generation = c.read_u16().ok()?;
            // La taille à la naissance et à la mort, en part de la pleine taille.
            let base_scale = c.read_f32().ok().filter(|s| (0.0..=1.0).contains(s)).unwrap_or(0.0);
            let plausible = |t: f32| t.is_finite() && (0.0..=600.0).contains(&t);
            (plausible(grow_time) && plausible(fade_time)).then_some(Modifier::GrowFade { grow_time, fade_time, base_scale })
        }

        "NiPSysRotationModifier" => {
            let speed = c.read_f32().ok()?;
            let speed_variation = c.read_f32().ok()?;
            let angle = c.read_f32().ok()?;
            let angle_variation = c.read_f32().ok()?;
            let random_sign = c.read_bool().ok()?;
            // Suivent l'axe de rotation et son tirage, sans objet pour un quad face caméra.
            let plausible = |v: f32| v.is_finite() && v.abs() <= 100.0;
            [speed, speed_variation, angle, angle_variation]
                .into_iter()
                .all(plausible)
                .then_some(Modifier::Spin(ParticleSpin { speed, speed_variation, angle, angle_variation, random_sign }))
        }

        _ if type_name.ends_with("Emitter") => parse_emitter(c, type_name).map(Modifier::Emitter),

        _ => None,
    }
}

fn parse_emitter(c: &mut Cursor, type_name: &str) -> Option<EmitterParams> {
    let speed = c.read_f32().ok()?;
    let speed_variation = c.read_f32().ok()?;
    let declination = c.read_f32().ok()?;
    let declination_variation = c.read_f32().ok()?;
    let planar_angle = c.read_f32().ok()?;
    let planar_angle_variation = c.read_f32().ok()?;
    let color = [
        c.read_f32().ok()?,
        c.read_f32().ok()?,
        c.read_f32().ok()?,
        c.read_f32().ok()?,
    ];
    let radius = c.read_f32().ok()?;
    let radius_variation = c.read_f32().ok()?;
    let life_span = c.read_f32().ok()?;
    let life_span_variation = c.read_f32().ok()?;

    // `NiPSysVolumeEmitter` insère une référence vers l'objet qui porte le volume, avant les
    // dimensions. `NiPSysMeshEmitter` range autre chose : la liste des géométries dont la surface
    // sert de lieu de naissance.
    let mut mesh = -1;
    let shape = match type_name {
        "NiPSysBoxEmitter" => {
            let _emitter_object = c.read_i32().ok()?;
            EmitterShape::Box {
                width: c.read_f32().ok()?,
                height: c.read_f32().ok()?,
                depth: c.read_f32().ok()?,
            }
        }
        "NiPSysSphereEmitter" => {
            let _emitter_object = c.read_i32().ok()?;
            EmitterShape::Sphere { radius: c.read_f32().ok()? }
        }
        "NiPSysCylinderEmitter" => {
            let _emitter_object = c.read_i32().ok()?;
            EmitterShape::Cylinder {
                radius: c.read_f32().ok()?,
                height: c.read_f32().ok()?,
            }
        }
        // Les particules naissent sur la surface d'une géométrie du même fichier. Le bloc liste
        // ses émetteurs, puis deux énumérations et l'axe d'émission dont on n'a pas l'usage : la
        // vitesse de départ vient déjà de `speed` et de la déclinaison.
        //
        // Sans ce cas, les deux systèmes du tourbillon de poussière de la Mojave naissaient tous
        // à l'origine du nœud au lieu de se répartir sur les huit cents unités de son cône. Dix
        // -neuf volutes de trois cent trente unités superposées au même point ne font pas un
        // tourbillon : elles font un mur beige, exactement ce qu'on voyait.
        "NiPSysMeshEmitter" => {
            let count = c.read_u32().ok()?.min(64);
            let meshes: Vec<i32> = (0..count).filter_map(|_| c.read_i32().ok()).collect();
            mesh = meshes.first().copied().unwrap_or(-1);
            EmitterShape::Point
        }
        _ => EmitterShape::Point,
    };

    let params = EmitterParams {
        speed,
        speed_variation,
        declination,
        declination_variation,
        planar_angle,
        planar_angle_variation,
        color,
        radius,
        radius_variation,
        life_span,
        life_span_variation,
        shape,
        mesh,
    };
    is_plausible_emitter(&params).then_some(params)
}

/// Garde-fou contre un bloc mal aligné : toutes les valeurs doivent rester dans des plages que
/// le jeu peut réellement produire.
fn is_plausible_emitter(e: &EmitterParams) -> bool {
    let finite = [
        e.speed,
        e.speed_variation,
        e.declination,
        e.planar_angle,
        e.radius,
        e.life_span,
    ]
    .iter()
    .all(|v| v.is_finite());

    let dimensions_ok = match e.shape {
        EmitterShape::Point => true,
        EmitterShape::Box { width, height, depth } => {
            [width, height, depth].iter().all(|&d| (0.0..=100_000.0).contains(&d))
        }
        EmitterShape::Sphere { radius } => (0.0..=100_000.0).contains(&radius),
        EmitterShape::Cylinder { radius, height } => {
            (0.0..=100_000.0).contains(&radius) && (0.0..=100_000.0).contains(&height)
        }
    };

    finite
        && (0.0..=100_000.0).contains(&e.speed)
        && e.speed_variation.abs() <= 100_000.0
        && e.declination.abs() <= 10.0
        && e.planar_angle.abs() <= 10.0
        && (0.0..=10_000.0).contains(&e.radius)
        && (0.001..=3_600.0).contains(&e.life_span)
        && e.life_span_variation.abs() <= 3_600.0
        && e.color.iter().all(|c| (0.0..=4.0).contains(c))
        && dimensions_ok
}

/// Décode une `NiProperty`. Renvoie aussi la tête de sa chaîne de contrôleurs, qui est ce qui
/// anime le sous-maillage — l'opacité et le défilement des UV sont pilotés depuis la propriété,
/// pas depuis la forme.
fn parse_property(c: &mut Cursor, type_name: &str, header: &NifHeader) -> Option<(Property, i32)> {
    let controller = parse_niobjectnet(c).ok()?;
    let property = match type_name {
        "BSShaderPPLightingProperty" => {
            let (flags, environment) = read_bsshader_common(c, header, true).ok()?;
            let texture_set = c.read_i32().ok()?;
            Property::ShaderTextureSet(texture_set, flags, environment)
        }
        // Les deux portent leur chemin de texture au même endroit, juste après les champs
        // communs des `BSShaderProperty` ; seul l'éclairage les sépare.
        "BSShaderNoLightingProperty" | "TallGrassShaderProperty" => {
            let (flags, _) = read_bsshader_common(c, header, type_name != "TallGrassShaderProperty").ok()?;
            let file_name = texture_reference(c.read_sized_string().ok()?);
            if file_name.is_empty() {
                return None;
            }
            match type_name {
                "TallGrassShaderProperty" => Property::GrassTextureFile(file_name),
                _ => Property::ShaderTextureFile(file_name, read_falloff(c, header), flags),
            }
        }
        "NiAlphaProperty" => {
            let flags = c.read_u16().ok()?;
            let threshold = c.read_u8().ok()?;
            Property::Alpha { flags, threshold }
        }
        "NiStencilProperty" => {
            let flags = c.read_u16().ok()?;
            Property::Stencil { flags }
        }
        "NiMaterialProperty" => {
            // Depuis la version 26 du format Bethesda, les couleurs ambiante et diffuse ont
            // disparu du bloc : restent le spéculaire, l'émissif, la brillance, l'opacité, puis
            // le multiplicateur d'auto-illumination — ce dernier ajouté par Fallout 3.
            if header.bs_version < 26 {
                for _ in 0..6 {
                    c.read_f32().ok()?;
                }
            }
            // Couleurs spéculaire puis émissive : la première est noire 92 fois sur cent.
            for _ in 0..3 {
                c.read_f32().ok()?;
            }
            let mut color = [0.0; 3];
            for channel in &mut color {
                let read = c.read_f32().ok()?;
                *channel = if read.is_finite() { read.clamp(0.0, 1.0) } else { 0.0 };
            }
            let gloss = c.read_f32().ok()?;
            let alpha = c.read_f32().ok()?;
            // Absent des versions anciennes : son absence ne doit pas invalider la propriété.
            let emissive = match header.bs_version >= 22 {
                true => c.read_f32().unwrap_or(1.0),
                false => 1.0,
            };
            Property::Material {
                alpha: alpha.clamp(0.0, 1.0),
                emissive: emissive.clamp(0.0, 16.0),
                color,
                gloss: if gloss.is_finite() { gloss } else { 10.0 },
            }
        }
        "NiTexturingProperty" => {
            let _flags = c.read_u16().ok()?;
            let _texture_count = c.read_u32().ok()?;
            let has_base = c.read_bool().ok()?;
            if !has_base {
                return None;
            }
            let source = c.read_i32().ok()?;
            Property::TexturingBase(source)
        }
        _ => return None,
    };
    Some((property, controller))
}

/// Décode un contrôleur à valeur scalaire. Les champs communs viennent de `NiTimeController`,
/// puis de `NiSingleInterpController` pour l'interpolateur.
fn parse_float_controller(c: &mut Cursor, type_name: &str) -> Option<FloatController> {
    // Les deux premiers font vivre les nappes de fumée, la
    // poussière et la brume, c'est-à-dire l'essentiel des effets d'ambiance de la Mojave.
    // S'y ajoutent les deux qui allument les enseignes.
    if !matches!(
        type_name,
        "NiAlphaController" | "NiTextureTransformController" | "NiMaterialColorController" | "BSMaterialEmittanceMultController"
    ) {
        return None;
    }

    let next = c.read_i32().ok()?;
    let _flags = c.read_u16().ok()?;
    let _frequency = c.read_f32().ok()?;
    let _phase = c.read_f32().ok()?;
    let _start_time = c.read_f32().ok()?;
    let _stop_time = c.read_f32().ok()?;
    let _target = c.read_i32().ok()?;
    let interpolator = c.read_i32().ok()?;

    let kind = if type_name == "NiAlphaController" {
        FloatControllerKind::Alpha
    } else if type_name == "BSMaterialEmittanceMultController" {
        FloatControllerKind::Force
    } else if type_name == "NiMaterialColorController" {
        // 0 ambiante, 1 diffuse, 2 spéculaire, 3 émissive.
        if c.read_u16().ok()? == 3 { FloatControllerKind::Color } else { FloatControllerKind::Other }
    } else {
        let _shader_map = c.read_bool().ok()?;
        let _texture_slot = c.read_u32().ok()?;
        // `TexTransform` : le contrôleur ne pilote qu'un scalaire de la transformation, désigné
        // par cette énumération.
        match c.read_u32().ok()? {
            0 => FloatControllerKind::UvTranslate(0),
            1 => FloatControllerKind::UvTranslate(1),
            2 => FloatControllerKind::UvRotate,
            3 => FloatControllerKind::UvScale(0),
            4 => FloatControllerKind::UvScale(1),
            _ => return None,
        }
    };

    Some(FloatController { kind, next, interpolator })
}

/// Ce qu'un `NiSkinInstance` dit de la forme qu'il habille.
struct SkinRef {
    /// `NiSkinData`, qui porte les poids et les matrices de repos.
    data: i32,
    /// Blocs des `NiNode` d'os, dans l'ordre où `NiSkinData` les décrit.
    bones: Vec<i32>,
    /// Toutes les parties du corps déclarées sont des capuchons de démembrement.
    all_caps: bool,
    /// `NiSkinPartition`, qui range les triangles par partie du corps, et ces parties dans l'ordre.
    partition: i32,
    parts: Vec<u16>,
}

/// Décode un `NiSkinInstance`, ou son cousin `BSDismemberSkinInstance` qui dit en plus quelles
/// parties du corps la forme représente.
///
/// Le bloc de base tient en quatre champs — données, partition, racine du squelette, puis la
/// liste des os. La variante Bethesda y ajoute sa liste de parties, deux entiers courts chacune :
/// des drapeaux, puis le numéro de la partie.
///
/// Ces numéros ne sont pas arbitraires : sous cent, ce sont les morceaux d'un corps entier (torse,
/// tête, bras, jambes) ; au-dessus, les capuchons qui bouchent la section d'un membre arraché. Un
/// `upperbody.nif` du jeu contient les deux — quatre formes sur six sont des capuchons, et les
/// dessiner sans condition sanglait le cou, les poignets et les genoux de tout le monde.
fn parse_skin_instance(c: &mut Cursor, dismember: bool) -> Option<SkinRef> {
    /// Premier numéro réservé aux capuchons.
    const FIRST_CAP: u16 = 100;
    /// Un corps est découpé en une poignée de morceaux ; au-delà, la lecture est désalignée.
    const MAX_PARTITIONS: u32 = 256;
    /// Le squelette du jeu compte une centaine d'os ; une forme n'en cite jamais autant.
    const MAX_BONES: u32 = 4096;

    let data = c.read_i32().ok()?;
    let partition = c.read_i32().ok()?;
    let _skeleton_root = c.read_i32().ok()?;
    let bone_count = c.read_u32().ok()?;
    if bone_count > MAX_BONES {
        return None;
    }
    let mut bones = Vec::with_capacity(bone_count as usize);
    for _ in 0..bone_count {
        bones.push(c.read_i32().ok()?);
    }

    if !dismember {
        return Some(SkinRef { data, bones, all_caps: false, partition, parts: Vec::new() });
    }

    let partitions = c.read_u32().ok()?;
    if partitions == 0 || partitions > MAX_PARTITIONS {
        return None;
    }

    let mut parts = Vec::with_capacity(partitions as usize);
    for _ in 0..partitions {
        let _flags = c.read_u16().ok()?;
        parts.push(c.read_u16().ok()?);
    }
    let all_caps = parts.iter().all(|&part| part >= FIRST_CAP);
    Some(SkinRef { data, bones, all_caps, partition, parts })
}

/// Lit la partie du corps de chaque triangle, dans l'ordre d'`indices`.
///
/// Le `NiSkinPartition` range ses propres copies des triangles, numérotées dans ses propres listes de
/// sommets : on les ramène à ceux de la forme, et on les reconnaît à leurs trois sommets. Vide si le
/// bloc ne se lit pas ou n'en reconnaît pas la grande majorité.
fn read_sections(c: &mut Cursor, start: usize, parts: &[u16], indices: &[u32]) -> Option<Vec<u16>> {
    let key = |mut t: [u32; 3]| {
        t.sort_unstable();
        t
    };
    c.seek(start).ok()?;
    let count = c.read_u32().ok()? as usize;
    if count != parts.len() {
        return None;
    }
    let mut of: HashMap<[u32; 3], u16> = HashMap::with_capacity(indices.len() / 3);
    for &part in parts {
        let [vertices, triangles, bones, strips, weights] = {
            let mut head = [0usize; 5];
            for value in &mut head {
                *value = c.read_u16().ok()? as usize;
            }
            head
        };
        for _ in 0..bones {
            c.read_u16().ok()?;
        }
        let mut map: Vec<u32> = (0..vertices as u32).collect();
        if c.read_u8().ok()? != 0 {
            for slot in &mut map {
                *slot = c.read_u16().ok()?.into();
            }
        }
        if c.read_u8().ok()? != 0 {
            for _ in 0..vertices * weights {
                c.read_f32().ok()?;
            }
        }
        let lengths: Vec<usize> = (0..strips).map(|_| c.read_u16().ok().map(usize::from)).collect::<Option<_>>()?;
        let mut note = |t: [u16; 3]| -> Option<()> {
            let mut corners = [0; 3];
            for (corner, &local) in corners.iter_mut().zip(&t) {
                *corner = *map.get(local as usize)?;
            }
            of.insert(key(corners), part);
            Some(())
        };
        if c.read_u8().ok()? != 0 {
            match strips {
                0 => {
                    for _ in 0..triangles {
                        note([c.read_u16().ok()?, c.read_u16().ok()?, c.read_u16().ok()?])?;
                    }
                }
                _ => {
                    for length in lengths {
                        let strip: Vec<u16> = (0..length).map(|_| c.read_u16().ok()).collect::<Option<_>>()?;
                        for t in strip.windows(3) {
                            note([t[0], t[1], t[2]])?;
                        }
                    }
                }
            }
        }
        if c.read_u8().ok()? != 0 {
            for _ in 0..vertices * weights {
                c.read_u8().ok()?;
            }
        }
    }
    let mut found = 0;
    let mut last = *parts.first()?;
    let sections: Vec<u16> = indices
        .chunks_exact(3)
        .map(|t| {
            if let Some(&part) = of.get(&key([t[0], t[1], t[2]])) {
                found += 1;
                last = part;
            }
            last
        })
        .collect();
    (found * 10 >= sections.len() * 9).then_some(sections)
}

/// Ce qu'un `NiSkinData` donne pour un os : sa matrice de repos inverse, et qui il tire.
struct BoneWeights {
    inverse_bind: NifTransform,
    /// `(sommet, poids)`, dans l'ordre du fichier.
    weights: Vec<(u16, f32)>,
}

/// Décode un `NiSkinData` : la transformation globale de la peau, puis un enregistrement par os.
///
/// Attention à deux champs qui n'existent **pas** en 20.2.0.7, et dont la lecture décalerait tout :
/// la référence de partition (partie au `NiSkinInstance` depuis la 10.2) et les tangentes de
/// chaque poids. Un `bool` y fait un octet, pas quatre.
fn parse_skin_data(c: &mut Cursor) -> Option<(NifTransform, Vec<BoneWeights>)> {
    /// Le squelette du jeu compte une centaine d'os.
    const MAX_BONES: u32 = 4096;

    let skin_transform = read_transform(c)?;
    let bone_count = c.read_u32().ok()?;
    if bone_count > MAX_BONES {
        return None;
    }
    let has_weights = c.read_u8().ok()? != 0;

    let mut bones = Vec::with_capacity(bone_count as usize);
    for _ in 0..bone_count {
        let inverse_bind = read_transform(c)?;
        // Sphère englobante de la part de maillage que cet os emporte : le moteur d'origine s'en
        // sert pour son niveau de détail d'os, nous pas.
        let _bounding_centre = c.read_vec3().ok()?;
        let _bounding_radius = c.read_f32().ok()?;
        let count = c.read_u16().ok()? as usize;

        // `has_weights` ne dit pas seulement si les poids sont utilisables : il dit s'ils sont
        // **écrits**. Le compte de sommets, lui, est toujours là. Lire le tableau quand il est
        // absent décale la fin du bloc et transforme les os suivants en bruit — c'est ce qui
        // envoyait la tête des capuchons de démembrement au double de sa hauteur.
        let mut weights = Vec::with_capacity(count * usize::from(has_weights));
        for _ in 0..count * usize::from(has_weights) {
            let vertex = c.read_u16().ok()?;
            let weight = c.read_f32().ok()?;
            if !weight.is_finite() {
                return None;
            }
            weights.push((vertex, weight));
        }
        bones.push(BoneWeights { inverse_bind, weights });
    }
    Some((skin_transform, bones))
}

/// Lit un compound `NiTransform` : rotation 3x3, translation, échelle.
fn read_transform(c: &mut Cursor) -> Option<NifTransform> {
    let rotation = [c.read_vec3().ok()?, c.read_vec3().ok()?, c.read_vec3().ok()?];
    let translation = c.read_vec3().ok()?;
    let scale = c.read_f32().ok()?;
    let sane = scale.is_finite()
        && scale.abs() > 1e-6
        && translation.iter().all(|v| v.is_finite())
        && rotation.iter().flatten().all(|v| v.is_finite());
    sane.then_some(NifTransform { rotation, translation, scale })
}

/// La valeur d'un `BSValueNode`, rangée avec un octet de drapeaux tout au bout du bloc.
fn value_of_node(c: &mut Cursor, header: &NifHeader, block: usize) -> Option<i32> {
    let end = header.block_offsets.get(block)? + header.block_sizes[block] as usize;
    c.seek(end.checked_sub(5)?).ok()?;
    c.read_i32().ok()
}

/// Décode un `NiPSysEmitterCtlr` et renvoie `(système visé, interpolateur du débit)`.
///
/// C'est ce bloc qui dit combien de particules naissent par seconde. Sans lui il faut deviner,
/// et la seule borne disponible est la capacité du tampon — une borne que les artistes prennent
/// large. Émettre à ce rythme remplit chaque effet à ras bord : une volute de fumée devient un
/// mur opaque, et la simulation coûte plusieurs fois son prix.
fn parse_emitter_ctlr(c: &mut Cursor) -> Option<(usize, i32, i32)> {
    let _next = c.read_i32().ok()?;
    let _flags = c.read_u16().ok()?;
    let _frequency = c.read_f32().ok()?;
    let _phase = c.read_f32().ok()?;
    let _start_time = c.read_f32().ok()?;
    let _stop_time = c.read_f32().ok()?;
    let target = c.read_i32().ok()?;
    let interpolator = c.read_i32().ok()?;
    // Nom du modificateur visé (index de chaîne), puis l'interpolateur de visibilité.
    let _modifier_name = c.read_i32().ok()?;
    let visibility = c.read_i32().unwrap_or(-1);
    Some((usize::try_from(target).ok()?, interpolator, visibility))
}

/// Dit si un émetteur attend le déclenchement d'une animation pour cracher.
///
/// Un `NiPSysEmitterCtlr` a deux pistes : le débit, et une visibilité qui l'allume et l'éteint.
/// Quand un `NiControllerManager` pilote le modèle, cette seconde piste vit dans les séquences,
/// et seule une séquence de repos qui boucle — `Idle` ou `SpecialIdle` — se joue sans qu'on la
/// demande. C'est la règle de [`resolve_node_motion`] pour les pièces mobiles. Un émetteur allumé
/// seulement par `Forward`, `Open` et consorts est donc éteint au repos.
///
/// Sans elle, le dôme du site d'essai de la REPCONN (`repbay.nif`) jouait sans fin les
/// 56 systèmes du lancement de ses fusées, avec des bouffées de plusieurs milliers d'unités.
/// Seize modèles posés dans le jeu ont ainsi, sans aucune séquence de repos, des émetteurs à
/// déclencher.
fn awaits_trigger(idx: &BlockIndex, header: &NifHeader, controller: usize) -> bool {
    const CYCLE_LOOP: u32 = 0;

    let switch = |reference: i32| {
        let &(value, data) = idx.bool_interpolators.get(&usize::try_from(reference).ok()?)?;
        let keys = usize::try_from(data).ok().and_then(|data| idx.bool_data.get(&data));
        Some(match keys {
            Some(keys) if !keys.is_empty() => keys.iter().any(|key| key.1),
            _ => value,
        })
    };
    // Un interrupteur que l'émetteur porte lui-même tourne tout seul, sans séquence.
    if idx.emitter_visibility.get(&controller).is_some_and(|&own| switch(own).is_some()) {
        return false;
    }

    let mut driven = false;
    for sequence in &idx.sequences {
        let resting = sequence.cycle == CYCLE_LOOP
            && usize::try_from(sequence.name)
                .ok()
                .and_then(|name| header.strings.get(name))
                .is_some_and(|name| name.eq_ignore_ascii_case("Idle") || name.eq_ignore_ascii_case("SpecialIdle"));
        for &(target, interpolator, _) in &sequence.controlled {
            if usize::try_from(target) != Ok(controller) {
                continue;
            }
            if let Some(on) = switch(interpolator) {
                if resting && on {
                    return false;
                }
                driven = true;
            }
        }
    }
    driven
}

/// Décode un `NiBoolData` : une piste de clés tout-ou-rien.
///
/// Les valeurs sont des octets, non des flottants : `read_key_group` ne convient pas. Une piste
/// quadratique porterait deux octets de tangentes par clé ; aucune du jeu ne l'est, mais on les
/// saute quand même plutôt que de lire de travers.
fn parse_bool_data(c: &mut Cursor) -> Option<Vec<(f32, bool)>> {
    const MAX_KEYS: u32 = 8192;
    let count = c.read_u32().ok()?;
    if count == 0 {
        return Some(Vec::new());
    }
    if count > MAX_KEYS {
        return None;
    }
    let extra = match c.read_u32().ok()? {
        2 => 2,
        3 => 12,
        _ => 0,
    };
    let mut keys = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let time = c.read_f32().ok()?;
        let value = c.read_u8().ok()?;
        for _ in 0..extra {
            c.read_u8().ok()?;
        }
        if !time.is_finite() || value > 1 {
            return None;
        }
        keys.push((time, value == 1));
    }
    Some(keys)
}

/// Décode un contrôleur de transformation de nœud.
///
/// Les deux variantes partagent l'en-tête `NiTimeController` et divergent ensuite : la simple
/// nomme son interpolateur, la multi-cibles énumère les nœuds qu'elle pilote et laisse les
/// séquences fournir les pistes.
fn parse_transform_controller(c: &mut Cursor, type_name: &str) -> Option<TransformController> {
    /// Un fichier du jeu n'en liste jamais plus d'une trentaine ; au-delà, la lecture est
    /// désalignée et le compte est du bruit.
    const MAX_TARGETS: u16 = 256;

    let multi = match type_name {
        "NiTransformController" => false,
        "NiMultiTargetTransformController" => true,
        _ => return None,
    };

    let _next = c.read_i32().ok()?;
    let flags = c.read_u16().ok()?;
    let _frequency = c.read_f32().ok()?;
    let _phase = c.read_f32().ok()?;
    let start = c.read_f32().ok()?;
    let stop = c.read_f32().ok()?;
    let target = c.read_i32().ok()?;

    let (targets, interpolator) = match multi {
        // La cible propre d'un contrôleur multi-cibles est la racine du fichier : les nœuds
        // réellement animés sont ceux de la liste qui suit.
        true => {
            let count = c.read_u16().ok()?;
            if count > MAX_TARGETS {
                return None;
            }
            let mut targets = Vec::with_capacity(count as usize);
            for _ in 0..count {
                targets.push(c.read_i32().ok()?);
            }
            (targets, -1)
        }
        false => (vec![target], c.read_i32().ok()?),
    };

    Some(TransformController { targets, interpolator, start, stop, looping: (flags >> 1) & 3 == 0 })
}

// --- Blocs de collision ----------------------------------------------------------------------

/// Lit un `bhk*CollisionObject` : le corps qu'il attache au nœud.
///
/// Le bloc commence par un pointeur vers sa cible — le nœud qui le porte, que l'on connaît déjà
/// puisque c'est lui qui nous a menés ici — puis deux octets de drapeaux.
fn parse_collision_object(c: &mut Cursor) -> Option<i32> {
    c.skip(4).ok()?;
    c.read_u16().ok()?;
    c.read_i32().ok()
}

/// Lit un `bhkRigidBody` ou `bhkRigidBodyT` : sa forme, et la transformation qu'il lui applique.
///
/// Seule la variante `T` déplace réellement sa forme ; l'autre la laisse dans le repère du nœud.
/// La distinction n'est pas cosmétique : **50 293** des 92 258 objets de la Mojave qui portent une
/// soupe de triangles passent par un `bhkRigidBodyT`, et ignorer sa transformation poserait plus
/// de la moitié des murs à côté de leur bâtiment.
///
/// Voir `RIGID_BODY_TRANSFORM` pour la façon dont l'emplacement a été trouvé.
fn parse_rigid_body(c: &mut Cursor, type_name: &str, start: usize) -> Option<RigidBody> {
    let translated = match type_name {
        "bhkRigidBody" => false,
        "bhkRigidBodyT" => true,
        _ => return None,
    };

    let shape = c.read_i32().ok()?;
    let layer = c.read_u8().ok()?;
    let motion = parse_rigid_body_motion(c, start);
    if !translated {
        return Some(RigidBody { shape, layer, local: NifTransform::identity(), motion });
    }

    c.seek(start + RIGID_BODY_TRANSFORM).ok()?;
    let translation = c.read_vec3().ok()?;
    let _w = c.read_f32().ok()?;
    let quaternion = [
        c.read_f32().ok()?,
        c.read_f32().ok()?,
        c.read_f32().ok()?,
        c.read_f32().ok()?,
    ];

    // Un quaternion non unitaire signale que la lecture est tombée à côté : mieux vaut alors la
    // forme non déplacée qu'une rotation aberrante qui enverrait un mur à l'autre bout du monde.
    let norm: f32 = quaternion.iter().map(|v| v * v).sum();
    if !norm.is_finite() || (norm - 1.0).abs() > 0.05 {
        return Some(RigidBody { shape, layer, local: NifTransform::identity(), motion });
    }

    Some(RigidBody {
        shape,
        layer,
        local: NifTransform {
            rotation: quaternion_matrix(quaternion),
            // La translation est en longueurs Havok comme les sommets, mais elle s'ajoute
            // *après* eux : elle porte donc le même facteur.
            translation: std::array::from_fn(|a| translation[a] * HAVOK_SCALE),
            scale: 1.0,
        },
        motion,
    })
}

/// Lit ce que `bhkRigidBody` dit du **mouvement** de son corps : masse, frottement, rebond, et le
/// régime que Havok lui applique.
///
/// Les champs viennent après la transformation, dans un ordre que le format ne nomme pas et qui
/// n'est donc pas plus sûr qu'elle (voir [`RIGID_BODY_TRANSFORM`]) — d'où les mêmes précautions :
/// tout ce qui sort des plages plausibles fait retomber sur un corps fixe, qui est ce que le
/// moteur faisait de toute façon avant de savoir lire ceci.
///
/// L'ordre a été relevé sur les octets eux-mêmes, et il dément la documentation courante : Fallout
/// n'insère **ni** facteur de temps, **ni** facteur de gravité, **ni** frottement de roulement
/// entre l'amortissement et le rebond. La boîte de conserve, qui sert de témoin, donne à la suite
/// `10`, `0,1`, `0,05`, `0,5`, `0,4`, `1068`, `31,57`, `0,15` — soit exactement les huit
/// flottants ci-dessous, les deux derniers étant les plafonds de vitesse aux valeurs maison de
/// Havok. Un champ de trop décalait le rebond sur `1068`, que le contrôle de plausibilité
/// refusait : tous les corps du jeu ressortaient illisibles.
fn parse_rigid_body_motion(c: &mut Cursor, start: usize) -> Option<RigidBodyMotion> {
    /// Après la transformation viennent deux vitesses, le tenseur d'inertie et le centre de
    /// masse — 96 octets qui n'ont aucune valeur au repos, puisque rien n'a encore bougé.
    const MASS: usize = RIGID_BODY_TRANSFORM + 32 + 32 + 48 + 16;

    c.seek(start + MASS).ok()?;
    let mass = c.read_f32().ok()?;
    let _linear_damping = c.read_f32().ok()?;
    let _angular_damping = c.read_f32().ok()?;
    let friction = c.read_f32().ok()?;
    let restitution = c.read_f32().ok()?;
    let _max_linear_velocity = c.read_f32().ok()?;
    let _max_angular_velocity = c.read_f32().ok()?;
    let _penetration_depth = c.read_f32().ok()?;
    let system = c.read_u8().ok()?;

    // Un corps dont la masse est absurde, ou dont le régime n'est pas l'un des dix que Havok
    // connaît, n'est pas un corps : c'est une lecture qui est tombée à côté.
    let plausible = mass.is_finite()
        && (0.0..=100_000.0).contains(&mass)
        && (0.0..=2.0).contains(&friction)
        && (0.0..=2.0).contains(&restitution)
        && system <= MOTION_CHARACTER;
    if !plausible {
        return None;
    }

    Some(RigidBodyMotion {
        mass,
        friction,
        restitution,
        system,
        // Un corps dynamique sans masse ne tomberait nulle part : c'est le cas de quelques
        // fichiers du jeu, que le moteur d'origine laisse tranquilles.
        dynamic: !matches!(system, MOTION_FIXED | MOTION_KEYFRAMED) && mass > 0.0,
    })
}

/// Matrice de rotation d'un quaternion `(x, y, z, w)`, en lignes comme le reste du module.
fn quaternion_matrix([x, y, z, w]: [f32; 4]) -> [[f32; 3]; 3] {
    [
        [1.0 - 2.0 * (y * y + z * z), 2.0 * (x * y - z * w), 2.0 * (x * z + y * w)],
        [2.0 * (x * y + z * w), 1.0 - 2.0 * (x * x + z * z), 2.0 * (y * z - x * w)],
        [2.0 * (x * z - y * w), 2.0 * (y * z + x * w), 1.0 - 2.0 * (x * x + y * y)],
    ]
}

/// Lit un `bhkConvexVerticesShape` : une coque convexe, donnée par ses sommets **et** par les plans
/// de ses faces.
///
/// Les plans dispensent de calculer l'enveloppe : les sommets d'une face sont ceux qui touchent
/// son plan, et les ranger en tournant autour de leur centre suffit à la découper en triangles.
fn parse_convex_vertices(c: &mut Cursor) -> Option<TriangleSoup> {
    const MAX_COUNT: u32 = 1024;
    /// Écart toléré au plan, en unités Havok : un quatorzième d'unité du jeu.
    const TOUCHES: f32 = 0.01;

    let _material = c.read_u32().ok()?;
    let _radius = c.read_f32().ok()?;
    for _ in 0..6 {
        c.read_u32().ok()?; // deux `hkWorldObjCinfoProperty`, vides dans tout le jeu
    }
    let list = |c: &mut Cursor| -> Option<Vec<[f32; 4]>> {
        let count = c.read_u32().ok().filter(|&n| n <= MAX_COUNT)?;
        (0..count)
            .map(|_| Some([c.read_f32().ok()?, c.read_f32().ok()?, c.read_f32().ok()?, c.read_f32().ok()?]))
            .collect()
    };
    let points = list(c)?;
    let planes = list(c)?;

    let mut triangles = Vec::new();
    for [nx, ny, nz, d] in planes {
        let normal = [nx, ny, nz];
        let along = |p: &[f32; 4], axis: [f32; 3]| p[0] * axis[0] + p[1] * axis[1] + p[2] * axis[2];
        let mut face: Vec<u32> = (0..points.len() as u32)
            .filter(|&i| (along(&points[i as usize], normal) + d).abs() < TOUCHES)
            .collect();
        if face.len() < 3 {
            continue;
        }
        // Un repère dans le plan : l'axe du monde le moins aligné sur la normale, redressé.
        let flat = (0..3).min_by(|&a, &b| normal[a].abs().total_cmp(&normal[b].abs())).unwrap_or(0);
        let mut u: [f32; 3] = std::array::from_fn(|a| f32::from(a == flat) - normal[a] * normal[flat]);
        let length = u.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-6);
        u = u.map(|x| x / length);
        let v = [ny * u[2] - nz * u[1], nz * u[0] - nx * u[2], nx * u[1] - ny * u[0]];
        let share = 1.0 / face.len() as f32;
        let centre = face.iter().fold([0.0f32; 2], |sum, &i| {
            let p = &points[i as usize];
            [sum[0] + along(p, u) * share, sum[1] + along(p, v) * share]
        });
        let angle = |i: u32| {
            let p = &points[i as usize];
            (along(p, v) - centre[1]).atan2(along(p, u) - centre[0])
        };
        face.sort_by(|&a, &b| angle(a).total_cmp(&angle(b)));
        triangles.extend((1..face.len() - 1).map(|i| [face[0], face[i], face[i + 1]]));
    }
    let vertices = points.iter().map(|p| std::array::from_fn(|a| p[a] * HAVOK_SCALE)).collect();
    (!triangles.is_empty()).then_some((vertices, triangles))
}

/// Matière Havok d'une coque simple : le premier champ du bloc. Les valeurs 32 et plus sont les
/// mêmes matières posées sur une plateforme ou un escalier.
fn peek_matter(c: &mut Cursor) -> u32 {
    let start = c.pos;
    let matter = c.read_u32().ok().filter(|&m| m < 128);
    match c.seek(start) {
        Ok(()) => matter.map_or(0, |m| 1 << (m & 31)),
        Err(_) => 0,
    }
}

/// Matières d'une soupe de triangles, rangées derrière ses sommets : pour chaque sous-forme un
/// filtre de collision, un nombre de sommets et la matière.
fn packed_matters(c: &mut Cursor) -> Option<u32> {
    let count = c.read_u16().ok()?;
    (0..count).try_fold(0, |matters, _| {
        let _filter = c.read_u32().ok()?;
        let _vertices = c.read_u32().ok()?;
        let matter = c.read_u32().ok().filter(|&m| m < 128)?;
        Some(matters | 1 << (matter & 31))
    })
}

/// Lit un `bhkBoxShape` : une boîte centrée, par ses demi-dimensions.
fn parse_box_shape(c: &mut Cursor) -> Option<TriangleSoup> {
    let _material = c.read_u32().ok()?;
    let _radius = c.read_f32().ok()?;
    let _unused = (c.read_u32().ok()?, c.read_u32().ok()?);
    let half = c.read_vec3().ok()?.map(|h| h * HAVOK_SCALE);
    if half.iter().any(|h| !h.is_finite() || *h <= 0.0) {
        return None;
    }
    // Le sommet `i` prend le côté positif de l'axe `a` quand son bit `a` est levé.
    let vertices = (0..8u32).map(|i| std::array::from_fn(|a| if i >> a & 1 == 1 { half[a] } else { -half[a] })).collect();
    let faces = [[0, 2, 3, 1], [4, 5, 7, 6], [0, 1, 5, 4], [2, 6, 7, 3], [0, 4, 6, 2], [1, 3, 7, 5]];
    Some((vertices, faces.iter().flat_map(|&[a, b, c, d]| [[a, b, c], [a, c, d]]).collect()))
}

/// Lit un `bhkConvexTransformShape` : la forme enveloppée, et la matrice qui la déplace, rangée
/// colonne par colonne avec sa translation en longueurs Havok.
fn parse_transform_shape(c: &mut Cursor) -> Option<(i32, NifTransform)> {
    let shape = c.read_i32().ok()?;
    let _material = c.read_u32().ok()?;
    let _radius = c.read_f32().ok()?;
    let _unused = (c.read_u32().ok()?, c.read_u32().ok()?);
    let mut m = [[0.0f32; 4]; 4];
    for column in &mut m {
        for cell in column {
            *cell = c.read_f32().ok().filter(|x| x.is_finite())?;
        }
    }
    Some((
        shape,
        NifTransform {
            rotation: std::array::from_fn(|r| std::array::from_fn(|k| m[k][r])),
            translation: std::array::from_fn(|a| m[3][a] * HAVOK_SCALE),
            scale: 1.0,
        },
    ))
}

/// Lit un `hkPackedNiTriStripsData` : la soupe de triangles elle-même, en longueurs Havok.
///
/// Un triangle y tient sur **huit** octets et non vingt : trois indices de sommet, puis deux
/// octets d'information de soudure. La normale que le format y rangeait autrefois a disparu en
/// 20.0.0.6, et la lire quand même décalerait tout ce qui suit — à commencer par le nombre de
/// sommets, qui deviendrait un nombre astronomique.
fn parse_packed_data(c: &mut Cursor) -> Option<TriangleSoup> {
    /// Un fichier du jeu plafonne à sept mille triangles de collision (la grande courbe du
    /// El Diablo, à Primm) ; au-delà, la lecture est désalignée.
    const MAX_TRIANGLES: u32 = 1 << 20;

    let count = c.read_u32().ok()?;
    if count > MAX_TRIANGLES {
        return None;
    }
    let mut triangles = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let tri = [
            c.read_u16().ok()? as u32,
            c.read_u16().ok()? as u32,
            c.read_u16().ok()? as u32,
        ];
        let _welding = c.read_u16().ok()?;
        triangles.push(tri);
    }

    let num_vertices = c.read_u32().ok()?;
    if num_vertices > MAX_TRIANGLES {
        return None;
    }
    let _unknown = c.read_u8().ok()?;
    let mut vertices = Vec::with_capacity(num_vertices as usize);
    for _ in 0..num_vertices {
        let v = c.read_vec3().ok()?;
        vertices.push(std::array::from_fn(|a| v[a] * HAVOK_SCALE));
    }

    // Un indice hors du tableau ferait paniquer le test de collision bien plus tard, dans une
    // boucle serrée : autant écarter le triangle ici.
    let limit = vertices.len() as u32;
    triangles.retain(|t| t.iter().all(|&i| i < limit));
    Some((vertices, triangles))
}

/// Décode un `KeyGroup<T>` : un compte, un mode d'interpolation, puis les clés.
///
/// Le mode change la taille d'une clé, pas seulement la façon de l'interpoler. Une clé
/// quadratique porte deux tangentes de la même dimension que la valeur ; une clé TBC porte trois
/// scalaires quelle que soit cette dimension. Se tromper décale tout le reste du bloc.
fn read_key_group<const N: usize>(c: &mut Cursor) -> Option<Vec<(f32, [f32; N])>> {
    /// Les pistes de nœud les plus fournies du jeu comptent quelques centaines de clés.
    const MAX_KEYS: u32 = 8192;

    let count = c.read_u32().ok()?;
    if count == 0 {
        return Some(Vec::new());
    }
    if count > MAX_KEYS {
        return None;
    }
    let extra = match c.read_u32().ok()? {
        2 => 2 * N,
        3 => 3,
        _ => 0,
    };

    let mut keys = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let time = c.read_f32().ok()?;
        let mut value = [0.0f32; N];
        for component in value.iter_mut() {
            *component = c.read_f32().ok()?;
        }
        for _ in 0..extra {
            c.read_f32().ok()?;
        }
        if !time.is_finite() || value.iter().any(|v| !v.is_finite()) {
            return None;
        }
        keys.push((time, value));
    }
    Some(keys)
}

/// Ce qu'on retient d'un `NiTransformData` : les trois pistes d'un repère qui bouge.
#[derive(Debug, Clone, Default)]
struct TransformKeys {
    translation: Vec<(f32, [f32; 3])>,
    /// Quaternions `(w, x, y, z)` des os ou des éléments mobiles d'un décor.
    rotation: Vec<(f32, [f32; 4])>,
    scale: FloatTrack,
}

/// Décode un `NiTransformData` : rotation, translation, échelle.
fn parse_transform_data(c: &mut Cursor) -> Option<TransformKeys> {
    /// Valeur de `KeyType` qui range les rotations en trois pistes d'angles d'Euler plutôt qu'en
    /// quaternions.
    const XYZ_ROTATION: u32 = 4;

    let count = c.read_u32().ok()?;
    let mut rotation = Vec::new();
    if count > 0 {
        match c.read_u32().ok()? {
            // Trois pistes d'angles indépendantes, une par axe. On les recompose en quaternion
            // pour n'avoir qu'une forme de rotation à interpoler ensuite.
            XYZ_ROTATION => {
                let axes: [Vec<(f32, [f32; 1])>; 3] =
                    [read_key_group(c)?, read_key_group(c)?, read_key_group(c)?];
                let mut times: Vec<f32> = axes.iter().flatten().map(|&(t, _)| t).collect();
                times.sort_by(f32::total_cmp);
                times.dedup();
                let angles = |time: f32| -> [f32; 3] {
                    std::array::from_fn(|a| sample_keys(&axes[a], time)[0])
                };
                // Un quaternion par clé ne suffit pas : les angles d'Euler disent aussi **combien
                // de tours** on fait, et un quaternion l'oublie. Les cartes du testeur de VIGUEUR
                // (`nv_vitomaticvigortester_activate.nif`) passent de -180° à +180° en un tiers
                // de seconde : deux clés qui donnent exactement la même orientation, donc une
                // carte immobile si l'on s'en tient à elles. On redécoupe chaque intervalle en pas
                // d'au plus `MAX_STEP`, assez fins pour que l'interpolation suive le bon chemin.
                const MAX_STEP: f32 = 0.5;
                for (number, &time) in times.iter().enumerate() {
                    rotation.push((time, euler_to_quaternion(angles(time))));
                    let Some(&next) = times.get(number + 1) else { break };
                    let (from, to) = (angles(time), angles(next));
                    let turn = (0..3).map(|a| (to[a] - from[a]).abs()).fold(0.0f32, f32::max);
                    let steps = (turn / MAX_STEP).ceil().min(256.0) as usize;
                    for step in 1..steps {
                        let k = step as f32 / steps as f32;
                        let angle = std::array::from_fn(|a| from[a] + (to[a] - from[a]) * k);
                        rotation.push((time + (next - time) * k, euler_to_quaternion(angle)));
                    }
                }
            }
            // Un quaternion par clé, plus trois paramètres TBC le cas échéant. Les clés
            // quadratiques n'ajoutent rien ici : une tangente de quaternion n'a pas de sens.
            kind => {
                let extra = usize::from(kind == 3) * 3;
                for _ in 0..count {
                    let time = c.read_f32().ok()?;
                    let q: [f32; 4] = [
                        c.read_f32().ok()?,
                        c.read_f32().ok()?,
                        c.read_f32().ok()?,
                        c.read_f32().ok()?,
                    ];
                    c.skip(extra * 4).ok()?;
                    if !time.is_finite() || q.iter().any(|v| !v.is_finite()) {
                        return None;
                    }
                    rotation.push((time, q));
                }
            }
        }
    }

    let translation = read_key_group::<3>(c)?;
    let scale = read_key_group::<1>(c)?;
    Some(TransformKeys {
        translation,
        rotation,
        scale: FloatTrack::from_keys(scale.into_iter().map(|(t, v)| (t, v[0])).collect()),
    })
}

/// Valeur d'un groupe de clés à l'instant donné, en interpolant linéairement et en tenant les
/// bords. Sert aux pistes qu'on doit rééchantillonner sur un temps commun.
fn sample_keys<const N: usize>(keys: &[(f32, [f32; N])], time: f32) -> [f32; N] {
    let (Some(first), Some(last)) = (keys.first(), keys.last()) else { return [0.0; N] };
    if time <= first.0 {
        return first.1;
    }
    if time >= last.0 {
        return last.1;
    }
    for pair in keys.windows(2) {
        let ((t0, v0), (t1, v1)) = (pair[0], pair[1]);
        if time <= t1 {
            let k = match t1 > t0 {
                true => (time - t0) / (t1 - t0),
                false => 0.0,
            };
            return std::array::from_fn(|a| v0[a] + (v1[a] - v0[a]) * k);
        }
    }
    last.1
}

/// Trois angles d'Euler (X puis Y puis Z, en radians) vers un quaternion `(w, x, y, z)`.
fn euler_to_quaternion(angle: [f32; 3]) -> [f32; 4] {
    let (sx, cx) = (angle[0] * 0.5).sin_cos();
    let (sy, cy) = (angle[1] * 0.5).sin_cos();
    let (sz, cz) = (angle[2] * 0.5).sin_cos();
    [
        cx * cy * cz + sx * sy * sz,
        sx * cy * cz - cx * sy * sz,
        cx * sy * cz + sx * cy * sz,
        cx * cy * sz - sx * sy * cz,
    ]
}

/// Décode un `NiFloatData` : un groupe de clés `(temps, valeur)`.
fn parse_float_data(c: &mut Cursor) -> Option<FloatTrack> {
    /// Les pistes réelles comptent 2 à 10 clés ; au-delà, c'est que la lecture est désalignée.
    const MAX_KEYS: u32 = 4096;

    let count = c.read_u32().ok()?;
    if count == 0 {
        return Some(FloatTrack::default());
    }
    if count > MAX_KEYS {
        return None;
    }

    // 2 = quadratique (deux tangentes en plus par clé), 3 = TBC (trois paramètres).
    let extra = match c.read_u32().ok()? {
        2 => 2,
        3 => 3,
        _ => 0,
    };

    let mut keys = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let time = c.read_f32().ok()?;
        let value = c.read_f32().ok()?;
        for _ in 0..extra {
            c.read_f32().ok()?;
        }
        if !time.is_finite() || !value.is_finite() {
            return None;
        }
        keys.push((time, value));
    }
    Some(FloatTrack::from_keys(keys))
}

/// Décode un `NiTextKeyExtraData` : le nom (`NiExtraData`), puis des couples instant / texte, le
/// texte étant un index dans la table de chaînes de l'en-tête.
fn parse_text_keys(c: &mut Cursor, header: &NifHeader) -> Option<Vec<(f32, String)>> {
    const MAX_KEYS: u32 = 1024;
    let _name = c.read_i32().ok()?;
    let count = c.read_u32().ok()?;
    if count > MAX_KEYS {
        return None;
    }
    let mut keys = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let time = c.read_f32().ok()?;
        let text = c.read_i32().ok()?;
        let text = usize::try_from(text).ok().and_then(|s| header.strings.get(s)).cloned().unwrap_or_default();
        keys.push((time, text));
    }
    Some(keys)
}

/// Décode une `NiControllerSequence` : son nom, son mode de bouclage, et les blocs qu'elle anime.
///
/// La référence du contrôleur suffit à retrouver une piste scalaire — chaque bloc contrôlé la
/// porte explicitement. Le nom du nœud, lui, devient indispensable dès qu'un contrôleur pilote
/// plusieurs cibles : un `NiMultiTargetTransformController` figure autant de fois dans la
/// séquence qu'il anime de nœuds, et seul ce nom dit lequel reçoit quelles clés.
fn parse_controller_sequence(c: &mut Cursor, header: &NifHeader) -> Option<Sequence> {
    const MAX_BLOCKS: u32 = 4096;

    let name = c.read_i32().ok()?;
    let count = c.read_u32().ok()?;
    if count > MAX_BLOCKS {
        return None;
    }
    let _array_grow_by = c.read_u32().ok()?;

    let block_count = header.block_count() as i32;
    let mut controlled = Vec::new();
    for _ in 0..count {
        let interpolator = c.read_i32().ok()?;
        let controller = c.read_i32().ok()?;
        let _priority = c.read_u8().ok()?;
        let node = c.read_i32().ok()?;
        // Type de propriété, type de contrôleur, identifiants de variable : quatre autres index
        // dans la table de chaînes de l'en-tête, dont aucun ne nous sert.
        for _ in 0..4 {
            c.read_u32().ok()?;
        }

        if interpolator >= block_count || controller >= block_count {
            return None;
        }
        // Le contrôleur peut manquer, et manque toujours dans un `.kf` : le fichier ne contient
        // que les interpolateurs, le contrôleur étant celui du personnage sur lequel la séquence
        // sera plaquée. Ce qui compte alors est le nom du nœud visé, jamais la référence.
        if interpolator >= 0 {
            controlled.push((controller, interpolator, node));
        }
    }

    let _weight = c.read_f32().ok()?;
    let text_keys = c.read_i32().ok()?;
    let cycle = c.read_u32().ok()?;
    let _frequency = c.read_f32().ok()?;
    let start = c.read_f32().ok()?;
    let stop = c.read_f32().ok()?;

    Some(Sequence { name, cycle, start, stop, controlled, text_keys })
}

/// L'effacement d'une surface d'effet selon l'angle de vue : deux angles, donnés par leur cosinus (1 de
/// face, 0 par la tranche), et l'opacité à chacun.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Falloff {
    pub start: f32,
    pub stop: f32,
    pub start_opacity: f32,
    pub stop_opacity: f32,
}

/// Les quatre nombres qui suivent le chemin de texture d'un `BSShaderNoLightingProperty`.
fn read_falloff(c: &mut Cursor, header: &NifHeader) -> Option<Falloff> {
    if header.bs_version <= 26 {
        return None;
    }
    let read = Falloff {
        start: c.read_f32().ok()?,
        stop: c.read_f32().ok()?,
        start_opacity: c.read_f32().ok()?,
        stop_opacity: c.read_f32().ok()?,
    };
    [read.start, read.stop, read.start_opacity, read.stop_opacity].iter().all(|v| v.is_finite()).then_some(read)
}

/// Champs communs à toutes les `BSShaderProperty`, entre l'en-tête `NiObjectNET` et les champs
/// spécifiques à la sous-classe : `NiShadeProperty.Flags`, puis le bloc `BSShaderProperty`.
/// Renvoie le premier mot de drapeaux du shader (`BSShaderFlags`).
///
/// `lighting` ajoute le `TextureClampMode` de `BSShaderLightingProperty`, l'étage intermédiaire
/// dont héritent les shaders de décor. `TallGrassShaderProperty`, lui, descend directement de
/// `BSShaderProperty` et n'a pas ce champ : lui lire quatre octets de trop faisait tomber la
/// longueur du chemin de texture sur du bruit, la propriété était rejetée, et toute l'herbe du
/// jeu se retrouvait sans diffuse — donc jamais dessinée.
fn read_bsshader_common(c: &mut Cursor, header: &NifHeader, lighting: bool) -> Result<(u32, f32), NifError> {
    if header.bs_version <= 34 {
        let _flags = c.read_u16()?; // NiShadeProperty
    }
    let _shader_type = c.read_u32()?;
    // On y a cherché le bit qui marque une plante animée par le vent. Il n'y en a pas : recensés
    // sur les 3 016 modèles du monde extérieur, aucun des trente-deux bits ne sépare la
    // végétation du reste — le plus prometteur (0x20000000) est porté par neuf plantes et dix
    // objets quelconques. Le moteur d'origine n'anime que l'herbe, et il la reconnaît à son
    // shader, pas à un drapeau. Le premier mot sert en revanche à reconnaître les coiffures
    // (voir `NifMaterial::hair`).
    //
    // Le second mot porte en principe un bit *Vertex_Colors* (0x20), qu'on aurait pu croire
    // décider de l'usage des couleurs par sommet. Aucun modèle du jeu ne le lève, rochers et
    // façades compris, dont les couleurs portent pourtant l'occlusion : il ne décide de rien.
    let shader_flags = c.read_u32()?;
    let _shader_flags_2 = c.read_u32()?;
    let env_map_scale = c.read_f32()?;
    if lighting && header.bs_version <= 34 {
        let _texture_clamp_mode = c.read_u32()?; // BSShaderLightingProperty
    }
    Ok((shader_flags, env_map_scale))
}

/// `BSShaderFlags` bit 18 : le shader de cheveux.
const SHADER_FLAG_HAIR: u32 = 1 << 18;

/// Un export Windows peut avoir conservé le disque et le dossier de fabrication.
/// Retirer cette partie avant de construire la clé de matériau. Le moteur réserve
/// les clés avec « : » aux images virtuelles, hors du chargement de proximité.
fn texture_reference(path: String) -> String {
    if let [drive, b':', b'/' | b'\\', ..] = path.as_bytes()
        && drive.is_ascii_alphabetic()
    {
        let key = path.replace('/', "\\").to_lowercase();
        if let Some((_, name)) = key.split_once("\\data\\textures\\")
            && !name.contains([':', '|'])
            && name.split('\\').all(|part| !matches!(part, "" | "." | ".."))
        {
            return format!("textures\\{name}");
        }
    }
    path
}

fn parse_texture_set(c: &mut Cursor) -> Result<Vec<String>, NifError> {
    let count = c.read_u32()? as usize;
    if count > 32 {
        return Err(NifError::Malformed("BSShaderTextureSet : compte de textures aberrant"));
    }
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(texture_reference(c.read_sized_string()?));
    }
    Ok(out)
}

fn parse_source_texture(c: &mut Cursor, header: &NifHeader) -> Result<Option<String>, NifError> {
    skip_niobjectnet(c)?;
    if !c.read_bool()? {
        return Ok(None); // texture embarquée dans le fichier, non gérée
    }
    // Depuis la 20.1.0.3 le nom de fichier est un index dans la table de chaînes de l'en-tête.
    let string_index = c.read_u32()? as usize;
    Ok(header.strings.get(string_index).filter(|s| !s.is_empty()).cloned().map(texture_reference))
}

// --- Géométrie -----------------------------------------------------------------------------

/// Sommets et attributs d'un `NiGeometryData`, avant découpage en triangles.
struct GeometryCommon {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    colors: Vec<[u8; 4]>,
}

/// Champs communs à tous les `NiGeometryData` : sommets, normales, UV, couleurs.
fn parse_geometry_common(c: &mut Cursor, bs_version: u32) -> Result<GeometryCommon, NifError> {
    let _group_id = c.read_i32()?;
    let num_vertices = c.read_u16()? as usize;
    let _keep_flags = c.read_u8()?;
    let _compress_flags = c.read_u8()?;

    let has_vertices = c.read_bool()?;
    let mut positions = Vec::new();
    if has_vertices {
        positions.reserve(num_vertices);
        for _ in 0..num_vertices {
            positions.push(c.read_vec3()?);
        }
    }

    // « BS Vector Flags » (et pas « Vector Flags ») : on est toujours en Bethesda 20.2.0.7.
    let bs_vector_flags = c.read_u16()?;
    let has_uv = bs_vector_flags & 0x0001 != 0;
    let has_tangents = bs_vector_flags & 0x1000 != 0;

    // « Material CRC » n'existe que pour BSVersion > 34 (Skyrim et plus) : jamais pour FO3/FNV.
    if bs_version > 34 {
        let _material_crc = c.read_u32()?;
    }

    let has_normals = c.read_bool()?;
    let mut normals = Vec::new();
    if has_normals {
        normals.reserve(num_vertices);
        for _ in 0..num_vertices {
            normals.push(c.read_vec3()?);
        }
        if has_tangents {
            c.skip(num_vertices * 12)?; // tangentes
            c.skip(num_vertices * 12)?; // bitangentes
        }
    }

    c.skip(16)?; // Bounding Sphere : centre (Vector3) + rayon (float)

    // Couleurs par sommet : les artistes s'en servent pour l'occlusion ambiante et les
    // variations de teinte cuites dans le maillage (rochers, façades). Les ignorer aplatit
    // tous ces reliefs.
    let mut colors = Vec::new();
    if c.read_bool()? {
        colors.reserve(num_vertices);
        for _ in 0..num_vertices {
            let (r, g, b, a) = (c.read_f32()?, c.read_f32()?, c.read_f32()?, c.read_f32()?);
            colors.push([to_u8(r), to_u8(g), to_u8(b), to_u8(a)]);
        }
    }

    let mut uvs = Vec::with_capacity(num_vertices);
    if has_uv {
        for _ in 0..num_vertices {
            uvs.push([c.read_f32()?, c.read_f32()?]);
        }
    } else {
        // On garde quand même un UV par sommet : le renderer zippe positions/normales/UV, et
        // un vecteur plus court tronquerait silencieusement le maillage.
        uvs.resize(num_vertices, [0.0, 0.0]);
    }

    let _consistency_flags = c.read_u16()?;
    let _additional_data = c.read_i32()?;

    Ok(GeometryCommon { positions, normals, uvs, colors })
}

/// Composante de couleur flottante (0..1) vers 8 bits, en bornant : quelques maillages
/// débordent légèrement de l'intervalle.
fn to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

fn parse_tri_shape_data(c: &mut Cursor, bs_version: u32) -> Result<NifSubMesh, NifError> {
    let geom = parse_geometry_common(c, bs_version)?;

    let num_triangles = c.read_u16()? as usize;
    let _num_triangle_points = c.read_u32()?;

    let mut indices = Vec::new();
    if c.read_bool()? {
        indices.reserve(num_triangles * 3);
        for _ in 0..num_triangles {
            indices.push(c.read_u16()? as u32);
            indices.push(c.read_u16()? as u32);
            indices.push(c.read_u16()? as u32);
        }
    }

    Ok(NifSubMesh {
        positions: geom.positions,
        normals: geom.normals,
        uvs: geom.uvs,
        colors: geom.colors,
        indices,
        material: NifMaterial::default(),
        animation: SubMeshAnimation::default(),
        dismember_cap: false,
        sections: Vec::new(),
        skin: None,
        name: String::new(),
    })
}

fn parse_tri_strips_data(c: &mut Cursor, bs_version: u32) -> Result<NifSubMesh, NifError> {
    let geom = parse_geometry_common(c, bs_version)?;

    let _num_triangles = c.read_u16()?; // indicatif seulement pour des bandes
    let num_strips = c.read_u16()? as usize;
    let mut strip_lengths = Vec::with_capacity(num_strips);
    for _ in 0..num_strips {
        strip_lengths.push(c.read_u16()? as usize);
    }

    let mut indices = Vec::new();
    if c.read_bool()? {
        for &len in &strip_lengths {
            let mut strip = Vec::with_capacity(len);
            for _ in 0..len {
                strip.push(c.read_u16()? as u32);
            }
            // Dans une bande, le triangle i est formé des sommets (i, i+1, i+2), avec un sens
            // de rotation qui alterne. Les indices répétés (utilisés pour recoller deux bandes)
            // donnent des triangles dégénérés qu'on saute.
            for i in 0..strip.len().saturating_sub(2) {
                let (a, b, cc) = (strip[i], strip[i + 1], strip[i + 2]);
                if a == b || b == cc || a == cc {
                    continue;
                }
                if i % 2 == 0 {
                    indices.extend_from_slice(&[a, b, cc]);
                } else {
                    indices.extend_from_slice(&[a, cc, b]);
                }
            }
        }
    }

    Ok(NifSubMesh {
        positions: geom.positions,
        normals: geom.normals,
        uvs: geom.uvs,
        colors: geom.colors,
        indices,
        material: NifMaterial::default(),
        animation: SubMeshAnimation::default(),
        dismember_cap: false,
        sections: Vec::new(),
        skin: None,
        name: String::new(),
    })
}

// --- Squelette -------------------------------------------------------------------------------

/// Lit le squelette d'un fichier NIF : ses `NiNode` nommés, à plat, chaque enfant après son parent.
///
/// Le fichier de squelette du jeu (`characters\_male\skeleton.nif`) ne contient aucune géométrie :
/// rien que cette hiérarchie de repères. C'est elle qui sert de référence commune à toutes les
/// pièces d'un personnage — corps, tête, mains, vêtements viennent de fichiers distincts et ne se
/// connaissent que par les noms d'os qu'ils citent.
/// Une place d'un meuble (`BSFurnitureMarker`) : où se met celui qui s'en sert, et tourné vers où.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FurnitureSpot {
    /// Position dans le repère du modèle.
    pub offset: [f32; 3],
    /// Vers où regarde celui qui s'y assoit, en radians, dans le repère du modèle.
    pub heading: f32,
    /// Les deux octets que la version Fallout 3 du format met à la place du type d'animation de
    /// Skyrim. Gardés bruts : leur sens se lit sur les meubles du jeu.
    pub refs: [u8; 2],
}

/// Les places d'un meuble : chaises, tabourets, lits. Vide pour un modèle qui n'en a pas.
///
/// Le bloc, de la version 20.2.0.7 : le nom (rang de chaîne), le nombre de places, puis pour
/// chacune la position (trois flottants), l'orientation (un entier court, en millièmes de
/// radian selon `nif.xml`) et deux octets.
pub fn furniture_spots(bytes: &[u8]) -> Vec<FurnitureSpot> {
    let mut c = Cursor::new(bytes);
    let Ok(header) = parse_header(&mut c) else { return Vec::new() };
    let mut spots = Vec::new();
    for i in 0..header.block_count() {
        if header.block_type(i) != "BSFurnitureMarker" || c.seek(header.block_offsets[i]).is_err() {
            continue;
        }
        let read = |c: &mut Cursor| -> Result<Vec<FurnitureSpot>, NifError> {
            c.read_i32()?;
            let count = c.read_u32()?.min(64);
            (0..count)
                .map(|_| {
                    let offset = c.read_vec3()?;
                    let heading = c.read_u16()? as f32 / 1_000.0;
                    Ok(FurnitureSpot { offset, heading, refs: [c.read_u8()?, c.read_u8()?] })
                })
                .collect()
        };
        spots.extend(read(&mut c).unwrap_or_default());
    }
    spots
}

/// La boîte du personnage que porte son squelette (`BSBound`) : centre, puis demi-côtés.
pub fn body_box(bytes: &[u8]) -> Option<[f32; 6]> {
    let mut c = Cursor::new(bytes);
    let header = parse_header(&mut c).ok()?;
    let block = (0..header.block_count()).find(|&i| header.block_type(i) == "BSBound")?;
    c.seek(header.block_offsets[block]).ok()?;
    let _name = c.read_i32().ok()?;
    let mut sides = [0.0; 6];
    for side in &mut sides {
        *side = c.read_f32().ok().filter(|x| x.is_finite())?;
    }
    Some(sides)
}

pub fn parse_skeleton(bytes: &[u8]) -> Result<Skeleton, NifError> {
    let mut c = Cursor::new(bytes);
    let header = parse_header(&mut c)?;
    let idx = index_blocks(&mut c, &header);
    let (skeleton, _) = skeleton_of(&idx, &header);
    match skeleton.bones.is_empty() {
        true => Err(NifError::Malformed("aucun nœud nommé : ce n'est pas un squelette")),
        false => Ok(skeleton),
    }
}

/// Les nœuds nommés du fichier mis à plat, et le rang de chacun par numéro de bloc.
fn skeleton_of(idx: &BlockIndex, header: &NifHeader) -> (Skeleton, HashMap<usize, usize>) {
    // Les blocs d'un NIF sont déjà rangés parents avant enfants, mais rien dans le format ne
    // l'impose. On le garantit en descendant l'arbre depuis ses racines, ce qui permet ensuite de
    // composer les poses monde en une seule passe.
    let mut skeleton = Skeleton::default();
    let mut rank: HashMap<usize, usize> = HashMap::new();
    let mut stack: Vec<(usize, Option<usize>)> = (0..header.block_count())
        .filter(|i| idx.name_of_node.contains_key(i) && !idx.parents.contains_key(i))
        .rev()
        .map(|i| (i, None))
        .collect();

    while let Some((block, parent)) = stack.pop() {
        if rank.contains_key(&block) {
            continue; // cycle ou double parentage : le premier chemin fait foi
        }
        let name = idx
            .name_of_node
            .get(&block)
            .and_then(|&s| header.strings.get(s as usize))
            .cloned()
            .unwrap_or_default();
        rank.insert(block, skeleton.bones.len());
        skeleton.bones.push(Bone {
            name,
            parent,
            rest: idx.transforms.get(&block).copied().unwrap_or_else(NifTransform::identity),
        });

        let here = rank[&block];
        for &child in idx.children.get(&block).into_iter().flatten().rev() {
            if let Ok(child) = usize::try_from(child) {
                if idx.name_of_node.contains_key(&child) {
                    stack.push((child, Some(here)));
                }
            }
        }
    }
    (skeleton, rank)
}

/// Reconstitue l'attache d'une forme au squelette à partir de son `NiSkinInstance`.
///
/// Les poids arrivent rangés par os — une liste de sommets par os — alors que le dessin les veut
/// rangés par sommet. C'est ici que la transposition se fait, et c'est aussi ici qu'on retombe sur
/// les quatre os par sommet que le matériel sait mélanger.
///
/// Le `placement` est la transformation que le nœud de la forme a déjà fait subir aux sommets.
/// La plupart des formes habillées pendent directement à la racine et il vaut l'identité — mais
/// pas les capuchons de démembrement, accrochés **sous l'os** qu'ils bouchent. Leurs sommets sont
/// alors rangés dans le repère de cet os, et leurs matrices de repos avec : sans défaire ce
/// placement, la tête d'un personnage part au double de sa hauteur.
fn resolve_skin(
    c: &mut Cursor,
    idx: &BlockIndex,
    header: &NifHeader,
    skin_ref: i32,
    vertices: usize,
    placement: &NifTransform,
) -> Option<SkinBinding> {
    let skin = idx.skins.get(&usize::try_from(skin_ref).ok()?)?;
    let data = usize::try_from(skin.data).ok()?;
    c.seek(*header.block_offsets.get(data)?).ok()?;
    let (_skin_transform, bone_data) = parse_skin_data(c)?;

    // Le `NiSkinInstance` et le `NiSkinData` décrivent les mêmes os dans le même ordre ; si les
    // deux listes n'ont pas la même longueur, c'est qu'une des deux lectures est désalignée et
    // qu'il vaut mieux ne rien habiller du tout.
    if bone_data.len() != skin.bones.len() || bone_data.is_empty() {
        return None;
    }

    let mut binding = SkinBinding {
        bones: Vec::with_capacity(bone_data.len()),
        inverse_bind: Vec::with_capacity(bone_data.len()),
        bone_of: vec![[0; BONES_PER_VERTEX]; vertices],
        weight_of: vec![[0.0; BONES_PER_VERTEX]; vertices],
    };

    let undo = placement.inverse();
    for (&block, bone) in skin.bones.iter().zip(&bone_data) {
        let name = usize::try_from(block)
            .ok()
            .and_then(|block| idx.name_of_node.get(&block))
            .and_then(|&s| header.strings.get(s as usize))
            .cloned()
            .unwrap_or_default();
        binding.bones.push(name);
        binding.inverse_bind.push(NifTransform::combine(&bone.inverse_bind, &undo));
    }

    // Un fichier sur trois range ses poids **uniquement** dans son `NiSkinPartition`, et laisse
    // `NiSkinData` vide de ce côté. Sans poids, tous les sommets se rattacheraient au premier os
    // et la forme partirait en bloc à l'autre bout du personnage : mieux vaut dire qu'on n'a pas
    // su l'habiller.
    if bone_data.iter().all(|b| b.weights.is_empty()) {
        return None;
    }

    // Un os n'est pas retenu s'il tire moins fort que les quatre déjà en place : on remplace alors
    // le plus faible des quatre. Les corps du jeu n'atteignent jamais ce cas, mais un vêtement de
    // mod le peut, et un poids ignoré en silence vaut mieux qu'un sommet parti à l'origine.
    for (number, bone) in bone_data.iter().enumerate() {
        for &(vertex, weight) in &bone.weights {
            let Some(slot) = binding.weight_of.get_mut(vertex as usize) else { continue };
            let Some((worst, &least)) =
                slot.iter().enumerate().min_by(|a, b| a.1.total_cmp(b.1))
            else {
                continue;
            };
            if weight > least {
                slot[worst] = weight;
                binding.bone_of[vertex as usize][worst] = number as u8;
            }
        }
    }

    // Les poids d'un sommet doivent sommer à 1, sinon il rétrécit vers l'origine du repère. Ils y
    // sommaient déjà avant qu'on écarte les surnuméraires ; c'est cette normalisation qui répare
    // la part perdue. Un sommet qu'aucun os ne tire — il en traîne dans quelques vêtements —
    // reste rattaché entièrement à son premier os plutôt que de s'effondrer.
    for weights in binding.weight_of.iter_mut() {
        let total: f32 = weights.iter().sum();
        match total > 1e-6 {
            true => weights.iter_mut().for_each(|w| *w /= total),
            false => weights[0] = 1.0,
        }
    }

    Some(binding)
}

// --- Assemblage ----------------------------------------------------------------------------

/// Remonte la chaîne de parents pour composer la transformation monde d'un bloc.
fn world_transform(idx: &BlockIndex, start: usize) -> NifTransform {
    let mut chain = Vec::new();
    let mut seen = HashSet::new();
    let mut cur = Some(start);
    while let Some(i) = cur {
        if !seen.insert(i) {
            break; // cycle (fichier corrompu) : on s'arrête plutôt que boucler
        }
        chain.push(i);
        cur = idx.parents.get(&i).copied();
    }

    let mut transform = NifTransform::identity();
    for &i in chain.iter().rev() {
        let local = idx.transforms.get(&i).copied().unwrap_or_else(NifTransform::identity);
        transform = NifTransform::combine(&transform, &local);
    }
    transform
}

/// `true` si le bloc est sous un `RootCollisionNode`.
fn is_collision(idx: &BlockIndex, start: usize) -> bool {
    let mut seen = HashSet::new();
    let mut cur = Some(start);
    while let Some(i) = cur {
        if idx.collision_roots.contains(&i) {
            return true;
        }
        if !seen.insert(i) {
            return false;
        }
        cur = idx.parents.get(&i).copied();
    }
    false
}

/// Décode le mode de mélange d'un `NiAlphaProperty`.
///
/// Disposition des drapeaux : bit 0 = mélange activé, bits 1-4 = facteur source, bits 5-8 =
/// facteur destination. Les facteurs suivent l'énumération Gamebryo :
/// `0 = ONE, 1 = ZERO, 2 = SRC_COLOR, 3 = INV_SRC_COLOR, 4 = DST_COLOR, 5 = INV_DST_COLOR,
///  6 = SRC_ALPHA, 7 = INV_SRC_ALPHA, 8 = DST_ALPHA, 9 = INV_DST_ALPHA, 10 = SRC_ALPHA_SAT`.
///
/// La valeur de très loin la plus fréquente est `0x00ED` : mélange activé, source `SRC_ALPHA`,
/// destination `INV_SRC_ALPHA` — la transparence classique. Le second cas courant garde la même
/// source mais met `ONE` en destination : c'est l'additif des effets lumineux.
///
/// Tout ce qui ne rentre pas dans ces deux familles retombe sur le mélange classique : c'est le
/// choix le moins spectaculaire quand on se trompe, alors qu'un additif indu fait briller un
/// objet entier.
fn blend_mode_from_flags(flags: u16) -> BlendMode {
    const ONE: u16 = 0;
    const DST_ALPHA: u16 = 8;

    if flags & 0x0001 == 0 {
        return BlendMode::Opaque;
    }
    let destination = (flags >> 5) & 0xF;
    // `ONE` en destination = la source s'ajoute au fond. `DST_ALPHA` s'en approche assez pour
    // être traité pareil : aucune cible de rendu du moteur n'a de canal alpha significatif.
    if destination == ONE || destination == DST_ALPHA {
        BlendMode::Additive
    } else {
        BlendMode::Alpha
    }
}

/// Rassemble les propriétés qui s'appliquent à une forme.
///
/// Dans un graphe Gamebryo, une `NiProperty` attachée à un nœud vaut pour **tout son
/// sous-arbre** ; celle attachée à la forme elle-même n'est que le dernier maillon. Ne lire que
/// les propriétés de la forme laisse donc passer à côté de la transparence et du rendu double
/// face de beaucoup de fichiers — les maillages d'effets rangent presque systématiquement leur
/// `NiAlphaProperty` sur le nœud racine, ce qui les faisait afficher en aplats opaques.
///
/// Les propriétés sont renvoyées de la racine vers la forme : la plus proche gagne.
fn inherited_properties(idx: &BlockIndex, shape: &ShapeRef) -> Vec<i32> {
    let mut ancestors = Vec::new();
    let mut seen = HashSet::new();
    let mut cur = idx.parents.get(&shape.index).copied();
    while let Some(node) = cur {
        if !seen.insert(node) {
            break; // cycle (fichier corrompu)
        }
        ancestors.push(node);
        cur = idx.parents.get(&node).copied();
    }

    let mut out = Vec::new();
    for node in ancestors.iter().rev() {
        if let Some(props) = idx.node_properties.get(node) {
            out.extend_from_slice(props);
        }
    }
    out.extend_from_slice(&shape.properties);
    out
}

/// Construit le matériau d'une forme à partir des `NiProperty` qui s'y appliquent.
fn resolve_material(idx: &BlockIndex, properties: &[i32]) -> NifMaterial {
    let mut mat = NifMaterial::default();

    for &prop_ref in properties {
        if prop_ref < 0 {
            continue;
        }
        let Some(prop) = idx.properties.get(&(prop_ref as usize)) else { continue };

        match prop {
            Property::ShaderTextureSet(set_ref, flags, environment) if *set_ref >= 0 => {
                mat.shader_flags = *flags;
                mat.environment_scale = *environment;
                if let Some(textures) = idx.texture_sets.get(&(*set_ref as usize)) {
                    // Goodsprings, 7 matériaux avec un cube dans le slot 4.
                    // Les deux masques de la boîte Mojave Express réutilisent la diffuse.
                    mat.environment = textures.get(4).filter(|s| !s.is_empty()).cloned();
                    mat.environment_mask = textures.get(5).filter(|s| !s.is_empty()).cloned();
                    mat.diffuse = textures.first().filter(|s| !s.is_empty()).cloned();
                    mat.normal = textures.get(1).filter(|s| !s.is_empty()).cloned();
                    mat.glow = textures.get(2).filter(|s| !s.is_empty()).cloned();
                }
                mat.hair = flags & SHADER_FLAG_HAIR != 0;
            }
            Property::ShaderTextureFile(path, falloff, flags) => {
                mat.shader_flags = *flags;
                mat.falloff = *falloff;
                mat.diffuse.get_or_insert_with(|| path.clone());
                mat.unlit = true;
            }
            Property::GrassTextureFile(path) => {
                mat.diffuse.get_or_insert_with(|| path.clone());
                mat.grass = true;
            }
            Property::TexturingBase(source_ref) if *source_ref >= 0 => {
                if let Some(path) = idx.source_textures.get(&(*source_ref as usize)) {
                    mat.diffuse.get_or_insert_with(|| path.clone());
                }
            }
            Property::Alpha { flags, threshold } => {
                mat.blend = blend_mode_from_flags(*flags);
                // Bit 9 : test alpha activé.
                if flags & 0x0200 != 0 {
                    mat.alpha_threshold = Some(*threshold as f32 / 255.0);
                }
            }
            Property::Stencil { flags } => {
                // Bits 10-11 : mode de dessin. 3 = DRAW_BOTH, 2 = DRAW_CW (face avant inversée).
                // On traite les deux comme « double face » : mieux vaut une face en trop
                // qu'un panneau invisible.
                let draw_mode = (flags & 0x0C00) >> 10;
                mat.two_sided = draw_mode == 2 || draw_mode == 3;
            }
            Property::Material { alpha, emissive, color, gloss } => {
                mat.alpha = *alpha;
                mat.emissive = *emissive;
                mat.emissive_color = *color;
                mat.gloss = *gloss;
            }
            _ => {}
        }
    }


    mat
}

/// Rassemble les contrôleurs d'animation qui s'appliquent à une forme.
///
/// Ils ne sont pas accrochés à la forme mais à ses propriétés : c'est la chaîne
/// `NiObjectNET::Controller` de chaque `NiProperty` qu'il faut parcourir, maillon par maillon.
fn resolve_animation(idx: &BlockIndex, properties: &[i32]) -> SubMeshAnimation {
    /// Garde-fou contre une chaîne circulaire dans un fichier abîmé.
    const MAX_CHAIN: usize = 32;

    let mut animation = SubMeshAnimation::default();
    let mut lights = Vec::new();

    for &prop_ref in properties {
        let Ok(prop) = usize::try_from(prop_ref) else { continue };
        let mut next = idx.controller_of.get(&prop).copied().unwrap_or(-1);

        for _ in 0..MAX_CHAIN {
            let Ok(current) = usize::try_from(next) else { break };
            let Some(controller) = idx.float_controllers.get(&current) else { break };
            next = controller.next;
            if matches!(controller.kind, FloatControllerKind::Color | FloatControllerKind::Force) {
                lights.push((current, controller));
                continue;
            }

            let Some(track) = resolve_float_track(idx, controller, current) else { continue };
            match controller.kind {
                FloatControllerKind::Alpha => animation.alpha = track,
                FloatControllerKind::UvTranslate(axis) => animation.uv_translate[axis] = track,
                FloatControllerKind::UvScale(axis) => animation.uv_scale[axis] = track,
                FloatControllerKind::UvRotate => animation.uv_rotate = track,
                FloatControllerKind::Color | FloatControllerKind::Force | FloatControllerKind::Other => {}
            }
        }
    }
    if lights.is_empty() {
        return animation;
    }

    // Un fichier sans séquence porte ses clés sur le contrôleur même : l'enseigne de l'Aces Theater.
    animation.glow = resolve_glow(idx, lights.iter().map(|&(_, c)| (c.kind, c.interpolator))).map(|mut glow| {
        let last = |a: Option<f32>, b: Option<f32>| a.unwrap_or(0.0).max(b.unwrap_or(0.0));
        glow.stop = last(glow.color.last().map(|k| k.0), glow.force.last().map(|k| k.0));
        glow.looping = true;
        glow
    });
    for (rank, sequence) in idx.sequences.iter().enumerate() {
        let driven = sequence.controlled.iter().filter_map(|&(controller, interpolator, _)| {
            let &(_, light) = lights.iter().find(|&&(at, _)| usize::try_from(controller) == Ok(at))?;
            Some((light.kind, interpolator))
        });
        let Some(glow) = resolve_glow(idx, driven) else { continue };
        let glow = Glow { start: sequence.start, stop: sequence.stop, looping: sequence.cycle != 2, ..glow };
        if idx.ambient == Some(rank) {
            animation.glow.get_or_insert_with(|| glow.clone());
        }
        animation.orders.push((rank, glow));
    }

    animation
}

/// Les clés de lumière d'une série de contrôleurs, chacun avec l'interpolateur qui le mène.
fn resolve_glow(idx: &BlockIndex, driven: impl Iterator<Item = (FloatControllerKind, i32)>) -> Option<Glow> {
    let block = |reference: i32| usize::try_from(reference).ok();
    let mut glow = Glow::default();
    for (kind, interpolator) in driven {
        let Some(interpolator) = block(interpolator) else { continue };
        match kind {
            FloatControllerKind::Color => {
                let data = idx.point_interpolators.get(&interpolator).and_then(|&data| block(data));
                if let Some(keys) = data.and_then(|data| idx.pos_data.get(&data)) {
                    glow.color = keys.clone();
                }
            }
            _ => {
                let data = idx.float_interpolators.get(&interpolator).and_then(|&(_, data)| block(data));
                if let Some(track) = data.and_then(|data| idx.float_data.get(&data)) {
                    glow.force = track.keys.iter().map(|&(t, force)| (t, [force])).collect();
                }
            }
        }
    }
    (!glow.color.is_empty() || !glow.force.is_empty()).then_some(glow)
}

/// L'exporteur a figé les sommets dans la pose de repos du fichier. Une clé
/// décrit l'orientation absolue dans le repère parent. On ne garde que l'écart
/// dans le repère du fichier, une seule fois à la lecture.
fn ambient_rotation(
    keys: &[(f32, [f32; 4])],
    parent: &NifTransform,
    rest: &NifTransform,
    start: f32,
    stop: f32,
) -> Option<Arc<RotationTrack>> {
    if keys.len() < 2 {
        return None;
    }
    let back = NifTransform::combine(parent, rest).inverse().rotation;
    let mut relative: Vec<_> = keys.iter().map(|&(t, q)| {
        let local = NifTransform::from_quaternion(q, [0.0; 3], 1.0);
        let rotation = mat3_mul(&mat3_mul(&parent.rotation, &local.rotation), &back);
        (t, NifTransform { rotation, ..NifTransform::identity() }.to_quaternion())
    }).collect();
    if relative.iter().all(|(_, q)| q[1..].iter().all(|v| v.abs() < 1e-5)) {
        return None;
    }
    relative.sort_by(|a, b| a.0.total_cmp(&b.0));
    let (start, stop) = if stop > start && (stop - start).is_finite() {
        (start, stop)
    } else {
        (relative[0].0, relative[relative.len() - 1].0)
    };
    if stop <= start || !(stop - start).is_finite() {
        return None;
    }
    let mut curve = Curve::Keys(relative);
    align_quaternions(&mut curve);
    let Curve::Keys(keys) = curve else { return None };
    Some(Arc::new(RotationTrack { keys, start, duration: stop - start }))
}

/// Rassemble, pour une forme ou un système de particules, la chaîne des nœuds animés qui le
/// portent — du plus proche au plus lointain.
///
/// La géométrie a été figée dans l'espace du fichier, transformations de la hiérarchie
/// comprises : le déplacement doit donc être exprimé dans ce même espace, et relativement à la
/// position au repos qui a servi à la figer. Les clés, elles, vivent dans le repère du **parent**
/// du nœud animé — c'est ce que dit le format, et c'est la transformation de ce parent qui les
/// ramène dans l'espace du fichier.
fn node_motion_chain(idx: &BlockIndex, from: usize) -> Vec<NodeMotion> {
    /// Garde-fou contre une hiérarchie circulaire dans un fichier abîmé.
    const MAX_DEPTH: usize = 64;

    let mut chain = Vec::new();
    let mut node = Some(from);
    for _ in 0..MAX_DEPTH {
        let Some(current) = node else { break };
        node = idx.parents.get(&current).copied();

        if let Some(motion) = idx.node_motion.get(&current) {
            chain.push(motion.clone());
        }
    }
    chain
}

/// Ramène les clés dans le même repère que les sommets déjà chargés.
fn file_motion(
    idx: &BlockIndex,
    current: usize,
    translate: MotionTrack,
    scale: FloatTrack,
    turns: &[(f32, [f32; 4])],
    (start, stop): (f32, f32),
) -> Option<NodeMotion> {
    let rest = idx.transforms.get(&current).copied().unwrap_or_else(NifTransform::identity);
    let parent = idx
        .parents
        .get(&current)
        .map_or_else(NifTransform::identity, |&p| world_transform(idx, p));

    let keys = translate
        .keys
        .iter()
        .map(|&(t, v)| {
            let local: [f32; 3] =
                std::array::from_fn(|a| (v[a] - rest.translation[a]) * parent.scale);
            (t, parent.apply_normal_unscaled(local))
        })
        .collect();

    // L'échelle du fichier est déjà cuite dans les sommets : seule compte la proportion entre
    // l'échelle animée et celle qui a servi à les cuire. Une piste qui vaut 1 partout ne
    // ferait que du travail pour rien à chaque image.
    let ratio: Vec<(f32, f32)> = match rest.scale.abs() > 1e-6 {
        true => scale.keys.iter().map(|&(t, v)| (t, v / rest.scale)).collect(),
        false => Vec::new(),
    };
    let scale = match ratio.iter().any(|&(_, v)| (v - 1.0).abs() > 1e-3) {
        true => FloatTrack::from_keys(ratio),
        false => FloatTrack::default(),
    };

    let translate = MotionTrack::new(keys, translate.parameter);
    let rotation = ambient_rotation(turns, &parent, &rest, start, stop);
    if translate.is_empty() && scale.is_empty() && rotation.is_none() {
        return None;
    }
    Some(NodeMotion {
        translate,
        scale,
        rotation,
        pivot: parent.apply_point(rest.translation),
    })
}

/// Suit un contrôleur jusqu'à ses clés, en passant par la séquence d'animation si son
/// interpolateur direct est un interpolateur de mélange sans données.
fn resolve_float_track(
    idx: &BlockIndex,
    controller: &FloatController,
    controller_index: usize,
) -> Option<FloatTrack> {
    // Une séquence qui ne se joue qu'une fois attend qu'on la demande : le champ de force qui garde
    // les portes de New Vegas n'a que l'éclair d'un impact, et reste invisible d'ici là. Seule dans
    // son fichier, elle garde le sens d'une ambiance, comme les effets que rien ne commande.
    let waiting = idx.sequences.len() > 1 && !idx.looping.contains(&controller_index);
    std::iter::once(controller.interpolator)
        .chain(idx.sequenced.get(&controller_index).into_iter().flatten().copied().filter(|_| !waiting))
        .filter_map(|r| usize::try_from(r).ok())
        .filter_map(|interpolator| idx.float_interpolators.get(&interpolator))
        .filter_map(|&(_value, data)| usize::try_from(data).ok())
        .find_map(|data| idx.float_data.get(&data))
        .filter(|track| !track.is_empty())
        .cloned()
}

/// Inventaire des types de blocs d'un fichier, du plus fréquent au moins fréquent.
///
/// Sert au mode `demo` : quand un maillage ne rend pas ce qu'on attend, savoir de quoi il est
/// fait — et repérer d'un coup d'œil un type qu'on ne sait pas encore traiter — est le premier
/// renseignement utile.
pub fn block_type_summary(bytes: &[u8]) -> Result<Vec<(String, usize)>, NifError> {
    let header = parse_header(&mut Cursor::new(bytes))?;

    let mut counts: HashMap<&str, usize> = HashMap::new();
    for i in 0..header.block_count() {
        *counts.entry(header.block_type(i)).or_default() += 1;
    }

    let mut summary: Vec<(String, usize)> = counts.into_iter().map(|(t, n)| (t.to_string(), n)).collect();
    summary.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    Ok(summary)
}

/// Parse un fichier NIF et renvoie sa géométrie affichable, découpée par matériau.
pub fn parse(bytes: &[u8]) -> Result<NifModel, NifError> {
    parse_indexed(bytes).map(|(model, ..)| model)
}

/// Les pièces pondérées d'un décor animé utilisent le squelette de ce
/// fichier. Laisser les corps et vêtements au squelette des personnages.
fn fabric(idx: &BlockIndex, shape: &ShapeRef, sub: &NifSubMesh) -> Option<Arc<Fabric>> {
    let skin = sub.skin.as_ref()?;
    if idx.node_motion.is_empty() {
        return None;
    }
    let blocks = &idx.skins.get(&usize::try_from(shape.skin_ref).ok()?)?.bones;
    let mut bones = Vec::with_capacity(blocks.len());
    for (&block, inverse) in blocks.iter().zip(&skin.inverse_bind) {
        let node = usize::try_from(block).ok()?;
        let base = NifTransform::combine(&world_transform(idx, node), inverse);
        bones.push((base, node_motion_chain(idx, node)));
    }
    if bones.iter().all(|(_, chain)| chain.is_empty()) {
        return None;
    }
    Some(Arc::new(Fabric {
        positions: sub.positions.clone(),
        normals: sub.normals.clone(),
        skin: skin.clone(),
        bones,
    }))
}

/// Comme [`parse`], en gardant pour chaque sous-maillage le bloc de la forme d'où il vient, avec
/// l'en-tête et l'index : de quoi retrouver ensuite le nœud qui le porte.
fn parse_indexed(bytes: &[u8]) -> Result<(NifModel, Vec<usize>, NifHeader, BlockIndex), NifError> {
    let mut c = Cursor::new(bytes);
    let header = parse_header(&mut c)?;
    let idx = index_blocks(&mut c, &header);

    let mut model = NifModel { collision: resolve_collision(&idx), root: idx.root, carrier: idx.carrier.clone(), ..Default::default() };
    let mut owners = Vec::new();

    let is_named = |node: usize, start: &str| {
        let name = idx.name_of_node.get(&node).and_then(|&name| header.strings.get(usize::try_from(name).ok()?));
        name.is_some_and(|name| name.starts_with(start))
    };
    let called = idx.addons.iter().filter(|&&(node, _)| is_named(node, "AddOnNode"));
    model.addons = called.map(|&(node, value)| (value, world_transform(&idx, node))).collect();
    let lit = idx.name_of_node.keys().copied().filter(|&node| is_named(node, "AttachLight")).min();
    model.light = lit.map(|node| world_transform(&idx, node).translation);

    for shape in &idx.shapes {
        // Bit 0 des drapeaux NiAVObject : nœud masqué (marqueurs d'éditeur, variantes de LOD
        // désactivées...). Le jeu ne les affiche pas non plus.
        if shape.flags & 0x0001 != 0 {
            continue;
        }
        if is_collision(&idx, shape.index) {
            continue;
        }
        if shape.data_ref < 0 {
            continue;
        }

        let data_index = shape.data_ref as usize;
        let Some(&offset) = header.block_offsets.get(data_index) else { continue };
        if c.seek(offset).is_err() {
            continue;
        }

        let mut sub = match header.block_type(data_index) {
            "NiTriShapeData" => match parse_tri_shape_data(&mut c, header.bs_version) {
                Ok(s) => s,
                Err(_) => continue,
            },
            "NiTriStripsData" => match parse_tri_strips_data(&mut c, header.bs_version) {
                Ok(s) => s,
                Err(_) => continue,
            },
            _ => continue,
        };

        if sub.positions.is_empty() || sub.indices.is_empty() {
            continue;
        }

        // Les indices viennent du fichier : un indice hors bornes ferait lire n'importe quoi
        // côté GPU. On jette la forme entière plutôt que de risquer un plantage du pilote.
        let vertex_count = sub.positions.len() as u32;
        if sub.indices.iter().any(|&i| i >= vertex_count) {
            continue;
        }

        let transform = world_transform(&idx, shape.index);
        for p in sub.positions.iter_mut() {
            *p = transform.apply_point(*p);
        }
        for n in sub.normals.iter_mut() {
            *n = transform.apply_normal(*n);
        }
        // Une échelle négative retourne la géométrie : sans inverser l'ordre des sommets, les
        // triangles seraient éliminés par le culling et l'objet deviendrait invisible.
        if transform.flips_winding() {
            for tri in sub.indices.chunks_exact_mut(3) {
                tri.swap(1, 2);
            }
        }

        let properties = inherited_properties(&idx, shape);
        sub.material = resolve_material(&idx, &properties);
        sub.material.matters = idx.matters;
        sub.animation = resolve_animation(&idx, &properties);
        for glow in sub.animation.glow.iter_mut().chain(sub.animation.orders.iter_mut().map(|(_, glow)| glow)) {
            glow.still = (sub.material.emissive_color, sub.material.emissive);
            glow.outside = sub.material.follows_outside();
        }
        sub.animation.motion = node_motion_chain(&idx, shape.index);
        sub.name = usize::try_from(shape.name)
            .ok()
            .and_then(|n| header.strings.get(n))
            .cloned()
            .unwrap_or_default();
        sub.dismember_cap = usize::try_from(shape.skin_ref)
            .is_ok_and(|skin| idx.dismember_caps.contains(&skin));
        sub.skin =
            resolve_skin(&mut c, &idx, &header, shape.skin_ref, sub.positions.len(), &transform);
        if let Some(skin) = usize::try_from(shape.skin_ref).ok().and_then(|skin| idx.skins.get(&skin)) {
            sub.sections = usize::try_from(skin.partition)
                .ok()
                .and_then(|block| header.block_offsets.get(block))
                .and_then(|&start| read_sections(&mut c, start, &skin.parts, &sub.indices))
                .unwrap_or_default();
        }
        if let Some(fabric) = fabric(&idx, shape, &sub) {
            sub.animation.motion.clear();
            sub.animation.fabric = Some(fabric);
        }
        model.submeshes.push(sub);
        owners.push(shape.index);
    }

    for system in &idx.particle_systems {
        if system.flags & 0x0001 != 0 || is_collision(&idx, system.index) {
            continue;
        }
        if let Some(built) = build_particle_system(&mut c, &idx, &header, system) {
            model.particle_systems.push(built);
        }
    }

    // Avec le drapeau, l'exporteur livre aussi les boîtes des os. Une
    // boîte sans shader sous un os sert à l'édition, jamais de tissu.
    if model.submeshes.iter().any(|s| s.animation.fabric.is_some()) {
        let mut joints = HashSet::new();
        for &bone in idx.skins.values().flat_map(|s| &s.bones) {
            let mut at = usize::try_from(bone).ok();
            while let Some(b) = at {
                if !joints.insert(b) {
                    break;
                }
                at = idx.parents.get(&b).copied();
            }
        }
        let helpers: HashSet<_> = idx.shapes.iter().filter(|s| {
            s.skin_ref < 0 && idx.parents.get(&s.index).is_some_and(|p| joints.contains(p))
                && matches!(inherited_properties(&idx, s).as_slice(),
                    &[id] if id >= 0 && header.block_type(id as usize) == "NiMaterialProperty")
        }).map(|s| s.index).collect();
        (model.submeshes, owners) = model.submeshes.into_iter().zip(owners)
            .filter(|(s, id)| !(helpers.contains(id) && s.indices.len() == 36 && s.positions.len() == 24))
            .unzip();
    }

    trim_stray_collision(&mut model);
    Ok((model, owners, header, idx))
}

/// Jette les morceaux de coque qui tombent loin de tout ce que le modèle montre.
///
/// Une poignée de fichiers — les collections statiques assemblées par l'éditeur, surtout —
/// traînent une coque isolée à des milliers d'unités du reste : `SCOLParkingLotChunk03b.NIF`
/// range la sienne à 3 500 unités alors que son maillage s'arrête à 470. Rien dans le fichier ne
/// permet de dire s'il s'agit d'une scorie de l'assemblage ou d'un repère mal recopié ; ce qui est
/// sûr, c'est qu'un mur invisible planté loin de tout décor visible ne peut être qu'une gêne.
///
/// La marge est large — la taille du modèle de chaque côté de sa propre boîte — pour ne toucher
/// qu'à ces cas francs. Un modèle sans maillage visible n'est pas concerné : ce sont les blocs de
/// collision pure du jeu, qui n'ont rien à montrer et tout à arrêter.
fn trim_stray_collision(model: &mut NifModel) {
    if model.collision.is_empty() || model.submeshes.is_empty() {
        return;
    }
    let mut min = [f32::MAX; 3];
    let mut max = [f32::MIN; 3];
    for p in model.submeshes.iter().flat_map(|s| &s.positions) {
        for a in 0..3 {
            min[a] = min[a].min(p[a]);
            max[a] = max[a].max(p[a]);
        }
    }
    let margin = (0..3).map(|a| max[a] - min[a]).fold(0.0f32, f32::max);
    if !margin.is_finite() || margin <= 0.0 {
        return;
    }

    // De proche en proche : ce qui touche un morceau gardé l'est aussi. Le décor découpé en plusieurs
    // fichiers range toute sa coque dans un seul. Celui du terminal McCarran fait 800 unités et porte le sol
    // des 5 000 du hall : à ne garder que les alentours, on perdait 659 de ses 1 097 triangles, et l'on
    // tombait à travers le palier.
    let hull = &mut model.collision;
    let reach = |t: &[u32; 3]| {
        let corners = t.map(|i| hull.vertices[i as usize]);
        let side = |pick: fn(f32, f32) -> f32| -> [f32; 3] { std::array::from_fn(|a| pick(pick(corners[0][a], corners[1][a]), corners[2][a])) };
        (side(f32::min), side(f32::max))
    };
    let (mut low, mut high) = (min.map(|v| v - margin), max.map(|v| v + margin));
    let mut waiting: Vec<_> = hull.triangles.iter().map(|t| (*t, reach(t))).collect();
    let mut kept = Vec::with_capacity(waiting.len());
    loop {
        let before = kept.len();
        waiting.retain(|&(triangle, (from, to))| {
            let touches = (0..3).all(|a| to[a] >= low[a] && from[a] <= high[a]);
            if touches {
                kept.push(triangle);
                for a in 0..3 {
                    (low[a], high[a]) = (low[a].min(from[a]), high[a].max(to[a]));
                }
            }
            !touches
        });
        if waiting.is_empty() || kept.len() == before {
            break;
        }
    }
    hull.triangles = kept;

    // Les sommets devenus orphelins partiraient sinon fausser la boîte englobante de la coque —
    // et c'est elle qui sert à vérifier que le décor solide épouse le décor visible.
    let mut remap = vec![u32::MAX; hull.vertices.len()];
    let mut vertices = Vec::with_capacity(hull.vertices.len());
    for tri in &mut hull.triangles {
        for i in tri.iter_mut() {
            if remap[*i as usize] == u32::MAX {
                remap[*i as usize] = vertices.len() as u32;
                vertices.push(hull.vertices[*i as usize]);
            }
            *i = remap[*i as usize];
        }
    }
    hull.vertices = vertices;
}

/// Rassemble un système de particules à partir de son bloc et de ses modificateurs.
///
/// Le débit d'émission n'est pas dans le système : il vit dans un `NiPSysEmitterCtlr`, un
/// contrôleur animé par une courbe. Plutôt que de décoder cette courbe pour une valeur qui est
/// constante dans l'immense majorité des cas, on la déduit du régime permanent que le fichier
/// dimensionne lui-même : `capacité / durée de vie` particules par seconde remplit exactement le
/// tampon prévu par l'artiste, sans jamais le dépasser.
fn build_particle_system(
    c: &mut Cursor,
    idx: &BlockIndex,
    header: &NifHeader,
    system: &ParticleSystemRef,
) -> Option<NifParticleSystem> {
    let mut emitter: Option<EmitterParams> = None;
    let mut pulls: Vec<(i32, [f32; 3])> = Vec::new();
    let mut grow_time = 0.0;
    let mut fade_time = 0.0;
    let mut base_scale = 0.0;
    let mut color_curve = None;
    let mut spin = None;

    for &reference in &system.modifiers {
        if reference < 0 {
            continue;
        }
        match idx.modifiers.get(&(reference as usize)) {
            Some(Modifier::Emitter(params)) => emitter.get_or_insert(*params),
            Some(Modifier::Gravity(object, g)) => {
                pulls.push((*object, *g));
                continue;
            }
            Some(Modifier::GrowFade { grow_time: g, fade_time: f, base_scale: b }) => {
                base_scale = *b;
                grow_time = *g;
                fade_time = *f;
                continue;
            }
            Some(Modifier::ColorCurve(curve)) => {
                color_curve = Some(*curve);
                continue;
            }
            Some(Modifier::Spin(s)) => {
                spin = Some(*s);
                continue;
            }
            None => continue,
        };
    }

    // Sans émetteur, rien à simuler : le système reste vide toute la partie.
    let emitter = emitter?;

    let capacity = (system.data_ref >= 0)
        .then(|| idx.psys_capacity.get(&(system.data_ref as usize)).copied())
        .flatten()
        .unwrap_or(0);
    if capacity == 0 {
        return None;
    }

    let properties = inherited_properties(
        idx,
        &ShapeRef {
            index: system.index,
            data_ref: -1,
            skin_ref: -1,
            properties: system.properties.clone(),
            flags: 0,
            name: -1,
        },
    );
    let material = resolve_material(idx, &properties);
    let alpha = resolve_animation(idx, &properties).alpha;
    let transform = world_transform(idx, system.index);
    let scale = transform.scale.abs().max(1e-3);

    // Chaque force est écrite dans le repère de son propre nœud, souvent nommé « Wind01 », et toutes
    // s'ajoutent ; le reste de la simulation se fait en coordonnées monde. Ce nœud est tourné pour 713
    // des 748 forces du jeu. À lire son axe dans le repère de l'émetteur, le vent qui couche la fumée
    // la poussait droit vers le ciel, et la pesanteur faisait monter les gravats.
    let gravity = pulls.iter().fold([0.0f32; 3], |sum, &(object, pull)| {
        let node = usize::try_from(object).ok().filter(|node| idx.transforms.contains_key(node));
        let pull = node.map_or(transform, |node| world_transform(idx, node)).apply_normal_unscaled(pull);
        std::array::from_fn(|k| sum[k] + pull[k])
    });

    let emitter_mesh = emitter_surface(c, idx, header, emitter.mesh, &transform);

    Some(NifParticleSystem {
        origin: transform.translation,
        rotation: transform.rotation,
        max_particles: capacity.min(4096),
        birth_rate: idx.birth_rates.get(&system.index).copied(),
        awaits_trigger: idx.awaiting_trigger.contains(&system.index),
        texture: material.diffuse,
        additive: material.blend == BlendMode::Additive,
        emitter: scale_shape(emitter.shape, scale),
        speed: emitter.speed * scale,
        speed_variation: emitter.speed_variation * scale,
        declination: emitter.declination,
        declination_variation: emitter.declination_variation,
        planar_angle: emitter.planar_angle,
        planar_angle_variation: emitter.planar_angle_variation,
        color: emitter.color,
        radius: emitter.radius * scale,
        radius_variation: emitter.radius_variation * scale,
        life_span: emitter.life_span,
        life_span_variation: emitter.life_span_variation,
        gravity,
        grow_time,
        fade_time,
        base_scale,
        color_curve,
        emitter_mesh,
        alpha,
        motion: node_motion_chain(idx, system.index),
        atlas: (system.data_ref >= 0)
            .then(|| idx.psys_atlas.get(&(system.data_ref as usize)).cloned())
            .flatten()
            .unwrap_or_default(),
        spin,
    })
}

/// Les vignettes d'un `NiPSysData`, lues à partir du début du bloc.
///
/// Sous Fallout 3 et New Vegas (*BS* 34), le tampon ne range **aucun** tableau par particule :
/// les drapeaux « a des sommets », « a des rayons »… valent 1 mais rien ne suit. Le bloc fait
/// donc 45 octets, plus 16 par vignette, et le nombre de vignettes est un **octet** à l'offset 43
/// (vérifié sur les 1 579 tampons du jeu : tous retombent exactement sur leur taille).
fn parse_atlas(c: &mut Cursor, start: usize, size: u32) -> Option<Vec<[f32; 4]>> {
    const COUNT_AT: usize = 43;
    c.seek(start + COUNT_AT).ok()?;
    let count = c.read_u8().ok()? as usize;
    if count < 2 || size as usize != COUNT_AT + 1 + 16 * count + 1 {
        return None;
    }
    let atlas: Vec<[f32; 4]> = (0..count)
        .map(|_| Some([c.read_f32().ok()?, c.read_f32().ok()?, c.read_f32().ok()?, c.read_f32().ok()?]))
        .collect::<Option<_>>()?;
    let plausible = |&[u, w, v, h]: &[f32; 4]| (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v) && w > 0.0 && h > 0.0 && w <= 1.0 && h <= 1.0;
    atlas.iter().all(plausible).then_some(atlas)
}

/// Ramène la surface de naissance d'un `NiPSysMeshEmitter` dans le repère de l'émetteur.
///
/// La géométrie visée vit ailleurs dans le graphe, avec sa propre transformation ; il faut donc
/// la porter en coordonnées du fichier, puis la ramener dans le repère du système — qui est celui
/// dans lequel la simulation tire ses positions de naissance.
///
/// Le maillage n'est pas dessiné ici : il ne sert qu'à semer des points. C'est parfois la même
/// forme que le décor de l'effet — le cône du tourbillon de poussière — parfois une forme
/// invisible faite exprès.
fn emitter_surface(
    c: &mut Cursor,
    idx: &BlockIndex,
    header: &NifHeader,
    mesh: i32,
    system_transform: &NifTransform,
) -> Vec<[[f32; 3]; 3]> {
    /// Au-delà, la surface ne gagne plus en précision et ne fait que coûter de la mémoire.
    const MAX_TRIANGLES: usize = 4096;

    let Ok(mesh) = usize::try_from(mesh) else { return Vec::new() };
    let Some(shape) = idx.shapes.iter().find(|s| s.index == mesh) else { return Vec::new() };
    let Ok(data) = usize::try_from(shape.data_ref) else { return Vec::new() };
    let Some(&offset) = header.block_offsets.get(data) else { return Vec::new() };
    if c.seek(offset).is_err() {
        return Vec::new();
    }

    let sub = match header.block_type(data) {
        "NiTriShapeData" => parse_tri_shape_data(c, header.bs_version),
        "NiTriStripsData" => parse_tri_strips_data(c, header.bs_version),
        _ => return Vec::new(),
    };
    let Ok(sub) = sub else { return Vec::new() };

    let to_file = world_transform(idx, mesh);
    let count = sub.positions.len() as u32;
    sub.indices
        .chunks_exact(3)
        .take(MAX_TRIANGLES)
        .filter(|t| t.iter().all(|&i| i < count))
        .map(|t| {
            std::array::from_fn(|corner| {
                let point = to_file.apply_point(sub.positions[t[corner] as usize]);
                system_transform.local_unscaled(point)
            })
        })
        .collect()
}

/// Applique l'échelle du nœud aux dimensions d'un volume d'émission.
fn scale_shape(shape: EmitterShape, scale: f32) -> EmitterShape {
    match shape {
        EmitterShape::Point => EmitterShape::Point,
        EmitterShape::Box { width, height, depth } => EmitterShape::Box {
            width: width * scale,
            height: height * scale,
            depth: depth * scale,
        },
        EmitterShape::Sphere { radius } => EmitterShape::Sphere { radius: radius * scale },
        EmitterShape::Cylinder { radius, height } => EmitterShape::Cylinder {
            radius: radius * scale,
            height: height * scale,
        },
    }
}

// ---------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------
#[cfg(test)]
mod tests {
    use super::*;

    /// Une guirlande qui boucle reprend au début ; une enseigne qu'on éteint garde sa dernière couleur,
    /// et une force absente du fichier reste celle du matériau.
    #[test]
    fn a_light_loops_or_holds_its_last_color() {
        let color = vec![(1.0, [0.0; 3]), (3.0, [1.0, 0.5, -1.0])];
        let glow = Glow { color, still: ([9.0; 3], 2.0), start: 1.0, stop: 3.0, looping: true, ..Default::default() };
        assert_eq!(glow.at(0.0), ([0.0; 3], 2.0));
        assert_eq!(glow.at(1.0), ([0.5, 0.25, 0.0], 2.0));
        assert_eq!(glow.at(5.0), glow.at(1.0));
        assert!(!glow.is_over(100.0));
        let once = Glow { looping: false, ..glow };
        assert_eq!(once.at(9.0), ([1.0, 0.5, 0.0], 2.0));
        assert!(once.is_over(2.0) && !once.is_over(1.9));
        assert_eq!(Glow { still: ([0.3; 3], 1.5), ..Default::default() }.at(4.0), ([0.3; 3], 1.5));
    }

    /// Les huit flottants de mouvement d'un `bhkRigidBody` doivent se lire dans cet ordre-là et
    /// pas un autre : un champ inséré de trop, et le rebond ramasse un plafond de vitesse que le
    /// contrôle de plausibilité rejette, ce qui rend tous les corps du jeu illisibles d'un coup.
    #[test]
    fn the_movement_fields_follow_one_another_without_a_gap() {
        const MASS: usize = RIGID_BODY_TRANSFORM + 32 + 32 + 48 + 16;
        // Les valeurs relevées sur la boîte de conserve du jeu.
        let releve = [10.0f32, 0.1, 0.05, 0.5, 0.4, 1068.0, 31.57, 0.15];

        let mut data = vec![0u8; MASS];
        for v in releve {
            data.extend_from_slice(&v.to_le_bytes());
        }
        data.extend_from_slice(&[4, 2, 2, 3]); // régime, désactivation, solveur, qualité

        let motion = parse_rigid_body_motion(&mut Cursor::new(&data), 0)
            .expect("les valeurs du jeu doivent passer le contrôle de plausibilité");
        assert_eq!(motion.mass, 10.0);
        assert_eq!(motion.friction, 0.5);
        assert_eq!(motion.restitution, 0.4);
        assert_eq!(motion.system, 4);
        assert!(motion.dynamic, "l'inertie de boîte est un corps libre de bouger");
    }

    /// Le décor ne doit pas se mettre à tomber : régime fixe et masse nulle donnent un corps figé.
    #[test]
    fn scenery_stays_where_it_was_put() {
        const MASS: usize = RIGID_BODY_TRANSFORM + 32 + 32 + 48 + 16;
        let mut data = vec![0u8; MASS];
        for v in [0.0f32, 0.1, 0.05, 0.5, 0.4, 1068.0, 31.57, 0.15] {
            data.extend_from_slice(&v.to_le_bytes());
        }
        data.extend_from_slice(&[MOTION_FIXED, 1, 1, 1]);

        let motion = parse_rigid_body_motion(&mut Cursor::new(&data), 0).expect("lisible");
        assert!(!motion.dynamic);
    }

    /// Une lecture tombée à côté doit se dire telle, pas se déguiser en décor : sans quoi on ne
    /// mesure plus que ses propres replis.
    #[test]
    fn a_reading_that_missed_says_so() {
        const MASS: usize = RIGID_BODY_TRANSFORM + 32 + 32 + 48 + 16;
        let mut data = vec![0u8; MASS];
        // Un rebond de 1068 — le plafond de vitesse lu une case trop loin — n'est pas un rebond.
        for v in [10.0f32, 0.1, 0.05, 0.5, 1068.0, 31.57, 0.15, 0.0] {
            data.extend_from_slice(&v.to_le_bytes());
        }
        data.extend_from_slice(&[4, 2, 2, 3]);

        assert!(parse_rigid_body_motion(&mut Cursor::new(&data), 0).is_none());
    }

    fn push_export_string(buf: &mut Vec<u8>, s: &str) {
        let mut bytes = s.as_bytes().to_vec();
        bytes.push(0);
        buf.push(bytes.len() as u8);
        buf.extend_from_slice(&bytes);
    }

    fn push_sized_string(buf: &mut Vec<u8>, s: &str) {
        buf.extend_from_slice(&(s.len() as u32).to_le_bytes());
        buf.extend_from_slice(s.as_bytes());
    }

    fn push_vec3(buf: &mut Vec<u8>, v: [f32; 3]) {
        for x in v {
            buf.extend_from_slice(&x.to_le_bytes());
        }
    }

    /// En-tête `NiAVObject` : identité, sans propriété. Les NIF de test déclarent BSVersion 34,
    /// donc `Flags` s'écrit sur 4 octets (cf. `parse_avobject`).
    fn push_avobject(buf: &mut Vec<u8>, properties: &[i32]) {
        buf.extend_from_slice(&(-1i32).to_le_bytes()); // Name
        buf.extend_from_slice(&0u32.to_le_bytes()); // Num Extra Data
        buf.extend_from_slice(&(-1i32).to_le_bytes()); // Controller
        buf.extend_from_slice(&0u32.to_le_bytes()); // Flags
        push_vec3(buf, [0.0, 0.0, 0.0]); // Translation
        push_vec3(buf, [1.0, 0.0, 0.0]); // Rotation, ligne 0
        push_vec3(buf, [0.0, 1.0, 0.0]);
        push_vec3(buf, [0.0, 0.0, 1.0]);
        buf.extend_from_slice(&1.0f32.to_le_bytes()); // Scale
        buf.extend_from_slice(&(properties.len() as u32).to_le_bytes());
        for &p in properties {
            buf.extend_from_slice(&p.to_le_bytes());
        }
        buf.extend_from_slice(&(-1i32).to_le_bytes()); // Collision Object
    }

    /// `NiTriShape` pointant sur le bloc `data_ref`, avec les propriétés données.
    fn build_trishape(data_ref: i32, properties: &[i32]) -> Vec<u8> {
        let mut b = Vec::new();
        push_avobject(&mut b, properties);
        b.extend_from_slice(&data_ref.to_le_bytes()); // Data
        b.extend_from_slice(&(-1i32).to_le_bytes()); // Skin Instance
        b
    }

    /// `NiTriShapeData` : un triangle, avec UV et normales.
    fn build_trishape_data() -> Vec<u8> {
        build_trishape_data_with_colors(&[])
    }

    /// Idem, avec une couleur par sommet (niveau de gris, alpha 1) pour chaque valeur donnée.
    fn build_trishape_data_with_colors(greys: &[f32]) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&0i32.to_le_bytes()); // Group ID
        b.extend_from_slice(&3u16.to_le_bytes()); // Num Vertices
        b.push(0); // Keep Flags
        b.push(0); // Compress Flags
        b.push(1); // Has Vertices
        push_vec3(&mut b, [0.0, 0.0, 0.0]);
        push_vec3(&mut b, [1.0, 0.0, 0.0]);
        push_vec3(&mut b, [0.0, 1.0, 0.0]);
        b.extend_from_slice(&0x0001u16.to_le_bytes()); // BS Vector Flags : UV, pas de tangentes
        b.push(1); // Has Normals
        push_vec3(&mut b, [0.0, 0.0, 1.0]);
        push_vec3(&mut b, [0.0, 0.0, 1.0]);
        push_vec3(&mut b, [0.0, 0.0, 1.0]);
        b.extend_from_slice(&[0u8; 16]); // Bounding Sphere
        b.push(u8::from(!greys.is_empty())); // Has Vertex Colors
        for &g in greys {
            for component in [g, g, g, 1.0] {
                b.extend_from_slice(&component.to_le_bytes());
            }
        }
        b.extend_from_slice(&[0u8; 24]); // 3 UV * 8 octets
        b.extend_from_slice(&0u16.to_le_bytes()); // Consistency Flags
        b.extend_from_slice(&(-1i32).to_le_bytes()); // Additional Data
        b.extend_from_slice(&1u16.to_le_bytes()); // Num Triangles
        b.extend_from_slice(&3u32.to_le_bytes()); // Num Triangle Points
        b.push(1); // Has Triangles
        for i in [0u16, 1, 2] {
            b.extend_from_slice(&i.to_le_bytes());
        }
        b
    }

    /// `NiTriStripsData` : un quad en une bande de 4 sommets, sans UV ni normales.
    fn build_tristrips_data() -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&0i32.to_le_bytes());
        b.extend_from_slice(&4u16.to_le_bytes());
        b.push(0);
        b.push(0);
        b.push(1);
        push_vec3(&mut b, [0.0, 0.0, 0.0]);
        push_vec3(&mut b, [1.0, 0.0, 0.0]);
        push_vec3(&mut b, [0.0, 1.0, 0.0]);
        push_vec3(&mut b, [1.0, 1.0, 0.0]);
        b.extend_from_slice(&0x0000u16.to_le_bytes()); // ni UV ni tangentes
        b.push(0); // Has Normals
        b.extend_from_slice(&[0u8; 16]);
        b.push(0); // Has Vertex Colors
        b.extend_from_slice(&0u16.to_le_bytes());
        b.extend_from_slice(&(-1i32).to_le_bytes());
        b.extend_from_slice(&2u16.to_le_bytes()); // Num Triangles
        b.extend_from_slice(&1u16.to_le_bytes()); // Num Strips
        b.extend_from_slice(&4u16.to_le_bytes()); // Strip Lengths[0]
        b.push(1); // Has Points
        for i in [0u16, 1, 2, 3] {
            b.extend_from_slice(&i.to_le_bytes());
        }
        b
    }

    fn build_texture_set(paths: &[&str]) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&(paths.len() as u32).to_le_bytes());
        for p in paths {
            push_sized_string(&mut b, p);
        }
        b
    }

    /// `BSShaderPPLightingProperty` pointant sur le `BSShaderTextureSet` `set_ref`.
    fn build_shader_property(set_ref: i32) -> Vec<u8> {
        build_shader_property_flagged(set_ref, 0)
    }

    /// Idem, avec le premier mot de drapeaux du shader donné.
    fn build_shader_property_flagged(set_ref: i32, flags: u32) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&(-1i32).to_le_bytes()); // Name
        b.extend_from_slice(&0u32.to_le_bytes()); // Num Extra Data
        b.extend_from_slice(&(-1i32).to_le_bytes()); // Controller
        b.extend_from_slice(&0u16.to_le_bytes()); // NiShadeProperty Flags
        b.extend_from_slice(&1u32.to_le_bytes()); // Shader Type
        b.extend_from_slice(&flags.to_le_bytes()); // Shader Flags
        b.extend_from_slice(&0u32.to_le_bytes()); // Shader Flags 2
        b.extend_from_slice(&1.0f32.to_le_bytes()); // Env Map Scale
        b.extend_from_slice(&0u32.to_le_bytes()); // Texture Clamp Mode
        b.extend_from_slice(&set_ref.to_le_bytes()); // Texture Set
        b
    }

    /// `NiAlphaProperty` avec les drapeaux et le seuil donnés.
    fn build_alpha_property(flags: u16, threshold: u8) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&(-1i32).to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&(-1i32).to_le_bytes());
        b.extend_from_slice(&flags.to_le_bytes());
        b.push(threshold);
        b
    }

    /// `NiNode` avec la liste d'enfants donnée (transformation identité).
    fn build_node(children: &[i32]) -> Vec<u8> {
        let mut b = Vec::new();
        push_avobject(&mut b, &[]);
        b.extend_from_slice(&(children.len() as u32).to_le_bytes());
        for &c in children {
            b.extend_from_slice(&c.to_le_bytes());
        }
        b.extend_from_slice(&0u32.to_le_bytes()); // Num Effects
        b
    }

    /// Assemble un NIF complet à partir de (type, octets) par bloc.
    fn build_nif(blocks: &[(&str, Vec<u8>)], strings: &[&str]) -> Vec<u8> {
        let mut types: Vec<&str> = Vec::new();
        for (t, _) in blocks {
            if !types.contains(t) {
                types.push(t);
            }
        }

        let mut f = Vec::new();
        f.extend_from_slice(b"Gamebryo File Format, Version 20.2.0.7\n");
        f.extend_from_slice(&NIF_VERSION_FO_NV.to_le_bytes());
        f.push(1); // little-endian
        f.extend_from_slice(&NIF_USER_VERSION_FALLOUT.to_le_bytes());
        f.extend_from_slice(&(blocks.len() as u32).to_le_bytes());

        f.extend_from_slice(&34u32.to_le_bytes()); // BS Version (FO3/FNV)
        push_export_string(&mut f, ""); // Author
        push_export_string(&mut f, ""); // Process Script
        push_export_string(&mut f, ""); // Export Script

        f.extend_from_slice(&(types.len() as u16).to_le_bytes());
        for t in &types {
            push_sized_string(&mut f, t);
        }
        for (t, _) in blocks {
            let i = types.iter().position(|x| x == t).unwrap() as u16;
            f.extend_from_slice(&i.to_le_bytes());
        }
        for (_, data) in blocks {
            f.extend_from_slice(&(data.len() as u32).to_le_bytes());
        }

        f.extend_from_slice(&(strings.len() as u32).to_le_bytes());
        f.extend_from_slice(&32u32.to_le_bytes()); // Max String Length
        for s in strings {
            push_sized_string(&mut f, s);
        }
        f.extend_from_slice(&0u32.to_le_bytes()); // Num Groups

        for (_, data) in blocks {
            f.extend_from_slice(data);
        }
        f
    }

    /// `NiTransformController` visant `target`, avec ses drapeaux `NiTimeController`.
    fn build_transform_controller(flags: u16, target: i32, interpolator: i32) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&(-1i32).to_le_bytes()); // Next Controller
        b.extend_from_slice(&flags.to_le_bytes());
        for value in [1.0f32, 0.0, 0.0, 4.0] {
            b.extend_from_slice(&value.to_le_bytes()); // Frequency, Phase, Start, Stop
        }
        b.extend_from_slice(&target.to_le_bytes());
        b.extend_from_slice(&interpolator.to_le_bytes());
        b
    }

    /// `NiMultiTargetTransformController` : sa cible propre est la racine, les nœuds animés sont
    /// dans la liste qui suit.
    fn build_multi_target_controller(targets: &[i32]) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&(-1i32).to_le_bytes());
        b.extend_from_slice(&0x006Cu16.to_le_bytes());
        for value in [1.0f32, 0.0, f32::MAX, -f32::MAX] {
            b.extend_from_slice(&value.to_le_bytes());
        }
        b.extend_from_slice(&0i32.to_le_bytes()); // Target : la racine
        b.extend_from_slice(&(targets.len() as u16).to_le_bytes());
        for &t in targets {
            b.extend_from_slice(&t.to_le_bytes());
        }
        b
    }

    fn build_transform_interpolator(data: i32) -> Vec<u8> {
        let mut b = Vec::new();
        for _ in 0..8 {
            b.extend_from_slice(&f32::MIN.to_le_bytes()); // transformation de repos, non renseignée
        }
        b.extend_from_slice(&data.to_le_bytes());
        b
    }

    /// `NiTransformData` sans rotation, avec des clés de translation linéaires et pas d'échelle.
    fn build_transform_data(keys: &[(f32, [f32; 3])]) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&0u32.to_le_bytes()); // Num Rotation Keys
        b.extend_from_slice(&(keys.len() as u32).to_le_bytes());
        b.extend_from_slice(&1u32.to_le_bytes()); // interpolation linéaire
        for &(time, value) in keys {
            b.extend_from_slice(&time.to_le_bytes());
            push_vec3(&mut b, value);
        }
        b.extend_from_slice(&0u32.to_le_bytes()); // Num Scale Keys
        b
    }

    /// `NiControllerSequence` cyclique nommée `name`, animant un seul nœud.
    fn build_sequence(name: i32, cycle: u32, controlled: &[(i32, i32, i32)]) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&name.to_le_bytes());
        b.extend_from_slice(&(controlled.len() as u32).to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes()); // Array Grow By
        for &(interpolator, controller, node) in controlled {
            b.extend_from_slice(&interpolator.to_le_bytes());
            b.extend_from_slice(&controller.to_le_bytes());
            b.push(0); // Priority
            b.extend_from_slice(&node.to_le_bytes());
            for _ in 0..4 {
                b.extend_from_slice(&(-1i32).to_le_bytes()); // types et identifiants
            }
        }
        b.extend_from_slice(&1.0f32.to_le_bytes()); // Weight
        b.extend_from_slice(&(-1i32).to_le_bytes()); // Text Keys
        b.extend_from_slice(&cycle.to_le_bytes());
        b.extend_from_slice(&1.0f32.to_le_bytes()); // Frequency
        b.extend_from_slice(&0.0f32.to_le_bytes()); // Start Time
        b.extend_from_slice(&4.0f32.to_le_bytes()); // Stop Time
        b
    }

    /// `NiNode` nommé, pour que les séquences puissent le désigner.
    fn build_named_node(name: i32, children: &[i32]) -> Vec<u8> {
        let mut b = build_node(children);
        b[..4].copy_from_slice(&name.to_le_bytes());
        b
    }

    /// Un contrôleur autonome qui boucle déplace bien la géométrie.
    /// Un interpolateur sans clés porte sa pose : `2hraim.kf` tient ainsi le nœud `Weapon` du
    /// squelette subjectif. Une composante à `-FLT_MAX` ne dit rien.
    #[test]
    fn keyless_interpolators_carry_their_pose() {
        let mut bytes = Vec::new();
        // Quatre composantes distinctes pour détecter une permutation de w, x, y et z.
        for v in [6.0f32, 2.0, 0.5, 0.8, -0.4, 0.4, 0.2, 1.0] {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        bytes.extend_from_slice(&(-1i32).to_le_bytes());
        let ((translation, rotation), data) = fixed_pose(&mut Cursor::new(&bytes)).unwrap();
        assert_eq!(data, -1);
        assert_eq!(translation, Some([6.0, 2.0, 0.5]));
        assert_eq!(rotation, Some([0.8, -0.4, 0.4, 0.2]));

        let unset = build_transform_interpolator(5);
        let ((translation, rotation), data) = fixed_pose(&mut Cursor::new(&unset)).unwrap();
        assert_eq!((translation, rotation, data), (None, None, 5));
    }

    #[test]
    fn standalone_looping_controller_moves_the_mesh() {
        let nif = build_nif(
            &[
                ("NiNode", build_node(&[1])),
                ("NiTriShape", build_trishape(2, &[])),
                ("NiTriShapeData", build_trishape_data()),
                // 0x0008 : actif, type de cycle 0 (boucle).
                ("NiTransformController", build_transform_controller(0x0008, 1, 4)),
                ("NiTransformInterpolator", build_transform_interpolator(5)),
                (
                    "NiTransformData",
                    build_transform_data(&[(0.0, [0.0; 3]), (2.0, [100.0, 0.0, 0.0])]),
                ),
            ],
            &[],
        );

        let model = parse(&nif).expect("doit parser");
        let animation = &model.submeshes[0].animation;
        let NifTransform { scale, translation: offset, .. } = animation.node_motion(1.0).expect("le nœud doit être animé");
        assert!((scale - 1.0).abs() < 1e-6, "aucune clé d'échelle : le facteur reste neutre");
        assert!((offset[0] - 50.0).abs() < 1e-3, "à mi-parcours, la moitié du chemin : {offset:?}");
        assert!((animation.motion_reach([0.0; 3], 0.0) - 100.0).abs() < 1e-3);
    }

    /// Le même fichier, mais dont le contrôleur ne joue qu'une fois : c'est une animation que le
    /// jeu déclenche par script — porte, ascenseur, véhicule — et rien ne doit bouger tout seul.
    #[test]
    fn play_once_controller_stays_put() {
        let nif = build_nif(
            &[
                ("NiNode", build_node(&[1])),
                ("NiTriShape", build_trishape(2, &[])),
                ("NiTriShapeData", build_trishape_data()),
                // 0x000C : actif, type de cycle 2 (une seule fois).
                ("NiTransformController", build_transform_controller(0x000C, 1, 4)),
                ("NiTransformInterpolator", build_transform_interpolator(5)),
                (
                    "NiTransformData",
                    build_transform_data(&[(0.0, [0.0; 3]), (2.0, [100.0, 0.0, 0.0])]),
                ),
            ],
            &[],
        );

        let model = parse(&nif).expect("doit parser");
        assert!(model.submeshes[0].animation.node_motion(1.0).is_none());
    }

    /// Un `NiControllerManager` dont l'unique séquence est `Idle` en boucle : c'est de
    /// l'ambiance, elle se joue.
    #[test]
    fn lone_idle_sequence_moves_the_mesh() {
        let nif = build_nif(
            &[
                ("NiNode", build_node(&[1])),
                ("NiNode", build_named_node(1, &[2])),
                ("NiTriShape", build_trishape(3, &[])),
                ("NiTriShapeData", build_trishape_data()),
                ("NiMultiTargetTransformController", build_multi_target_controller(&[1])),
                ("NiControllerSequence", build_sequence(0, 0, &[(6, 4, 1)])),
                ("NiTransformInterpolator", build_transform_interpolator(7)),
                (
                    "NiTransformData",
                    build_transform_data(&[(0.0, [0.0; 3]), (4.0, [0.0, 80.0, 0.0])]),
                ),
            ],
            &["Idle", "Mover"],
        );

        let model = parse(&nif).expect("doit parser");
        let NifTransform { translation: offset, .. } = model.submeshes[0]
            .animation
            .node_motion(1.0)
            .expect("la séquence d'ambiance doit animer le nœud");
        assert!((offset[1] - 20.0).abs() < 1e-3, "un quart du chemin après une seconde : {offset:?}");
    }

    /// Le même fichier avec une seconde séquence : le maillage attend un script pour choisir
    /// laquelle jouer, et ne doit donc rien jouer du tout.
    #[test]
    fn a_second_sequence_disables_the_idle_one() {
        let nif = build_nif(
            &[
                ("NiNode", build_node(&[1])),
                ("NiNode", build_named_node(1, &[2])),
                ("NiTriShape", build_trishape(3, &[])),
                ("NiTriShapeData", build_trishape_data()),
                ("NiMultiTargetTransformController", build_multi_target_controller(&[1])),
                ("NiControllerSequence", build_sequence(0, 0, &[(6, 4, 1)])),
                ("NiTransformInterpolator", build_transform_interpolator(7)),
                (
                    "NiTransformData",
                    build_transform_data(&[(0.0, [0.0; 3]), (4.0, [0.0, 80.0, 0.0])]),
                ),
                // `Open` : la séquence d'une porte, jouée sur commande.
                ("NiControllerSequence", build_sequence(2, 2, &[(6, 4, 1)])),
            ],
            &["Idle", "Mover", "Open"],
        );

        let model = parse(&nif).expect("doit parser");
        assert!(model.submeshes[0].animation.node_motion(1.0).is_none());
    }

    /// Un demi-tour en deux secondes, puis deux secondes sans nouvelle clé.
    fn turning_sign(name: &str, cycle: u32) -> SubMeshAnimation {
        let mut keys = Vec::new();
        keys.extend_from_slice(&2u32.to_le_bytes());
        keys.extend_from_slice(&1u32.to_le_bytes()); // linéaire
        for value in [0.0f32, 1.0, 0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 1.0] {
            keys.extend_from_slice(&value.to_le_bytes());
        }
        keys.extend_from_slice(&[0; 8]); // ni translation ni échelle
        let nif = build_nif(
            &[
                ("NiNode", build_node(&[1])),
                ("NiNode", build_named_node(1, &[2])),
                ("NiTriShape", build_trishape(3, &[])),
                ("NiTriShapeData", build_trishape_data()),
                ("NiMultiTargetTransformController", build_multi_target_controller(&[1])),
                ("NiControllerSequence", build_sequence(0, cycle, &[(6, 4, 1)])),
                ("NiTransformInterpolator", build_transform_interpolator(7)),
                ("NiTransformData", keys),
            ],
            &[name, "Sign"],
        );
        parse(&nif).unwrap().submeshes.remove(0).animation
    }

    #[test]
    fn special_idle_holds_the_last_rotation_until_the_loop_ends() {
        let anim = turning_sign("specialIDLE", 0);
        let point = [3.0, 0.0, 0.0];
        let at = |time| anim.node_motion(time).unwrap().apply_point(point);
        assert!((at(1.0)[1] - 3.0).abs() < 1e-5);
        assert!((at(3.0)[0] + 3.0).abs() < 1e-5);
        assert_eq!(at(4.0), point);
        assert!(anim.motion_reach(point, 1.0) >= 6.0);
        for (name, cycle) in [("Open", 0), ("Close", 0), ("SpecialIdle", 2)] {
            assert!(turning_sign(name, cycle).node_motion(1.0).is_none());
        }
    }

    #[test]
    fn turning_a_child_keeps_its_pivot_in_the_parent_frame() {
        let parent = NifTransform::from_quaternion([1.0, 1.0, 0.0, 0.0], [2.0, 7.0, 6.0], 2.0);
        let rest = NifTransform::from_quaternion([1.0, 0.0, 0.0, 1.0], [5.0, 0.0, 3.0], 1.0);
        let keys = [(1.0, rest.to_quaternion()), (2.0, [0.0, 0.0, 0.0, -1.0])];
        let rotation = ambient_rotation(&keys, &parent, &rest, 1.0, 3.0);
        let pivot = parent.apply_point(rest.translation);
        let turn = NodeMotion { rotation, pivot, ..Default::default() };
        let point = parent.apply_point(rest.apply_point([1.0, 0.0, 0.0]));
        let near = |a: [f32; 3], b: [f32; 3]| (0..3).all(|i| (a[i] - b[i]).abs() < 1e-4);
        assert!(near(turn.pose(0.0).apply_point(point), point));
        assert!(near(turn.pose(0.5).apply_point(pivot), pivot));
        assert!(near(turn.pose(1.5).apply_point(point), [pivot[0] - 2.0, pivot[1], pivot[2]]));
    }

    #[test]
    fn fabric_combines_motion_with_the_bind_pose() {
        let mut base = NifTransform::identity();
        base.translation = [0.0, 3.0, 0.0];
        let turn = turning_sign("Idle", 0);
        let fabric = Fabric {
            positions: Vec::new(),
            normals: Vec::new(),
            skin: SkinBinding::default(),
            bones: vec![(base, turn.motion), (base, Vec::new())],
        };
        let mut palette = vec![base; 4];
        fabric.palette(1.0, &mut palette);
        assert_eq!(palette.len(), 2);
        assert!((palette[0].translation[0] + 3.0).abs() < 1e-5);
        assert_eq!(palette[1].translation, base.translation);
        assert!(fabric.reach([0.0; 3], 1.0) >= 3.0);
    }

    /// Deux nœuds animés l'un sous l'autre — un qui glisse, un qui gonfle — se composent, comme
    /// dans `SandDust02`.
    #[test]
    fn nested_motions_compose() {
        let nif = build_nif(
            &[
                ("NiNode", build_node(&[1])),
                ("NiNode", build_node(&[2])), // glisse de 100 sur X
                ("NiTriShape", build_trishape(3, &[])),
                ("NiTriShapeData", build_trishape_data()),
                ("NiTransformController", build_transform_controller(0x0008, 1, 5)),
                ("NiTransformInterpolator", build_transform_interpolator(6)),
                (
                    "NiTransformData",
                    build_transform_data(&[(0.0, [0.0; 3]), (2.0, [100.0, 0.0, 0.0])]),
                ),
                ("NiTransformController", build_transform_controller(0x0008, 2, 8)),
                ("NiTransformInterpolator", build_transform_interpolator(9)),
                ("NiTransformData", build_scaling_transform_data(3.0)),
            ],
            &[],
        );

        // À mi-cycle : le nœud interne est à mi-chemin de son grossissement, l'externe à
        // mi-chemin de sa glissade. Les deux se composent au lieu de s'exclure.
        let model = parse(&nif).expect("doit parser");
        let NifTransform { scale, translation: offset, .. } = model.submeshes[0]
            .animation
            .node_motion(1.0)
            .expect("les deux étages doivent être retenus");
        assert!((scale - 2.0).abs() < 1e-3, "le grossissement du nœud interne : {scale}");
        assert!((offset[0] - 50.0).abs() < 1e-3, "la glissade du nœud externe : {offset:?}");
    }

    /// `NiTransformData` qui ne porte qu'une piste d'échelle, de 1 à `to` en deux secondes.
    fn build_scaling_transform_data(to: f32) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&0u32.to_le_bytes()); // Num Rotation Keys
        b.extend_from_slice(&0u32.to_le_bytes()); // Num Translation Keys
        b.extend_from_slice(&2u32.to_le_bytes()); // Num Scale Keys
        b.extend_from_slice(&1u32.to_le_bytes()); // interpolation linéaire
        for (time, value) in [(0.0f32, 1.0f32), (2.0, to)] {
            b.extend_from_slice(&time.to_le_bytes());
            b.extend_from_slice(&value.to_le_bytes());
        }
        b
    }

    #[test]
    fn parses_simple_triangle() {
        let nif = build_nif(
            &[("NiTriShape", build_trishape(1, &[])), ("NiTriShapeData", build_trishape_data())],
            &[],
        );
        let model = parse(&nif).expect("le NIF synthétique doit parser");
        assert_eq!(model.submeshes.len(), 1);
        assert_eq!(model.vertex_count(), 3);
        assert_eq!(model.triangle_count(), 1);
        assert_eq!(model.submeshes[0].indices, vec![0, 1, 2]);
        assert_eq!(model.submeshes[0].positions[1], [1.0, 0.0, 0.0]);
    }

    #[test]
    fn windows_texture_references_are_relative_before_material_keys() {
        let paths = [r"D:\Mes jeux\DATA/Textures\Été/Mur.DDS", r"c:/data/textures/été/mur_N.dds"];
        let nif = build_nif(
            &[
                ("NiTriShape", build_trishape(1, &[2])),
                ("NiTriShapeData", build_trishape_data()),
                ("BSShaderPPLightingProperty", build_shader_property(3)),
                ("BSShaderTextureSet", build_texture_set(&paths)),
            ],
            &[],
        );
        let model = parse(&nif).unwrap();
        let material = &model.submeshes[0].material;
        assert_eq!(material.diffuse.as_deref(), Some(r"textures\été\mur.dds"));
        assert_eq!(material.normal.as_deref(), Some(r"textures\été\mur_n.dds"));

        let others = [
            r"Mod\Data\Textures\a.dds", r"Textures/Été/Mur.DDS", r"Data/Textures/Été/Mur.DDS",
            r"D:\Metadata\textures\a.dds", r"D:\Data\Meshes\a.dds",
            r"D:\Data\Textures2\a.dds", r"D:\Data\Textures\..\a.dds", r"visage:01234567:x.dds",
        ];
        let bytes = build_texture_set(&others);
        assert_eq!(parse_texture_set(&mut Cursor::new(&bytes)).unwrap(), others);
    }

    /// Le cœur du correctif : deux formes, deux textures distinctes. L'ancien parseur
    /// renvoyait un seul maillage avec la première texture appliquée aux deux.
    #[test]
    fn each_shape_keeps_its_own_texture() {
        let nif = build_nif(
            &[
                ("NiTriShape", build_trishape(1, &[2])),
                ("NiTriShapeData", build_trishape_data()),
                ("BSShaderPPLightingProperty", build_shader_property(3)),
                ("BSShaderTextureSet", build_texture_set(&["textures\\mur.dds", "textures\\mur_n.dds", "", "", "chrome_e.dds", "mur_m.dds"])),
                ("NiTriShape", build_trishape(5, &[6])),
                ("NiTriShapeData", build_trishape_data()),
                ("BSShaderPPLightingProperty", build_shader_property(7)),
                ("BSShaderTextureSet", build_texture_set(&["textures\\toit.dds"])),
            ],
            &[],
        );

        let model = parse(&nif).expect("doit parser");
        assert_eq!(model.submeshes.len(), 2, "une forme = un sous-maillage");
        assert_eq!(model.submeshes[0].material.diffuse.as_deref(), Some("textures\\mur.dds"));
        assert_eq!(model.submeshes[0].material.normal.as_deref(), Some("textures\\mur_n.dds"));
        assert_eq!(model.submeshes[0].material.environment.as_deref(), Some("chrome_e.dds"));
        assert_eq!(model.submeshes[0].material.environment_mask.as_deref(), Some("mur_m.dds"));
        assert_eq!(model.submeshes[1].material.environment, None);
        assert_eq!(model.submeshes[1].material.diffuse.as_deref(), Some("textures\\toit.dds"));
        assert_eq!(model.submeshes[1].material.normal, None);
    }

    /// Les drapeaux d'une coiffure de `hairbase.nif` (0x82040101) : spéculaire, texture alpha,
    /// cheveux, textures remappables, test de profondeur. Seul le bit des cheveux compte ici, et
    /// un décor ordinaire (0x82000101, les planchers de Goodsprings) ne doit pas le porter.
    #[test]
    fn recognises_the_hair_shader() {
        let shape = |flags| {
            build_nif(
                &[
                    ("NiTriShape", build_trishape(1, &[2])),
                    ("NiTriShapeData", build_trishape_data()),
                    ("BSShaderPPLightingProperty", build_shader_property_flagged(3, flags)),
                    ("BSShaderTextureSet", build_texture_set(&["textures\\cheveux.dds"])),
                ],
                &[],
            )
        };
        let hair = parse(&shape(0x8204_0101)).expect("doit parser");
        assert!(hair.submeshes[0].material.hair);
        assert_eq!(hair.submeshes[0].material.diffuse.as_deref(), Some("textures\\cheveux.dds"));
        let floor = parse(&shape(0x8200_0101)).expect("doit parser");
        assert!(!floor.submeshes[0].material.hair);
    }

    #[test]
    fn reads_alpha_property() {
        // 0x00ED : mélange classique (src ALPHA, dst INV_ALPHA). Plus le bit 9 : test alpha,
        // seuil 128.
        let nif = build_nif(
            &[
                ("NiTriShape", build_trishape(1, &[2])),
                ("NiTriShapeData", build_trishape_data()),
                ("NiAlphaProperty", build_alpha_property(0x02ED, 128)),
            ],
            &[],
        );
        let model = parse(&nif).expect("doit parser");
        let mat = &model.submeshes[0].material;
        assert_eq!(mat.blend, BlendMode::Alpha);
        assert_eq!(mat.alpha_threshold, Some(128.0 / 255.0));
    }

    /// Les effets lumineux se distinguent des surfaces translucides par leur seul facteur de
    /// destination. Les confondre transforme un halo en tache grise.
    #[test]
    fn distinguishes_additive_from_regular_blending() {
        // src = SRC_ALPHA (6), dst = INV_SRC_ALPHA (7) -> 1 | 6<<1 | 7<<5 = 0xED
        assert_eq!(blend_mode_from_flags(0x00ED), BlendMode::Alpha);
        // src = SRC_ALPHA (6), dst = ONE (0) -> 1 | 6<<1 = 0x0D
        assert_eq!(blend_mode_from_flags(0x000D), BlendMode::Additive);
        // src = ONE, dst = ONE -> 1
        assert_eq!(blend_mode_from_flags(0x0001), BlendMode::Additive);
        // Bit 0 à zéro : la propriété ne sert qu'au test alpha, la forme reste opaque.
        assert_eq!(blend_mode_from_flags(0x02EC), BlendMode::Opaque);
    }

    /// Un `BSShaderNoLightingProperty` marque le matériau comme auto-illuminé : c'est ce qui
    /// évite de rendre les flammes et les halos en gris terne.
    #[test]
    fn no_lighting_property_marks_material_unlit() {
        let mut prop = Vec::new();
        prop.extend_from_slice(&(-1i32).to_le_bytes()); // Name
        prop.extend_from_slice(&0u32.to_le_bytes()); // Num Extra Data
        prop.extend_from_slice(&(-1i32).to_le_bytes()); // Controller
        prop.extend_from_slice(&0u16.to_le_bytes()); // NiShadeProperty Flags
        prop.extend_from_slice(&1u32.to_le_bytes()); // Shader Type
        prop.extend_from_slice(&0u32.to_le_bytes()); // Shader Flags
        prop.extend_from_slice(&0u32.to_le_bytes()); // Shader Flags 2
        prop.extend_from_slice(&1.0f32.to_le_bytes()); // Env Map Scale
        prop.extend_from_slice(&0u32.to_le_bytes()); // Texture Clamp Mode
        push_sized_string(&mut prop, "textures\\effects\\halo.dds");

        let nif = build_nif(
            &[
                ("NiTriShape", build_trishape(1, &[2])),
                ("NiTriShapeData", build_trishape_data()),
                ("BSShaderNoLightingProperty", prop),
            ],
            &[],
        );
        let mat = &parse(&nif).expect("doit parser").submeshes[0].material;
        assert!(mat.unlit);
        assert_eq!(mat.diffuse.as_deref(), Some("textures\\effects\\halo.dds"));
    }

    /// Les couleurs par sommet portent l'occlusion cuite dans le maillage : elles doivent
    /// arriver jusqu'au sous-maillage, et une par sommet.
    #[test]
    fn reads_vertex_colors() {
        let nif = build_nif(
            &[
                ("NiTriShape", build_trishape(1, &[])),
                ("NiTriShapeData", build_trishape_data_with_colors(&[0.25, 0.5, 1.0])),
            ],
            &[],
        );
        let sub = &parse(&nif).expect("doit parser").submeshes[0];
        assert_eq!(sub.colors.len(), 3, "une couleur par sommet");
        assert_eq!(sub.colors[0], [64, 64, 64, 255]);
        assert_eq!(sub.colors[2], [255, 255, 255, 255]);
    }

    /// Une propriété portée par un nœud parent doit s'appliquer à la forme qu'il contient :
    /// c'est là que les maillages d'effets rangent leur transparence.
    #[test]
    fn properties_are_inherited_from_parent_nodes() {
        let mut node = Vec::new();
        push_avobject(&mut node, &[3]); // NiAlphaProperty portée par le nœud
        node.extend_from_slice(&1u32.to_le_bytes()); // Num Children
        node.extend_from_slice(&1i32.to_le_bytes()); // Children[0]
        node.extend_from_slice(&0u32.to_le_bytes()); // Num Effects

        let nif = build_nif(
            &[
                ("NiNode", node),                                       // 0
                ("NiTriShape", build_trishape(2, &[])),                 // 1 : sans propriété
                ("NiTriShapeData", build_trishape_data()),              // 2
                ("NiAlphaProperty", build_alpha_property(0x000D, 128)), // 3 : additif
            ],
            &[],
        );

        let mat = &parse(&nif).expect("doit parser").submeshes[0].material;
        assert_eq!(mat.blend, BlendMode::Additive, "la forme hérite du mélange de son parent");
    }

    /// Quand parent et forme portent la même propriété, celle de la forme l'emporte.
    #[test]
    fn shape_properties_win_over_inherited_ones() {
        let mut node = Vec::new();
        push_avobject(&mut node, &[3]); // additif sur le nœud
        node.extend_from_slice(&1u32.to_le_bytes());
        node.extend_from_slice(&1i32.to_le_bytes());
        node.extend_from_slice(&0u32.to_le_bytes());

        let nif = build_nif(
            &[
                ("NiNode", node),                                       // 0
                ("NiTriShape", build_trishape(2, &[4])),                // 1
                ("NiTriShapeData", build_trishape_data()),              // 2
                ("NiAlphaProperty", build_alpha_property(0x000D, 128)), // 3 : additif
                ("NiAlphaProperty", build_alpha_property(0x00ED, 128)), // 4 : mélange classique
            ],
            &[],
        );

        let mat = &parse(&nif).expect("doit parser").submeshes[0].material;
        assert_eq!(mat.blend, BlendMode::Alpha);
    }

    /// Un morceau planté au loin est jeté ; un sol qui touche la coque est gardé, si loin qu'il aille.
    #[test]
    fn the_hull_keeps_what_touches_the_model() {
        let mut hull = CollisionMesh::default();
        let mut slab = |x: f32| {
            let base = hull.vertices.len() as u32;
            hull.vertices.extend([[x, 0.0, 0.0], [x + 300.0, 0.0, 0.0], [x, 300.0, 0.0]]);
            hull.triangles.push([base, base + 1, base + 2]);
        };
        // Du plus loin au plus près : l'ordre du fichier ne doit rien y changer.
        [9000.0, 900.0, 600.0, 300.0, 0.0].into_iter().for_each(&mut slab);
        let shown = NifSubMesh { positions: vec![[0.0; 3], [200.0, 200.0, 0.0]], ..Default::default() };
        let mut model = NifModel { collision: hull, submeshes: vec![shown], ..Default::default() };
        trim_stray_collision(&mut model);
        assert_eq!((model.collision.triangles.len(), model.collision.vertices.len()), (4, 12));
        assert!(model.collision.vertices.iter().all(|v| v[0] <= 1200.0));
    }

    /// La géométrie sous un `RootCollisionNode` ne doit jamais être affichée.
    #[test]
    fn skips_collision_geometry() {
        let nif = build_nif(
            &[
                ("NiNode", build_node(&[1, 2])),           // 0 : racine
                ("NiTriShape", build_trishape(3, &[])),    // 1 : géométrie visible
                ("RootCollisionNode", build_node(&[4])),   // 2 : collision
                ("NiTriShapeData", build_trishape_data()), // 3
                ("NiTriShape", build_trishape(5, &[])),    // 4 : sous la collision
                ("NiTriShapeData", build_trishape_data()), // 5
            ],
            &[],
        );
        let model = parse(&nif).expect("doit parser");
        assert_eq!(model.submeshes.len(), 1, "seule la forme hors collision est conservée");
    }

    /// Un `NiNode` translaté de (10, 0, 0) dont l'unique enfant est le bloc `child`.
    fn shifted_node(child: i32) -> Vec<u8> {
        let mut node = Vec::new();
        node.extend_from_slice(&(-1i32).to_le_bytes());
        node.extend_from_slice(&0u32.to_le_bytes());
        node.extend_from_slice(&(-1i32).to_le_bytes());
        node.extend_from_slice(&0u32.to_le_bytes()); // Flags (4 octets en BSVersion 34)
        push_vec3(&mut node, [10.0, 0.0, 0.0]); // Translation
        push_vec3(&mut node, [1.0, 0.0, 0.0]);
        push_vec3(&mut node, [0.0, 1.0, 0.0]);
        push_vec3(&mut node, [0.0, 0.0, 1.0]);
        node.extend_from_slice(&1.0f32.to_le_bytes());
        node.extend_from_slice(&0u32.to_le_bytes()); // Num Properties
        node.extend_from_slice(&(-1i32).to_le_bytes()); // Collision Object
        node.extend_from_slice(&1u32.to_le_bytes()); // Num Children
        node.extend_from_slice(&child.to_le_bytes()); // Children[0]
        node.extend_from_slice(&0u32.to_le_bytes()); // Num Effects
        node
    }

    #[test]
    fn applies_parent_node_transform() {
        // Sous la racine, un nœud translaté de (10, 0, 0) porte la forme : les sommets suivent.
        let nif = build_nif(
            &[
                ("NiNode", build_node(&[1])),
                ("NiNode", shifted_node(2)),
                ("NiTriShape", build_trishape(3, &[])),
                ("NiTriShapeData", build_trishape_data()),
            ],
            &[],
        );
        let model = parse(&nif).expect("doit parser");
        assert_eq!(model.submeshes[0].positions[0], [10.0, 0.0, 0.0]);
        assert_eq!(model.submeshes[0].positions[1], [11.0, 0.0, 0.0]);
    }

    #[test]
    fn ignores_root_transform() {
        // La même translation portée par la racine elle-même : le jeu la remplace par la
        // position de la référence, les sommets restent donc où le fichier les met.
        let nif = build_nif(
            &[
                ("NiNode", shifted_node(1)),
                ("NiTriShape", build_trishape(2, &[])),
                ("NiTriShapeData", build_trishape_data()),
            ],
            &[],
        );
        let model = parse(&nif).expect("doit parser");
        assert_eq!(model.submeshes[0].positions[0], [0.0, 0.0, 0.0]);
        assert_eq!(model.submeshes[0].positions[1], [1.0, 0.0, 0.0]);
        // Elle reste à part pour une pièce accrochée à un os.
        let root = model.root.expect("la racine déplacée est gardée");
        assert!(!root.is_identity());
    }

    #[test]
    fn parses_tristrips() {
        let nif = build_nif(
            &[("NiTriStrips", build_trishape(1, &[])), ("NiTriStripsData", build_tristrips_data())],
            &[],
        );
        let model = parse(&nif).expect("doit parser");
        assert_eq!(model.vertex_count(), 4);
        assert_eq!(model.triangle_count(), 2, "une bande de 4 sommets donne 2 triangles");
    }

    /// Un bloc d'un type totalement inconnu doit être sauté via la table Block Size.
    #[test]
    fn skips_unknown_blocks() {
        let nif = build_nif(
            &[
                ("bhkRigidBody", vec![0xAA; 37]),
                ("NiTriShape", build_trishape(2, &[])),
                ("NiTriShapeData", build_trishape_data()),
            ],
            &[],
        );
        let model = parse(&nif).expect("un bloc inconnu doit être ignoré proprement");
        assert_eq!(model.triangle_count(), 1);
    }

    #[test]
    fn rejects_unsupported_version() {
        let mut bad = b"Gamebryo File Format, Version 4.0.0.2\n".to_vec();
        bad.extend_from_slice(&0x0400_0002u32.to_le_bytes());
        match parse(&bad) {
            Err(NifError::UnsupportedVersion(v)) => assert_eq!(v, 0x0400_0002),
            other => panic!("attendu UnsupportedVersion, obtenu {other:?}"),
        }
    }

    #[test]
    fn rejects_truncated_file() {
        let nif = build_nif(
            &[("NiTriShape", build_trishape(1, &[])), ("NiTriShapeData", build_trishape_data())],
            &[],
        );
        let truncated = &nif[..nif.len() - 20];
        assert!(
            parse(truncated).is_err(),
            "un fichier tronqué doit échouer proprement, jamais paniquer"
        );
    }

    /// Un indice qui dépasse le nombre de sommets ferait lire hors du vertex buffer côté GPU.
    #[test]
    fn drops_shape_with_out_of_range_indices() {
        let mut data = build_trishape_data();
        // Le dernier indice du triangle est le u16 final du bloc : on le rend invalide.
        let len = data.len();
        data[len - 2..].copy_from_slice(&99u16.to_le_bytes());

        let nif = build_nif(&[("NiTriShape", build_trishape(1, &[])), ("NiTriShapeData", data)], &[]);
        let model = parse(&nif).expect("doit parser");
        assert!(model.submeshes.is_empty(), "la forme aux indices invalides doit être écartée");
    }

    /// Une piste s'interpole linéairement entre ses clés et boucle au-delà de la dernière :
    /// c'est ce qui fait tourner une nappe de fumée indéfiniment.
    #[test]
    fn float_track_interpolates_then_loops() {
        let track = FloatTrack::from_keys(vec![(0.0, 0.0), (2.0, 10.0), (4.0, 0.0)]);
        assert_eq!(track.duration(), 4.0);
        assert!((track.sample(0.0) - 0.0).abs() < 1e-5);
        assert!((track.sample(1.0) - 5.0).abs() < 1e-5, "milieu de la première clé");
        assert!((track.sample(3.0) - 5.0).abs() < 1e-5, "milieu de la seconde");
        assert!((track.sample(5.0) - 5.0).abs() < 1e-5, "un cycle plus tard, même valeur");
    }

    /// Les clés arrivent parfois dans le désordre ; l'échantillonnage suppose l'inverse.
    #[test]
    fn float_track_sorts_its_keys() {
        let track = FloatTrack::from_keys(vec![(3.0, 30.0), (1.0, 10.0)]);
        assert!((track.sample(2.0) - 20.0).abs() < 1e-5);
    }

    /// Une piste réduite à une clé vaut cette clé partout, sans division par une durée nulle.
    #[test]
    fn float_track_with_one_key_is_constant() {
        let track = FloatTrack::from_keys(vec![(1.5, 7.0)]);
        assert_eq!(track.sample(0.0), 7.0);
        assert_eq!(track.sample(100.0), 7.0);
    }

    /// La durée d'une animation est celle de son contrôleur le plus long : c'est ce qui décide
    /// combien de temps simuler avant qu'elle ne se répète.
    #[test]
    fn animation_duration_is_the_longest_track() {
        let mut animation = SubMeshAnimation::default();
        assert!(animation.is_empty());
        animation.uv_translate[0] = FloatTrack::from_keys(vec![(0.0, 0.0), (5.0, 1.0)]);
        animation.alpha = FloatTrack::from_keys(vec![(0.0, 0.0), (12.0, 1.0)]);
        assert!(!animation.is_empty());
        assert_eq!(animation.duration(), 12.0);
    }

    /// Sans piste, la transformation d'UV doit être exactement l'identité : la très grande
    /// majorité des sous-maillages passent par là, et le moindre écart déplacerait leur texture.
    #[test]
    fn an_animation_without_tracks_leaves_uvs_untouched() {
        let (matrix, offset) = SubMeshAnimation::default().uv_transform(3.7);
        assert_eq!(matrix, [1.0, 0.0, 0.0, 1.0]);
        assert_eq!(offset, [0.0, 0.0]);
    }

    /// Une rotation d'un quart de tour tourne bien autour du centre de la texture : le coin
    /// `(0, 0)` doit venir en `(0, 1)`, et le centre rester sur place.
    #[test]
    fn uv_rotation_turns_around_the_texture_centre() {
        let mut animation = SubMeshAnimation::default();
        animation.uv_rotate = FloatTrack::from_keys(vec![(0.0, std::f32::consts::FRAC_PI_2)]);

        let (matrix, offset) = animation.uv_transform(0.0);
        let apply = |uv: [f32; 2]| {
            [
                matrix[0] * uv[0] + matrix[2] * uv[1] + offset[0],
                matrix[1] * uv[0] + matrix[3] * uv[1] + offset[1],
            ]
        };

        let centre = apply([0.5, 0.5]);
        assert!((centre[0] - 0.5).abs() < 1e-6 && (centre[1] - 0.5).abs() < 1e-6);
        let corner = apply([0.0, 0.0]);
        assert!((corner[0] - 1.0).abs() < 1e-6 && corner[1].abs() < 1e-6, "coin obtenu {corner:?}");
    }

    fn sample_curve() -> ParticleColorCurve {
        ParticleColorCurve {
            fade_in: 0.2,
            fade_out: 0.8,
            color1: (0.1, 0.3),
            color2: (0.6, 0.9),
            colors: [
                [1.0, 0.0, 0.0, 1.0],
                [0.0, 1.0, 0.0, 1.0],
                [0.0, 0.0, 1.0, 1.0],
            ],
        }
    }

    /// Une particule doit naître et mourir transparente : c'est toute la différence entre une
    /// volute de poussière et une tache blanche qui apparaît et disparaît d'un coup.
    #[test]
    fn particles_fade_in_and_out() {
        let curve = sample_curve();
        assert_eq!(curve.sample(0.0)[3], 0.0);
        assert_eq!(curve.sample(1.0)[3], 0.0);
        // Entre les deux fondus, l'opacité est pleine.
        assert!((curve.sample(0.5)[3] - 1.0).abs() < 1e-6);
        // À mi-fondu d'apparition, la moitié.
        assert!((curve.sample(0.1)[3] - 0.5).abs() < 1e-6);
    }

    /// La couleur traverse les trois paliers dans l'ordre, en tenant entre les transitions.
    #[test]
    fn particle_colour_walks_through_its_three_stages() {
        let curve = sample_curve();
        assert_eq!(curve.sample(0.05)[0..3], [1.0, 0.0, 0.0], "avant la première transition");
        assert_eq!(curve.sample(0.45)[0..3], [0.0, 1.0, 0.0], "palier intermédiaire");
        assert_eq!(curve.sample(0.95)[0..3], [0.0, 0.0, 1.0], "après la seconde transition");

        let middle = curve.sample(0.2);
        assert!((middle[0] - 0.5).abs() < 1e-6 && (middle[1] - 0.5).abs() < 1e-6);
    }

    /// Le baril d'où monte la fumée de Primm : le plugin le pose 73 unités sous elle, et ses flammes
    /// sont à cette hauteur-là dans le fichier. Sa lumière est au-dessus du bord.
    #[test]
    #[ignore = "lit l'installation du jeu"]
    fn installed_barrel_burns_where_its_smoke_starts() {
        let vfs = crate::vfs::VirtualFileSystem::mount(crate::vfs::installed_data()).unwrap();
        let barrel = parse(&vfs.read(r"meshes\clutter\barrel02firelight.nif").unwrap()).unwrap();
        let [(14, at)] = barrel.addons[..] else { panic!("{:?}", barrel.addons) };
        assert!((at.translation[2] - 72.5).abs() < 0.1, "{at:?}");
        assert!((barrel.light.unwrap()[2] - 102.1).abs() < 0.1);

        let fire = parse(&vfs.read(r"meshes\mps\mpsfiresmall01.nif").unwrap()).unwrap();
        let rates: Vec<_> = fire.particle_systems.iter().map(|system| system.birth_rate).collect();
        assert_eq!(rates, [Some(15.0), Some(22.5)]);
        for system in &fire.particle_systems {
            assert!(!system.awaits_trigger);
            let placed = system.attached(&at);
            assert!((placed.origin[2] - system.origin[2] - at.translation[2]).abs() < 1e-3);
            assert_eq!((placed.radius, placed.gravity), (system.radius, system.gravity));
        }
    }

    /// La fumée de Primm sort de son foyer au lieu d'apparaître en l'air, et s'épaissit sans saut.
    #[test]
    #[ignore = "lit l'installation du jeu"]
    fn installed_smoke_leaves_its_hearth() {
        let vfs = crate::vfs::VirtualFileSystem::mount(crate::vfs::installed_data()).unwrap();
        let model = parse(&vfs.read(r"meshes\dlc03\effects\dlc03fxdarksmoke.nif").unwrap()).unwrap();
        let smoke = &model.particle_systems[0];
        // Le vent du fichier souffle vers +X, presque à plat.
        assert!(smoke.gravity[0] > 4.0 && smoke.gravity[2].abs() < 1.0, "{:?}", smoke.gravity);
        assert!((smoke.base_scale - 0.45).abs() < 1e-3);
        let curve = smoke.color_curve.unwrap();
        assert!(curve.color1.0 < curve.color1.1 && curve.color1.1 < curve.color2.0 && curve.color2.0 < curve.color2.1);
        assert!(curve.sample(0.12)[3] > 0.15, "invisible à la naissance : {:?}", curve.sample(0.12));
        let mut previous = 0.0;
        for i in 0..=200 {
            let now = curve.sample(i as f32 / 200.0)[3];
            assert!((now - previous).abs() < 0.03, "saut d'opacité de {previous} à {now}");
            previous = now;
        }
    }

    /// Un bloc mal aligné produit des flottants aberrants : mieux vaut ignorer le dégradé que
    /// teindre tout un effet en noir ou le rendre invisible.
    #[test]
    fn an_implausible_curve_is_rejected() {
        assert!(sample_curve().is_plausible());

        let mut broken = sample_curve();
        broken.fade_in = 1.4e12;
        assert!(!broken.is_plausible());

        let mut nan = sample_curve();
        nan.colors[1][2] = f32::NAN;
        assert!(!nan.is_plausible());
    }

    /// Une mise à l'échelle double doit dilater les coordonnées autour du centre, donc afficher
    /// la texture deux fois plus grande, sans la décaler.
    #[test]
    fn uv_scale_expands_around_the_texture_centre() {
        let mut animation = SubMeshAnimation::default();
        animation.uv_scale[0] = FloatTrack::from_keys(vec![(0.0, 2.0)]);

        let (matrix, offset) = animation.uv_transform(0.0);
        assert_eq!(matrix, [2.0, 0.0, 0.0, 1.0]);
        // 0.5 doit rester sur 0.5 : 2 * 0.5 + offset = 0.5.
        assert!((2.0 * 0.5 + offset[0] - 0.5).abs() < 1e-6);
        assert_eq!(offset[1], 0.0, "l'axe V n'est pas concerné");
    }

    // --- Squelette et animation ---------------------------------------------------------------

    /// `NiNode` nommé, translaté de `offset` par rapport à son parent.
    fn build_bone(name: i32, offset: [f32; 3], children: &[i32]) -> Vec<u8> {
        let mut b = build_node(children);
        b[..4].copy_from_slice(&name.to_le_bytes());
        // La translation suit le nom, les extra data, le contrôleur et les drapeaux.
        let at = 4 + 4 + 4 + 4;
        for (a, v) in offset.iter().enumerate() {
            b[at + a * 4..at + a * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        b
    }

    /// Le squelette se lit à plat, chaque os après son parent, et les poses monde se composent.
    #[test]
    fn le_squelette_se_lit_parents_avant_enfants() {
        let nif = build_nif(
            &[
                ("NiNode", build_bone(0, [0.0, 0.0, 0.0], &[1])),
                ("NiNode", build_bone(1, [0.0, 0.0, 60.0], &[2])),
                ("NiNode", build_bone(2, [0.0, 0.0, 25.0], &[])),
            ],
            &["racine", "bassin", "torse"],
        );

        let skeleton = parse_skeleton(&nif).expect("squelette lisible");
        assert_eq!(skeleton.bones.len(), 3);
        for (rank, bone) in skeleton.bones.iter().enumerate() {
            assert!(bone.parent.is_none_or(|p| p < rank), "'{}' précède son parent", bone.name);
        }

        let torse = skeleton.find("torse").expect("os nommé retrouvé");
        let world = skeleton.rest_pose();
        assert!((world[torse].translation[2] - 85.0).abs() < 1e-4, "{:?}", world[torse]);

        // Tourner un os emmène sa descendance : le bassin entraîne le torse, pas la racine.
        assert_eq!(skeleton.descendants("bassin"), vec![1, 2]);
        assert_eq!(skeleton.descendants("torse"), vec![2]);
        assert!(skeleton.descendants("inconnu").is_empty());
    }

    /// Une B-spline serrée aux deux bouts part de son premier point de contrôle et finit sur le
    /// dernier — c'est la propriété qui permet de vérifier la lecture sans connaître la courbe.
    #[test]
    fn une_spline_touche_ses_deux_extremites() {
        let control: Vec<[f32; 1]> = vec![[0.0], [10.0], [-4.0], [7.0], [3.0]];
        let curve = Curve::Spline { start: 0.0, stop: 2.0, control: control.clone() };

        assert!((curve.sample(0.0).unwrap()[0] - 0.0).abs() < 1e-4);
        assert!((curve.sample(2.0).unwrap()[0] - 3.0).abs() < 1e-4);

        // Entre les deux, la courbe reste dans l'enveloppe de ses points : une évaluation qui
        // sortirait de l'intervalle signalerait un mauvais découpage des nœuds.
        for step in 0..=40 {
            let value = curve.sample(2.0 * step as f32 / 40.0).unwrap()[0];
            assert!((-4.0..=10.0).contains(&value), "{value} hors de l'enveloppe");
        }
    }

    /// Un quaternion de quart de tour autour de Z amène l'axe X sur l'axe Y.
    #[test]
    fn un_quaternion_tourne_dans_le_bon_sens() {
        let half = std::f32::consts::FRAC_PI_4;
        let turn = NifTransform::from_quaternion(
            [half.cos(), 0.0, 0.0, half.sin()],
            [0.0; 3],
            1.0,
        );

        let moved = turn.apply_point([1.0, 0.0, 0.0]);
        assert!(moved[0].abs() < 1e-5, "{moved:?}");
        assert!((moved[1] - 1.0).abs() < 1e-5, "{moved:?}");
    }

    /// Le retour de la matrice au quaternion sert à mélanger deux poses : il doit être exact sur
    /// toutes les orientations, y compris celles où la trace est négative et où la méthode change
    /// de branche.
    #[test]
    fn une_rotation_fait_l_aller_retour_par_le_quaternion() {
        let axes = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0], [0.577, 0.577, 0.577]];
        for axis in axes {
            for eighth in 0..8 {
                let angle = eighth as f32 * std::f32::consts::TAU / 8.0;
                let (s, c) = (angle / 2.0).sin_cos();
                let start = [c, axis[0] * s, axis[1] * s, axis[2] * s];
                let transform = NifTransform::from_quaternion(start, [0.0; 3], 1.0);

                let back = NifTransform::from_quaternion(transform.to_quaternion(), [0.0; 3], 1.0);
                for row in 0..3 {
                    for column in 0..3 {
                        let gap = (transform.rotation[row][column] - back.rotation[row][column]).abs();
                        assert!(gap < 1e-4, "axe {axis:?} angle {angle} : écart {gap}");
                    }
                }
            }
        }
    }

    /// Les quaternions d'une piste doivent tous regarder du même côté, sinon l'interpolation
    /// entre deux clés opposées fait faire un tour complet au membre.
    #[test]
    fn les_quaternions_opposes_sont_remis_dans_le_bon_sens() {
        let mut curve = Curve::Keys(vec![(0.0, [1.0, 0.0, 0.0, 0.0]), (1.0, [-1.0, 0.0, 0.0, 0.0])]);
        align_quaternions(&mut curve);

        let middle = curve.sample(0.5).expect("piste échantillonnable");
        assert!((middle[0] - 1.0).abs() < 1e-5, "{middle:?}");
    }
}

#[cfg(test)]
mod particles_on_data {
    use super::*;

    /// Le dôme de la REPCONN garde ses fusées éteintes ; les effets d'ambiance, eux, tournent.
    #[test]
    #[ignore = "lit l'installation du jeu"]
    fn installed_rocket_launch_waits_for_its_animation() {
        let vfs = crate::vfs::VirtualFileSystem::mount(crate::vfs::installed_data()).unwrap();
        let waiting = |path: &str| {
            let systems = parse(&vfs.read(path).unwrap()).unwrap().particle_systems;
            (systems.iter().filter(|s| s.awaits_trigger).count(), systems.len())
        };
        assert_eq!(waiting(r"meshes\architecture\repcon\repbay.nif"), (56, 56));
        for ambient in [r"meshes\effects\fxlightsmoke.nif", r"meshes\effects\fxhelios_steam.nif"] {
            assert_eq!(waiting(ambient).0, 0, "{ambient}");
        }
    }

    #[test]
    #[ignore = "lit l'installation du jeu"]
    fn installed_smoke_shows_one_tile_of_its_sheet_and_turns() {
        let vfs = crate::vfs::VirtualFileSystem::mount(crate::vfs::installed_data()).unwrap();
        let model = parse(&vfs.read(r"meshes\effects\fxlightsmoke.nif").unwrap()).unwrap();
        let smoke = &model.particle_systems[0];
        // Une planche de 4×4 : seize cases d'un quart de côté, rangées ligne par ligne.
        assert_eq!(smoke.atlas.len(), 16);
        assert_eq!(smoke.atlas[0], [0.0, 0.25, 0.0, 0.25]);
        assert_eq!(smoke.atlas[5], [0.25, 0.25, 0.25, 0.25]);
        let spin = smoke.spin.expect("la fumée tourne sur elle-même");
        assert!(spin.speed > 0.0 && spin.random_sign);
        // La vapeur de Helios One n'a qu'une image : pas de planche.
        let steam = parse(&vfs.read(r"meshes\effects\fxhelios_steam.nif").unwrap()).unwrap();
        assert!(steam.particle_systems[0].atlas.is_empty());
    }
}
