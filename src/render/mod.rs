//! Le renderer wgpu : initialisation GPU, pipelines, culling et boucle de dessin.

pub mod camera;
mod cloth;
mod coarse;
pub mod effects;
mod adaptation;
mod air;
mod bounce;
mod cull;
mod blood;
pub use blood::Fall;
pub mod debris;
pub mod doorway;
mod dust;
mod eyes;
mod fabric;
mod fills;
mod hairline;
mod fsr3;
mod gather;
pub mod fixtures;
pub mod face;
mod indices;
mod leaves;
mod lamps;
mod materials;
mod meshes;
mod veils;
mod night;
mod offscreen;
mod rocks;
mod sculpt;
mod temporal;
pub mod quality;
pub mod interior;
pub mod windows;
pub mod avatar;
pub mod viewmodel;
pub mod bust;
pub mod machine;
pub mod particles;
mod puffs;
pub mod props;
pub mod shaders;
pub mod sightline;
pub mod spill;
pub(crate) mod skin;
pub mod shadow;
mod soil;
pub mod sky;
mod clouds;
mod relief;
mod repaint;
pub mod texture;
mod trace;
mod trees;
pub mod ui;
pub mod world;
mod water;
mod ripples;
mod highlight;

use std::collections::HashMap;
use std::sync::Arc;

use wgpu::util::DeviceExt;
use winit::window::Window;

use crate::formats::ini::Ini;
use crate::formats::nif::{BlendMode, NifTransform, SubMeshAnimation};
use crate::game::display::{Display, Scale, Upscaler};
use crate::game::sky::{Atmosphere, SkyMode};
use crate::vfs::VirtualFileSystem;
use camera::{Camera, FrameUniform, SceneLight};
use particles::ParticleSystem;
use shaders::{InstanceRaw, ModelVertex};
use sky::SkyTextures;
use texture::TextureManager;
use ui::{DrawList, UiAssets, UiRenderer};

const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;

/// Format dans lequel la scène est dessinée, avant composition.
///
/// La scène ne va plus directement à l'écran : l'occlusion ambiante doit la relire pour la
/// corriger, et une texture ne se lit pas pendant qu'on y écrit. Elle passe donc par une cible
/// hors écran, composée ensuite sur la fenêtre.
///
/// Seize bits flottants par canal plutôt que les huit entiers de la fenêtre. Deux raisons : la
/// composition relit ces valeurs et les remultiplie, ce qu'un aller-retour en 8 bits sRGB
/// quantifierait deux fois ; et les mélanges additifs — halos, flammes, poussière au soleil —
/// cessent d'être écrêtés à 1, ce dont l'exposition HDR aura besoin.
const SCENE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

/// Format du second attachement de la passe de scène : xyz = normale monde repliée dans
/// `[0, 1]`, w = part d'ambiance. Voir `SceneOutput` dans le shader des modèles.
///
/// Huit bits par canal suffisent : une normale y est connue à un quart de degré près, et
/// l'occlusion ambiante n'en tire que des angles d'horizon lissés ensuite sur sept pixels.
/// Chaque fragment opaque de la scène écrit dans cette cible, surimpressions comprises — la
/// moitié de la bande passante que coûteraient seize bits flottants, pour rien de visible.
const SURFACE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// L'occlusion elle-même : une seule valeur par pixel, entre 0 (recoin fermé) et 1 (plein ciel).
const AO_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R8Unorm;

/// Les étages du bloom gardent le format de la scène : ce qui déborde déborde parfois de
/// beaucoup, et un format entier ramènerait le soleil au blanc avant même de l'avoir flouté —
/// il déborderait alors autant qu'une feuille de papier.
const BLOOM_FORMAT: wgpu::TextureFormat = SCENE_FORMAT;

/// L'image de FSR 1 est déjà passée par la courbe filmique et le gamma.
/// Une cible sRGB appliquerait une seconde conversion.
const FSR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// Nombre maximal d'étages du bloom, le premier étant à la moitié de l'écran.
///
/// Six étages portent la traîne jusqu'au soixante-quatrième de l'écran : de quoi qu'un soleil
/// éclaire tout son quartier de ciel. Au-delà, le flou couvre l'image entière et ne fait plus que
/// la voiler.
///
/// Le compte se paie en passes, et le prix d'une passe est presque tout entier son ouverture :
/// mesuré sur la vue de Goodsprings depuis les hauteurs, la pyramide entière coûte 1,31 ms
/// (5,83 ms l'image sans bloom, 7,14 avec) et en retirer deux étages n'en rend que 0,68 — alors
/// que ces deux étages sont ceux qui portent la traîne large. Démarrer au quart d'écran plutôt
/// qu'à la moitié n'en rend que 0,19 : ce ne sont pas les pixels qui coûtent. Le bloom se coupe
/// donc entièrement (`bloom 0`) plutôt que de se rogner par la moitié.
const BLOOM_LEVELS: usize = 6;

/// Format de la carte d'ombre : la profondeur seule, en flottants 32 bits.
///
/// Trente-deux bits pour une valeur qui va de 0 à 1, c'est beaucoup — mais la projection de la
/// lumière est orthographique, donc sa profondeur est **linéaire** et s'étale sur les cinquante
/// mille unités que couvre la dernière cascade. En seize bits entiers, un pas vaudrait presque
/// une unité : le décalage qui évite l'auto-ombrage devrait alors être plus gros que le contact
/// qu'il a précisément pour but de préserver.
const SHADOW_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;

/// Côté de la carte d'ombre au démarrage, en texels et par cascade.
///
/// Mesuré sur la première cascade, à 70° de champ en 16/9 : elle couvre alors deux mille unités
/// de profondeur pour 2,7 unités par texel, soit quatre centimètres. C'est en dessous de ce que
/// distingue un pixel d'écran à cette distance, donc le filtrage adoucit le bord sans le flouter.
/// Les trois tranches coûtent cinquante mégaoctets de mémoire vidéo.
pub const SHADOW_RESOLUTION: u32 = 2048;

/// Les tampons d'un personnage : dessinés, et recopiés pour les rayons.
const CAST_VERTICES: wgpu::BufferUsages = wgpu::BufferUsages::VERTEX.union(wgpu::BufferUsages::COPY_SRC);
const CAST_INDICES: wgpu::BufferUsages = wgpu::BufferUsages::INDEX.union(wgpu::BufferUsages::COPY_SRC);

/// Nombre de variantes de pipeline : trois mélanges x deux modes de culling x deux profondeurs.
const PIPELINE_COUNT: usize = 12;

/// Index du pipeline correspondant à un triplet (mélange, double face, écriture de profondeur).
fn pipeline_index(blend: BlendMode, two_sided: bool, writes_depth: bool) -> usize {
    let mode = match blend {
        BlendMode::Opaque => 0,
        BlendMode::Alpha => 1,
        BlendMode::Additive => 2,
    };
    mode + usize::from(two_sided) * 3 + usize::from(writes_depth) * 6
}

/// À quel étage du dessin appartient un lot.
///
/// Le mode de mélange ne suffit pas à ranger la scène. Gamebryo dissocie deux réglages que les
/// moteurs modernes confondent volontiers : `NiAlphaProperty` décide du mélange, `NiZBufferProperty`
/// de l'écriture de profondeur — et une découpe alpha écrit la profondeur comme n'importe quel
/// mur. Tout confondre dans un unique seau « translucide » produisait un défaut spectaculaire :
/// le panneau du Prospector Saloon n'écrivant pas la profondeur, les **couches peintes du
/// terrain**, dessinées après lui, repassaient par-dessus — on voyait la route et les cailloux à
/// travers la planche, ce qui donnait exactement l'impression d'un panneau fantôme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Layer {
    /// Décor plein. Écrit la profondeur, aucun mélange.
    Solid,
    /// Panneau derrière une vitre, remplacé par la vue du dehors. Voir [`windows`].
    Opening,
    /// Décalque posé sur le terrain : une couche peinte partage exactement les sommets du sol
    /// qu'elle recouvre. Elle se dessine juste après lui et avant tout objet, sinon elle
    /// repeindrait par-dessus ce qui est posé sur le sol.
    GroundDecal,
    /// Découpe par test alpha : feuillage, grillage, panneau ajouré. Un fragment passe ou est
    /// rejeté, jamais entre les deux : la surface est aussi franche qu'un opaque et doit écrire
    /// la profondeur.
    Cutout,
    /// Lit le fond opaque une seule fois, avant les vitres et les particules.
    Water,
    /// Vraie translucidité — verre, fumée, halo. Dessinée en dernier et sans écrire la
    /// profondeur, faute de quoi la première surface rencontrée masquerait celles derrière elle.
    Translucent,
}

impl Layer {
    fn writes_depth(self) -> bool {
        matches!(self, Layer::Solid | Layer::Cutout | Layer::Opening)
    }
}

/// Un lot de géométrie prêt à être envoyé au GPU, tel que le construit `render::world`.
pub struct GroupUpload {
    pub vertices: Vec<ModelVertex>,
    pub indices: Vec<u32>,
    pub texture: Arc<wgpu::BindGroup>,
    /// Comment les fragments se combinent avec le fond.
    pub blend: BlendMode,
    /// À quel étage du dessin le lot appartient : c'est lui, et non `blend`, qui décide de
    /// l'ordre et de l'écriture de profondeur.
    pub layer: Layer,
    /// Rendu des deux côtés (végétation, panneaux fins).
    pub two_sided: bool,
    pub instances: Vec<InstanceRaw>,
    /// Sphère englobante monde de chaque instance, pour le culling. Même longueur qu'`instances`.
    pub instance_spheres: Vec<([f32; 3], f32)>,
    /// Numéro de corps rigide de chaque instance, pour les lots que la physique déplace. Vide pour
    /// la géométrie posée une fois pour toutes, soit l'immense majorité de la carte.
    ///
    /// C'est le seul lien entre un corps et ses instances, et il ne peut pas être un simple rang :
    /// `build_clusters` réordonne les instances par voisinage, et un même corps se retrouve dans
    /// autant de lots que son modèle a de sous-maillages.
    pub mobile: Vec<u32>,
    /// Système de particules qui réécrit les instances du lot à chaque image. `None` pour la
    /// géométrie statique, qui est de loin le cas courant.
    pub particles: Option<ParticleSystem>,
    /// Plage de distances à la caméra dans laquelle le lot est dessiné, en unités du jeu.
    /// C'est le mécanisme de bascule des niveaux de détail : la géométrie fine s'arrête où
    /// celle de LOD commence, et les deux ne se recouvrent jamais.
    pub visible_from: f32,
    pub visible_to: f32,
    /// Largeur, en unités du jeu, de la bande sur laquelle le lot apparaît et disparaît.
    ///
    /// Elle vaut `LOD_FADE_BAND` pour tout ce qui se relaie avec un niveau de détail — les deux
    /// versions doivent progresser au même rythme pour que leurs tramages soient complémentaires.
    /// Un objet qui s'efface sans remplaçant a la sienne, proportionnelle à sa distance de
    /// disparition : une bande fixe de 4 096 unités laisserait un caillou visible jusqu'à 3 000
    /// unités tramé sur tout son parcours, donc grésillant en permanence.
    pub fade_band: f32,
    /// Contrôleurs qui font défiler la texture et varier l'opacité du lot au fil du temps.
    pub animation: SubMeshAnimation,
    /// Le lieu auquel le lot appartient : 0 pour le monde extérieur, un numéro par cellule close
    /// montée. Voir [`Renderer::enter`].
    pub location: u16,
}

/// Instant auquel commencer la lecture des contrôleurs d'un lot.
///
/// Les effets d'ambiance sont posés par dizaines dans la Mojave : les laisser tous démarrer à
/// zéro ferait battre toutes les nappes de poussière à l'unisson, ce qui se voit immédiatement.
/// La position sert de graine, donc le résultat reste reproductible d'une exécution à l'autre.
fn animation_start(animation: &SubMeshAnimation, origin: &[f32; 4]) -> f32 {
    let duration = animation.duration();
    if duration <= 0.0 {
        return 0.0;
    }
    let seed = origin[..3]
        .iter()
        .fold(0u32, |acc, &v| acc.wrapping_mul(2_654_435_761).wrapping_add(v.to_bits()));
    duration * (seed >> 8) as f32 / (1u32 << 24) as f32
}

/// Une matrice d'instance qui ramène tout le modèle en un seul point : `at`.
///
/// C'est la façon d'effacer une instance sans toucher au tableau qui la contient. Garder la
/// translation plutôt que tout mettre à zéro laisse une coordonnée homogène de 1 : une matrice
/// entièrement nulle donnerait `w = 0`, et une division par zéro dans le pipeline.
fn collapsed(at: [f32; 4]) -> [[f32; 4]; 4] {
    [[0.0; 4], [0.0; 4], [0.0; 4], [at[0], at[1], at[2], 1.0]]
}

/// Une pièce de décor escamotée pour un temps. Voir [`Renderer::tuck`].
pub struct Tucked {
    model: [[f32; 4]; 4],
    sphere: ([f32; 3], f32),
    location: u16,
}

/// Les rotations du NIF sont en lignes, les matrices d'instance en colonnes.
/// Composer dans cet ordre conserve l'orientation de chaque référence en jeu.
fn move_model(base: &[[f32; 4]; 4], step: NifTransform) -> [[f32; 4]; 4] {
    let mut model = *base;
    for row in 0..4 {
        for col in 0..3 {
            model[col][row] = step.scale * (base[0][row] * step.rotation[0][col]
                + base[1][row] * step.rotation[1][col]
                + base[2][row] * step.rotation[2][col]);
            model[3][row] += base[col][row] * step.translation[col];
        }
    }
    model
}

/// Un morceau de corps à installer dans un emplacement de casting.
///
/// Un habitant en compte une quinzaine — le torse, les mains, chaque pièce de vêtement, la
/// chevelure — parce que le découpage suit les matériaux et non les membres.
pub struct CastPart<'a> {
    /// Sommets déjà déformés, en coordonnées du modèle. C'est l'instance qui les place.
    pub vertices: &'a [ModelVertex],
    pub indices: &'a [u32],
    pub texture: Arc<wgpu::BindGroup>,
    pub two_sided: bool,
    pub instance: InstanceRaw,
    /// Sphère englobante monde, culling compris.
    pub sphere: ([f32; 3], f32),
    /// Distance de disparition et largeur du fondu, celles-là mêmes que la statue de l'habitant.
    ///
    /// Les deux doivent coïncider : sans quoi un habitant qui quitte la scène passerait d'un
    /// personnage dessiné en plein à une statue déjà effacée, et s'évanouirait d'un coup.
    pub visible_to: f32,
    pub fade_band: f32,
}

/// Tampons de travail partagés par les instances de la même toile.
struct FabricBuffer {
    vertices: Vec<ModelVertex>,
    palette: Vec<NifTransform>,
}

impl FabricBuffer {
    fn pose(&mut self, fabric: &crate::formats::nif::Fabric, time: f32) {
        fabric.palette(time, &mut self.palette);
        crate::game::animation::deform_each(
            &fabric.positions, &fabric.normals, &fabric.skin, &self.palette,
            |i, p, n| {
                self.vertices[i].position = p;
                self.vertices[i].normal = n;
            },
        );
    }
}

/// Deux feuilles à la même profondeur se départagent par l'ordre du dessin. L'adresse du jeu de
/// textures permet de le reconnaître, mais change à chaque lancement. Numéroter les textures dans
/// l'ordre de rencontre, indépendamment par lieu et par étage, avant de regrouper les lots.
fn sort_groups<T>(groups: &mut [T], parts: impl Fn(&T) -> (u16, Layer, BlendMode, usize)) {
    let key = |g: &T| {
        let (place, layer, mode, texture) = parts(g);
        let blend = match mode {
            BlendMode::Opaque => 0u8,
            BlendMode::Alpha => 1,
            BlendMode::Additive => 2,
        };
        (place, layer, blend, texture)
    };
    let mut order = HashMap::new();
    for g in groups.iter() {
        let k = key(g);
        if k.1.writes_depth() {
            let next = order.len();
            order.entry(k).or_insert(next);
        }
    }
    groups.sort_by_cached_key(|g| {
        let k = key(g);
        (k.0, k.1, k.2, order.get(&k).copied().unwrap_or(0))
    });
}

#[test]
fn short_shadow_boxes_are_reserved_for_grass_and_still_scenery() {
    let Some(gpu) = Gpu::take() else { return };
    let device = &gpu.device;
    let part = || meshes::Piece::own(device.create_buffer(&wgpu::BufferDescriptor {
        label: None, size: 4, usage: wgpu::BufferUsages::VERTEX, mapped_at_creation: false,
    }));
    let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: None, entries: &[] });
    let texture = device.create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout: &layout, entries: &[] });
    let mut group = DrawGroup::blank(part(), part(), 3, 3, Arc::new(texture), BlendMode::Opaque, Layer::Solid, 0);
    assert!(group.trim_near_shadows(0, false));
    assert!(!group.trim_near_shadows(1, false));
    assert!(!group.trim_near_shadows(0, true));
    group.mobile.push(0);
    assert!(!group.trim_near_shadows(0, false));
    group.mobile.clear();
    group.cast = Some(1);
    assert!(!group.trim_near_shadows(0, false));
    group.cast = None;
    for flags in [skin::SKIN, shaders::MATERIAL_SWAY] {
        group.instances[0].flags = flags;
        assert!(!group.trim_near_shadows(0, false));
    }
    group.grass = true;
    assert!(group.trim_near_shadows(0, false));
    group.grass = false;
    group.instances.clear();
    assert!(!group.trim_near_shadows(0, false));
}

#[test]
fn shared_textures_sort_by_first_use_in_each_place_regardless_of_address() {
    for [a, b] in [[100, 500], [500, 100]] {
        let mut groups = [
            (1, a, 0), (0, b, 1), (0, a, 2), (1, b, 3), (0, b, 4), (1, a, 5),
        ];
        for _ in 0..2 {
            sort_groups(&mut groups, |&(place, texture, _)| (place, Layer::Cutout, BlendMode::Opaque, texture));
            assert_eq!(groups.map(|g| g.2), [1, 4, 2, 0, 5, 3]);
        }
    }
}

#[test]
fn painted_layers_and_glass_keep_their_order_even_with_repeated_textures() {
    for layer in [Layer::GroundDecal, Layer::Translucent] {
        let mut groups = [(2, 0), (1, 1), (2, 2), (1, 3)];
        sort_groups(&mut groups, |&(texture, _)| (0, layer, BlendMode::Alpha, texture));
        assert_eq!(groups.map(|g| g.1), [0, 1, 2, 3]);
    }
}

/// Chaque lieu occupe une plage après le tri de `finalize_scene`. Retrouver ses
/// bornes ne garde aucun indice qui périmerait à l'ajout d'une pièce ou d'un acteur.
fn location_range<T>(groups: &[T], place: u16, location: impl Fn(&T) -> u16) -> std::ops::Range<usize> {
    let start = groups.partition_point(|g| location(g) < place);
    let end = groups.partition_point(|g| location(g) <= place);
    start..end
}

#[test]
fn a_room_selects_only_its_own_groups_in_drawing_order() {
    let mut groups = vec![(2, 3), (0, 4), (2, 1), (0, 2), (u16::MAX, 5)];
    groups.sort_by_key(|g| g.0);
    let at = |place| &groups[location_range(&groups, place, |g| g.0)];
    assert_eq!(at(0), [(0, 4), (0, 2)]);
    assert!(at(1).is_empty());
    assert_eq!(at(2), [(2, 3), (2, 1)]);
    assert_eq!(at(u16::MAX), [(u16::MAX, 5)]);
    groups.push((1, 6));
    groups.sort_by_key(|g| g.0);
    assert_eq!(location_range(&groups, 2, |g| g.0), 3..5);
}

/// Une grappe, réduite à ce qui l'écarte de loin.
///
/// Les 26 115 lots de la Mojave tiennent 73 000 grappes, éparpillées en mémoire avec eux. Les visiter
/// tous coûtait six millisecondes par image, presque entièrement pour constater qu'ils sont trop loin.
/// À la suite dans un seul tableau, elles se balaient d'un trait.
struct Reach {
    center: [f32; 3],
    /// Distance au-delà de laquelle rien de la grappe ne se dessine ni ne porte d'ombre.
    limit: f32,
    group: u32,
}

/// Un lot à examiner, et la part de `Renderer::at_reach` qui liste ses grappes.
struct Visit {
    group: u32,
    clusters: std::ops::Range<u32>,
}

/// Un lot instancié résident sur le GPU.
struct DrawGroup {
    vertex_buffer: meshes::Piece,
    fabric: Option<Box<FabricBuffer>>,
    index_buffer: meshes::Piece,
    num_indices: u32,
    num_vertices: u32,
    /// Le modèle vu par les rayons, s'il y est. Voir [`trace`].
    tree: Option<wgpu::Blas>,
    texture: Arc<wgpu::BindGroup>,
    blend: BlendMode,
    layer: Layer,
    /// Le lot se découpe au test alpha, et sa carte d'ombre doit donc passer par la texture.
    ///
    /// C'est une propriété du **matériau**, pas de l'étage de dessin, et les deux ne coïncident
    /// pas : un feuillage dont le `NiAlphaProperty` arme le test sans armer le mélange reste un
    /// opaque du point de vue de l'ordre de dessin — il écrit la profondeur et se dessine avec le
    /// décor plein — tout en étant ajouré. Le confondre avec `Layer::Cutout` faisait projeter aux
    /// buissons de la Mojave l'ombre de leur *quad*, un pentagone noir posé sur le sable : le
    /// worldspace en compte 78 550 instances, soit l'essentiel de sa végétation.
    alpha_tested: bool,
    /// Le matériau ne reçoit pas la lumière : sa texture *est* le résultat. Voir `casts_shadow`.
    unlit: bool,
    /// Nappe de poussière ou faisceau : voir [`veils`].
    veil: bool,
    /// Des nappes montrées en volume, et qu'on ne dessine donc pas : voir [`dust`].
    cloud: Option<dust::Cloud>,
    eye_point: Option<[f32; 3]>,
    /// Boîte des sommets dans le repère du modèle : ce que la carte compare à la profondeur, et ce
    /// qui cadre l'ombre que les lampes font porter à un emplacement de casting.
    bounds: [[f32; 3]; 2],
    /// Les triangles d'un feuillage, à rebours. Voir [`Renderer::plan_draws`].
    leaves: Option<meshes::Piece>,
    /// Les versions allégées du modèle. Voir [`coarse`].
    coarse: coarse::Coarse,
    two_sided: bool,
    /// La forme de modèle dont vient la géométrie, pour la relire à une autre finesse.
    origin: Option<quality::Origin>,
    /// Instances gardées côté CPU : le culling reconstruit chaque frame la liste de celles
    /// qui sont réellement visibles. Elles sont rangées par voisinage (cf. `build_clusters`).
    instances: Vec<InstanceRaw>,
    instance_spheres: Vec<([f32; 3], f32)>,
    /// Matrices d'origine des instances, gardées pour les seuls lots dont l'animation déplace la
    /// géométrie. Le déplacement est recalculé à partir d'elles à chaque image plutôt qu'ajouté
    /// à la matrice courante : ajouter cumulerait la dérive image après image.
    base_models: Vec<[[f32; 4]; 4]>,
    /// Découpage spatial des instances, premier étage du culling.
    clusters: Vec<Cluster>,
    /// Grappe de chaque instance, pour retrouver celle qu'il faut réajuster quand la physique
    /// déplace un corps. Vide pour les lots que rien ne déplace.
    cluster_of: Vec<u32>,
    /// Numéro de corps rigide de chaque instance. Gardé ici et non seulement dans l'index du
    /// renderer parce que les lots se font **réordonner** au tri de l'ordre de dessin : l'index
    /// se refait à partir de ces listes, qui voyagent avec leur lot.
    mobile: Vec<u32>,
    /// Un effet dont l'objet n'est pas en scène : ni simulé, ni montré.
    muted: bool,
    /// Emplacement de casting occupé par ce lot, pour les seuls lots de personnage animé.
    ///
    /// Ces lots-là ne sont pas remplis au chargement mais **réattribués** en cours de partie : la
    /// Mojave compte sept cents habitants, en désinstancier la totalité coûterait 182 Mo de
    /// mémoire vidéo et dix mille lots de plus, alors qu'une dizaine seulement est assez près du
    /// joueur pour qu'on voie sa poitrine se soulever.
    cast: Option<u32>,
    /// Plages occupées dans le buffer d'instances global, remplies à chaque frame par le culling :
    /// celle du champ de la caméra en tête, puis une par cascade d'ombre. Elles se suivent, si
    /// bien qu'un unique téléversement les porte toutes.
    ranges: [std::ops::Range<u32>; 1 + shadow::CASCADES],
    /// Où commencent, dans chaque plage, les instances de chaque version allégée.
    cuts: [[u32; coarse::LEVELS]; 1 + shadow::CASCADES],
    /// Les triangles d'une vitre de façade, dans le repère du modèle. `None` pour tout le reste.
    glass: Option<Box<[windows::Triangle]>>,
    /// Une de ses instances est le battant de la porte ouverte : voir [`doorway`].
    leaf: bool,
    /// En tête de la première plage, les vitres et panneaux qui montrent un autre lieu.
    panes: std::ops::Range<u32>,
    /// Simulation qui réécrit `instances` à chaque image, pour les lots de particules.
    particles: Option<ParticleSystem>,
    /// Temps que doit encore vivre un système lointain, qu'on n'avance pas à chaque image.
    owed: f32,
    /// Contrôleurs du lot, et l'instant où en est sa lecture.
    animation: SubMeshAnimation,
    time: f32,
    visible_from: f32,
    visible_to: f32,
    fade_band: f32,
    /// Tout un quartier en un seul maillage : ses pixels apparaissent chacun à leur distance.
    /// Voir [`piece_fade`].
    pieced: bool,
    /// De l'herbe : chaque touffe a sa portée. Voir [`world::grass::Lawn`].
    grass: bool,
    /// Prise au vent maximale de cette herbe. Marge entière pour les autres lots.
    grass_hold: u8,
    /// Un sol redessiné en plus fin autour de l'œil : ce qu'il couvre. Voir [`soil`].
    fine: Option<Box<soil::Cover>>,
    /// Les trois niveaux de feuillage suivent la taille de chaque arbre.
    foliage: Option<trees::Detail>,
    /// Nombre d'instances réellement porteuses de géométrie, en tête du tableau.
    ///
    /// Vaut `instances.len()` pour la géométrie statique. Pour un système de particules, le lot
    /// est dimensionné à la capacité du fichier mais rarement rempli : ne soumettre que les
    /// vivantes évite d'envoyer au GPU des centaines de milliers de quads dégénérés par image.
    active: usize,
    /// Le lieu auquel ce lot appartient.
    location: u16,
}

/// Une grappe d'instances voisines à l'intérieur d'un lot.
///
/// Les instances d'un lot sont dispersées sur toute la carte : un même modèle de rocher est posé
/// des centaines de fois, de Goodsprings à Novac. Les interroger une par une à chaque image, ce
/// sont sept cent mille tests de sphère pour n'en retenir que quelques dizaines de milliers, et
/// c'est le poste dominant du temps processeur par image.
///
/// Elles sont donc rangées par voisinage au chargement, puis découpées en grappes : un seul test
/// écarte les soixante-quatre instances d'une grappe hors champ, et quand une grappe est
/// entièrement dans le champ ses instances partent en bloc, sans être examinées.
struct Cluster {
    center: [f32; 3],
    radius: f32,
    /// Rayon de la plus grosse instance de la grappe.
    ///
    /// C'est ce qui permet d'écarter une grappe entière d'une cascade d'ombre lointaine : si même
    /// sa plus grosse instance n'y couvrirait pas un texel, aucune ne mérite d'être dessinée. Sur
    /// le semis d'herbe et les cailloux, qui forment l'essentiel des instances de la carte, c'est
    /// un seul test au lieu de soixante-quatre.
    max_radius: f32,
    /// Plage occupée dans `instances` et `instance_spheres`.
    range: std::ops::Range<usize>,
}

/// Nombre maximal d'instances par grappe. Au-delà, le rejet groupé devient trop grossier : une
/// seule instance visible obligerait à examiner tout le paquet.
const CLUSTER_MAX_INSTANCES: usize = 64;

/// En deçà, une particule bouge à chaque image. Deux cellules : une fumée y fait un doigt à bout de bras.
const PARTICLES_NEAR: f32 = 2.0 * crate::formats::esm::CELL_SIZE;

/// Étendue maximale d'une grappe, en unités du jeu (quatre cellules).
///
/// Sans cette borne, un lot de cinquante instances éparpillées sur toute la Mojave formerait une
/// grappe unique large de 500 000 unités, que rien ne pourrait jamais écarter.
const CLUSTER_MAX_SPAN: f32 = 4.0 * crate::formats::esm::CELL_SIZE;

/// Range les instances d'un lot par voisinage et les découpe en grappes.
///
/// Le tri se fait sur un code de Morton : entrelacer les bits des deux coordonnées de cellule met
/// côte à côte les cellules voisines dans les deux directions à la fois, là où un tri
/// lexicographique donnerait des bandes larges d'une cellule et longues comme la carte.
fn build_clusters(
    instances: &mut Vec<InstanceRaw>,
    spheres: &mut Vec<([f32; 3], f32)>,
    mobile: &mut Vec<u32>,
) -> Vec<Cluster> {
    let mut order: Vec<usize> = (0..spheres.len()).collect();
    order.sort_unstable_by_key(|&i| morton_key(spheres[i].0));
    *instances = order.iter().map(|&i| instances[i]).collect();
    *spheres = order.iter().map(|&i| spheres[i]).collect();
    // Les numéros de corps suivent leurs instances, sans quoi la physique déplacerait le voisin.
    if !mobile.is_empty() {
        *mobile = order.iter().map(|&i| mobile[i]).collect();
    }

    let mut clusters = Vec::new();
    let (mut min, mut max) = ([f32::MAX; 3], [f32::MIN; 3]);
    let mut start = 0usize;

    for (index, &(center, radius)) in spheres.iter().enumerate() {
        let grown_min: [f32; 3] = std::array::from_fn(|a| min[a].min(center[a] - radius));
        let grown_max: [f32; 3] = std::array::from_fn(|a| max[a].max(center[a] + radius));
        let span = (0..3).map(|a| grown_max[a] - grown_min[a]).fold(0.0f32, f32::max);

        // La grappe en cours est pleine, ou déborderait trop : on la ferme et on repart de cette
        // instance. Le test `index > start` garantit qu'une instance seule, fût-elle immense,
        // forme toujours une grappe valide plutôt qu'une grappe vide.
        if index > start && (index - start >= CLUSTER_MAX_INSTANCES || span > CLUSTER_MAX_SPAN) {
            clusters.push(bounding_cluster(start..index, min, max, spheres));
            start = index;
            min = std::array::from_fn(|a| center[a] - radius);
            max = std::array::from_fn(|a| center[a] + radius);
        } else {
            min = grown_min;
            max = grown_max;
        }
    }
    if start < spheres.len() {
        clusters.push(bounding_cluster(start..spheres.len(), min, max, spheres));
    }
    clusters
}

/// Refait la grappe d'une plage d'instances à partir de leurs sphères du moment.
///
/// Le découpage, lui, ne bouge pas : une instance déplacée reste dans la grappe où le voisinage
/// l'avait rangée, quitte à l'élargir. Redécouper obligerait à réordonner les instances, donc à
/// renuméroter tout ce qui les désigne — pour un culling à peine plus serré autour de la poignée
/// d'objets qu'un joueur bouscule.
fn refreshed_cluster(range: std::ops::Range<usize>, spheres: &[([f32; 3], f32)]) -> Cluster {
    let (mut min, mut max) = ([f32::MAX; 3], [f32::MIN; 3]);
    for &(center, radius) in &spheres[range.clone()] {
        for a in 0..3 {
            min[a] = min[a].min(center[a] - radius);
            max[a] = max[a].max(center[a] + radius);
        }
    }
    bounding_cluster(range, min, max, spheres)
}

/// Sphère englobante d'une boîte, et la grappe qui va avec.
fn bounding_cluster(
    range: std::ops::Range<usize>,
    min: [f32; 3],
    max: [f32; 3],
    spheres: &[([f32; 3], f32)],
) -> Cluster {
    let center: [f32; 3] = std::array::from_fn(|a| (min[a] + max[a]) * 0.5);
    let radius = (0..3)
        .map(|a| {
            let half = (max[a] - min[a]) * 0.5;
            half * half
        })
        .sum::<f32>()
        .sqrt();
    let max_radius = spheres[range.clone()].iter().map(|s| s.1).fold(0.0f32, f32::max);
    Cluster { center, radius, max_radius, range }
}

/// Code de Morton d'une position, sur la grille des cellules.
fn morton_key(center: [f32; 3]) -> u32 {
    // Décalage puis borne : les coordonnées de cellule de la Mojave tiennent entre -128 et 128,
    // mais un plugin peut placer n'importe quoi n'importe où, et un débordement d'entier ferait
    // simplement voisiner deux instances qui ne le sont pas.
    let cell = |v: f32| ((v / crate::formats::esm::CELL_SIZE).floor() as i64 + 0x8000).clamp(0, 0xFFFF) as u32;
    spread_bits(cell(center[0])) | (spread_bits(cell(center[1])) << 1)
}

/// Carré de la distance entre deux points. Comparer des carrés évite une racine par test, et sur
/// la carte entière l'immense majorité des instances ne va pas plus loin que cette comparaison.
fn distance2(a: [f32; 3], b: [f32; 3]) -> f32 {
    (0..3).map(|i| (a[i] - b[i]) * (a[i] - b[i])).sum()
}

/// Écarte les 16 bits d'une valeur un sur deux, pour les entrelacer avec ceux d'une autre.
fn spread_bits(value: u32) -> u32 {
    let mut v = value & 0xFFFF;
    v = (v | (v << 8)) & 0x00FF_00FF;
    v = (v | (v << 4)) & 0x0F0F_0F0F;
    v = (v | (v << 2)) & 0x3333_3333;
    (v | (v << 1)) & 0x5555_5555
}

/// Largeur de la bande sur laquelle deux niveaux de détail se relaient, en unités du jeu.
///
/// Les deux versions d'un même morceau de paysage se recouvrent sur cette bande, chacune ne
/// dessinant qu'une fraction des pixels (voir `dither_threshold` dans le shader). Une cellule
/// entière : assez large pour que le glissement s'étale sur plusieurs secondes de marche, assez
/// étroite pour que le surcoût — deux géométries soumises au lieu d'une — reste marginal.
pub const LOD_FADE_BAND: f32 = 4096.0;

/// Le fondu d'un bloc lointain, ou `None` s'il est encore tout entier trop près.
///
/// Un bloc réunit quatre cellules sur quatre, et le Strip tient dans deux. Mesurer sa distance
/// à son bord le plus proche le faisait paraître jusqu'à six cellules après que les immeubles
/// du fond, qui comptent la leur, s'étaient effacés : entre les deux, Vegas n'existait plus.
/// Au-dessus de 1, la valeur dit donc au shader d'où partir, et chaque pixel fait son compte.
fn piece_fade(from: f32, center: f32, radius: f32) -> Option<f32> {
    (center + radius > from).then_some(1.0 + from)
}

impl DrawGroup {
    /// Un lot dont les instances viendront en cours de partie. D'ici là il n'en porte aucune de vivante :
    /// le culling le saute entièrement, sans même regarder sa sphère.
    #[allow(clippy::too_many_arguments)]
    fn blank(
        vertex_buffer: meshes::Piece, index_buffer: meshes::Piece, num_indices: u32, num_vertices: u32,
        texture: Arc<wgpu::BindGroup>, blend: BlendMode, layer: Layer, location: u16,
    ) -> Self {
        Self {
            vertex_buffer,
            fabric: None,
            index_buffer,
            num_indices,
            num_vertices,
            tree: None,
            texture,
            blend,
            layer,
            alpha_tested: false,
            unlit: false,
            veil: false,
            cloud: None,
            eye_point: None,
            bounds: [[0.0; 3]; 2],
            leaves: None,
            coarse: Default::default(),
            origin: None,
            two_sided: false,
            instances: vec![shaders::identity_instance(0.0, 0)],
            instance_spheres: vec![([0.0; 3], 0.0)],
            base_models: Vec::new(),
            clusters: vec![Cluster { center: [0.0; 3], radius: 0.0, max_radius: 0.0, range: 0..1 }],
            cluster_of: Vec::new(),
            mobile: Vec::new(),
            muted: false,
            cast: None,
            ranges: std::array::from_fn(|_| 0..0),
            cuts: Default::default(),
            glass: None,
            leaf: false,
            panes: 0..0,
            particles: None,
            owed: 0.0,
            animation: SubMeshAnimation::default(),
            time: 0.0,
            visible_from: 0.0,
            visible_to: f32::INFINITY,
            fade_band: LOD_FADE_BAND,
            pieced: false,
            grass: false,
            grass_hold: u8::MAX,
            fine: None,
            foliage: None,
            active: 0,
            location,
        }
    }

    /// Le lot n'est de rien dans l'image qui se prépare.
    fn unsee(&mut self) {
        self.ranges = std::array::from_fn(|_| 0..0);
        self.panes = 0..0;
    }

    // Seuls les rochers ont deux relais successifs. Le premier, vers le maillage
    // d'origine, est beaucoup plus court que celui du LOD à l'horizon.
    fn entry_band(&self) -> f32 {
        if self.visible_from > 0. && self.visible_to.is_finite() {
            rocks::band(self.visible_from)
        } else {
            self.fade_band.max(1.)
        }
    }

    /// Fraction du lot à dessiner à cette distance, dans l'encodage attendu par le shader :
    /// `1` = tout, `0..1` = version lointaine en cours d'apparition, négatif = version fine en
    /// cours de disparition.
    ///
    /// Les bornes du lot débordent volontairement de part et d'autre du point de bascule, d'une
    /// demi-bande chacune. Les deux versions couvrent donc le même intervalle et y progressent au
    /// même rythme, ce qui rend leurs tramages exactement complémentaires.
    fn lod_fade(&self, distance: f32) -> f32 {
        let band = self.fade_band.max(1.0);
        if self.visible_to.is_finite() {
            let fade_start = self.visible_to - band;
            if distance > fade_start {
                return -((distance - fade_start) / band).clamp(0.0, 1.0);
            }
        }
        if self.visible_from > 0.0 {
            let progress = (distance - self.visible_from) / self.entry_band();
            if progress < 1.0 {
                return progress.clamp(0.0, 1.0);
            }
        }
        1.0
    }

    /// Ce lot bouche-t-il la lumière ?
    ///
    /// Le décor plein et les découpes alpha, oui — ce sont eux qui remplissent le tampon de
    /// profondeur. Les couches peintes du sol partagent exactement les sommets du terrain
    /// qu'elles recouvrent : leur ombre serait celle du terrain, à l'auto-ombrage près, et une
    /// route projetterait la sienne sur la terre qu'elle est censée être. Le verre, la fumée et
    /// les halos laissent passer la lumière ; une vitre qui projette une ombre pleine est le
    /// contresens le plus visible qu'on puisse commettre ici.
    ///
    /// Restent les matériaux **auto-illuminés**, qui ne sont d'aucun étage en particulier : un
    /// `BSShaderNoLightingProperty` peut être opaque, découpé ou mélangé. Ce ne sont pas des
    /// surfaces mais des apparences — nappes de poussière, coulées de vent, flammes, faisceaux.
    /// Le jeu en pose 918 sur le worldspace, à plat sur le désert, et leur laisser boucher la
    /// lumière y couchait de longues traînées noires venues de nulle part.
    fn casts_shadow(&self) -> bool {
        matches!(self.layer, Layer::Solid | Layer::Cutout) && !self.unlit && self.fine.is_none()
    }

    /// En plein air, le décor fixe peut partager les limites de l’herbe dans
    /// le plan du soleil. Conserver toute la profondeur vers l’astre, même pour
    /// les objets hors champ. Les vues séparées gardent leurs propres cartes.
    fn trim_near_shadows(&self, here: u16, apart: bool) -> bool {
        self.grass || (here == 0 && !apart && self.cast.is_none() && self.mobile.is_empty()
            && self.animation.is_empty() && self.particles.is_none() && self.fabric.is_none()
            && self.instances.first().is_some_and(|i| i.flags & (shaders::MATERIAL_SWAY | skin::SKIN) == 0))
    }

    /// Ce lot est-il celui qui projette à cette distance ?
    ///
    /// Le fondu de niveau de détail dessine les deux versions à la fois sur toute la bande de
    /// transition, chacune pour une moitié des pixels. C'est le bon procédé pour l'image, où les
    /// deux tramages se complètent ; ce serait le mauvais pour une carte d'ombre, où il n'y a pas
    /// de pixels à se partager : les deux géométries se disputeraient la profondeur, et la plus
    /// haute des deux ombrerait l'autre en travers de toute la bande. On tranche donc net au
    /// milieu, là où les deux versions se relaient exactement.
    fn casts_at(&self, distance: f32, index: usize, eye: [f32; 3]) -> bool {
        if self.foliage.is_some_and(|detail| !detail.casts(&self.instances[index], eye, distance)) {
            return false;
        }
        let half = self.fade_band * 0.5;
        let from = match self.visible_from > 0.0 {
            true => self.visible_from + self.entry_band() * 0.5,
            false => f32::NEG_INFINITY,
        };
        let to = match self.visible_to.is_finite() {
            true => self.visible_to - half,
            false => f32::INFINITY,
        };
        distance >= from && distance < to
    }
}

// ==============================================================================================
// Ombres portées
// ==============================================================================================

/// Ce que la passe d'ombre a besoin de savoir, pour une cascade.
///
/// Le vent y est recopié depuis l'uniforme d'image, auquel cette passe n'a pas accès : sans lui,
/// la carte d'ombre garderait la végétation dans sa pose de repos et l'ombre de chaque buisson se
/// décollerait du buisson dès la première rafale.
#[repr(C)]
#[derive(Copy, Clone, bytemuck::Pod, bytemuck::Zeroable)]
struct CascadeUniform {
    view_proj: camera::Mat4,
    /// xy = direction du vent, z = amplitude, w = temps en secondes.
    wind: [f32; 4],
}

/// Chaque vue garde le vent de son lieu. Le décor et les cartes d'ombre
/// utilisent la même horloge, même depuis l'autre côté d'une vitre.
fn view_wind(sky: &Atmosphere, scale: f32, elapsed: f32) -> [f32; 4] {
    let [x, y, amplitude] = sky.wind;
    [x, y, (amplitude * scale).max(0.0), elapsed]
}

fn shadow_wind(open_air: bool, here: &FrameUniform, beyond: Option<&FrameUniform>) -> [f32; 4] {
    match beyond {
        Some(view) if !open_air => view.wind,
        _ => here.wind,
    }
}

#[test]
fn the_wind_outside_a_window_also_moves_the_shadows() {
    let sky = Atmosphere { wind: [1., 0., 29.], ..Default::default() };
    let room = Atmosphere::indoors(&Default::default());
    let mut outside = FrameUniform::new();
    let mut inside = FrameUniform::new();
    outside.wind = view_wind(&sky, 2., 4.);
    inside.wind = view_wind(&room, 2., 4.);
    assert_eq!(inside.wind, [0., 0., 0., 4.]);
    assert_eq!(outside.wind, [1., 0., 58., 4.]);
    assert_eq!(shadow_wind(false, &inside, Some(&outside)), outside.wind);
    assert_eq!(shadow_wind(true, &outside, Some(&inside)), outside.wind);
    assert_eq!(shadow_wind(true, &outside, None), outside.wind);
    assert_eq!(view_wind(&sky, 0., 5.), [1., 0., 0., 5.]);
}

/// Les cartes d'ombre, leurs pipelines de remplissage, et de quoi les relire.
///
/// Les dispositions de ressources et les pipelines sont construits une fois pour toutes ; seules
/// les textures se refont, quand on change la résolution. C'est nécessaire : la disposition de
/// lecture est le troisième groupe du pipeline des modèles, et la remplacer obligerait à
/// recompiler celui-ci.
struct Shadows {
    /// Côté d'une tranche, en texels. `1` quand les ombres sont éteintes — la carte est alors
    /// réduite au minimum plutôt que supprimée, ce qui évite au reste du moteur d'avoir à
    /// distinguer les deux cas.
    resolution: u32,
    /// Trois tranches de plus pour ce que les rayons n'ombrent pas. Voir [`trace`].
    apart: bool,
    /// Ce que lit le shader d'éclairage : le tableau de tranches et son échantillonneur.
    read_layout: wgpu::BindGroupLayout,
    read: wgpu::BindGroup,
    array: wgpu::TextureView,
    /// Ce que lit la vue de la pièce à la place du masque des fenêtres : un texel, jamais consulté.
    no_opening: wgpu::TextureView,
    sampler: wgpu::Sampler,
    /// Une vue par tranche, pour y dessiner.
    slices: Vec<wgpu::TextureView>,
    /// L'uniforme de la cascade en cours. Un petit tampon par tranche plutôt qu'un seul réécrit
    /// entre les passes : les trois passes s'enregistrent d'affilée dans le même encodeur, et
    /// rien n'est exécuté au moment où on l'enregistre.
    cascade_layout: wgpu::BindGroupLayout,
    cascade_buffers: Vec<wgpu::Buffer>,
    cascade_binds: Vec<wgpu::BindGroup>,
    /// Décor plein : profondeur seule, sans étage de fragments.
    opaque: wgpu::RenderPipeline,
    /// Découpes alpha : il faut la texture pour ne projeter que ce qui existe.
    cutout: wgpu::RenderPipeline,
    /// Les cartes des lampes, lues par le même groupe de liaison.
    lamps: lamps::Maps,
}

impl Shadows {
    fn new(device: &wgpu::Device, texture_layout: &wgpu::BindGroupLayout, resolution: u32) -> Self {
        let [lamp_room, lamp_people, lamp_uniform] = lamps::Maps::layout_entries();
        let read_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Ombres Layout"),
            entries: &[
                lamp_room,
                lamp_people,
                lamp_uniform,
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2Array,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    // Échantillonneur de comparaison : c'est le matériel qui tranche « devant ou
                    // derrière », et qui rend la moyenne bilinéaire des quatre comparaisons.
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });
        let cascade_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Cascade Layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("Comparaison d'ombre"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            // « Éclairé si ma profondeur ne dépasse pas celle inscrite. »
            compare: Some(wgpu::CompareFunction::LessEqual),
            ..Default::default()
        });

        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Shader carte d'ombre"),
            source: wgpu::ShaderSource::Wgsl(
                format!("{}{}", shaders::WIND_SWAY, shaders::SHADOW_SHADER).into(),
            ),
        });

        let build = |label: &str, groups: &[Option<&wgpu::BindGroupLayout>], fragment: bool| {
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: groups,
                immediate_size: 0,
            });
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs_main"),
                    compilation_options: Default::default(),
                    buffers: &[Some(ModelVertex::desc()), Some(InstanceRaw::desc())],
                },
                // Sans découpe alpha, il n'y a pas d'étage de fragments du tout : le rastériseur
                // écrit la profondeur et s'arrête là.
                fragment: fragment.then(|| wgpu::FragmentState {
                    module: &module,
                    entry_point: Some("fs_cutout"),
                    compilation_options: Default::default(),
                    targets: &[],
                }),
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    front_face: wgpu::FrontFace::Ccw,
                    // Aucune face éliminée, contrairement à la passe de scène. La végétation de
                    // la Mojave est faite de quads croisés sans envers et les clôtures n'ont
                    // qu'une face : en éliminer une moitié laisserait la lumière passer au
                    // travers de tout ce qui est fin.
                    cull_mode: None,
                    ..Default::default()
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: SHADOW_FORMAT,
                    depth_write_enabled: Some(true),
                    depth_compare: Some(wgpu::CompareFunction::Less),
                    stencil: wgpu::StencilState::default(),
                    // Un biais de pente, en complément du décalage de normale que fait le shader
                    // d'éclairage. Les deux ne traitent pas le même défaut : celui-ci recule les
                    // faces vues de biais par la lumière, où un texte couvre beaucoup de
                    // profondeur ; celui-là déplace le point interrogé le long de la surface.
                    bias: wgpu::DepthBiasState { constant: 2, slope_scale: 2.0, clamp: 0.0 },
                }),
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        };

        let opaque = build("Ombre (plein)", &[Some(&cascade_layout)], false);
        let cutout = build("Ombre (découpe)", &[Some(&cascade_layout), Some(texture_layout)], true);

        let (placeholder, no_opening) = placeholder_views(device);
        let lamps = lamps::Maps::new(device, texture_layout);
        let mut shadows = Self {
            resolution: 0,
            apart: false,
            read: shadow_bind(device, &read_layout, &sampler, &placeholder, &no_opening, &lamps),
            array: placeholder,
            no_opening,
            read_layout,
            sampler,
            slices: Vec::new(),
            cascade_buffers: Vec::new(),
            cascade_binds: Vec::new(),
            cascade_layout,
            opaque,
            cutout,
            lamps,
        };
        shadows.allocate(device, resolution);
        shadows
    }

    /// (Re)crée les cartes à une résolution donnée. `0` les éteint.
    fn allocate(&mut self, device: &wgpu::Device, resolution: u32) {
        let side = resolution.clamp(1, 8192);
        let layers = if self.apart { 2 * shadow::CASCADES } else { shadow::CASCADES };
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Carte d'ombre"),
            size: wgpu::Extent3d {
                width: side,
                height: side,
                depth_or_array_layers: layers as u32,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: SHADOW_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });

        self.slices = (0..layers)
            .map(|layer| {
                texture.create_view(&wgpu::TextureViewDescriptor {
                    label: Some("Tranche d'ombre"),
                    dimension: Some(wgpu::TextureViewDimension::D2),
                    base_array_layer: layer as u32,
                    array_layer_count: Some(1),
                    ..Default::default()
                })
            })
            .collect();
        let array = texture.create_view(&wgpu::TextureViewDescriptor {
            label: Some("Cartes d'ombre"),
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            ..Default::default()
        });
        self.array = array;
        self.read = self.read_through(device, &self.no_opening);

        // Les uniformes de cascade ne dépendent pas de la résolution : on ne les refait qu'au
        // premier passage.
        if self.cascade_buffers.is_empty() {
            self.cascade_buffers = (0..shadow::CASCADES)
                .map(|slot| {
                    device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some(&format!("Cascade {slot}")),
                        size: std::mem::size_of::<CascadeUniform>() as u64,
                        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    })
                })
                .collect();
            self.cascade_binds = self
                .cascade_buffers
                .iter()
                .map(|buffer| {
                    device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("Cascade"),
                        layout: &self.cascade_layout,
                        entries: &[wgpu::BindGroupEntry {
                            binding: 0,
                            resource: buffer.as_entire_binding(),
                        }],
                    })
                })
                .collect();
        }

        self.resolution = side;
    }

    /// Les ombres, et le masque des fenêtres par lequel on regarde.
    fn read_through(&self, device: &wgpu::Device, opening: &wgpu::TextureView) -> wgpu::BindGroup {
        shadow_bind(device, &self.read_layout, &self.sampler, &self.array, opening, &self.lamps)
    }

    /// `true` si la carte a la résolution d'un vrai rendu, et non celle du minimum syndical.
    fn enabled(&self) -> bool {
        self.resolution > 1
    }
}

/// Une carte d'ombre minuscule, le temps que `allocate` pose la vraie, et un masque de fenêtre d'un
/// texel. Le groupe de liaison ne peut pas être laissé vide : il fait partie du pipeline des
/// modèles, qui est construit avant.
fn placeholder_views(device: &wgpu::Device) -> (wgpu::TextureView, wgpu::TextureView) {
    let view = |layers: usize, format, dimension| {
        device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("Profondeur (vide)"),
                size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: layers as u32 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&wgpu::TextureViewDescriptor { dimension: Some(dimension), ..Default::default() })
    };
    (
        view(shadow::CASCADES, SHADOW_FORMAT, wgpu::TextureViewDimension::D2Array),
        view(1, DEPTH_FORMAT, wgpu::TextureViewDimension::D2),
    )
}

fn shadow_bind(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    array: &wgpu::TextureView,
    opening: &wgpu::TextureView,
    lamps: &lamps::Maps,
) -> wgpu::BindGroup {
    let [lamp_room, lamp_people, lamp_uniform] = lamps.entries();
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("Ombres"),
        layout,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(array) },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(sampler) },
            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(opening) },
            lamp_room,
            lamp_people,
            lamp_uniform,
        ],
    })
}

/// L'astre qui porte les ombres d'une image, et les cascades cadrées sur lui.
struct ShadowFrame {
    /// Direction **vers** l'astre.
    light: [f32; 3],
    /// Force des ombres, de 0 à 1.
    strength: f32,
    cascades: shadow::Cascades,
}

// ==============================================================================================
// Après-rendu
// ==============================================================================================

/// Les pipelines d'après-rendu et leurs dispositions de ressources.
///
/// Trois passes plein écran s'enchaînent après la scène : l'occlusion ambiante lit la profondeur
/// et les normales, le débruitage la lisse en deux temps sans franchir les arêtes, la composition
/// pose le tout sur la fenêtre. Aucune n'a de sommets ni de sampler — un triangle débordant et des
/// `textureLoad` sur des coordonnées entières.
struct Post {
    /// Profondeur + surfaces -> occlusion.
    occlusion_layout: wgpu::BindGroupLayout,
    occlusion: wgpu::RenderPipeline,
    /// Profondeur + fond + ronds -> ce que lisent l'eau et les fumées.
    water_layout: wgpu::BindGroupLayout,
    rings: wgpu::Texture,
    /// Profondeur + occlusion -> occlusion lissée. Deux pipelines, un par axe.
    blur_layout: wgpu::BindGroupLayout,
    blur: [wgpu::RenderPipeline; 2],
    /// Scène + surfaces + occlusion -> image, encore en flottant.
    composite_layout: wgpu::BindGroupLayout,
    composite: wgpu::RenderPipeline,
    /// Un étage du bloom -> le suivant. Seuil, descente, remontée.
    bloom_layout: wgpu::BindGroupLayout,
    bloom: [wgpu::RenderPipeline; 3],
    /// Image + bloom -> la fenêtre, développés par la courbe filmique.
    tonemap_layout: wgpu::BindGroupLayout,
    tonemap: wgpu::RenderPipeline,
    linear: wgpu::RenderPipeline,
    perceptual: wgpu::RenderPipeline,
    fsr_layout: wgpu::BindGroupLayout,
    easu: wgpu::RenderPipeline,
    rcas: wgpu::RenderPipeline,
    /// Le bloom et l'agrandissement de la scène filtrent entre les pixels.
    sampler: wgpu::Sampler,
}

/// Les trois pipelines de `Post::bloom`, dans l'ordre.
const SEUIL: usize = 0;
const DESCENTE: usize = 1;
const REMONTEE: usize = 2;

impl Post {
    fn new(device: &wgpu::Device, frame_layout: &wgpu::BindGroupLayout, output: wgpu::TextureFormat) -> Self {
        // Toutes les textures sont lues par `textureLoad`, jamais échantillonnées : on les
        // déclare non filtrables, ce qui accepte aussi bien celles qui le seraient.
        let read = |binding: u32, sample: wgpu::TextureSampleType| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: sample,
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let depth = wgpu::TextureSampleType::Depth;
        let color = wgpu::TextureSampleType::Float { filterable: false };

        let layout = |label, entries: &[wgpu::BindGroupLayoutEntry]| {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some(label), entries })
        };
        // Le bloom, lui, échantillonne : ses textures doivent être filtrables et son sampler
        // annoncé comme tel.
        let filtered = wgpu::TextureSampleType::Float { filterable: true };
        let sampler_entry = |binding: u32| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        };

        let occlusion_layout = layout("Occlusion Layout", &[read(0, depth), read(1, color)]);
        let water_layout = layout("Eau Layout", &[read(0, depth), read(1, color), read(2, filtered)]);
        let blur_layout = layout("Débruitage Layout", &[read(0, depth), read(1, color), read(2, color)]);
        let composite_layout =
            layout("Composition Layout", &[read(0, color), read(1, color), read(2, color), read(3, depth), read(4, color), read(5, color), read(6, color), read(7, color)]);
        let bloom_layout = layout("Bloom Layout", &[read(0, filtered), sampler_entry(1)]);
        let tonemap_layout =
            layout("Développement Layout", &[read(0, filtered), read(1, filtered), sampler_entry(2)]);
        let dimensions = wgpu::BindGroupLayoutEntry {
            binding: 1,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let fsr_layout = layout("FSR 1 Layout", &[read(0, color), dimensions]);

        let module = |label, source: String| {
            device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(label),
                source: wgpu::ShaderSource::Wgsl(source.into()),
            })
        };
        let occlusion_module = module("Shader occlusion", shaders::ao_shader());
        let blur_module = module("Shader débruitage", shaders::ao_blur_shader());
        let composite_module = module("Shader composition", shaders::composite_shader());
        let bloom_module = module("Shader bloom", shaders::bloom_shader());
        let tonemap_module = module("Shader développement", shaders::tonemap_shader());
        let fsr_module = module("Shader FSR 1", shaders::fsr_shader());

        let build = |label: &str,
                     group: &wgpu::BindGroupLayout,
                     shader: &wgpu::ShaderModule,
                     entry: &'static str,
                     format: wgpu::TextureFormat,
                     blend: wgpu::BlendState| {
            let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: &[Some(frame_layout), Some(group)],
                immediate_size: 0,
            });
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState { module: shader, entry_point: Some("vs_main"), compilation_options: Default::default(), buffers: &[] },
                fragment: Some(wgpu::FragmentState {
                    module: shader,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(blend),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                primitive: wgpu::PrimitiveState::default(),
                // Une passe plein écran n'a que faire de la profondeur : elle repeint tout.
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        };

        // La remontée du bloom s'ajoute à l'étage d'accueil au lieu de le remplacer : c'est la
        // somme des étages, du plus serré au plus large, qui fait la traîne continue.
        let replace = wgpu::BlendState::REPLACE;
        let add = wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: wgpu::BlendComponent::REPLACE,
        };

        Self {
            occlusion: build("Occlusion", &occlusion_layout, &occlusion_module, "fs_main", AO_FORMAT, replace),
            blur: [
                build("Débruitage X", &blur_layout, &blur_module, "fs_horizontal", AO_FORMAT, replace),
                build("Débruitage Y", &blur_layout, &blur_module, "fs_vertical", AO_FORMAT, replace),
            ],
            composite: build("Composition", &composite_layout, &composite_module, "fs_main", SCENE_FORMAT, replace),
            bloom: [
                build("Bloom seuil", &bloom_layout, &bloom_module, "fs_threshold", BLOOM_FORMAT, replace),
                build("Bloom descente", &bloom_layout, &bloom_module, "fs_down", BLOOM_FORMAT, replace),
                build("Bloom remontée", &bloom_layout, &bloom_module, "fs_up", BLOOM_FORMAT, add),
            ],
            tonemap: build("Développement", &tonemap_layout, &tonemap_module, "fs_main", output, replace),
            linear: build("Agrandissement", &tonemap_layout, &tonemap_module, "fs_linear", output, replace),
            perceptual: build("Image FSR", &tonemap_layout, &tonemap_module, "fs_perceptual", FSR_FORMAT, replace),
            easu: build("FSR 1 EASU", &fsr_layout, &fsr_module, "fs_easu", FSR_FORMAT, replace),
            rcas: build("FSR 1 RCAS", &fsr_layout, &fsr_module, "fs_rcas", output, replace),
            sampler: device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("Bloom"),
                // Les bords se prolongent : un flou qui reboucle ferait déborder le soleil
                // couchant de l'autre côté de l'écran.
                address_mode_u: wgpu::AddressMode::ClampToEdge,
                address_mode_v: wgpu::AddressMode::ClampToEdge,
                address_mode_w: wgpu::AddressMode::ClampToEdge,
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            }),
            occlusion_layout,
            water_layout,
            rings: ripples::Ripples::texture(device),
            blur_layout,
            composite_layout,
            bloom_layout,
            tonemap_layout,
            fsr_layout,
        }
    }
}

/// Les cibles hors écran d'une résolution donnée, et les groupes de liaison qui les enchaînent.
///
/// Elles vivent ensemble parce qu'elles se refont ensemble : changer la taille de la fenêtre
/// invalide les textures *et* les groupes qui les désignent, et en oublier un donnerait une passe
/// lisant une texture à l'ancienne taille.
struct Targets {
    reduced: bool,
    fsr: Option<FsrTargets>,
    layers: Layers,
    through: std::cell::OnceCell<Through>,
    /// Deux tampons d'occlusion : le débruitage sépare ses deux axes, donc lit l'un en écrivant
    /// l'autre. Le résultat final revient toujours dans le premier.
    occlusion: [wgpu::TextureView; 2],
    /// L'image composée, occlusion comprise, toujours sans plafond.
    image: wgpu::TextureView,
    /// Les étages du bloom, du plus fin — la moitié de l'écran — au plus grossier.
    bloom: Vec<wgpu::TextureView>,
    /// De quoi accumuler les images, si l'anticrénelage temporel est allumé.
    history: Option<temporal::History>,
    /// La lumière indirecte par rayons, si elle est demandée.
    gathered: Option<gather::Gathered>,
    occlusion_bind: wgpu::BindGroup,
    blur_bind: [wgpu::BindGroup; 2],
    /// Un groupe par historique de la lumière indirecte ; le même deux fois sans elle.
    composite_bind: [wgpu::BindGroup; 2],
    /// L'air éclairé, à demi-taille, et la profondeur qu'il lit.
    air: (wgpu::TextureView, wgpu::BindGroup),
    /// La poussière en volume, à demi-taille elle aussi.
    dust: (wgpu::TextureView, wgpu::BindGroup),
    /// Un groupe par source possible du bloom : l'image en tête, puis chaque étage. La descente
    /// lit le rang `n` pour écrire le `n + 1`, la remontée fait le trajet inverse.
    bloom_bind: Vec<wgpu::BindGroup>,
    tonemap_bind: wgpu::BindGroup,
}

/// Les deux allocations supplémentaires ne concernent que le mode FSR.
struct FsrTargets {
    small: wgpu::TextureView,
    large: wgpu::TextureView,
    easu: wgpu::BindGroup,
    rcas: wgpu::BindGroup,
}

/// Ce qu'écrit la passe de scène. Il en faut un second jeu pour le dehors vu par une fenêtre.
struct Layers {
    water: water::Background,
    depth: wgpu::TextureView,
    scene: wgpu::TextureView,
    surface: wgpu::TextureView,
    pyramid: cull::Slot,
}

/// Une vue par les fenêtres, parmi celles d'une même image.
struct Glance {
    /// Le rectangle de l'écran qu'elle couvre, en pixels.
    scissor: [u32; 4],
    /// Le rang de ses vitres.
    look: usize,
    first: bool,
}

/// De quoi dessiner le dehors depuis une pièce. Alloué à la première fenêtre regardée.
struct Through {
    /// La profondeur des panneaux.
    mask: wgpu::TextureView,
    /// Celle de la scène avant qu'une porte ouverte n'y mette ce qu'on voit derrière elle.
    kept: wgpu::TextureView,
    kept_bind: wgpu::BindGroup,
    layers: Layers,
    /// L'image du dehors, telle que les panneaux la lisent.
    bind: wgpu::BindGroup,
}

impl Through {
    fn new(device: &wgpu::Device, post: &Post, like: &Layers) -> Self {
        let make = |label: &str, format: wgpu::TextureFormat| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: like.water.scene.size(),
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                })
                .create_view(&wgpu::TextureViewDescriptor::default())
        };
        let size = like.water.scene.size();
        let depth = make("Profondeur du dehors", DEPTH_FORMAT);
        let (water, scene, _) = water::Background::new(device, size.width, size.height, &depth, &post.water_layout, &post.rings.create_view(&Default::default()));
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Vue des fenêtres"),
            layout: &post.water_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&depth) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&scene) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&post.rings.create_view(&Default::default())) },
            ],
        });
        let (kept, surface) = (make("Profondeur devant la porte", DEPTH_FORMAT), make("Surfaces du dehors", SURFACE_FORMAT));
        let kept_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Fond de la porte"),
            layout: &post.water_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&kept) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&surface) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&post.rings.create_view(&Default::default())) },
            ],
        });
        Self {
            mask: make("Masque des fenêtres", DEPTH_FORMAT),
            kept,
            kept_bind,
            bind,
            layers: Layers { water, scene, surface, depth, pyramid: Default::default() },
        }
    }
}

impl Targets {
    fn new(device: &wgpu::Device, post: &Post, temporal: &temporal::Temporal, air: &air::Air, dust: &dust::Dust, gatherer: Option<&gather::Gatherer>, scale: Scale, screen_w: u32, screen_h: u32) -> Self {
        let (width, height) = scale.size(screen_w, screen_h);
        let reduced = (width, height) != (screen_w, screen_h);
        if reduced {
            let filter = match scale.upscaler() {
                Upscaler::Plain => "bilinéaire",
                Upscaler::Fsr1 => "FSR 1",
                Upscaler::Fsr3 => "FSR 3",
            };
            println!("[Affichage] Scène {width} × {height}, sortie et interface {screen_w} × {screen_h} ({filter}).");
        }
        let sized = |label: &str, format: wgpu::TextureFormat, width: u32, height: u32| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    // La profondeur se recopie avant qu'une porte ouverte ne la complète.
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
                    view_formats: &[],
                })
                .create_view(&wgpu::TextureViewDescriptor::default())
        };
        let make = |label: &str, format: wgpu::TextureFormat| sized(label, format, width, height);

        let depth = make("Profondeur", DEPTH_FORMAT);
        let (mut water, scene, image) = water::Background::new(device, width, height, &depth, &post.water_layout, &post.rings.create_view(&Default::default()));
        water.watched = temporal.enabled;
        let surface = make("Surfaces", SURFACE_FORMAT);
        let (air_view, air_bind) = air.target(device, width, height, &depth);
        let (dust_view, dust_bind) = dust.target(device, width, height, &depth);
        let occlusion = [make("Occlusion A", AO_FORMAT), make("Occlusion B", AO_FORMAT)];
        let gathered = gatherer.map(|gatherer| gatherer.targets(device, width, height, &depth, &surface));
        let nothing = sized("Sans lumière indirecte", AO_FORMAT, 1, 1);

        // FSR 3 accumule et agrandit d'un coup. Le bloom et le développement travaillent ensuite sur
        // son image, à la taille de l'écran, comme sans réduction.
        let upscaling = scale.upscaler() == Upscaler::Fsr3 && temporal.upscaling;
        let history = temporal.enabled.then(|| {
            let output = upscaling.then_some((screen_w, screen_h));
            temporal::History::new(device, temporal, [&depth, &surface, &scene, &image], &post.sampler, water.scene.size(), output)
        });
        let upscaled = history.as_ref().and_then(|history| history.upscaled.as_ref());
        let image = upscaled.map_or(image, |upscaled| upscaled.output.clone());
        let (reduced, width, height) = if upscaled.is_some() { (false, screen_w, screen_h) } else { (reduced, width, height) };

        // Les étages s'arrêtent avant de devenir dégénérés : sous huit pixels de côté, le motif
        // de treize prises déborde de la texture entière et ne moyenne plus que ses bords. Il en
        // reste toujours un, fût-il au plancher : la passe finale lit le premier étage sans
        // condition, et lui donner l'image elle-même la ferait s'ajouter à sa propre traîne.
        let levels = (0..BLOOM_LEVELS)
            .take_while(|level| (width >> (level + 1)) >= 8 && (height >> (level + 1)) >= 8)
            .count()
            .max(1);
        let bloom: Vec<wgpu::TextureView> = (0..levels)
            .map(|level| {
                let (w, h) = ((width >> (level + 1)).max(8), (height >> (level + 1)).max(8));
                sized(&format!("Bloom {level}"), BLOOM_FORMAT, w, h)
            })
            .collect();

        // `sampled` dit si la disposition finit par un sampler : celles du bloom et du
        // développement filtrent, les autres se contentent de `textureLoad`.
        let group = |label: &str, layout: &wgpu::BindGroupLayout, views: &[&wgpu::TextureView], sampled: bool| {
            let mut entries: Vec<wgpu::BindGroupEntry> = views
                .iter()
                .enumerate()
                .map(|(i, view)| wgpu::BindGroupEntry {
                    binding: i as u32,
                    resource: wgpu::BindingResource::TextureView(view),
                })
                .collect();
            if sampled {
                entries.push(wgpu::BindGroupEntry {
                    binding: views.len() as u32,
                    resource: wgpu::BindingResource::Sampler(&post.sampler),
                });
            }
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some(label),
                layout,
                entries: &entries,
            })
        };
        let bind = |label: &str, layout: &wgpu::BindGroupLayout, views: &[&wgpu::TextureView]| {
            group(label, layout, views, false)
        };

        // Le premier groupe part de l'image entière — c'est le seuil qui la réduit de moitié —,
        // les suivants de chaque étage déjà rempli.
        let bloom_bind: Vec<wgpu::BindGroup> = std::iter::once(&image)
            .chain(bloom.iter())
            .enumerate()
            .map(|(level, view)| {
                group(&format!("Bloom source {level}"), &post.bloom_layout, &[view], true)
            })
            .collect();

        let fsr = (reduced && scale.upscaler() == Upscaler::Fsr1).then(|| {
            let small = make("FSR source", FSR_FORMAT);
            let large = sized("FSR agrandie", FSR_FORMAT, screen_w, screen_h);
            // Seul un redimensionnement peut changer cette grille. La caméra reste
            // indépendante de la taille d'une capture ou d'une vignette de sauvegarde.
            let size = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("Dimensions de sortie FSR"),
                contents: bytemuck::cast_slice(&[screen_w, screen_h, 0, 0]),
                usage: wgpu::BufferUsages::UNIFORM,
            });
            let input = |label, view: &wgpu::TextureView| {
                device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some(label),
                    layout: &post.fsr_layout,
                    entries: &[
                        wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(view) },
                        wgpu::BindGroupEntry { binding: 1, resource: size.as_entire_binding() },
                    ],
                })
            };
            FsrTargets {
                easu: input("FSR source", &small),
                rcas: input("FSR agrandie", &large),
                small,
                large,
            }
        });
        Self {
            reduced,
            fsr,
            history,
            through: Default::default(),
            occlusion_bind: bind("Occlusion", &post.occlusion_layout, &[&depth, &surface]),
            blur_bind: [
                bind("Débruitage X", &post.blur_layout, &[&depth, &surface, &occlusion[0]]),
                bind("Débruitage Y", &post.blur_layout, &[&depth, &surface, &occlusion[1]]),
            ],
            composite_bind: [0, 1].map(|turn| {
                let [light, place] = gathered.as_ref().map_or([&nothing; 2], |gathered| gathered.views(turn));
                bind("Composition", &post.composite_layout, &[&scene, &surface, &occlusion[0], &depth, &air_view, &dust_view, light, place])
            }),
            gathered,
            air: (air_view, air_bind),
            dust: (dust_view, dust_bind),
            tonemap_bind: group("Développement", &post.tonemap_layout, &[&image, &bloom[0]], true),
            bloom_bind,
            layers: Layers { water, depth, scene, surface, pyramid: Default::default() },
            occlusion,
            image,
            bloom,
        }
    }
}

/// Compteurs de la dernière frame, affichés dans le titre de la fenêtre.
#[derive(Debug, Default, Clone, Copy)]
pub struct FrameStats {
    pub draw_calls: u32,
    pub instances_drawn: u32,
    pub instances_total: u32,
    pub triangles: u32,
}

pub struct Renderer {
    instance: wgpu::Instance,
    pub surface: Arc<wgpu::Surface<'static>>,
    pub device: Arc<wgpu::Device>,
    offscreen: offscreen::Progress,
    first_image: Option<(&'static str, std::time::Instant, std::time::Duration)>,
    pub queue: Arc<wgpu::Queue>,
    pub config: wgpu::SurfaceConfiguration,
    pub size: winit::dpi::PhysicalSize<u32>,
    pub adapter_name: String,

    pub textures: TextureManager,
    /// Les modèles et les textures en cours de remplacement.
    quality: quality::Quality,

    // Pipeline de secours : un triangle vert tant qu'aucune géométrie n'est chargée, pour ne
    // jamais laisser un écran vide quand le chargement échoue.
    debug_pipeline: wgpu::RenderPipeline,
    debug_vertex_buffer: wgpu::Buffer,
    debug_num_vertices: u32,

    /// Six variantes : opaque / alpha / additif, x face arrière éliminée / double face.
    pipelines: [wgpu::RenderPipeline; PIPELINE_COUNT],
    highlight: highlight::Highlight,
    water_pipeline: wgpu::RenderPipeline,
    /// Particules douces, alpha puis additives : elles lisent la profondeur du décor, et ne se
    /// dessinent donc que dans la passe reprise après les opaques (voir `water::resume`).
    /// Par mélange, puis à double face ou non : seules les nappes ont un envers.
    particle_pipelines: [wgpu::RenderPipeline; 7],
    water: water::Levels,
    /// La profondeur d'abord, et le tri de ce qu'elle cache. Voir [`cull`].
    cull: cull::Cull,
    /// Le ciel : un seul triangle, aucun sommet à téléverser.
    sky_pipeline: wgpu::RenderPipeline,
    atmosphere_pipeline: wgpu::RenderPipeline,
    pub sky_mode: SkyMode,
    clouds: clouds::Clouds,
    /// Les surfaces montrent leurs creux. Voir [`relief`].
    embossed: bool,
    /// Les nuages et la lune que le plugin lui donne.
    sky_textures: SkyTextures,

    camera: Camera,
    /// État du ciel de la dernière image. Le renderer ne fait pas avancer l'horloge — c'est le
    /// jeu qui la tient — mais il doit garder de quoi redessiner sans qu'on la lui repasse.
    atmosphere: Atmosphere,
    /// Toutes les lumières locales de la zone chargée. Le tri par distance se fait à l'image.
    lights: Vec<SceneLight>,
    /// Temps écoulé depuis le lancement, en secondes : c'est lui qui fait dériver la poussière.
    elapsed: f32,
    rocks: rocks::Field,
    soil: soil::Soil,
    camera_buffer: wgpu::Buffer,
    camera_bind_group: wgpu::BindGroup,

    groups: Vec<DrawGroup>,
    /// Toutes les grappes de la scène, dans l'ordre des lots. Voir [`Reach`].
    reaches: Vec<Reach>,
    /// Où commencent celles de chaque lot, et la fin en dernier.
    first_reach: Vec<u32>,
    /// Compte les pas de simulation, pour les systèmes lointains qui n'en suivent qu'une part.
    beat: usize,
    /// Les lots examinés à la dernière image : les seuls dont les plages ne sont pas vides.
    visited: Vec<Visit>,
    /// Leurs grappes à portée, bout à bout.
    at_reach: Vec<u32>,
    /// La géométrie de tous les lots qui ne se déforment pas.
    meshes: meshes::Meshes,
    ground_patterns: Vec<indices::Pattern<meshes::Piece>>,
    /// Qui allège les modèles pendant la partie. Voir [`coarse`].
    workshop: coarse::Workshop,
    /// Hauteur de l'image rendue, avant agrandissement.
    height_drawn: u32,
    /// Le lieu où se tient le joueur : seuls les lots qui en font partie sont dessinés.
    ///
    /// Les 388 cellules closes du jeu partagent un repère et s'y chevauchent — il ne s'agit donc
    /// pas d'écarter du lointain mais de trancher entre des géométries qui occupent *le même
    /// endroit*. Aucun test de distance ne saurait le faire ; seule l'appartenance le peut.
    here: u16,
    /// Où loge chaque corps rigide : `mobile[corps]` liste ses couples (lot, instance).
    ///
    /// Un corps en occupe autant que son modèle a de sous-maillages — une moto en a huit — parce
    /// que le lot est découpé par matériau et non par objet. Les déplacer ensemble est tout ce
    /// qui empêche un objet de se démonter en tombant.
    mobile: Vec<Vec<(u32, u32)>>,
    /// Où loge chaque emplacement de casting : `cast[emplacement]` est son numéro de lot. Refait
    /// au même endroit que `mobile`, et pour la même raison — le tri renumérote les lots.
    cast: Vec<u32>,
    /// Premier numéro de corps encore libre. Voir [`Renderer::claim_bodies`].
    bodies_claimed: u32,
    /// Numéro de la scène chargée, incrémenté à chaque `clear_scene`. Ce qui garde des
    /// emplacements de casting d'une image à l'autre s'en sert pour savoir s'ils existent encore.
    scene_epoch: u64,
    /// Les emplacements de casting attachés au joueur, par plages.
    followers: Vec<std::ops::Range<u32>>,
    /// Buffer d'instances unique pour toute la scène : le culling y réécrit les instances
    /// visibles de tous les lots en un seul `write_buffer` par frame, au lieu d'un buffer et
    /// d'une écriture par lot.
    instance_buffer: wgpu::Buffer,
    /// Tampon CPU réutilisé entre les frames pour éviter de réallouer à chaque culling.
    visible_scratch: Vec<InstanceRaw>,
    /// Les lots dont la plage correspondante n'est pas vide, pour la caméra
    /// puis les cascades. Ne garder que le numéro, la géométrie peut changer.
    drawn_groups: [Vec<usize>; 1 + shadow::CASCADES],
    /// Le décor fixe ne change pas pendant les pas de simulation.
    animated: Vec<usize>,
    /// Un tampon par cascade, réutilisé d'un lot à l'autre : il permet de ne changer de repère
    /// qu'une fois par instance au lieu d'une fois par cascade. Voir `cull_and_upload_instances`.
    shadow_scratch: [Vec<InstanceRaw>; shadow::CASCADES],
    /// Les instances du lot en cours qui se dessinent allégées, par version.
    slim_scratch: [Vec<InstanceRaw>; coarse::LEVELS],
    slim_shadows: [[Vec<InstanceRaw>; coarse::LEVELS]; shadow::CASCADES],

    /// Les cartes d'ombre, et le cadrage de l'image en cours. `None` quand aucun astre n'est
    /// assez haut pour projeter quoi que ce soit — ou quand les ombres sont éteintes.
    shadows: Shadows,
    shadow_frame: Option<ShadowFrame>,
    /// La carte d'ombre du lointain, tant que ce qu'elle montre vaut encore.
    far_shadow: Option<shadow::Far>,
    /// Finesse demandée, même quand les vitres masquent le dehors.
    requested_shadows: u32,
    /// Les lampes qui portent une ombre, dans une pièce. Voir [`lamps`].
    lamps: lamps::Lamps,
    lamp_shadows: bool,
    /// Le lieu dessiné est sous le ciel : la Mojave, ou un petit monde comme Freeside.
    open_air: bool,
    /// La lumière que le décor se renvoie. Voir [`bounce`].
    bounce: bounce::Bounce,
    /// Celle du lieu qu'on voit par une porte ouverte.
    bounce_beyond: bounce::Bounce,
    /// Les rayons de soleil. Voir [`air`].
    air: air::Air,
    /// La poussière en volume. Voir [`dust`].
    dust: dust::Dust,

    /// Les passes d'après-rendu, et les cibles hors écran qu'elles s'échangent.
    post: Post,
    temporal: temporal::Temporal,
    /// Choix du joueur avant que FSR 3 n'impose son propre anticrénelage.
    requested_smoothing: bool,
    /// Les cibles d'une suite de captures, qui doivent partager leur historique.
    reel: Option<Targets>,
    // Attendre la première scène. Le profil est lu après la création de la
    // fenêtre et les modes hors écran possèdent déjà leurs propres cibles.
    targets: std::cell::OnceCell<Targets>,
    scale: Scale,
    /// Force de l'occlusion ambiante, en exposant : 0 l'éteint (et court-circuite ses passes),
    /// 1 laisse le résultat physique, au-delà on creuse. Voir `set_ambient_occlusion`.
    ao_strength: f32,
    /// Afficher l'occlusion seule au lieu de l'image.
    ao_debug: bool,
    /// Correction de luminosité, en multiple de l'exposition que la météo commande. Au-dessus
    /// de 1 l'image s'éclaircit, en dessous elle s'assombrit ; 1 laisse décider l'heure.
    exposure_bias: f32,
    /// L'œil qui s'habitue à la lumière, par-dessus cette exposition. Voir [`adaptation`].
    adaptation: adaptation::Adaptation,
    /// Les effets d'image des scripts, à cet instant.
    grade: crate::formats::esm::image::Grade,
    windows: windows::Windows,
    /// Ce qu'on voit par les fenêtres d'ici. `None` dans une pièce aveugle, et dans une rue dont
    /// aucune maison n'est assez proche.
    outlook: Option<windows::Outlook>,
    /// Ce que montre une porte ouverte : un seul passage, qui s'ajoute à ceux des vitres si elles donnent
    /// sur le même lieu, et passe devant elles sinon.
    passage: Option<windows::Outlook>,
    /// La part de son battant qu'éclaire déjà l'autre lieu.
    swung: f32,
    /// La lumière que cette porte et les vitres laissent passer. Voir [`spill`].
    spill_door: Vec<spill::Spill>,
    spill_windows: Vec<spill::Spill>,
    /// La caméra portée de l'autre côté pour cette image, si une fenêtre est à l'écran.
    beyond: Vec<windows::View>,
    /// Force du bloom : ce qu'on ajoute de la traîne à l'image. `0` court-circuite sa pyramide.
    bloom: f32,
    /// Multiplicateur du vent que la météo commande. `0` fige la végétation, ce qui rend deux
    /// captures comparables au pixel près.
    wind_scale: f32,
    /// Bascule de comparaison à chaud, sans rechargement des matériaux.
    /// Voit-on à travers les vitres ? Sinon elles gardent ce que le jeu y a peint.
    see_through: bool,
    /// La mémoire de la carte graphique, en octets.
    pub video_memory: u64,
    /// Ce qui en est pris, sans les textures proches.
    lasting: u64,
    /// Ce que le joueur accorde aux textures, tant que le reste de la carte le permet.
    texture_share: u64,
    /// Dernier relevé de la mémoire, et combien de suite ont trouvé le décor trop grand.
    weighed: Option<(std::time::Instant, u32)>,
    /// L'étalonnage du lieu s'applique-t-il ? Voir [`Atmosphere::look`].
    tinted: bool,
    /// Les animations améliorées : voir [`crate::game::poise`].
    pub(crate) lively: bool,
    pub(crate) tuning: crate::game::poise::Tuning,
    /// L'ampleur de ce que sent l'arme en vue subjective : voir [`crate::game::handling`].
    pub(crate) carry: f32,
    lawn: world::grass::Lawn,
    trail: world::grass::Trail,
    pub(crate) normal_maps: bool,
    pub(crate) reflections: bool,
    /// Réponse propre à chaque matière (voir [`materials`]).
    pub(crate) materials: bool,
    /// La scène que les rayons traversent, et leur lumière indirecte.
    tracer: trace::Tracer,
    gatherer: Option<gather::Gatherer>,
    pub(crate) eyes: eyes::Eyes,
    pub(crate) skin_quality: u8,
    pub(crate) preview_blood: Option<u8>,
    pub(crate) player_skin: skin::Complexion,

    /// Le calque 2D, dessiné par-dessus la scène.
    interface: Arc<UiRenderer>,
    effects: effects::Effects,
    ripples: ripples::Ripples,
    /// Polices et images de l'interface. `None` tant que le VFS n'est pas monté — le renderer
    /// s'initialise avant lui, et doit pouvoir dessiner une image sans interface.
    interface_assets: Option<UiAssets>,
    /// Les images que le moteur réécrit lui-même, par nom : la vidéo en cours.
    streamed: HashMap<String, (wgpu::Texture, [u32; 2])>,

    pub stats: FrameStats,
    /// Désactive le culling (touche C) : pratique pour vérifier que rien ne disparaît à tort.
    pub culling_enabled: bool,
}

/// La pile du fil de chargement : celle d'un fil ordinaire ne suffit pas aux squelettes profonds.
pub const LOADING_STACK: usize = 8 * 1024 * 1024;

/// L'écran d'attente, détaché du renderer : la surface, et les sommets de la dernière interface.
pub struct LoadingScreen {
    pub lost: bool,
    surface: Arc<wgpu::Surface<'static>>,
    device: Arc<wgpu::Device>,
    queue: Arc<wgpu::Queue>,
    config: wgpu::SurfaceConfiguration,
    ui: Arc<UiRenderer>,
    pub start: std::time::Instant,
    pub frames: u32,
}

/// La fenêtre peut être momentanément masquée sans que le périphérique soit perdu.
#[derive(Debug)]
pub enum FrameError {
    Unavailable,
    Outdated,
    Lost,
    Validation,
}

fn acquire(surface: &wgpu::Surface<'_>) -> Result<(wgpu::SurfaceTexture, bool), FrameError> {
    use wgpu::CurrentSurfaceTexture as Frame;
    match surface.get_current_texture() {
        Frame::Success(frame) => Ok((frame, false)),
        Frame::Suboptimal(frame) => Ok((frame, true)),
        Frame::Timeout | Frame::Occluded => Err(FrameError::Unavailable),
        Frame::Outdated => Err(FrameError::Outdated),
        Frame::Lost => Err(FrameError::Lost),
        Frame::Validation => Err(FrameError::Validation),
    }
}

impl LoadingScreen {
    pub fn present(&mut self) {
        if self.lost {
            return;
        }
        self.ui.animate(&self.queue, self.start.elapsed().as_secs_f32());
        match Renderer::present_ui(&self.surface, &self.device, &self.queue, &self.ui) {
            Ok(_) => self.frames += 1,
            Err(FrameError::Outdated) => {
                self.surface.configure(&self.device, &self.config);
            }
            Err(FrameError::Lost) => self.lost = true,
            Err(_) => {}
        }
    }

    pub fn resize(&mut self, size: winit::dpi::PhysicalSize<u32>) {
        if self.lost || size.width == 0 || size.height == 0 {
            return;
        }
        (self.config.width, self.config.height) = (size.width, size.height);
        self.surface.configure(&self.device, &self.config);
    }
}

/// La carte graphique, le temps d'un test. Une seule à la fois, comme dans le jeu.
#[cfg(test)]
pub(crate) struct Gpu {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    _turn: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl Gpu {
    /// Attend son tour. `None` sans carte.
    pub fn take() -> Option<Gpu> {
        Self::with(|_| wgpu::Features::empty())
    }

    /// La même, avec ce que `features` demande à la carte.
    pub fn with(features: impl FnOnce(&wgpu::Adapter) -> wgpu::Features) -> Option<Gpu> {
        static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
        // Chercher la carte ouvre et referme aussi le pilote DX12. Refait à chaque test, cela le
        // déchargeait sous ses propres fils, et il plantait. On la cherche donc une fois, dans Vulkan
        // d'abord, comme le jeu.
        static CARD: std::sync::LazyLock<Option<wgpu::Adapter>> = std::sync::LazyLock::new(|| {
            [wgpu::Backends::VULKAN, wgpu::Backends::all()].into_iter().find_map(|backends| {
                let mut options = wgpu::InstanceDescriptor::new_without_display_handle();
                options.backends = backends;
                pollster::block_on(wgpu::Instance::new(options).request_adapter(&Default::default())).ok()
            })
        });
        let turn = TURN.lock().unwrap_or_else(|failed| failed.into_inner());
        let adapter = CARD.as_ref()?;
        let features = features(adapter);
        let limits = if features.is_empty() { wgpu::Limits::default() } else { adapter.limits() };
        let wanted = wgpu::DeviceDescriptor { required_features: features, required_limits: limits, ..Default::default() };
        let (device, queue) = pollster::block_on(adapter.request_device(&wanted)).ok()?;
        Some(Gpu { device, queue, _turn: turn })
    }
}

// Dériver les exigences du périphérique réellement utilisé. Ne pas transmettre les
// limites ou les formats de l'adaptateur préféré à un éventuel second pilote.
async fn open_device(adapter: &wgpu::Adapter) -> Result<(wgpu::Device, wgpu::Queue), wgpu::RequestDeviceError> {
    let mut features = adapter.features() & wgpu::Features::TEXTURE_COMPRESSION_BC;
    if adapter.get_downlevel_capabilities().flags.contains(wgpu::DownlevelFlags::INDIRECT_EXECUTION) {
        features |= cull::FEATURES & adapter.features();
    }
    features |= fsr3::features(adapter);
    let open = |features, experimental_features| {
        adapter.request_device(&wgpu::DeviceDescriptor {
            required_features: features,
            required_limits: adapter.limits(),
            label: Some("Périphérique REngine"),
            experimental_features,
            ..Default::default()
        })
    };
    let rays = trace::features(adapter);
    if !rays.is_empty() {
        // SAFETY : wgpu dit ses rayons « expérimentaux » et demande qu'on l'accepte. Ce
        // que le moteur en fait passe par sa validation habituelle ; rien n'y touche tant que les
        // options sont éteintes.
        match open(features | rays, unsafe { wgpu::ExperimentalFeatures::enabled() }).await {
            Ok(opened) => return Ok(opened),
            Err(error) => eprintln!("[Rendu] {rays:?} refusé par le pilote ({error}) : on s'en passe."),
        }
    }
    open(features, wgpu::ExperimentalFeatures::disabled()).await
}

async fn open_adapter(
    instance: &wgpu::Instance,
    surface: &wgpu::Surface<'_>,
    preferred: wgpu::Adapter,
) -> (wgpu::Adapter, wgpu::Device, wgpu::Queue) {
    let error = match open_device(&preferred).await {
        Ok((device, queue)) => return (preferred, device, queue),
        Err(error) => error,
    };
    // Sous Windows un pilote DX12 peut annoncer la surface puis échouer à la
    // création du périphérique (par exemple sous Wine). Garder la validation
    // de wgpu et essayer l'autre API uniquement après un tel échec.
    let info = preferred.get_info();
    if cfg!(target_os = "windows") {
        let other = match info.backend {
            wgpu::Backend::Dx12 => wgpu::Backends::VULKAN,
            wgpu::Backend::Vulkan => wgpu::Backends::DX12,
            _ => wgpu::Backends::empty(),
        };
        let mut candidates = instance.enumerate_adapters(other).await;
        candidates.retain(|a| a.is_surface_supported(surface));
        candidates.sort_by_key(|a| match a.get_info().device_type {
            wgpu::DeviceType::DiscreteGpu => 0,
            wgpu::DeviceType::IntegratedGpu => 1,
            wgpu::DeviceType::Cpu => 3,
            _ => 2,
        });
        for adapter in candidates {
            let alt = adapter.get_info();
            eprintln!("[Rendu] Échec de {:?} ({error}), essai de {} ({:?}).", info.backend, alt.name, alt.backend);
            match open_device(&adapter).await {
                Ok((device, queue)) => return (adapter, device, queue),
                Err(e) => eprintln!("[Rendu] Échec de {:?} sur {} : {e}", alt.backend, alt.name),
            }
        }
    }
    panic!("initialisation du périphérique GPU impossible sur {} ({:?}) : {error}", info.name, info.backend)
}

/// Entre deux relevés de la mémoire vidéo, et combien de suite doivent trouver le décor trop grand.
const WEIGHING: std::time::Duration = std::time::Duration::from_millis(250);
const CONVINCED: u32 = 8;

/// Ce que les textures peuvent occuper, d'après ce que le reste du jeu occupe déjà.
///
/// Un quart de la carte reste libre : pour le bureau et les autres programmes, et pour les blocs du
/// pilote, qui réservent jusqu'à un cinquième de plus que ce qu'on y range (2 432 Mio pour 2 026).
fn texture_room(card: u64, used: u64, textures: u64, share: u64) -> u64 {
    let others = used.saturating_sub(textures);
    (card / 4 * 3).saturating_sub(others).min(share).max(card / 16)
}

/// La mémoire propre de la carte. wgpu ne la donne pas : on la lit dans Vulkan, l'API retenue presque
/// partout. Ailleurs, on compte sur quatre gigaoctets, ce qu'ont les cartes modestes.
fn video_memory(adapter: &wgpu::Adapter) -> u64 {
    const UNKNOWN: u64 = 4 << 30;
    const ON_THE_CARD: u32 = 1;
    // SAFETY : la carte est ouverte, et cette lecture n'y change rien.
    let heaps = unsafe {
        adapter.as_hal::<wgpu::hal::api::Vulkan>().map(|card| {
            let instance = card.shared_instance().raw_instance();
            instance.get_physical_device_memory_properties(card.raw_physical_device())
        })
    };
    heaps.map_or(UNKNOWN, |all| {
        let heaps = &all.memory_heaps[..all.memory_heap_count as usize];
        heaps.iter().filter(|heap| heap.flags.as_raw() & ON_THE_CARD != 0).map(|heap| heap.size).max().unwrap_or(UNKNOWN)
    })
}

impl Renderer {
    pub async fn new(window: Arc<Window>) -> Self {
        let size = window.inner_size();

        let mut options = wgpu::InstanceDescriptor::new_with_display_handle(Box::new(window.clone()));
        options.backends = wgpu::Backends::PRIMARY; // Vulkan / DX12 sur Windows
        let instance = wgpu::Instance::new(options);

        let surface = instance.create_surface(window).expect("création de la surface impossible");

        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: Some(&surface),
                force_fallback_adapter: false,
                apply_limit_buckets: false,
            })
            .await
            .expect("aucun adaptateur graphique compatible");

        let (adapter, device, queue) = open_adapter(&instance, &surface, adapter).await;
        let supports_bc = device.features().contains(wgpu::Features::TEXTURE_COMPRESSION_BC);
        let info = adapter.get_info();
        let adapter_name = info.name.clone();
        println!("[GPU] {} ({:?}, {:?})", info.name, info.backend, info.device_type);
        if !supports_bc {
            println!("[GPU] Compression BC indisponible : les textures seront décompressées en RGBA8.");
        }

        let surface_caps = surface.get_capabilities(&adapter);
        let surface_format = surface_caps
            .formats
            .iter()
            .copied()
            .find(|f| f.is_srgb())
            .unwrap_or(surface_caps.formats[0]);

        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: surface_format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: wgpu::PresentMode::AutoVsync,
            alpha_mode: surface_caps.alpha_modes[0],
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&device, &config);

        let mut textures = TextureManager::new(&device, &queue, supports_bc, 16);
        let sky_textures = SkyTextures::empty(&device, &queue, &mut textures);

        // --- Caméra ---
        let camera_bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Camera Bind Group Layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }, wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    multisampled: false,
                    view_dimension: wgpu::TextureViewDimension::D2,
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                },
                count: None,
            }, rocks::binding(2, false), rocks::binding(3, true), bounce::Bounce::layout(4), rocks::binding(5, false), bounce::Bounce::layout(6), rocks::binding(7, true), wgpu::BindGroupLayoutEntry {
                binding: 8,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            }, wgpu::BindGroupLayoutEntry {
                binding: 9,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    multisampled: false,
                    view_dimension: wgpu::TextureViewDimension::D2Array,
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                },
                count: None,
            }, soil::layout(10, wgpu::BindingType::Texture {
                multisampled: false,
                view_dimension: wgpu::TextureViewDimension::D2,
                sample_type: wgpu::TextureSampleType::Float { filterable: false },
            }), soil::layout(11, wgpu::BindingType::Texture {
                multisampled: false,
                view_dimension: wgpu::TextureViewDimension::D2Array,
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
            }), soil::layout(12, wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering))],
        });
        let rocks = rocks::Field::new(&device);
        let soil = soil::Soil::new(&device, &mut textures.fills);
        let (bounce, bounce_beyond) = (bounce::Bounce::new(&device), bounce::Bounce::new(&device));
        let skin_lut = skin::lookup(&device, &queue);
        let noise = dust::Dust::blank_noise(&device);
        let clouds = clouds::Clouds::new(&device);
        let noise_view = noise.create_view(&wgpu::TextureViewDescriptor::default());

        let aspect = config.width as f32 / config.height as f32;
        let camera = Camera::spawn([0.0, 0.0, 0.0], aspect, 1000.0);
        let atmosphere = Atmosphere::default();

        let mut frame_uniform = FrameUniform::new();
        frame_uniform.update_camera(&camera, 0.0);
        frame_uniform.update_sky(&atmosphere);
        let camera_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Frame Buffer"),
            contents: bytemuck::cast_slice(&[frame_uniform]),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let frame_bind = |buffer: &wgpu::Buffer, bounce: &bounce::Bounce| device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Camera Bind Group"),
            layout: &camera_bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: buffer.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&skin_lut) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&rocks.height_view) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&rocks.contact_view) },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(&bounce.view) },
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&bounce.panes_view) },
                wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::TextureView(&noise_view) },
                wgpu::BindGroupEntry { binding: 7, resource: wgpu::BindingResource::TextureView(&clouds.shadow_view) },
                wgpu::BindGroupEntry { binding: 8, resource: wgpu::BindingResource::Sampler(&clouds.sampler) },
                wgpu::BindGroupEntry { binding: 9, resource: wgpu::BindingResource::TextureView(&clouds.map_view) },
                wgpu::BindGroupEntry { binding: 10, resource: wgpu::BindingResource::TextureView(&soil.window_view) },
                wgpu::BindGroupEntry { binding: 11, resource: wgpu::BindingResource::TextureView(&soil.grains_view) },
                wgpu::BindGroupEntry { binding: 12, resource: wgpu::BindingResource::Sampler(&soil.sampler) },
            ],
        });

        let camera_bind_group = frame_bind(&camera_buffer, &bounce);

        // --- Pipelines ---
        let debug_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Shader debug"),
            source: wgpu::ShaderSource::Wgsl(shaders::DEBUG_SHADER.into()),
        });
        let debug_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Debug Pipeline Layout"),
            bind_group_layouts: &[],
            immediate_size: 0,
        });
        let debug_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Debug Pipeline"),
            layout: Some(&debug_layout),
            vertex: wgpu::VertexState {
                module: &debug_shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[Some(shaders::DebugVertex::desc())],
            },
            fragment: Some(wgpu::FragmentState {
                module: &debug_shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &scene_targets(wgpu::BlendState::REPLACE, true),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: Some(depth_state(true)),
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let debug_vertex_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Debug Vertex Buffer"),
            contents: bytemuck::cast_slice(shaders::TRIANGLE_VERTICES),
            usage: wgpu::BufferUsages::VERTEX,
        });

        // Les ombres avant les modèles : leur disposition de lecture est le troisième groupe du
        // pipeline des modèles, et il faut donc qu'elle existe déjà.
        let shadows = Shadows::new(&device, &textures.layout, SHADOW_RESOLUTION);

        let model_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Shader modèle"),
            source: wgpu::ShaderSource::Wgsl(shaders::model_shader().into()),
        });
        let model_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Model Pipeline Layout"),
            bind_group_layouts: &[Some(&camera_bind_group_layout), Some(&textures.layout), Some(&shadows.read_layout)],
            immediate_size: 0,
        });

        let highlight = highlight::Highlight::new(&device, &model_shader, &camera_bind_group_layout);
        let pipelines = std::array::from_fn(|i| {
            let blend = [BlendMode::Opaque, BlendMode::Alpha, BlendMode::Additive][i % 3];
            let two_sided = (i / 3) % 2 == 1;
            let writes_depth = i >= 6;
            make_model_pipeline(&device, &model_layout, &model_shader, blend, two_sided, writes_depth, false)
        });

        // --- Ciel ---
        // Ni sommets ni instances : rien qu'un triangle plein écran, les uniformes de l'image, et
        // les textures que le plugin donne à la météo.
        let sky_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Shader ciel"),
            source: wgpu::ShaderSource::Wgsl(sky::shader().into()),
        });
        let sky_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Sky Pipeline Layout"),
            bind_group_layouts: &[Some(&camera_bind_group_layout), Some(&sky_textures.layout)],
            immediate_size: 0,
        });
        let make_sky = |entry_point, compare| device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Sky Pipeline"),
            layout: Some(&sky_layout),
            vertex: wgpu::VertexState { module: &sky_shader, entry_point: Some("vs_main"), compilation_options: Default::default(), buffers: &[] },
            fragment: Some(wgpu::FragmentState {
                module: &sky_shader,
                entry_point: Some(entry_point),
                compilation_options: Default::default(),
                targets: &scene_targets(wgpu::BlendState::REPLACE, true),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                // Le ciel remplit le fond sans jamais rien masquer : il est dessiné en premier,
                // n'écrit pas la profondeur, et laisse donc toute la scène passer devant lui.
                depth_write_enabled: Some(false),
                depth_compare: Some(compare),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let sky_pipeline = make_sky("fs_main", wgpu::CompareFunction::Always);
        let atmosphere_pipeline = make_sky("fs_atmosphere", wgpu::CompareFunction::Always);
        let cull = cull::Cull::new(
            &device,
            &camera_bind_group_layout,
            &textures.layout,
            &model_layout,
            &model_shader,
            &camera_buffer,
            ["fs_main", "fs_atmosphere"].map(|entry_point| make_sky(entry_point, wgpu::CompareFunction::LessEqual)),
        );

        // Lier un tampon valide même pour un premier dessin sans instance.
        // Il grandira avec ce que la caméra et les cascades voient réellement.
        let instance_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Instance Buffer"),
            size: std::mem::size_of::<InstanceRaw>() as u64,
            usage: cull::INSTANCES | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let post = Post::new(&device, &camera_bind_group_layout, config.format);
        let air = air::Air::new(&device, &camera_bind_group_layout, &shadows.read_layout);
        let dust = dust::Dust::new(&device, &camera_bind_group_layout, &shadows.read_layout, noise);

        let water_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Eau"),
            bind_group_layouts: &[Some(&camera_bind_group_layout), Some(&textures.layout), Some(&shadows.read_layout), Some(&post.water_layout)],
            immediate_size: 0,
        });
        let water_pipeline = make_model_pipeline(&device, &water_layout, &model_shader, BlendMode::Opaque, true, false, true);
        let particle_pipelines = [
            ("fs_particle", BlendMode::Alpha, true),
            ("fs_particle", BlendMode::Additive, true),
            ("fs_particle", BlendMode::Alpha, false),
            ("fs_particle", BlendMode::Additive, false),
            ("fs_puff", BlendMode::Alpha, true),
            ("fs_flame", BlendMode::Additive, true),
            ("fs_plume", BlendMode::Alpha, true),
        ]
        .map(|(entry, blend, two_sided)| make_particle_pipeline(&device, &water_layout, &model_shader, entry, blend, two_sided));
        let windows = windows::Windows::new(&device, &model_shader, &camera_bind_group_layout, &model_layout, &water_layout, &post.water_layout, |buffer| frame_bind(buffer, &bounce_beyond));
        let interface = UiRenderer::new(&device, config.format, &textures);
        let effects = effects::Effects::new(&device, &camera_bind_group_layout);
        let ripples = ripples::Ripples::new(post.rings.clone());
        let tracer = trace::Tracer::new([&camera_bind_group_layout, &textures.layout, &shadows.read_layout, &post.water_layout]);
        let more = trace::readable(&device);
        let temporal = temporal::Temporal::new(&device, &camera_bind_group_layout);
        let adaptation = adaptation::Adaptation::new(&device);

        Self {
            instance,
            surface: Arc::new(surface),
            offscreen: offscreen::Progress::track(&device),
            first_image: None,
            device: Arc::new(device),
            queue: Arc::new(queue),
            config,
            size,
            adapter_name,
            textures,
            interface: Arc::new(interface),
            effects,
            ripples,
            interface_assets: None,
            streamed: HashMap::new(),
            debug_pipeline,
            debug_vertex_buffer,
            debug_num_vertices: shaders::TRIANGLE_VERTICES.len() as u32,
            pipelines,
            highlight,
            water_pipeline,
            particle_pipelines,
            water: water::Levels::default(),
            sky_pipeline,
            cull,
            atmosphere_pipeline,
            sky_mode: SkyMode::default(),
            clouds,
            embossed: true,
            sky_textures,
            camera,
            atmosphere,
            lights: Vec::new(),
            elapsed: 0.0,
            rocks,
            soil,
            camera_buffer,
            camera_bind_group,
            groups: Vec::new(),
            reaches: Vec::new(),
            first_reach: Vec::new(),
            visited: Vec::new(),
            at_reach: Vec::new(),
            beat: 0,
            meshes: meshes::Meshes::new(more),
            ground_patterns: Vec::new(),
            workshop: Default::default(),
            height_drawn: 0,
            here: 0,
            mobile: Vec::new(),
            cast: Vec::new(),
            quality: Default::default(),
            tracer,
            gatherer: None,
            scene_epoch: 0,
            followers: Vec::new(),
            bodies_claimed: 0,
            instance_buffer,
            visible_scratch: Vec::new(),
            drawn_groups: std::array::from_fn(|_| Vec::new()),
            animated: Vec::new(),
            shadow_scratch: std::array::from_fn(|_| Vec::new()),
            slim_scratch: Default::default(),
            slim_shadows: Default::default(),
            shadows,
            shadow_frame: None,
            far_shadow: None,
            requested_shadows: SHADOW_RESOLUTION,
            lamps: Default::default(),
            lamp_shadows: true,
            open_air: true,
            air,
            dust,
            bounce,
            bounce_beyond,
            post,
            requested_smoothing: temporal.enabled,
            temporal,
            reel: None,
            targets: Default::default(),
            scale: Scale::default(),
            ao_strength: 1.0,
            ao_debug: false,
            exposure_bias: 1.0,
            adaptation,
            grade: Default::default(),
            windows,
            outlook: None,
            passage: None,
            swung: 0.0,
            spill_door: Vec::new(),
            spill_windows: Vec::new(),
            beyond: Vec::new(),
            bloom: 1.0,
            wind_scale: 1.0,
            see_through: false,
            video_memory: video_memory(&adapter),
            lasting: 0,
            texture_share: u64::MAX,
            weighed: None,
            tinted: false,
            lively: true,
            tuning: Default::default(),
            carry: 1.0,
            lawn: Default::default(),
            trail: Default::default(),
            normal_maps: true,
            reflections: true,
            materials: true,
            eyes: eyes::Eyes::default(),
            skin_quality: 2,
            preview_blood: None,
            player_skin: skin::Complexion::healthy(),
            stats: FrameStats::default(),
            culling_enabled: true,
        }
    }

    // --- Interface --------------------------------------------------------------------------

    /// Charge les nuages de la météo et les phases de la lune. À appeler une fois la zone lue.
    pub fn load_sky(&mut self, vfs: &VirtualFileSystem, sky: &crate::game::sky::Sky) {
        self.sky_textures.load(
            &self.device,
            &self.queue,
            &mut self.textures,
            vfs,
            &sky.cloud_textures(),
            sky.moon_phase(),
        );
    }

    /// Charge les polices et prépare le calque 2D. À appeler une fois le VFS monté.
    pub fn load_interface(&mut self, vfs: Arc<VirtualFileSystem>, settings: &Ini) {
        self.textures.source = Some(vfs.clone());
        self.interface_assets =
            Some(UiAssets::load(vfs, settings, &self.device, &self.queue, &mut self.textures));
    }

    /// Écrit une image RGBA que l'interface désignera sous `key`, la créant à sa première venue
    /// ou quand sa taille change. C'est ainsi qu'une vidéo s'affiche : une image d'interface
    /// comme une autre, dont le contenu change à chaque trame.
    pub fn set_streamed_image(&mut self, key: &str, rgba: &[u8], width: u32, height: u32) {
        if rgba.len() < (width * height * 4) as usize || width == 0 || height == 0 {
            return;
        }
        let fresh = self.streamed.get(key).is_none_or(|(_, size)| *size != [width, height]);
        if fresh {
            let (texture, bind_group) = self.textures.streamed(&self.device, key, width, height);
            if let Some(assets) = self.interface_assets.as_mut() {
                assets.set_image(key, bind_group);
            }
            self.streamed.insert(key.to_string(), (texture, [width, height]));
        }
        let (texture, _) = &self.streamed[key];
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &rgba[..(width * height * 4) as usize],
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(width * 4), rows_per_image: Some(height) },
            wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        );
    }

    /// Oublie une image produite par le moteur : la vidéo est finie, sa mémoire repart.
    pub fn drop_streamed_image(&mut self, key: &str) {
        self.streamed.remove(key);
    }

    /// Une image RGBA à poser sur une pièce du casting, hors du cache des textures.
    pub fn picture(&self, label: &str, width: u32, height: u32, pixels: &[u8]) -> Arc<wgpu::BindGroup> {
        let (texture, group) = self.textures.streamed(&self.device, label, width, height);
        self.queue.write_texture(
            texture.as_image_copy(),
            pixels,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(width * 4), rows_per_image: Some(height) },
            wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        );
        group
    }

    /// Remplace le contenu du calque 2D pour les images à venir.
    ///
    /// Séparé du rendu : une liste préparée sert aussi bien à l'image affichée qu'à une capture,
    /// et un menu qui ne bouge pas n'a pas à être reconstruit deux fois.
    pub fn set_interface(&mut self, list: &DrawList) {
        let Some(assets) = self.interface_assets.as_mut() else { return };
        let screen = (self.config.width, self.config.height);
        // La liste reste immuable tant que le chargement la présente.
        if let Some(ui) = Arc::get_mut(&mut self.interface) {
            ui.prepare(list, assets, &mut self.textures, &self.device, &self.queue, screen);
        }
    }

    // --- Caméra -----------------------------------------------------------------------------

    pub fn camera(&self) -> &Camera {
        &self.camera
    }

    /// Règle l'occlusion ambiante : sa force en exposant, et l'affichage de contrôle.
    ///
    /// L'uniforme est réécrit tout de suite plutôt qu'à la prochaine image : la console met le
    /// monde en pause, et rien ne le réécrirait tant qu'elle est ouverte — le réglage ne
    /// prendrait effet qu'une fois la console refermée, ce qui est exactement le moment où on
    /// ne peut plus le comparer.
    pub fn set_ambient_occlusion(&mut self, strength: f32, debug: bool) {
        self.ao_strength = strength.max(0.0);
        self.ao_debug = debug;
        self.write_camera_uniform();
    }

    pub fn ambient_occlusion(&self) -> (f32, bool) {
        (self.ao_strength, self.ao_debug)
    }

    /// Règle la luminosité et le bloom. `bias` multiplie l'exposition de l'heure, `bloom` dose
    /// la traîne des sources vives — `0` éteint sa pyramide de passes.
    pub fn set_tonemap(&mut self, bias: f32, bloom: f32) {
        self.exposure_bias = bias.max(0.0);
        self.bloom = bloom.max(0.0);
        self.write_camera_uniform();
    }

    /// Ce que les effets d'image des scripts font à l'image. Le reste de l'interface n'en sait rien :
    /// elle se dessine après, et reste nette.
    pub fn set_grade(&mut self, grade: crate::formats::esm::image::Grade) {
        if self.grade != grade {
            self.grade = grade;
            self.write_camera_uniform();
        }
    }

    pub fn tonemap(&self) -> (f32, f32) {
        (self.exposure_bias, self.bloom)
    }

    /// De combien multiplier la scène avant de la développer.
    ///
    /// Elle ne se mesure pas sur l'image mais se **déduit du ciel**, qui est déjà connu heure par
    /// heure. Une mesure sur l'image serait une boucle : elle réagirait à ce qu'on regarde, si
    /// bien que balayer l'horizon ferait respirer toute la scène, et un mur sombre qui remplit
    /// l'écran l'éclaircirait jusqu'à révéler ce que l'obscurité devait cacher. Le ciel, lui, ne
    /// dépend pas de l'orientation de la caméra : l'exposition est parfaitement stable, et deux
    /// captures prises au même instant sont comparables.
    ///
    /// La lumière dépend de la hauteur des astres et de la phase de lune.
    /// Les lampes d'un intérieur gardent leur réglage propre.
    ///
    /// C'est la base. Qui le demande y ajoute une correction mesurée, bornée et lente, qui évite ces
    /// défauts : voir [`adaptation`].
    fn exposure(&self, sky: &Atmosphere, light: night::Lighting) -> f32 {
        light.exposure(sky) * self.exposure_bias
    }

    /// Règle la finesse des ombres portées : le côté d'une cascade en texels, `0` les éteint.
    ///
    /// Recrée les cartes, ce qui n'est pas gratuit — cinquante mégaoctets de mémoire vidéo en
    /// 2048 — mais reste un réglage qu'on veut pouvoir comparer en jeu.
    pub(crate) fn set_sun_shadows(&mut self, side: u32) {
        self.requested_shadows = side;
        self.refresh_sun_shadows();
    }

    /// Une porte ou une vitre change la visibilité du soleil, pas la finesse choisie.
    pub(crate) fn refresh_sun_shadows(&mut self) {
        let doorway = self.outlook.as_ref().is_some_and(|outlook| outlook.looks.iter().any(|look| look.door.is_some()));
        let outside = self.open_air || ((self.see_through || doorway) && self.shown() == Some(0));
        let resolution = if outside { self.requested_shadows } else { 0 };
        if resolution.clamp(1, 8192) == self.shadows.resolution {
            return;
        }
        self.shadows.allocate(&self.device, resolution);
        self.far_shadow = None;
        // Éteintes, les cartes gardent la dernière image dessinée : on efface le cadrage pour que
        // le shader d'éclairage cesse tout de suite de les lire.
        if !self.shadows.enabled() {
            self.shadow_frame = None;
        }
        self.write_camera_uniform();
    }

    /// Côté d'une cascade en texels, ou `0` si les ombres sont éteintes.
    pub fn shadows(&self) -> u32 {
        match self.shadows.enabled() {
            true => self.shadows.resolution,
            false => 0,
        }
    }

    pub fn rotate_camera(&mut self, dx: f32, dy: f32) {
        self.camera.look_from_mouse(dx, dy);
    }

    /// La molette règle la vitesse de déplacement : l'échelle d'une carte Fallout NV n'a rien
    /// d'intuitif au premier lancement, pouvoir accélérer d'un cran aide beaucoup.
    pub fn adjust_move_speed(&mut self, scroll: f32) {
        self.camera.move_speed = (self.camera.move_speed * (1.0 + scroll * 0.15)).clamp(10.0, 200_000.0);
    }

    pub fn move_camera(&mut self, forward: f32, right: f32, up: f32, dt: f32, boost: bool) {
        if forward == 0.0 && right == 0.0 && up == 0.0 {
            return;
        }
        let speed = self.camera.move_speed * if boost { 6.0 } else { 1.0 };
        self.camera.move_by(forward * speed * dt, right * speed * dt, up * speed * dt);
    }

    /// Déplace la caméra sans toucher à son orientation.
    ///
    /// C'est ce que fait le mode première personne : le regard appartient à la souris, la
    /// position au personnage.
    pub fn set_camera_position(&mut self, position: [f32; 3]) {
        self.camera.position = position;
    }

    /// Cadre la caméra sur une sphère englobante (mode démo, un seul modèle).
    pub fn frame_camera(&mut self, center: [f32; 3], radius: f32) {
        let aspect = self.config.width as f32 / self.config.height as f32;
        self.camera = Camera::framing(center, radius, aspect);
    }

    /// Place la caméra à une position et une orientation précises (option `--camera`).
    /// Pratique pour reproduire exactement le même point de vue d'une exécution à l'autre et
    /// comparer deux captures.
    pub fn set_camera_pose(&mut self, position: [f32; 3], yaw_degrees: f32, pitch_degrees: f32) {
        self.camera.position = position;
        self.camera.up = [0.0, 0.0, 1.0];
        self.camera.yaw = yaw_degrees.to_radians();
        self.camera.pitch = pitch_degrees.to_radians().clamp(
            -std::f32::consts::FRAC_PI_2 + 0.01,
            std::f32::consts::FRAC_PI_2 - 0.01,
        );
    }

    /// Place la caméra comme une tête qui se penche : `up` est le haut du crâne. Seules les scènes
    /// qui animent le corps du joueur en ont besoin ; [`Renderer::set_camera_pose`] la redresse.
    pub fn set_camera_view(&mut self, position: [f32; 3], forward: [f32; 3], up: [f32; 3]) {
        self.camera.position = position;
        self.camera.yaw = forward[1].atan2(forward[0]);
        self.camera.pitch = forward[2].clamp(-1.0, 1.0).asin();
        self.camera.up = up;
    }

    /// Change le champ de vision vertical, en degrés, et rend l'ancien.
    pub fn set_field_of_view(&mut self, degrees: f32) -> f32 {
        let before = self.camera.fovy.to_degrees();
        self.camera.fovy = degrees.clamp(5.0, 120.0).to_radians();
        before
    }

    /// Fait apparaître la caméra au-dessus d'une scène chargée, regardant légèrement vers le bas.
    pub fn place_camera_above(&mut self, center: [f32; 3], top_z: f32, radius: f32) {
        /// Prendre un quart du rayon met la caméra en orbite dès que la zone est grande. Au-delà
        /// de quelques centaines d'unités on ne voit plus le décor, seulement le relief.
        const MAX_SPAWN_HEIGHT: f32 = 1_500.0;

        let aspect = self.config.width as f32 / self.config.height as f32;
        let height = top_z + (radius * 0.25).min(MAX_SPAWN_HEIGHT);
        let mut cam = Camera::spawn([center[0], center[1], height], aspect, radius);
        cam.pitch = -0.45;
        self.camera = cam;
    }

    // --- Ciel -------------------------------------------------------------------------------

    /// Installe l'état du ciel pour les images à venir : couleurs, direction du soleil, brouillard.
    ///
    /// Les distances de brouillard viennent de la météo, mais elles sont bornées par la portée de
    /// vue de la caméra : les météos claires du jeu annoncent cent mille unités de visibilité, ce
    /// qui est bien au-delà de ce que le moteur charge — le décor s'arrêterait alors net sur le
    /// ciel, sans rien pour masquer la coupure. On garde donc la plus courte des deux.
    pub fn set_atmosphere(&mut self, atmosphere: Atmosphere) {
        self.camera.set_fog(&atmosphere);
        self.atmosphere = atmosphere;
        // La phase de lune ne bouge qu'une fois tous les trois jours de jeu ; l'appel ne
        // reconstruit le bind group que lorsqu'elle change réellement.
        // Depuis une pièce, la seule lune qu'on puisse voir est celle des fenêtres.
        let outdoors = self.outlook.as_ref().filter(|outlook| outlook.place == 0);
        let phase = outdoors.map_or(atmosphere.moon_phase, |o| o.atmosphere.moon_phase);
        self.sky_textures.set_phase(&self.device, phase);
    }

    /// La vitesse de l'air autour de ce point : voir [`cloth::breeze`].
    fn breeze_at(&self, at: [f32; 3]) -> [f32; 3] {
        cloth::breeze(view_wind(&self.atmosphere, self.wind_scale, self.elapsed), at)
    }

    /// Exagère ou coupe le vent que la météo commande. `1` la laisse dire.
    pub fn set_wind(&mut self, scale: f32) {
        self.wind_scale = scale.clamp(0.0, 8.0);
        self.write_camera_uniform();
    }


    fn write_camera_uniform(&self) -> FrameUniform {
        // Les ombres sont toujours celles du dehors, même calculées depuis une pièce.
        let shadows = self.shadow_frame.as_ref().filter(|_| self.open_air);
        let mut uniform = self.frame_uniform(&self.camera, &self.atmosphere, &self.lights, self.here, shadows);
        uniform.menu[0] = self.interface.pause_blur;
        self.write_air(&mut uniform);
        uniform.materials[1] = f32::from(self.dust_shows());
        uniform.materials[2] = f32::from(self.active_rays());
        uniform.materials[3] = self.temporal.rank();
        if let Some(outlook) = &self.outlook {
            // L'image du lieu montré sera développée avec l'exposition d'ici : on la ramène à
            // celle qu'elle aurait eue là-bas.
            let exposure = |sky: &Atmosphere| self.exposure(sky, night::Lighting::new(sky)).max(1e-4);
            let ratio = exposure(&outlook.atmosphere) / exposure(&self.atmosphere);
            uniform.opening = [ratio * self.contrast(&outlook.atmosphere), outlook.amount, 0.0, 0.0];
            if let Some(door) = outlook.looks.iter().find_map(|look| look.door) {
                uniform.door = door.uniform(self.camera.position);
                uniform.door[3][0] = self.swung;
                // Ce qu'une direction de là-bas devient ici, pour les normales du lieu montré.
                if let Some(look) = outlook.looks.iter().find(|look| look.door.is_some()) {
                    (uniform.door[1][2], uniform.door[0][2]) = look.seam.turn().sin_cos();
                }
            }
        }
        self.queue.write_buffer(&self.camera_buffer, 0, bytemuck::bytes_of(&uniform));
        uniform
    }

    /// Les uniformes des vues par les fenêtres, chacun dans son propre tampon. Rend celui de la
    /// plus proche : l'éclairage est le même pour toutes.
    fn write_beyond_uniforms(&self) -> Option<FrameUniform> {
        let outlook = self.outlook.as_ref()?;
        let views = self.beyond.iter().zip(&self.windows.frames);
        views.map(|(view, (buffer, _))| self.write_beyond_uniform(view, outlook, buffer)).last()
    }

    fn write_beyond_uniform(&self, view: &windows::View, outlook: &windows::Outlook, buffer: &wgpu::Buffer) -> FrameUniform {
        let shadows = self.shadow_frame.as_ref().filter(|_| outlook.place == 0);
        let mut uniform =
            self.frame_uniform(&view.camera, &outlook.atmosphere, &outlook.lights, outlook.place, shadows);
        // Les fenêtres du fond d'une pièce vue de la rue donnent sur ce même dehors : on y met la
        // couleur de son horizon, ramenée à l'exposition de la pièce.
        let exposure = |sky: &Atmosphere| self.exposure(sky, night::Lighting::new(sky)).max(1e-4);
        let day = exposure(&self.atmosphere) / exposure(&outlook.atmosphere);
        let mut sky = FrameUniform::new();
        sky.update_sky(&self.atmosphere);
        night::Lighting::new(&self.atmosphere).apply(&mut sky, &self.atmosphere);
        uniform.opening = [-1.0, sky.horizon[0] * day, sky.horizon[1] * day, sky.horizon[2] * day];
        uniform.door = view.door.unwrap_or_default();
        // Une grenade lancée dans la pièce l'éclaire, et un coup de feu tiré du seuil aussi.
        if view.door.is_some() {
            self.effects.bursts.light(&mut uniform, Some(&outlook.looks[view.look].seam));
        }
        self.queue.write_buffer(buffer, 0, bytemuck::bytes_of(&uniform));
        uniform
    }

    fn frame_uniform(
        &self,
        camera: &Camera,
        sky: &Atmosphere,
        lights: &[SceneLight],
        place: u16,
        shadows: Option<&ShadowFrame>,
    ) -> FrameUniform {
        let mut uniform = FrameUniform::new();
        uniform.update_camera(camera, self.elapsed);
        uniform.update_sky(sky);
        let light = night::Lighting::new(sky);
        light.apply(&mut uniform, sky);
        uniform.update_lights(lights, camera.position, self.elapsed);
        self.lamps.write(&mut uniform, place);
        self.write_spill(&mut uniform, place, sky, camera);
        if place != self.here {
            self.bounce_beyond.write(&mut uniform, place);
        } else {
            self.bounce.write(&mut uniform, place);
            self.effects.bursts.light(&mut uniform, None);
        }
        uniform.light_count[1] = f32::from(self.normal_maps);
        uniform.light_count[2] = f32::from(self.reflections);
        uniform.light_count[3] = f32::from(self.skin_quality);
        uniform.materials[0] = f32::from(self.materials);
        uniform.relief[0] = f32::from(self.embossed);
        uniform.relief[1..].copy_from_slice(&self.soil.uniform(place));
        uniform.ambient[3] = self.eyes.setting();
        uniform.camera_forward[3] = self.preview_blood.map_or(-1., |p| f32::from(p) / 100.);
        uniform.view_params[2] = self.ao_strength.max(0.0);
        uniform.view_params[3] = f32::from(self.ao_debug);
        // Seuil et coude en unités d'écran, donc après exposition. Au soleil, le seuil monte à ce
        // que vaut un mur blanc : voir [`night::Lighting::glow_threshold`].
        let exposure = self.exposure(sky, light);
        // Tant que l'œil est ébloui, ce qui dépasse déborde : le seuil est celui de l'œil habitué.
        let (gain, settled) = self.adaptation.factors();
        let threshold = light.glow_threshold(sky, exposure * gain.min(settled));
        uniform.tonemap = [exposure * gain, self.bloom, threshold, 0.25];
        uniform.set_grade(&self.grade, sky.look.as_ref().filter(|_| self.tinted));
        uniform.wind = view_wind(sky, self.wind_scale, self.elapsed);
        self.temporal.write(&mut uniform, camera);
        let [tint, medium] = self.water.uniform(place, camera.position);
        let rings = if place == self.here { self.ripples.uniform() } else { [0.0; 4] };
        uniform.water = [tint, medium, rings];
        if place == 0 {
            self.clouds.write(&mut uniform, camera.position);
        }
        if let Some(frame) = shadows {
            frame.cascades.write(&mut uniform, frame.light, frame.strength);
        }
        uniform
    }

    /// Fait partir les écritures d'un pas simulé sans image. Chacune garde une copie jusqu'à l'envoi
    /// suivant : une minute d'attente dans un casino en retenait deux gigaoctets.
    pub(crate) fn settle(&self) {
        let sent = self.queue.submit([]);
        let _ = self.device.poll(wgpu::PollType::Wait { submission_index: Some(sent), timeout: None });
    }

    /// Garde de la place libre sur la carte graphique. À appeler à chaque image.
    ///
    /// Un lieu visité reste monté : ses modèles, ses habitants et ses images s'ajoutent à ceux du
    /// monde. Au bout de quelques minutes la carte était pleine, et le jeu s'arrêtait. Les textures
    /// cèdent donc ce que le reste prend, et le décor entier se relit plus petit s'il déborde.
    pub(crate) fn hold_memory(&mut self) {
        use std::time::Instant;
        let (at, crowded) = self.weighed.unwrap_or((Instant::now(), 0));
        if self.weighed.is_some() && at.elapsed() < WEIGHING {
            return;
        }
        let counters = self.device.get_internal_counters().hal;
        let used = [&counters.buffer_memory, &counters.texture_memory, &counters.acceleration_structure_memory]
            .iter().map(|c| c.read().max(0) as u64).sum();
        let (scenery, close, before) = self.textures.cache_bytes();
        for (kept, bytes) in crate::crash::CARD.iter().zip([used, scenery + close, self.video_memory]) {
            kept.store(bytes >> 20, std::sync::atomic::Ordering::Relaxed);
        }
        self.lasting = used.saturating_sub(close);
        self.textures.memory = texture_room(self.video_memory, used, scenery + close, self.texture_share);
        if self.textures.memory + (64 << 20) < before {
            self.textures.near.groups_changed();
        }
        // Un chargement envoie tout deux fois : attendre qu'il soit passé avant de le croire.
        let busy = self.quality.textures.is_some() || scenery <= self.textures.memory;
        let crowded = if busy { 0 } else { crowded + 1 };
        self.weighed = Some((Instant::now(), crowded));
        if crowded >= CONVINCED && self.textures.shrink() {
            println!("[Textures] Décor de {} Mio pour {} Mio de place : relu deux fois plus petit.", scenery >> 20, self.textures.memory >> 20);
            self.weighed = Some((Instant::now(), 0));
        }
    }

    /// Ce que nos images et nos tampons occupent, regroupés par nom. Ne compte ni le pilote
    /// ni les autres programmes.
    pub(crate) fn memory_report(&self, lines: usize) -> Vec<String> {
        let Some(report) = self.device.generate_allocator_report() else {
            return vec!["Le pilote ne détaille pas sa mémoire.".into()];
        };
        let mib = |bytes: u64| bytes as f64 / (1 << 20) as f64;
        let mut groups: HashMap<&str, (u64, usize)> = HashMap::new();
        for a in &report.allocations {
            // « textures\a.dds » et ses milliers de sœurs ne font qu'une ligne.
            let name = if a.name.contains(".dds") { "textures (.dds)" } else { a.name.as_str() };
            let group = groups.entry(name).or_default();
            (group.0, group.1) = (group.0 + a.size, group.1 + 1);
        }
        let mut groups: Vec<_> = groups.into_iter().collect();
        groups.sort_by(|a, b| b.1.0.cmp(&a.1.0).then(a.0.cmp(b.0)));
        let mut said = vec![format!(
            "Mémoire (Mio) : {:.0} utilisés, {:.0} réservés en {} blocs.",
            mib(report.total_allocated_bytes), mib(report.total_reserved_bytes), report.blocks.len(),
        )];
        said.extend(groups.iter().take(lines).map(|(name, (bytes, count))| format!("  {:>8.1}  × {count:<6} {name}", mib(*bytes))));
        said
    }

    /// Conserver le repli de wgpu si le pilote impose sa cadence. Un changement
    /// de présentation ne demande pas de recréer les cibles de la scène.
    pub fn set_display(&mut self, display: Display) {
        if self.see_through != display.interiors {
            self.see_through = display.interiors;
            if !self.open_air {
                self.refresh_sun_shadows();
            }
        }
        self.tinted = display.tint;
        self.adaptation.set(display.adaptive);
        self.lively = display.lively;
        self.tuning = display.tuning();
        self.carry = display.carry();
        self.set_lawn(display.grass);
        self.set_rays(display.rays);
        self.clouds.enabled = display.clouds;
        self.embossed = display.relief;
        self.textures.next_side = display.texture_side();
        // Le reste va aux modèles, aux ombres, aux images intermédiaires et aux autres programmes.
        self.texture_share = match display.texture_memory {
            0 => self.video_memory / 2,
            mib => u64::from(mib) << 20,
        };
        self.textures.memory = self.texture_share;
        self.weighed = None;
        let mode = if display.vsync { wgpu::PresentMode::AutoVsync } else { wgpu::PresentMode::AutoNoVsync };
        if self.config.present_mode != mode {
            self.config.present_mode = mode;
            self.surface.configure(&self.device, &self.config);
        }
        self.set_scale(display.scale, display.smooth);
    }

    /// Méthode réellement retenue, y compris en cas de repli du pilote.
    pub(crate) fn render_scale(&self) -> Scale {
        self.scale
    }

    pub(crate) fn fsr3_available(&self) -> bool {
        fsr3::available(&self.device)
    }

    /// À appeler avant de quitter, sur le fil qui dessine.
    pub(crate) fn close_filters() {
        fsr3::close();
    }

    fn set_scale(&mut self, wanted: Scale, smooth: bool) {
        self.requested_smoothing = smooth;
        let scale = if self.fsr3_available() { wanted } else { wanted.without_memory() };
        let upscaling = scale.upscaler() == Upscaler::Fsr3;
        if scale != self.scale || (smooth || upscaling) != self.temporal.enabled {
            self.scale = scale;
            self.temporal.enabled = smooth || upscaling;
            self.temporal.upscaling = upscaling;
            self.temporal.forget();
            self.targets.take();
            self.reel.take();
            fsr3::sweep();
        }
    }

    // Même traitement pour la fenêtre, les captures et la mesure hors écran.
    // L'aspect de la caméra reste celui de la sortie, y compris à taille impaire.
    fn make_targets(&self, width: u32, height: u32) -> Targets {
        Targets::new(&self.device, &self.post, &self.temporal, &self.air, &self.dust, self.gatherer.as_ref(), self.scale, width, height)
    }

    /// Une surface perdue doit être recréée sur la même fenêtre.
    pub fn restore_surface(&mut self, window: Arc<Window>) -> Result<(), String> {
        self.offscreen.check()?;
        let size = window.inner_size();
        self.surface = Arc::new(self.instance.create_surface(window).map_err(|e| e.to_string())?);
        let validation = self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        if size.width == 0 || size.height == 0 {
            self.surface.configure(&self.device, &self.config);
        } else {
            self.resize(size);
        }
        if let Some(e) = pollster::block_on(validation.pop()) {
            return Err(e.to_string());
        }
        self.offscreen.check()?;
        self.temporal.forget();
        Ok(())
    }

    pub fn resize(&mut self, new_size: winit::dpi::PhysicalSize<u32>) {
        if new_size.width == 0 || new_size.height == 0 {
            return;
        }
        self.size = new_size;
        self.config.width = new_size.width;
        self.config.height = new_size.height;
        self.surface.configure(&self.device, &self.config);
        self.targets.take();
        self.camera.aspect = new_size.width as f32 / new_size.height as f32;
        self.write_camera_uniform();
    }

    // --- Contenu de la scène ------------------------------------------------------------------

    pub fn clear_scene(&mut self) {
        self.trail = Default::default();
        self.close_windows();
        self.groups.clear();
        self.reaches.clear();
        self.first_reach.clear();
        self.visited.clear();
        self.meshes.clear();
        // Les fils abandonnent ce qui leur restait à alléger.
        self.workshop = Default::default();
        self.animated.clear();
        self.rocks.clear();
        self.soil.clear();
        self.dust.clear();
        self.effects.bursts.clear();
        self.water = water::Levels::default();
        self.ground_patterns.clear();
        // Les numéros de corps ne valent que pour les lots qui viennent d'être jetés : les garder
        // ferait pointer la physique de la zone suivante dans le vide. Le menu principal charge sa
        // propre scène avant celle de la partie, si bien que le cas se présente au premier pas.
        self.mobile.clear();
        self.cast.clear();
        self.temporal.forget();
        self.tracer.forget();
        self.bounce.forget();
        self.bounce_beyond.forget();
        self.bodies_claimed = 0;
        self.forget_quality();
        self.textures.clear();
        self.lights.clear();
        self.scene_epoch += 1;
        self.followers.clear();
    }

    /// Numéro de la scène chargée. Voir le champ du même nom.
    pub fn scene_epoch(&self) -> u64 {
        self.scene_epoch
    }

    /// Réserve des emplacements de casting dans le lieu courant, alors que la scène est déjà
    /// finalisée, et rend le rang du premier.
    ///
    /// Plus coûteux que [`Self::reserve_cast`] appelé au chargement : il faut refaire le tri des
    /// lots et le tampon d'instances. C'est le prix d'une machine qu'on ne monte qu'à la demande
    /// — le testeur de VIGUEUR, une fois par partie.
    ///
    /// Ceux-là suivent le joueur de lieu en lieu : voir [`Renderer::enter`].
    pub fn add_cast_slots(&mut self, slots: usize) -> usize {
        let first = self.reserve_cast(slots, self.here);
        self.followers.push(first as u32..(first + slots) as u32);
        self.finalize_scene();
        first
    }

    /// Installe les lumières locales de la zone chargée.
    ///
    /// Elles sont gardées **toutes**, sans découpage spatial : le worldspace entier n'en compte
    /// que trois cents, et les trier par distance à chaque image coûte moins qu'une grille à
    /// entretenir.
    pub fn set_lights(&mut self, lights: Vec<SceneLight>) {
        self.lights = lights;
        self.write_camera_uniform();
    }

    /// Ajoute la vitre d'une façade : un lot comme un autre, dont on garde les triangles pour
    /// savoir où elle tombe à l'écran.
    pub fn add_glass(&mut self, upload: GroupUpload, triangles: Vec<windows::Triangle>) {
        let before = self.groups.len();
        self.add_group(upload);
        if let Some(group) = self.groups.get_mut(before) {
            group.glass = Some(triangles.into());
        }
    }

    pub fn add_group(&mut self, upload: GroupUpload) {
        if upload.vertices.is_empty() || upload.indices.is_empty() || upload.instances.is_empty() {
            return;
        }
        debug_assert_eq!(upload.instances.len(), upload.instance_spheres.len());

        let cover = (upload.instances[0].flags & shaders::MATERIAL_GROUND != 0).then(|| soil::Cover::of(&upload));
        let instances_origin = upload.instances[0].model_matrix[3];
        let instance_count = upload.instances.len();
        let has_particles = upload.particles.is_some();
        if upload.particles.as_ref().is_some_and(|system| system.volume_rank().is_some()) {
            self.dust.stir(&self.queue);
        }

        let mut instances = upload.instances;
        let mut instance_spheres = upload.instance_spheres;
        let mut mobile = upload.mobile;
        // Un lot de particules n'est pas regroupable : ses instances sont réécrites à chaque
        // image et ne correspondent pas une à une aux sphères stockées — celles-ci décrivent le
        // système entier, pas chaque particule. Une grappe unique, donc, qui le couvre en bloc.
        let clusters = if has_particles {
            vec![Cluster {
                center: instance_spheres[0].0,
                radius: instance_spheres[0].1,
                max_radius: instance_spheres[0].1,
                range: 0..instance_count,
            }]
        } else {
            build_clusters(&mut instances, &mut instance_spheres, &mut mobile)
        };

        // Un lot mobile garde de quoi retrouver la grappe de chacune de ses instances : déplacer un
        // corps sans corriger la sphère de sa grappe le ferait disparaître dès qu'il en sortirait,
        // le culling rejetant la grappe entière sur des bornes devenues fausses.
        let cluster_of = match mobile.is_empty() {
            true => Vec::new(),
            false => {
                let mut of = vec![0u32; instances.len()];
                for (number, cluster) in clusters.iter().enumerate() {
                    of[cluster.range.clone()].fill(number as u32);
                }
                of
            }
        };

        let time = animation_start(&upload.animation, &instances_origin);
        let mut vertices = upload.vertices;
        let bounds = lamps::bounds(&vertices);
        let fabric = upload.animation.fabric.as_ref().map(|source| {
            let mut buf = Box::new(FabricBuffer { vertices: std::mem::take(&mut vertices), palette: Vec::new() });
            buf.pose(source, time);
            buf
        });
        let vertex_buffer = match &fabric {
            Some(fabric) => meshes::Piece::own(self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("Vertex Buffer"),
                contents: bytemuck::cast_slice(&fabric.vertices),
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            })),
            None => self.meshes.vertices(&self.device, &self.queue, &vertices),
        };
        let num_indices = upload.indices.len() as u32;
        let num_vertices = fabric.as_ref().map_or(vertices.len(), |fabric| fabric.vertices.len()) as u32;
        let leaves = (upload.layer == Layer::Solid && instances[0].alpha_threshold > 0.0)
            .then(|| self.meshes.indices(&self.device, &self.queue, &cull::backwards(&upload.indices)));
        let mut create = |indices: &[u32]| self.meshes.indices(&self.device, &self.queue, indices);
        let (index_buffer, coarse) = if upload.layer == Layer::Solid && instances[0].flags & shaders::MATERIAL_GROUND != 0 {
            (indices::ground_buffer(&mut self.ground_patterns, upload.indices, create).as_ref().clone(), Default::default())
        } else {
            let index_buffer = create(&upload.indices);
            let slims = upload.layer == Layer::Solid && upload.blend == BlendMode::Opaque && !has_particles && fabric.is_none();
            let coarse = if slims { self.workshop.order(vertices, upload.indices) } else { Default::default() };
            (index_buffer, coarse)
        };

        // Après le regroupement, qui réordonne les instances : les matrices d'origine doivent
        // rester en face des leurs.
        let base_models = match !upload.animation.motion.is_empty() {
            true => instances.iter().map(|i| i.model_matrix).collect(),
            false => Vec::new(),
        };

        let veil = !has_particles && veils::is_veil(instances[0].flags);
        for (instance, sphere) in instances.iter_mut().zip(&instance_spheres) {
            instance.emissive = veils::softness(instance.flags, sphere.1).filter(|_| veil).unwrap_or(instance.emissive);
        }

        self.textures.near.groups_changed();
        self.groups.push(DrawGroup {
            vertex_buffer,
            fabric,
            index_buffer,
            num_indices,
            num_vertices,
            tree: None,
            texture: self.textures.near.shown(upload.texture),
            blend: upload.blend,
            // Vingt-cinq nappes de poussière ont un test alpha à 1/255, qui ne rejette que le vide. Il
            // les rangeait avec les grillages : elles écrivaient la profondeur et se découpaient.
            layer: match upload.layer {
                Layer::Cutout if veil && instances[0].alpha_threshold < 0.02 => Layer::Translucent,
                layer => layer,
            },
            // Le seuil voyage avec l'instance, mais il vient du matériau du sous-maillage : toutes
            // les instances d'un lot portent le même. La première suffit donc à le connaître.
            alpha_tested: instances[0].alpha_threshold > 0.0,
            unlit: instances[0].flags & shaders::MATERIAL_UNLIT != 0,
            veil,
            cloud: None,
            eye_point: None,
            bounds,
            leaves,
            coarse,
            origin: None,
            two_sided: upload.two_sided,
            instances,
            instance_spheres,
            base_models,
            clusters,
            cluster_of,
            mobile,
            muted: false,
            cast: None,
            ranges: std::array::from_fn(|_| 0..0),
            cuts: Default::default(),
            glass: None,
            leaf: false,
            panes: 0..0,
            particles: upload.particles,
            owed: 0.0,
            // Deux exemplaires du même effet ne doivent pas jouer la même image au même
            // instant : on décale la lecture d'après la position, ce qui reste déterministe
            // (deux exécutions donnent la même scène) tout en désynchronisant les copies.
            time,
            animation: upload.animation,
            // Un lot de particules ne montre rien tant qu'il n'a pas été simulé : ses
            // emplacements ne contiennent encore aucune particule.
            active: if has_particles { 0 } else { instance_count },
            visible_from: upload.visible_from,
            visible_to: upload.visible_to,
            fade_band: upload.fade_band,
            pieced: false,
            grass: false,
            grass_hold: u8::MAX,
            fine: None,
            foliage: None,
            location: upload.location,
        });
        if let Some(cover) = cover {
            self.add_fine_ground(cover);
        }
    }

    /// Ajoute un bloc de décor lointain. Voir [`piece_fade`].
    pub fn add_distant_block(&mut self, upload: GroupUpload) {
        let before = self.groups.len();
        self.add_group(upload);
        for group in &mut self.groups[before..] {
            group.pieced = true;
        }
    }

    /// Réserve des emplacements pour les personnages animés. À appeler avant `finalize_scene`.
    ///
    /// Un emplacement est un lot ordinaire — il passe par le même culling, les mêmes cascades
    /// d'ombre et le même pipeline que le décor — mais vide, et dont la géométrie sera réécrite en
    /// cours de partie. Ses tampons naissent minuscules et grandissent à la demande : la taille
    /// d'un morceau de corps va de trente sommets pour une paire de lunettes à quatre mille pour
    /// un manteau, et les dimensionner tous au plus gros gaspillerait l'essentiel.
    ///
    /// Les emplacements appartiennent au lieu `location`, comme n'importe quel lot : ceux d'une
    /// cellule close ne se dessinent que lorsqu'on y est, ceux du dehors que dehors. Renvoie le
    /// rang du premier, que la scène ajoute aux siens pour désigner ses emplacements.
    pub fn reserve_cast(&mut self, slots: usize, location: u16) -> usize {
        let texture = self.textures.default_bind_group();
        let first = self.groups.iter().filter(|group| group.cast.is_some()).count();
        for slot in first..first + slots {
            let empty = |label, usage| {
                self.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some(label),
                    size: 4,
                    usage,
                    mapped_at_creation: false,
                })
            };
            let [vertices, indices] = [("Cast Vertex Buffer", CAST_VERTICES), ("Cast Index Buffer", CAST_INDICES)]
                .map(|(label, usage)| meshes::Piece::own(empty(label, usage | wgpu::BufferUsages::COPY_DST)));
            self.groups.push(DrawGroup {
                // Tout le casting passe par la découpe alpha. C'est l'étage qui convient aux deux
                // matériaux qu'on trouve sur un habitant : une peau pleine, dont le test passe
                // partout, et une chevelure ajourée, qui en a besoin. Un seul étage évite d'avoir
                // à retrier les lots chaque fois qu'un emplacement change d'occupant.
                alpha_tested: true,
                cast: Some(slot as u32),
                // Chaque lieu a son casting. Entrer dans une cellule close éteint donc d'office
                // celui du dehors, ce qui est exactement ce qu'il faut : les repères se recouvrant,
                // un emplacement rempli d'après la position du joueur y montrerait un passant de
                // la Mojave debout au milieu du saloon.
                ..DrawGroup::blank(vertices, indices, 0, 0, texture.clone(), BlendMode::Opaque, Layer::Cutout, location)
            });
        }
        first
    }

    /// Retient `count` numéros de corps consécutifs, et renvoie le premier.
    ///
    /// Un numéro de corps désigne des instances que [`Renderer::move_body`] déplace ensemble : un
    /// tonneau que la physique fait rouler, ou la statue qu'on retire à un habitant pendant qu'il
    /// est animé. Le dehors et chaque cellule close en prennent leur part, à la suite : deux lieux
    /// qui se partageraient un numéro escamoteraient chacun l'habitant de l'autre.
    pub fn claim_bodies(&mut self, count: u32) -> u32 {
        let first = self.bodies_claimed;
        self.bodies_claimed += count;
        first
    }

    /// Installe une partie de corps dans un emplacement, ou le vide si `part` est `None`.
    ///
    /// Coûteux comparé à `reskin_cast` : il réécrit les indices et peut réallouer les tampons.
    /// À n'appeler que quand le casting change, c'est-à-dire quand le joueur s'est assez déplacé
    /// pour que ses voisins ne soient plus les mêmes.
    pub fn fill_cast_slot(&mut self, slot: usize, part: Option<CastPart>) {
        let Some(&group) = self.cast.get(slot) else { return };
        self.temporal.replaced(group as usize);
        let group = &mut self.groups[group as usize];

        let Some(part) = part else {
            if group.active != 0 {
                group.texture = self.textures.default_bind_group();
                self.textures.near.groups_changed();
            }
            group.active = 0;
            group.num_indices = 0;
            return;
        };

        Self::write_growing(
            &self.device,
            &self.queue,
            group.vertex_buffer.own_mut(),
            "Cast Vertex Buffer",
            CAST_VERTICES,
            bytemuck::cast_slice(part.vertices),
        );
        Self::write_growing(
            &self.device,
            &self.queue,
            group.index_buffer.own_mut(),
            "Cast Index Buffer",
            CAST_INDICES,
            bytemuck::cast_slice(part.indices),
        );

        group.num_indices = part.indices.len() as u32;
        group.num_vertices = part.vertices.len() as u32;
        // L'arme ou la tenue gardent la texture avec laquelle elles ont été montées.
        let texture = self.textures.near.shown(self.textures.current(&part.texture).unwrap_or(part.texture));
        // Une nouvelle tenue peut déjà être en cache et le joueur rester immobile.
        if group.active == 0 || !Arc::ptr_eq(&group.texture, &texture) {
            self.textures.near.groups_changed();
        }
        group.texture = texture;
        group.two_sided = part.two_sided;
        group.alpha_tested = part.instance.alpha_threshold > 0.0;
        group.unlit = part.instance.flags & shaders::MATERIAL_UNLIT != 0;
        // La neige et le reflet d'un écran de Securitron ne font qu'ajouter leur lumière au visage
        // qu'ils recouvrent : dessinés comme le reste du corps, ils le cachaient. Deux tours de
        // dessin séparent déjà ces étages, sans qu'il faille retrier les lots.
        let glowing = part.instance.flags & shaders::MATERIAL_ADDITIVE != 0 && part.instance.alpha_threshold == 0.0;
        (group.blend, group.layer) = match glowing {
            true => (BlendMode::Additive, Layer::Translucent),
            false => (BlendMode::Opaque, Layer::Cutout),
        };
        group.veil = !glowing && veils::is_veil(part.instance.flags);
        group.instances[0] = part.instance;
        if let Some(softness) = veils::softness(part.instance.flags, part.sphere.1).filter(|_| group.veil) {
            group.instances[0].emissive = softness;
        }
        group.visible_to = part.visible_to;
        group.fade_band = part.fade_band;
        group.active = 1;
        group.eye_point = eyes::sample_point(part.instance.flags, part.vertices);
        group.bounds = lamps::bounds(part.vertices);
        group.instance_spheres[0] = part.sphere;
        group.clusters[0] = Cluster {
            center: part.sphere.0,
            radius: part.sphere.1,
            max_radius: part.sphere.1,
            range: 0..1,
        };
    }

    /// Réécrit les seuls sommets d'un emplacement déjà installé : c'est l'appel de chaque image.
    ///
    /// La sphère suit, parce qu'un personnage qui lève le bras ou fait un pas sort de celle de sa
    /// pose de repos, et disparaîtrait en bord d'écran au moment précis où il bouge.
    pub fn reskin_cast(
        &mut self,
        slot: usize,
        vertices: &[ModelVertex],
        sphere: ([f32; 3], f32),
        model: Option<[[f32; 4]; 4]>,
    ) {
        let Some(&number) = self.cast.get(slot) else { return };
        let group = &mut self.groups[number as usize];
        if group.active == 0 {
            return;
        }
        let before = group.instances[0].model_matrix;
        self.temporal.deforming(&self.device, number as usize, group.vertex_buffer.own_mut(), before);
        self.queue.write_buffer(group.vertex_buffer.own_mut(), 0, bytemuck::cast_slice(vertices));
        // La peau est déformée dans le repère du modèle : elle ne dit pas où le personnage se
        // tient ni de quel côté il regarde, et c'est la matrice qui doit suivre sa marche.
        if let Some(model) = model {
            group.instances[0].model_matrix = model;
        }
        group.eye_point = eyes::sample_point(group.instances[0].flags, vertices);
        group.bounds = lamps::bounds(vertices);
        group.instance_spheres[0] = sphere;
        group.clusters[0].center = sphere.0;
        group.clusters[0].radius = sphere.1;
        group.clusters[0].max_radius = sphere.1;
    }

    pub(super) fn body_skin(&mut self, body: u32, state: skin::Complexion) {
        if let Some(slots) = self.mobile.get(body as usize) {
            for &(group, index) in slots {
                state.apply(&mut self.groups[group as usize].instances[index as usize]);
            }
        }
    }

    pub(super) fn cast_skin(&mut self, slot: usize, state: skin::Complexion, creases: f32) {
        if let Some(&group) = self.cast.get(slot) {
            let group = &mut self.groups[group as usize];
            if group.active != 0 {
                state.apply(&mut group.instances[0]);
                // Une peau n'émet rien : ce nombre y dit combien le visage se plisse.
                if group.instances[0].flags & (skin::SKIN | skin::FACE) == skin::SKIN | skin::FACE {
                    group.instances[0].emissive = creases;
                }
            }
        }
    }

    /// Téléverse dans un tampon, en le réallouant s'il est devenu trop petit.
    fn write_growing(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        buffer: &mut wgpu::Buffer,
        label: &str,
        usage: wgpu::BufferUsages,
        bytes: &[u8],
    ) {
        // `write_buffer` exige un multiple de quatre octets, et les indices comme les sommets le
        // sont déjà ; la marge ne sert qu'à ne pas réallouer à chaque sommet de différence.
        if (buffer.size() as usize) < bytes.len() {
            *buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: ((bytes.len() * 3 / 2).next_multiple_of(256) as u64).min(device.limits().max_buffer_size),
                usage: usage | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
        }
        queue.write_buffer(buffer, 0, bytes);
    }

    /// Repose un corps rigide : toutes ses instances prennent la matrice et la sphère données.
    ///
    /// Appelée pour les seuls corps que la physique a bougés dans l'image — une poignée, le reste
    /// de la Mojave dormant. La sphère de la grappe concernée est refaite dans la foulée : elle
    /// borne le culling, et un corps sorti d'une grappe aux bornes périmées disparaîtrait de
    /// l'écran en même temps que ses voisins immobiles.
    pub fn move_body(&mut self, body: u32, model: [[f32; 4]; 4], sphere: ([f32; 3], f32)) {
        let Some(slots) = self.mobile.get(body as usize) else { return };
        for &(number, instance) in slots {
            let group = &mut self.groups[number as usize];
            // Les instances d'un effet sont ses particules : on ne fait que l'éteindre.
            if group.particles.is_some() {
                group.muted = sphere.1 <= 0.0;
                if group.muted {
                    group.active = 0;
                }
                continue;
            }
            let instance = instance as usize;
            self.lamps.moving(number as usize, instance, group.instances[instance].model_matrix, group.instance_spheres[instance]);
            self.temporal.moving(number as usize, instance, group.instances[instance].model_matrix);
            // Une animation repart de la dernière pose de la physique, y compris
            // lorsqu'un ramassage a réduit le corps à un seul point.
            if let Some(base) = group.base_models.get_mut(instance) {
                *base = model;
            }
            group.instances[instance].model_matrix = model;
            group.instance_spheres[instance] = sphere;
            let Some(&of) = group.cluster_of.get(instance) else { continue };
            let cluster = &mut group.clusters[of as usize];
            *cluster = refreshed_cluster(cluster.range.clone(), &group.instance_spheres);
            let (center, limit) = (cluster.center, group.visible_to + cluster.radius);
            let place = self.first_reach.get(number as usize).map(|first| first + of);
            if let Some(reach) = place.and_then(|place| self.reaches.get_mut(place as usize)) {
                (reach.center, reach.limit) = (center, limit);
            }
        }
    }

    /// Change la lumière qu'émet un corps, rangée comme par `materials::emittance`.
    pub(super) fn light_body(&mut self, body: u32, emissive: f32) {
        for &(number, instance) in self.mobile.get(body as usize).into_iter().flatten() {
            let group = &mut self.groups[number as usize];
            if group.particles.is_none() {
                group.instances[instance as usize].emissive = emissive;
            }
        }
    }

    /// Escamote ce qui est posé exactement à `position` dans le lieu `location` : un objet que le
    /// joueur vient de ramasser. Rend le nombre d'instances escamotées — une par sous-maillage
    /// du modèle, zéro si rien n'était là.
    ///
    /// Les lots ne savent pas à quelle référence appartient chacune de leurs instances : ils sont
    /// regroupés par modèle, puis triés par voisinage. Mais la position d'une instance est la
    /// position de sa référence recopiée telle quelle, sans calcul, et deux objets ne se posent
    /// pas au même point au demi-pouce près. On la retrouve donc par là, au prix d'un parcours de
    /// tous les lots — une fois par objet ramassé, soit rien du tout à l'échelle d'une image.
    ///
    /// L'instance n'est pas retirée du tableau, ce qui décalerait les grappes du culling et les
    /// numéros de corps : elle est **écrasée en un point**. Ses triangles, d'aire nulle, ne
    /// produisent plus un seul pixel ni une seule ombre.
    pub fn hide_at(&mut self, position: [f32; 3], location: u16) -> usize {
        const TOLERANCE: f32 = 0.5;
        let mut hidden = 0;
        for (number, group) in self.groups.iter_mut().enumerate() {
            if group.location != location || group.particles.is_some() || group.cast.is_some() {
                continue;
            }
            for (i, (instance, sphere)) in group.instances.iter_mut().zip(&mut group.instance_spheres).enumerate() {
                let at = group.base_models.get(i).unwrap_or(&instance.model_matrix)[3];
                let gap = (0..3).map(|a| (at[a] - position[a]).abs()).fold(0.0f32, f32::max);
                if gap > TOLERANCE || instance.model_matrix[0] == [0.0; 4] {
                    continue;
                }
                self.lamps.moving(number, i, instance.model_matrix, *sphere);
                self.tracer.stale = true;
                instance.model_matrix = collapsed(at);
                if let Some(base) = group.base_models.get_mut(i) {
                    *base = instance.model_matrix;
                }
                sphere.1 = 0.0;
                hidden += 1;
            }
        }
        hidden
    }

    /// Escamote, parmi les pièces posées en `position`, celles dont `which` reconnaît le milieu,
    /// donné par rapport à ce point. Rend de quoi les remettre avec [`Self::untuck`].
    pub fn tuck(&mut self, position: [f32; 3], location: u16, which: impl Fn([f32; 3]) -> bool) -> Vec<Tucked> {
        let mut tucked = Vec::new();
        for (number, group) in self.groups.iter_mut().enumerate() {
            if group.location != location || group.particles.is_some() || group.cast.is_some() {
                continue;
            }
            for (i, (instance, sphere)) in group.instances.iter_mut().zip(&mut group.instance_spheres).enumerate() {
                let model = instance.model_matrix;
                let away = (0..3).any(|a| (model[3][a] - position[a]).abs() > 0.5);
                if away || model[0] == [0.0; 4] || !which(std::array::from_fn(|a| sphere.0[a] - position[a])) {
                    continue;
                }
                self.lamps.moving(number, i, model, *sphere);
                self.tracer.stale = true;
                tucked.push(Tucked { model, sphere: *sphere, location });
                instance.model_matrix = collapsed(model[3]);
                sphere.1 = 0.0;
            }
        }
        tucked
    }

    /// Remet les pièces que [`Self::tuck`] avait escamotées. Les lots ont pu être retriés
    /// entre-temps : on les retrouve à leur place et non à leur rang.
    pub fn untuck(&mut self, tucked: Vec<Tucked>) {
        for piece in tucked {
            for (number, group) in self.groups.iter_mut().enumerate() {
                if group.location != piece.location || group.particles.is_some() || group.cast.is_some() {
                    continue;
                }
                let found = group.instances.iter().zip(&group.instance_spheres).position(|(instance, sphere)| {
                    instance.model_matrix == collapsed(piece.model[3]) && sphere.0 == piece.sphere.0
                });
                let Some(i) = found else { continue };
                group.instances[i].model_matrix = piece.model;
                group.instance_spheres[i] = piece.sphere;
                self.lamps.moving(number, i, piece.model, piece.sphere);
                self.tracer.stale = true;
                break;
            }
        }
    }

    /// Escamote un corps rigide, où que la physique l'ait mené. Voir [`Self::hide_at`].
    pub fn hide_body(&mut self, body: u32) {
        let Some(&(group, instance)) = self.mobile.get(body as usize).and_then(|slots| slots.first()) else {
            return;
        };
        let at = self.groups[group as usize].instances[instance as usize].model_matrix[3];
        self.move_body(body, collapsed(at), ([at[0], at[1], at[2]], 0.0));
    }

    /// Fait avancer toutes les simulations de particules et réécrit leurs instances.
    ///
    /// Séparé du rendu : la simulation dépend du temps écoulé, le rendu non. Une capture
    /// d'écran peut ainsi rejouer un état sans avancer le temps.
    pub fn advance(&mut self, dt: f32) {
        self.advance_until_frame(dt, 0);
    }

    fn advance_until_frame(&mut self, dt: f32, remaining: usize) {
        if dt <= 0.0 {
            return;
        }
        self.elapsed += dt;
        self.beat = self.beat.wrapping_add(1);
        self.effects.bursts.advance(dt);
        self.ripples.advance(&self.queue, dt, self.camera.position);
        self.trail.advance(dt);
        let outdoors = self.outlook.as_ref().filter(|_| !self.open_air).map_or(&self.atmosphere, |outlook| &outlook.atmosphere);
        self.clouds.advance(dt, outdoors);

        // Chaque lieu se simule autour de l'œil qui le regarde ; un lieu que personne ne regarde
        // attend. Les repères se recouvrent : juger le désert depuis le saloon n'aurait pas de sens.
        let (here, main) = (self.here, (self.camera.screen_axes(), self.camera.position));
        let shown = self.shown();
        let through = self.beyond.last().map(|view| (view.camera.screen_axes(), view.camera.position));
        // Au-delà du plan lointain, le brouillard a déjà tout effacé : simuler ces systèmes ne
        // changerait aucun pixel. Sur la carte entière, la moitié d'un million de particules
        // vivent hors de portée, et c'est le poste de calcul dominant si on les avance toutes.
        // Le critère est une distance, pas le frustum : se retourner ne doit pas révéler des
        // particules figées.
        let cutoff = self.camera.zfar;
        for &index in &self.animated {
            let group = &mut self.groups[index];
            let seen = if group.location == here { Some(main) } else { through.filter(|_| Some(group.location) == shown) };
            let Some(((right, up), eye)) = seen else { continue };
            if let Some(system) = group.particles.as_mut() {
                let (center, radius) = group.instance_spheres[0];
                let away = distance2(center, eye);
                if group.muted || away > (cutoff + radius) * (cutoff + radius) {
                    continue;
                }
                // De loin, une fumée monte aussi bien une image sur deux ou sur quatre. Chacune a son
                // tour, pour ne pas les reprendre toutes à la fois.
                let pace = match away.sqrt() - radius {
                    d if d < PARTICLES_NEAR => 1,
                    d if d < 2.0 * PARTICLES_NEAR => 2,
                    _ => 4,
                };
                // Une piste animée peut se servir de la pose précédente.
                let left = if remaining == 0 || group.animation.is_empty() { remaining } else { 0 };
                if !system.advance_for_frame(dt, &mut group.owed, self.beat.wrapping_add(index), pace, left) {
                    continue;
                }
                group.active = system.write_instances(right, up, &mut group.instances);
            }
            if !group.animation.is_empty() {
                group.time += dt;
                if let (Some(buf), Some(fabric)) = (&mut group.fabric, &group.animation.fabric) {
                    buf.pose(fabric, group.time);
                    self.temporal.deforming(&self.device, index, group.vertex_buffer.own_mut(), [[0.0; 4]; 4]);
                    self.queue.write_buffer(group.vertex_buffer.own_mut(), 0, bytemuck::cast_slice(&buf.vertices));
                }
                let (uv_matrix, uv_offset) = group.animation.uv_transform(group.time);
                // Une piste d'opacité *remplace* celle du matériau : c'est elle qui décide, et
                // c'est ce qui fait respirer une nappe de poussière au lieu de la figer.
                let alpha = (!group.animation.alpha.is_empty())
                    .then(|| (group.animation.alpha.sample(group.time).clamp(0.0, 1.0) * 255.0) as u8);
                let glow = group.animation.glow.as_ref().map(|glow| materials::animated(glow, group.time));
                let motion = group.animation.node_motion(group.time);
                for (rank, instance) in group.instances.iter_mut().enumerate() {
                    instance.uv_matrix = uv_matrix;
                    instance.uv_offset = uv_offset;
                    if let Some(alpha) = alpha {
                        instance.tint[3] = alpha;
                    }
                    if let Some(glow) = glow {
                        instance.emissive = glow;
                    }
                    // Le déplacement est exprimé dans l'espace du fichier : c'est la matrice de
                    // l'instance qui l'oriente et le met à l'échelle de la référence posée dans
                    // le monde. Sans ça, un tourbillon dériverait plein est où qu'il soit posé.
                    if let (Some(step), Some(base)) = (motion, group.base_models.get(rank)) {
                        self.temporal.moving(index, rank, instance.model_matrix);
                        instance.model_matrix = move_model(base, step);
                    }
                }
            }
        }
    }

    /// Amorce les systèmes de particules jusqu'à leur régime permanent.
    ///
    /// Sans ça, la première image d'une scène fraîchement chargée ne montre aucune particule,
    /// puis une bouffée pendant une seconde ou deux — visible au chargement, et inutilisable
    /// pour une capture d'écran.
    pub fn prime_particles(&mut self) {
        const STEP: f32 = 1.0 / 30.0;

        let longest = self
            .groups
            .iter()
            .filter_map(|g| g.particles.as_ref().map(|s| s.max_life()))
            .fold(0.0f32, f32::max);

        let steps = ((longest / STEP).ceil() as usize).min(600);
        for remaining in (0..steps).rev() {
            self.advance_until_frame(STEP, remaining);
        }
    }


    /// Trie les lots de la scène et refait les index après chaque ajout de pièce.
    pub fn finalize_scene(&mut self) {
        // Les lots gardent les tampons GPU. Les modèles de comparaison peuvent disparaître.
        self.ground_patterns.clear();
        let total: usize = self.groups.iter().map(|g| g.instances.len()).sum();
        // Les pièces restent résidentes une fois visitées. Les compter toutes
        // pour les statistiques, sans recréer un tampon pour toute la carte
        // chaque fois qu'une porte s'ouvre.
        self.stats.instances_total = total as u32;

        // L'ordre de dessin suit les étages de `Layer` : le décor plein remplit d'abord le tampon
        // de profondeur, les décalques du sol se posent dessus, les découpes alpha viennent
        // ensuite en écrivant la profondeur à leur tour, et la vraie translucidité passe en
        // dernier — l'additif tout au bout, puisqu'il ne fait qu'ajouter de la lumière à ce qui
        // est déjà là.
        //
        // Les lots qui écrivent la profondeur sont en outre regroupés par texture : changer de
        // jeu de textures est l'opération la plus chère du dessin, et les lots consécutifs qui
        // partagent la leur n'en demandent qu'un seul. Les translucides, eux, gardent l'ordre du
        // chargement — c'est lui qui décide quelle couche se peint par-dessus quelle autre, et le
        // tri est stable pour le préserver.
        sort_groups(&mut self.groups, |g| (g.location, g.layer, g.blend, Arc::as_ptr(&g.texture) as usize));

        // Le tri vient de renuméroter les lots : l'index des corps rigides ne vaut plus rien et se
        // refait ici. C'est le seul endroit d'où il puisse l'être sans risque, puisque c'est le
        // seul qui touche à l'ordre des lots.
        self.lay_reaches();
        self.lamps.redraw();
        self.tracer.stale = true;
        self.textures.sweep();
        self.temporal.forget();
        self.mobile.clear();
        self.cast.clear();
        self.animated.clear();
        for (number, group) in self.groups.iter().enumerate() {
            if group.particles.is_some() || !group.animation.is_empty() {
                self.animated.push(number);
            }
            for (slot, &body) in group.mobile.iter().enumerate().filter(|(_, body)| **body != props::FIXED) {
                let body = body as usize;
                if self.mobile.len() <= body {
                    self.mobile.resize(body + 1, Vec::new());
                }
                self.mobile[body].push((number as u32, slot as u32));
            }
            if let Some(slot) = group.cast {
                let slot = slot as usize;
                if self.cast.len() <= slot {
                    self.cast.resize(slot + 1, 0);
                }
                self.cast[slot] = number as u32;
            }
        }
    }

    fn lay_reaches(&mut self) {
        self.far_shadow = None;
        self.reaches.clear();
        self.first_reach.clear();
        self.visited.clear();
        for (number, group) in self.groups.iter_mut().enumerate() {
            group.unsee();
            self.first_reach.push(self.reaches.len() as u32);
            self.reaches.extend(group.clusters.iter().map(|cluster| Reach {
                center: cluster.center,
                // Un emplacement de casting change d'occupant, de place et de taille à toute image.
                limit: if group.cast.is_some() || group.fine.is_some() { f32::INFINITY } else { group.visible_to + cluster.radius },
                group: number as u32,
            }));
        }
        self.first_reach.push(self.reaches.len() as u32);
    }

    /// Les lots des lieux regardés qui ont quelque chose à portée, dans l'ordre du dessin.
    fn visit_groups(&mut self, here: [f32; 3], through: Option<[f32; 3]>) {
        for visit in self.visited.drain(..) {
            self.groups[visit.group as usize].unsee();
        }
        self.at_reach.clear();
        let other = self.shown().filter(|&place| place != self.here).zip(through);
        for (place, eye) in std::iter::once((self.here, here)).chain(other) {
            let groups = self.groups_at(place);
            let reaches = self.first_reach[groups.start] as usize..self.first_reach[groups.end] as usize;
            for (rank, reach) in reaches.clone().zip(&self.reaches[reaches]) {
                if self.culling_enabled && distance2(reach.center, eye) > reach.limit * reach.limit {
                    continue;
                }
                let place = self.at_reach.len() as u32;
                self.at_reach.push(rank as u32 - self.first_reach[reach.group as usize]);
                match self.visited.last_mut() {
                    Some(last) if last.group == reach.group => last.clusters.end = place + 1,
                    _ => self.visited.push(Visit { group: reach.group, clusters: place..place + 1 }),
                }
            }
        }
    }

    /// Change le lieu dessiné : le monde extérieur (0) ou une cellule close déjà montée.
    ///
    /// Rien n'est libéré ni retéléversé — les lots de l'ancien lieu restent en mémoire vidéo et
    /// cessent simplement d'être soumis. C'est ce qui rend le retour instantané : ressortir du
    /// saloon ne recharge pas la Mojave, alors que la reconstruire coûterait dix secondes.
    ///
    /// `open` dit qu'on y est à ciel ouvert : le soleil y porte ses ombres.
    pub fn enter(&mut self, location: u16, open: bool) {
        self.far_shadow = None;
        if location != self.here {
            self.trail = Default::default();
            self.effects.bursts.clear();
        }
        self.here = location;
        self.open_air = open;
        self.passage = None;
        self.close_windows();
        self.bring_followers();
    }

    /// Fait passer la porte au corps du joueur, à ses bras et à ce qui se montre devant lui.
    ///
    /// Un lot n'est dessiné que dans son lieu, et ces emplacements gardaient celui de leur première
    /// image : passé en vue extérieure dans une maison, on ressortait invisible.
    fn bring_followers(&mut self) {
        let here = self.here;
        let mut moved = false;
        for group in &mut self.groups {
            if group.location != here && group.cast.is_some_and(|slot| self.followers.iter().any(|own| own.contains(&slot))) {
                group.location = here;
                moved = true;
            }
        }
        if moved {
            self.finalize_scene();
        }
    }

    /// Les fenêtres d'ici ne montrent plus rien d'autre que ce que le jeu y a peint.
    pub fn close_windows(&mut self) {
        self.outlook = None;
        self.beyond.clear();
        self.blend_views();
    }

    /// Ouvre une porte sur un autre lieu.
    pub fn open_door(&mut self, look: windows::Look, place: u16, atmosphere: Atmosphere, lights: Vec<SceneLight>) {
        self.passage = Some(windows::Outlook { place, looks: vec![look], atmosphere, lights, amount: 0.0 });
        self.blend_views();
        self.refresh_sun_shadows();
    }

    /// Où en est son battant, de fermé à ouvert.
    pub fn swing_door(&mut self, open: f32) {
        // En fin de course seulement : avant, les deux battants, qui n'ont pas toujours la même largeur, se
        // verraient l'un à travers l'autre.
        let open = ((open - 0.7) / 0.3).clamp(0.0, 1.0);
        self.swung = open * open * (3.0 - 2.0 * open);
    }

    /// La referme. Rend `false` si elle avait pris la place de ce que montraient les vitres.
    pub fn shut_door(&mut self) -> bool {
        self.passage = None;
        let Some(outlook) = &mut self.outlook else { return false };
        outlook.looks.retain(|look| look.door.is_none());
        self.beyond.clear();
        let kept = !outlook.looks.is_empty();
        match kept {
            true => self.windows.load(&self.device, &outlook.looks),
            false => self.outlook = None,
        }
        self.refresh_sun_shadows();
        kept
    }

    /// Fait tenir ensemble la porte ouverte et les vitres.
    fn blend_views(&mut self) {
        let Some(passage) = &self.passage else { return };
        match &mut self.outlook {
            Some(outlook) if outlook.place == passage.place => {
                outlook.looks.retain(|look| look.door.is_none());
                outlook.looks.extend(passage.looks.iter().cloned());
            }
            outlook => *outlook = Some(passage.clone()),
        }
        if let Some(outlook) = &self.outlook {
            self.windows.load(&self.device, &outlook.looks);
        }
    }

    /// Le lieu que montrent les fenêtres d'ici.
    fn shown(&self) -> Option<u16> {
        self.outlook.as_ref().map(|outlook| outlook.place)
    }

    /// Une vitre à l'écran montre-t-elle l'autre lieu ? La porte ouverte ne compte pas.
    fn paned(&self) -> bool {
        self.beyond.iter().any(|view| view.door.is_none())
    }

    /// Désigne le battant de la porte ouverte, ou le rend au décor : tourné vers l'autre lieu, il se dessine
    /// par-dessus le passage. Voir [`doorway`].
    pub fn mark_leaf(&mut self, bodies: &[u32], open: bool) {
        for &(number, instance) in bodies.iter().filter_map(|&body| self.mobile.get(body as usize)).flatten() {
            let group = &mut self.groups[number as usize];
            if group.particles.is_some() || group.blend != BlendMode::Opaque || group.layer == Layer::Opening {
                continue;
            }
            let flags = &mut group.instances[instance as usize].flags;
            *flags = *flags & !shaders::MATERIAL_PANE | u32::from(open) * shaders::MATERIAL_PANE;
            group.leaf = group.instances.iter().any(|one| one.flags & shaders::MATERIAL_PANE != 0) && group.glass.is_none();
        }
    }

    /// L'œil vient de passer la porte ouverte, et le lieu a changé : la caméra le suit, et l'image d'avant
    /// reste celle d'avant.
    pub fn carry_through(&mut self, seam: &windows::Seam) {
        self.camera.position = seam.carry(self.camera.position);
        self.camera.yaw += seam.turn();
        self.temporal.carry(seam, self.here);
        self.effects.carry(seam);
        self.swap_lights();
    }

    /// Reste-t-il de quoi monter une pièce de plus d'avance ? Une maison de Goodsprings prend 140 Mio, et
    /// reste montée avec ce qu'on y a déplacé. Au-delà de trois cinquièmes de la carte, on attend que la
    /// porte s'ouvre : le décor se relirait plus petit (`hold_memory`) pour des pièces où l'on n'ira pas.
    /// Les textures proches ne comptent pas, elles cèdent leur place.
    pub fn has_room(&self) -> bool {
        self.lasting * 5 < self.video_memory * 3
    }

    fn groups_at(&self, place: u16) -> std::ops::Range<usize> {
        location_range(&self.groups, place, |group| group.location)
    }

    /// La sphère de chaque vitre du dehors.
    pub fn glass(&self) -> Vec<([f32; 3], f32)> {
        let panes = self.groups.iter().filter(|group| group.location == 0 && group.glass.is_some());
        panes.flat_map(|group| group.instance_spheres.iter().copied()).collect()
    }

    /// Ouvre sur une pièce les vitres d'une maison, vues de la rue.
    pub fn look_in(
        &mut self,
        panes: &[([f32; 3], f32)],
        looks: Vec<windows::Look>,
        place: u16,
        atmosphere: Atmosphere,
        lights: Vec<SceneLight>,
    ) {
        for group in self.groups.iter_mut().filter(|group| group.location == 0 && group.glass.is_some()) {
            for (instance, sphere) in group.instances.iter_mut().zip(&group.instance_spheres) {
                instance.flags &= !shaders::MATERIAL_PANE;
                if panes.contains(sphere) {
                    instance.flags |= shaders::MATERIAL_PANE;
                }
            }
        }
        self.windows.load(&self.device, &looks);
        self.outlook = Some(windows::Outlook { place, looks, atmosphere, lights, amount: 0.0 });
        self.blend_views();
    }

    /// Les vitres d'une maison, triangle par triangle, dans le monde.
    pub fn facade_glass(&self, facade: &windows::Facade) -> Vec<windows::Triangle> {
        let mut found = Vec::new();
        for group in self.groups.iter().filter(|group| group.location == 0) {
            let Some(triangles) = &group.glass else { continue };
            for (instance, sphere) in group.instances.iter().zip(&group.instance_spheres) {
                if facade.panes.contains(sphere) {
                    let place = |p| world::transform_point(&instance.model_matrix, p);
                    found.extend(triangles.iter().map(|triangle| triangle.map(place)));
                }
            }
        }
        found
    }

    /// De combien les vitres sont ouvertes, de 0 à 1.
    pub fn open_windows(&mut self, amount: f32) {
        if let Some(outlook) = &mut self.outlook {
            outlook.amount = amount;
        }
    }

    /// Ouvre les fenêtres de la pièce où l'on vient d'entrer.
    pub fn look_out(&mut self, outlook: windows::Outlook) {
        if outlook.looks.iter().all(|look| look.openings.is_empty()) {
            return;
        }
        // Les morceaux du bâtiment, à effacer un peu au-delà des vitres. Le sol et les personnages
        // n'en sont jamais ; un décor lointain, si : c'est la même façade en plus grossier.
        let is_shell = outlook.shell();
        for group in self.groups.iter_mut().filter(|g| g.location == 0 && g.cast.is_none() && g.particles.is_none()) {
            for (instance, &(centre, radius)) in group.instances.iter_mut().zip(&group.instance_spheres) {
                let shell = instance.flags & shaders::MATERIAL_GROUND == 0 && is_shell(centre, radius);
                instance.flags = instance.flags & !shaders::MATERIAL_SHELL | u32::from(shell) * shaders::MATERIAL_SHELL;
            }
        }
        self.windows.load(&self.device, &outlook.looks);
        self.outlook = Some(outlook);
        self.blend_views();
    }

    /// Le ciel qu'on voit par les fenêtres : il change d'heure pendant qu'on est dedans.
    pub fn set_outside_atmosphere(&mut self, atmosphere: Atmosphere) {
        if let Some(outlook) = self.outlook.as_mut().filter(|outlook| outlook.place == 0) {
            outlook.atmosphere = atmosphere;
        }
    }

    /// D'où l'on voit l'autre lieu, si une fenêtre était à l'écran à la dernière image.
    pub fn eye_beyond(&self) -> Option<[f32; 3]> {
        self.beyond.last().map(|view| view.camera.position)
    }

    /// L'œil porté dans le lieu que montrent les fenêtres, qu'elles soient à l'écran ou non.
    pub fn carried_eye(&self) -> Option<[f32; 3]> {
        self.outlook.as_ref()?.looks.last().map(|look| look.seam.carry(self.camera.position))
    }

    pub fn group_count(&self) -> usize {
        self.groups.len()
    }

    /// Attend ce que des fils préparent encore, pour qu'une capture n'en dépende pas.
    pub fn settle_textures(&mut self) {
        self.update_textures(true);
        self.slim_down(true);
    }

    fn update_textures(&mut self, wait: bool) {
        self.textures.fills.settle(&self.queue, wait);
        // Des textures arrivent encore, d'une autre qualité : attendre qu'elles y soient toutes.
        if self.quality.textures.is_some() {
            return;
        }
        self.textures.poll_near(&self.device, &self.queue, &mut self.groups, self.camera.position, self.here, wait);
    }

    /// Nombre de grappes du premier étage de culling, tous lots confondus.
    pub fn cluster_count(&self) -> usize {
        self.groups.iter().map(|g| g.clusters.len()).sum()
    }

    pub fn is_scene_empty(&self) -> bool {
        self.groups.is_empty()
    }

    // --- Rendu ------------------------------------------------------------------------------

    /// Sélectionne les instances visibles et remplit le buffer d'instances global.
    ///
    /// Deux sélections en une seule boucle : celle du champ de la caméra, et celle des projeteurs
    /// de chaque cascade d'ombre. Les faire séparément coûterait quatre parcours de toutes les
    /// grappes de la carte là où un seul suffit — et ce parcours est déjà le poste dominant du
    /// temps processeur par image.
    fn cull_and_upload_instances(&mut self, preview: bool, phase_margin: f32) {
        self.accustom();
        self.meshes.seal();
        self.slim_down(false);
        self.update_textures(false);
        self.trace_scene();
        // Des lots ont pu s'ajouter depuis le tri. Refaire leurs portées invalide
        // l'ombre du lointain, donc le faire avant de décider s'il faut la redessiner.
        if self.first_reach.len() != self.groups.len() + 1 {
            self.lay_reaches();
        }
        self.beyond = self.outlook.as_ref().map_or_else(Vec::new, |outlook| outlook.views(&self.camera, self.see_through));
        let paned = self.paned();
        // Seul le dehors a des ombres portées, d'où qu'on le regarde.
        self.shadow_frame = match (self.beyond.last(), &self.outlook) {
            _ if self.open_air => self.fit_shadows(&self.camera, &self.atmosphere),
            (Some(view), Some(outlook)) => self.fit_shadows(&view.camera, &outlook.atmosphere),
            _ => None,
        };
        if let Some(far) = self.shadow_frame.as_ref().and_then(|frame| frame.cascades.far_anew.clone()) {
            self.far_shadow = Some(far);
        }
        self.prepare_lamps();
        self.prepare_clouds(preview);
        self.lay_soil(self.camera.position);
        // Les mouvements, le temps et le ciel peuvent changer plusieurs fois entre deux images.
        // Préparer les lumières et envoyer la vue ici, quand la dernière pose est connue.
        let inside = (vec![self.camera.frustum()], self.camera.position, self.write_camera_uniform());
        let through = self
            .write_beyond_uniforms()
            .and_then(|lighting| self.beyond.last().map(|v| (v.camera.position, lighting)))
            .map(|(eye, lighting)| (self.beyond.iter().map(|v| v.frustum).collect::<Vec<_>>(), eye, lighting));
        if let Some(eye) = if self.here == 0 { Some(inside.1) } else { through.as_ref().map(|t| t.1) } {
            self.rocks.update(&self.queue, eye, &self.groups, self.lawn);
        }
        self.visit_groups(inside.1, through.as_ref().map(|t| t.1));
        let shadows = &self.shadow_frame;
        // Depuis une pièce, plusieurs fenêtres peuvent montrer le dehors.
        let grass_shadow = shadows.as_ref()
            .filter(|_| self.culling_enabled && self.open_air && self.beyond.is_empty())
            .map(|frame| frame.cascades.grass_slices(&self.camera, self.height_drawn, world::grass::Trail::REACH));
        self.effects.prepare(&self.camera, &self.queue);
        let dt = self.eyes.elapsed(self.elapsed);
        self.visible_scratch.clear();
        self.dust.unsee();
        for list in &mut self.drawn_groups {
            list.clear();
        }

        let mut drawn = 0u32;
        let (here, shown) = (self.here, self.shown());
        let (lawn, slack) = (self.lawn, self.slack());
        for visit in &self.visited {
            let index = visit.group as usize;
            let at_reach = &self.at_reach[visit.clusters.start as usize..visit.clusters.end as usize];
            let group = &mut self.groups[index];
            let start = self.visible_scratch.len() as u32;

            group.panes = 0..0;
            if group.active == 0 {
                group.ranges = std::array::from_fn(|_| 0..0);
                continue;
            }
            let seen = if group.location == here { Some(&inside) } else { through.as_ref().filter(|_| Some(group.location) == shown) };
            let Some(&(ref frusta, eye, ref lighting)) = seen else {
                group.ranges = std::array::from_fn(|_| 0..0);
                continue;
            };

            eyes::update(lighting, dt, group.eye_point, &mut group.instances[..group.active], &group.instance_spheres);

            let slims = !group.coarse.levels.is_empty() && !group.leaf;
            if self.culling_enabled {
                // Borne supérieure de la distance acceptée : sur la carte entière, la très grande
                // majorité des instances échouent ici. Ce test est un carré scalaire là où le
                // frustum coûte six produits scalaires, et il vaut donc d'être passé en premier
                // même s'il est moins sélectif.
                let far = if group.visible_to.is_finite() { group.visible_to } else { f32::MAX.sqrt() };
                // En deçà, aucune instance ne peut être en train de se tramer : le lot est soit
                // absent, soit entier.
                let solid_until = group.visible_to - group.fade_band;

                for cluster in at_reach.iter().map(|&rank| &group.clusters[rank as usize]) {
                    // Les lots de particules ne remplissent qu'un préfixe de leurs emplacements.
                    let end = cluster.range.end.min(group.active);
                    if cluster.range.start >= end {
                        continue;
                    }

                    let limit = far + cluster.radius;
                    if distance2(cluster.center, eye) > limit * limit {
                        continue;
                    }
                    // Une maison vue par plusieurs fenêtres a un champ par passage : on garde
                    // ce que l'un d'eux voit.
                    if !frusta.iter().any(|f| f.intersects_sphere(cluster.center, cluster.radius)) {
                        continue;
                    }
                    // La sphère reste celle du bloc pour le LOD. Cette boîte ne sert
                    // qu'à la vue directe, jamais aux fenêtres ni aux ombres.
                    if group.location == here
                        && let [tile] = group.instances.as_slice()
                        && tile.flags & !shaders::MATERIAL_BORDER == shaders::MATERIAL_GROUND
                        && tile.model_matrix == InstanceRaw::default().model_matrix
                        && !camera::ground_in_view(&lighting.view_proj, group.bounds, phase_margin)
                    {
                        continue;
                    }
                    let distance = distance2(cluster.center, eye).sqrt();

                    // Grappe entièrement dans le champ, et entièrement dans la plage où le lot se
                    // dessine en plein : aucune de ses instances ne peut être écartée ni tramée.
                    // On recopie le bloc sans l'examiner — c'est le cas courant du décor proche,
                    // et il remplace soixante-quatre tests par un `memcpy`.
                    if group.visible_from <= 0.0
                        && !group.grass
                        && !slims
                        && group.foliage.is_none()
                        && distance + cluster.radius <= solid_until
                        && frusta.iter().any(|f| f.contains_sphere(cluster.center, cluster.radius))
                    {
                        self.visible_scratch
                            .extend_from_slice(&group.instances[cluster.range.start..end]);
                        continue;
                    }

                    for index in cluster.range.start..end {
                        let (center, radius) = group.instance_spheres[index];
                        let squared = distance2(center, eye);
                        let limit = far + radius;
                        if squared > limit * limit {
                            continue;
                        }
                        if group.grass {
                            let mut instance = group.instances[index];
                            let surface = (squared.sqrt() - radius).max(0.0);
                            if let Some(lod_fade) = lawn.fade(instance.lod_fade, surface)
                                && frusta.iter().any(|f| f.intersects_sphere(center, radius))
                            {
                                instance.lod_fade = lod_fade;
                                self.trail.bend(&mut instance, surface);
                                self.visible_scratch.push(instance);
                            }
                            continue;
                        }
                        if !frusta.iter().any(|f| f.intersects_sphere(center, radius)) {
                            continue;
                        }

                        // La distance se mesure au plus proche de la sphère englobante : sur une
                        // cellule de terrain de 4096 unités, prendre son centre ferait basculer le
                        // niveau de détail alors qu'on a déjà les pieds dessus.
                        //
                        // Le plancher à zéro n'est pas cosmétique : dès que la caméra entre dans la
                        // sphère — ce qui arrive en permanence quand on marche sur le terrain — la
                        // soustraction passe sous zéro, et la comparaison à `visible_from` écartait
                        // alors la cellule qu'on a sous les pieds. C'est ce qui faisait disparaître
                        // le sol et les gros objets quand on s'en approchait.
                        let surface = (squared.sqrt() - radius).max(0.0);
                        let lod_fade = if group.pieced {
                            let Some(fade) = piece_fade(group.visible_from, squared.sqrt(), radius) else { continue };
                            fade
                        } else if surface < group.visible_from || surface > group.visible_to {
                            continue;
                        } else {
                            group.lod_fade(surface)
                        };

                        let mut instance = InstanceRaw { lod_fade, ..group.instances[index] };
                        if let Some(detail) = group.foliage {
                            let Some(fade) = detail.fade(&instance, eye, surface, lod_fade) else { continue };
                            instance.lod_fade = fade;
                        }
                        let version = if slims { group.coarse.pick(&instance.model_matrix, surface * slack) } else { 0 };
                        match version.checked_sub(1) {
                            None => self.visible_scratch.push(instance),
                            Some(slim) => self.slim_scratch[slim].push(instance),
                        }
                    }
                }
            } else if !matches!(group.foliage, Some(trees::Detail::Panels(_))) {
                self.visible_scratch.extend_from_slice(&group.instances[..group.active]);
            }

            group.cuts[0] = coarse::append(&mut self.visible_scratch, &mut self.slim_scratch);

            // Des vitres d'une pièce, la poussière du dehors ne se voit pas : la passe suit l'œil d'ici.
            if let Some(cloud) = group.cloud {
                for instance in self.visible_scratch.drain(start as usize..).filter(|_| group.location == here) {
                    self.dust.see(cloud, &instance, eye);
                }
                group.ranges = std::array::from_fn(|_| 0..0);
                continue;
            }

            let end = self.visible_scratch.len() as u32;
            group.ranges[0] = start..end;
            if start != end {
                self.drawn_groups[0].push(index);
            }
            if through.is_some() && group.location == here {
                // Les vitres ouvertes d'abord : elles ont leur propre pipeline, et leurs voisines
                // du même modèle gardent celui du décor.
                if group.layer == Layer::Opening {
                    group.panes = if paned { start..end } else { start..start };
                } else if group.glass.is_some() || group.leaf {
                    let seen = &mut self.visible_scratch[start as usize..];
                    seen.sort_by_key(|instance| instance.flags & shaders::MATERIAL_PANE == 0);
                    let open = seen.partition_point(|instance| instance.flags & shaders::MATERIAL_PANE != 0);
                    group.panes = start..start + open as u32;
                }
            }
            drawn += end - start;

            // --- Projeteurs d'ombre ---
            //
            // La sélection n'est pas celle du champ de vue : un rocher hors champ projette
            // parfaitement son ombre dans l'image, et c'est même le cas le plus courant quand le
            // soleil est dans le dos. Le critère est la boîte de la cascade, prolongée du côté
            // de l'astre pour attraper ce qui surplombe.
            //
            // Les trois cascades se remplissent d'un même parcours, chacune dans son propre
            // tampon : le changement de repère vers la lumière est alors payé une fois par
            // instance et non trois — les cascades partagent leur rotation, seule leur boîte
            // diffère. Les tampons sont recopiés bout à bout juste après, pour que les plages du
            // lot restent contiguës dans le tampon d'instances.
            let Some(frame) = shadows.as_ref().filter(|_| group.casts_shadow() && (through.is_none() || group.location == 0)) else {
                group.ranges[1..].fill(0..0);
                continue;
            };
            let slices = match &grass_shadow {
                Some(slices) if group.trim_near_shadows(here, self.shadows.apart) => slices,
                _ => &frame.cascades.slices,
            };
            for list in &mut self.shadow_scratch {
                list.clear();
            }
            // Comme dans wanted, un bit par carte. Seule la première ne
            // peut pas partager le début de la plage de sa voisine.
            let mut shares = if group.grass && !slims {
                (1..shadow::CASCADES).fold(0u32, |mask, i| mask | (1 << i))
            } else {
                0
            };
            for cluster in at_reach.iter().map(|&rank| &group.clusters[rank as usize]) {
                let last = cluster.range.end.min(group.active);
                if cluster.range.start >= last {
                    continue;
                }
                // Une touffe cesse de projeter à mi-fondu, au plus tard. La sphère contient
                // celles de toute la grappe. Laisser une unité de marge pour les arrondis.
                if group.grass {
                    let limit = group.visible_to - group.fade_band * 0.5 + cluster.radius + 1.0;
                    if distance2(cluster.center, eye) > limit * limit {
                        continue;
                    }
                }
                // Quelles cascades cette grappe peut-elle intéresser ? Une grappe dont même
                // la plus grosse instance ne couvrirait pas un texel n'en intéresse aucune —
                // et sur le semis d'herbe et les cailloux, qui font l'essentiel des instances
                // de la carte, ce seul test écarte tout.
                let at = frame.cascades.to_light(cluster.center);
                let mut wanted = 0u32;
                for (slot, cascade) in slices.iter().enumerate() {
                    let useful = cluster.max_radius >= cascade.min_caster
                        && (slot != shadow::FAR || frame.cascades.far_anew.is_some() && !group.grass)
                        && cascade.accepts(at, cluster.radius);
                    wanted |= u32::from(useful) << slot;
                }
                if wanted == 0 {
                    continue;
                }

                for index in cluster.range.start..last {
                    let (center, radius) = group.instance_spheres[index];
                    // Le niveau de détail se choisit toujours d'après la caméra : c'est la
                    // version qu'on voit qui doit projeter, sans quoi l'ombre et l'objet
                    // cesseraient de coïncider.
                    let surface = (distance2(center, eye).sqrt() - radius).max(0.0);
                    if !group.casts_at(surface, index, eye) || group.grass && !lawn.casts(group.instances[index].lod_fade, surface) {
                        continue;
                    }
                    let at = frame.cascades.to_light(center);
                    // Déterminer les cartes avant de préparer la copie. Le vent et les
                    // pas plient la même touffe de la même façon pour chacune d'elles.
                    let mut hit = 0u32;
                    let mut instance = group.instances[index];
                    for (slot, cascade) in slices.iter().enumerate() {
                        if wanted & (1 << slot) == 0 || !cascade.accepts(at, radius) {
                            continue;
                        }
                        // Les lots de base du terrain sont déjà en coordonnées monde.
                        if self.culling_enabled
                            && instance.flags == shaders::MATERIAL_GROUND
                            && instance.model_matrix == InstanceRaw::default().model_matrix
                            && !cascade.overlaps_ground(group.bounds)
                        {
                            continue;
                        }
                        hit |= 1 << slot;
                    }
                    if hit == 0 {
                        continue;
                    }
                    if group.grass {
                        self.trail.bend_shadow(&mut instance, surface, group.grass_hold);
                        if !slims {
                            world::grass::cast(&mut self.shadow_scratch, &mut shares, hit, instance);
                            continue;
                        }
                    } else {
                        instance.lod_fade = 1.0;
                    }
                    // Le décor et les éventuels détails réduits gardent des plages
                    // séparées. Parcourir les bits dans l'ordre des cartes.
                    while hit != 0 {
                        let slot = hit.trailing_zeros() as usize;
                        hit &= hit - 1;
                        let cascade = &slices[slot];
                        // Une ombre n'a pas besoin d'être plus fine que sa carte, ni que l'objet à l'écran.
                        let allowed = (surface * slack).max(cascade.texel * coarse::TEXELS);
                        let version = if slims { group.coarse.pick(&instance.model_matrix, allowed) } else { 0 };
                        match version.checked_sub(1) {
                            None => self.shadow_scratch[slot].push(instance),
                            Some(slim) => self.slim_shadows[slot][slim].push(instance),
                        }
                    }
                }
            }
            let mut start = self.visible_scratch.len() as u32;
            for (slot, list) in self.shadow_scratch.iter().enumerate() {
                if shares & (1 << slot) == 0 {
                    start = self.visible_scratch.len() as u32;
                }
                self.visible_scratch.extend_from_slice(list);
                group.cuts[1 + slot] = coarse::append(&mut self.visible_scratch, &mut self.slim_shadows[slot]);
                group.ranges[1 + slot] = start..self.visible_scratch.len() as u32;
                if !group.ranges[1 + slot].is_empty() {
                    self.drawn_groups[1 + slot].push(index);
                }
            }
        }

        self.dust.write(&self.queue, &self.camera_buffer);

        // Les ombres peuvent recopier plusieurs fois une instance. La taille
        // utile est connue ici, une fois les trois cascades et la vue réunies.
        if !self.visible_scratch.is_empty() {
            Self::write_growing(
                &self.device,
                &self.queue,
                &mut self.instance_buffer,
                "Instance Buffer",
                cull::INSTANCES,
                bytemuck::cast_slice(&self.visible_scratch),
            );
        }
        self.stats.instances_drawn = drawn;

        // Les cascades recadrées pour cette image ont déjà alimenté l’uniforme de la scène.
        if let Some(frame) = shadows.as_ref() {
            let wind = shadow_wind(self.open_air, &inside.2, through.as_ref().map(|view| &view.2));
            for (slot, cascade) in frame.cascades.slices.iter().enumerate() {
                let uniform = CascadeUniform { view_proj: cascade.view_proj, wind };
                self.queue.write_buffer(
                    &self.shadows.cascade_buffers[slot],
                    0,
                    bytemuck::cast_slice(&[uniform]),
                );
            }
        }
        self.plan_draws();
        self.gather_motion();
    }

    /// Le ciel qu'on voit, d'ici ou par une fenêtre. Le ciel d'origine garde ses nuages peints.
    fn prepare_clouds(&mut self, preview: bool) {
        let sky = match (self.beyond.last(), &self.outlook) {
            _ if self.sky_mode != SkyMode::Atmosphere => None,
            _ if self.here == 0 => Some((&self.atmosphere, self.camera.position)),
            (Some(view), Some(outlook)) if outlook.place == 0 => Some((&outlook.atmosphere, view.camera.position)),
            _ => None,
        };
        let eye = sky.map_or([0.0; 3], |(_, eye)| eye);
        self.clouds.prepare(&self.queue, sky.map(|(sky, _)| sky), eye, preview);
    }

    /// L'astre qui porte les ombres de cette image, et les cascades cadrées sur lui.
    ///
    /// Le soleil le jour, la lune la nuit. Les deux ne sont jamais hauts en même temps — la lune
    /// du jeu suit l'arc du soleil douze heures plus tard — et le shader d'éclairage les traite
    /// déjà comme un unique terme directionnel : une seule carte suffit donc pour les deux.
    ///
    /// Le choix se fait sur le produit « ce que l'astre éclaire » x « à quelle hauteur il est ».
    /// C'est ce qui rend le relais continu au crépuscule : quand le soleil passe l'horizon, son
    /// terme s'annule par la hauteur, celui de la lune est encore presque nul par la visibilité,
    /// et les ombres sont éteintes des deux côtés de la bascule. Elles ne reviennent qu'une fois
    /// la lune franchement établie, dans sa direction à elle.
    fn fit_shadows(&self, camera: &Camera, sky: &Atmosphere) -> Option<ShadowFrame> {
        if !self.shadows.enabled() {
            return None;
        }
        let lighting = night::Lighting::new(sky);
        let candidates = [
            (sky.sun_direction, lighting.sun),
            (sky.moon_direction, lighting.moon),
        ];
        let total: f32 = candidates.iter().map(|(_, weight)| weight).sum();
        let (light, score) = candidates
            .map(|(direction, weight)| (direction, weight * shadow::strength(direction[2])))
            .into_iter()
            .fold(([0.0, 0.0, 1.0], 0.0), |best, next| if next.1 > best.1 { next } else { best });

        // La force est la part de directionnelle que cet astre porte à lui seul : au crépuscule,
        // là où les deux comptent, aucun des deux n'a le droit d'ombrer la lumière de l'autre.
        let strength = score / total.max(1e-4);
        if strength <= 1e-3 {
            return None;
        }
        Some(ShadowFrame {
            cascades: shadow::Cascades::fit(camera, light, self.shadows.resolution, self.far_shadow.as_ref()),
            light,
            strength,
        })
    }

    /// Remplit les cartes d'ombre : une passe par cascade, profondeur seule.
    ///
    /// Rien n'y est calculé — ni couleur, ni éclairage, ni brouillard. Les lots sont parcourus
    /// dans l'ordre où `finalize_scene` les a rangés, si bien que tout le décor plein passe
    /// d'abord sous un unique pipeline sans étage de fragments, et que les découpes alpha, qui
    /// seules ont besoin de leur texture, viennent groupées derrière.
    fn encode_shadows(&self, encoder: &mut wgpu::CommandEncoder) -> u32 {
        let mut calls = self.encode_lamps(encoder);
        if self.shadow_frame.is_none() || self.groups.is_empty() {
            return calls;
        }

        let kept = self.shadow_frame.as_ref().is_some_and(|frame| frame.cascades.far_anew.is_none());
        for slot in 0..self.shadows.slices.len() {
            if kept && slot % shadow::CASCADES == shadow::FAR {
                continue;
            }
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Carte d'ombre"),
                // Aucune couleur : seule la profondeur est écrite, et c'est tout ce qu'on lira.
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.shadows.slices[slot],
                    depth_ops: Some(wgpu::Operations {
                        // 1 = infiniment loin, donc « rien devant » : c'est la valeur qui laisse
                        // le ciel entier atteindre le sol.
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                occlusion_query_set: None,
                multiview_mask: None,
                timestamp_writes: None,
            });

            pass.set_bind_group(0, &self.shadows.cascade_binds[slot % shadow::CASCADES], &[]);
            pass.set_vertex_buffer(1, self.instance_buffer.slice(..));

            calls += self.draw_shadows(&mut pass, slot);
        }
        calls
    }

    /// Enregistre la passe de rendu de la scène dans `encoder`.
    fn encode_scene(&self, encoder: &mut wgpu::CommandEncoder, targets: &Targets) -> FrameStats {
        let mut stats = FrameStats {
            instances_drawn: self.stats.instances_drawn,
            instances_total: self.stats.instances_total,
            ..Default::default()
        };
        let (main, read) = (&targets.layers, &self.shadows.read);
        let Some(shown) = self.shown().filter(|_| !self.beyond.is_empty()) else {
            self.encode_place(encoder, main, &self.camera_bind_group, self.here, read, None, None, &mut stats);
            return stats;
        };
        let through = targets.through.get_or_init(|| Through::new(&self.device, &self.post, main));
        let size = main.water.scene.size();
        let masked = self.shadows.read_through(&self.device, &through.mask);
        for (rank, (view, (_, frame))) in self.beyond.iter().zip(&self.windows.frames).enumerate() {
            let scissor = view.scissor(size.width, size.height);
            self.encode_openings(encoder, &through.mask, view);
            let glance = Glance { scissor, look: view.look, first: rank == 0 };
            self.encode_place(encoder, &through.layers, frame, shown, &masked, Some(glance), None, &mut stats);
        }
        self.encode_place(encoder, main, &self.camera_bind_group, self.here, read, None, Some(&through.bind), &mut stats);
        if let Some(view) = self.beyond.iter().find(|view| view.door.is_some()) {
            self.encode_threshold(encoder, main, through, view, size);
            stats.draw_calls += 1;
            if self.effects.any() {
                let mut pass = water::add_to(encoder, main);
                self.effects.draw(&mut pass, &self.camera_bind_group, &mut stats);
            }
        }
        stats
    }

    /// Donne à ce qu'on voit par la porte sa vraie profondeur et ses normales. Elle était à celle du seuil,
    /// pour cacher la façade derrière lui ; l'occlusion et l'anticrénelage la veulent juste, sinon les
    /// coins de la pièce s'assombriraient d'un coup au moment d'entrer.
    fn encode_threshold(&self, encoder: &mut wgpu::CommandEncoder, main: &Layers, through: &Through, view: &windows::View, size: wgpu::Extent3d) {
        encoder.copy_texture_to_texture(main.depth.texture().as_image_copy(), through.kept.texture().as_image_copy(), size);
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Fond de la porte"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &main.surface,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &main.depth,
                depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store }),
                stencil_ops: None,
            }),
            occlusion_query_set: None,
            multiview_mask: None,
            timestamp_writes: None,
        });
        let [x, y, width, height] = view.scissor(size.width, size.height);
        pass.set_scissor_rect(x, y, width, height);
        pass.set_pipeline(&self.windows.threshold);
        pass.set_bind_group(0, &self.camera_bind_group, &[]);
        pass.set_bind_group(1, &through.kept_bind, &[]);
        pass.set_bind_group(2, &through.bind, &[]);
        self.windows.draw(&mut pass, view.look);
    }

    /// Inscrit la profondeur des vitres, et rien d'autre.
    fn encode_openings(&self, encoder: &mut wgpu::CommandEncoder, mask: &wgpu::TextureView, view: &windows::View) {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Masque des fenêtres"),
            color_attachments: &[],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: mask,
                depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Store }),
                stencil_ops: None,
            }),
            occlusion_query_set: None,
            multiview_mask: None,
            timestamp_writes: None,
        });
        pass.set_pipeline(if view.door.is_some() { &self.windows.doorway[0] } else { &self.windows.mask });
        pass.set_bind_group(0, &self.camera_bind_group, &[]);
        self.windows.draw(&mut pass, view.look);
    }

    /// Dessine un lieu : celui où l'on est, ou celui que montrent ses fenêtres.
    #[allow(clippy::too_many_arguments)]
    fn encode_place(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        targets: &Layers,
        frame: &wgpu::BindGroup,
        place: u16,
        read: &wgpu::BindGroup,
        glance: Option<Glance>,
        panes: Option<&wgpu::BindGroup>,
        stats: &mut FrameStats,
    ) {
        let scissor = glance.as_ref().map(|glance| glance.scissor);
        // Les vues d'une même image se complètent : la première efface, les autres s'ajoutent. Un
        // fond transparent dit aux vitres où aucune n'est passée.
        let keep = glance.as_ref().is_some_and(|glance| !glance.first);
        let ground = if glance.is_some() { wgpu::Color::TRANSPARENT } else { wgpu::Color::BLACK };

        // La vue principale pose d'abord sa profondeur, et la carte trie d'après elle.
        let ahead = glance.is_none() && self.encode_ahead(encoder, targets, stats);
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Render Pass"),
            color_attachments: &[
                Some(wgpu::RenderPassColorAttachment {
                    view: &targets.scene,
                    depth_slice: None,
                    resolve_target: None,
                    // Le ciel repeint chaque pixel, mais pas quand la scène est vide et que seul
                    // le triangle de secours s'affiche : on efface, la cible étant de toute façon
                    // hors écran et jamais présentée telle quelle.
                    ops: wgpu::Operations {
                        load: if keep { wgpu::LoadOp::Load } else { wgpu::LoadOp::Clear(ground) },
                        store: wgpu::StoreOp::Store,
                    },
                }),
                Some(wgpu::RenderPassColorAttachment {
                    view: &targets.surface,
                    depth_slice: None,
                    resolve_target: None,
                    // Zéro = ni normale ni ambiance, donc rien à occulter. C'est la valeur que
                    // gardent les pixels où seul du translucide s'est posé.
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                }),
            ],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &targets.depth,
                depth_ops: Some(wgpu::Operations {
                    load: if keep || ahead { wgpu::LoadOp::Load } else { wgpu::LoadOp::Clear(1.0) },
                    // Conservée, et non jetée à la fin de la passe : l'occlusion ambiante la relit
                    // comme une texture. C'est elle qui porte toute la géométrie de la scène.
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            occlusion_query_set: None,
            multiview_mask: None,
            timestamp_writes: None,
        });

        pass.set_bind_group(0, frame, &[]);
        if let Some([x, y, width, height]) = scissor {
            pass.set_scissor_rect(x, y, width, height);
        }

        // Le ciel en premier : il donne le fond sur lequel le brouillard fera fondre le décor
        // lointain, et son dégradé doit être exactement la couleur vers laquelle celui-ci tend.
        // En intérieur, le fond est la brume de la pièce, sans astre.
        let sky = match (place, self.sky_mode) {
            (0, SkyMode::Atmosphere) if ahead => &self.cull.sky[1],
            // Une seconde vue du dehors ne repeint pas le décor de la première.
            (0, SkyMode::Atmosphere) if keep => &self.cull.sky[1],
            _ if ahead || keep => &self.cull.sky[0],
            (0, SkyMode::Atmosphere) => &self.atmosphere_pipeline,
            _ => &self.sky_pipeline,
        };
        // Une pièce vue de la rue n'a pas de ciel : derrière ses murs, il fait noir.
        if let Some(glance) = glance.as_ref().filter(|_| place != 0) {
            let door = self.beyond.iter().any(|view| view.look == glance.look && view.door.is_some());
            pass.set_pipeline(if door { &self.windows.doorway[1] } else { &self.windows.backing });
            pass.set_bind_group(0, &self.camera_bind_group, &[]);
            self.windows.draw(&mut pass, glance.look);
            pass.set_bind_group(0, frame, &[]);
            stats.draw_calls += 1;
        } else {
            pass.set_pipeline(sky);
            pass.set_bind_group(1, &self.sky_textures.bind_group, &[]);
            pass.draw(0..3, 0..1);
            stats.draw_calls += 1;
        }

        if self.groups.is_empty() {
            // Le triangle de secours ne sert qu'à ne pas laisser un écran vide quand le
            // chargement échoue. Derrière un menu, il passerait pour un bug.
            if self.interface.is_empty() {
                pass.set_pipeline(&self.debug_pipeline);
                pass.set_vertex_buffer(0, self.debug_vertex_buffer.slice(..));
                pass.draw(0..self.debug_num_vertices, 0..1);
                stats.draw_calls += 1;
            }
            return;
        }

        // Le buffer d'instances est le même pour toute la scène : le lier une fois suffit, et
        // c'est autant d'appels de moins. À cinq mille lots par image, chaque commande épargnée
        // se voit — le coût du dessin est ici celui de la validation côté processeur, pas celui
        // des triangles.
        pass.set_vertex_buffer(1, self.instance_buffer.slice(..));

        let mut bound = meshes::Bound::default();
        // Les vitres en tête : elles sont pleines, et cachent la façade creuse derrière elles.
        let groups = self.drawn_groups[0].iter().map(|&i| &self.groups[i]).filter(|group| group.location == place);
        if let Some(panes) = panes {
            if let Some(view) = self.beyond.iter().find(|view| view.door.is_some()) {
                pass.set_pipeline(&self.windows.doorway[2]);
                pass.set_bind_group(1, self.textures.default_bind_group().as_ref(), &[]);
                pass.set_bind_group(2, read, &[]);
                pass.set_bind_group(3, panes, &[]);
                self.windows.draw(&mut pass, view.look);
                stats.draw_calls += 1;
            }
            for group in groups.clone().filter(|group| !group.panes.is_empty()) {
                pass.set_pipeline(match group.glass {
                    Some(_) => &self.windows.glass,
                    None if group.leaf => &self.windows.leaf,
                    None => &self.windows.pane,
                });
                pass.set_bind_group(1, group.texture.as_ref(), &[]);
                pass.set_bind_group(2, read, &[]);
                pass.set_bind_group(3, panes, &[]);
                group.draw(&mut pass, &mut bound, group.panes.clone());
                stats.draw_calls += 1;
                stats.triangles += (group.num_indices / 3) * group.panes.len() as u32;
            }
        }

        if ahead {
            self.draw_sieved(&mut pass, read, stats);
            bound = meshes::Bound::default();
        }
        // Les rayons ne connaissent que le lieu où l'on est.
        let traced = self.tracer.pipelines().filter(|_| place == self.here);
        let mut current_pipeline = usize::MAX;
        let mut current_texture = None;
        let mut matter = 1;
        // La passe n'est reprise qu'une fois, par la première nappe ou la première particule.
        let mut resumed = false;
        // L'eau reprend la passe avec une profondeur en lecture seule : tout ce qui l'écrit doit
        // être passé avant. Le tri par `Layer` ne suffit pas à le garantir, car les emplacements
        // des personnages (`reserve_cast`) s'ajoutent après lui, en fin de liste. Chez Doc, une
        // nappe posée précédait ainsi le corps de Doc, et la partie plantait au réveil. D'où deux
        // tours : ce qui précède l'eau, puis l'eau et les translucides, chacun dans son ordre.
        let before_water = groups.clone().filter(|group| group.layer < Layer::Water && !ahead);
        let from_water = groups.filter(|group| group.layer >= Layer::Water);
        for group in before_water.chain(from_water) {
            let range = group.panes.end.max(group.ranges[0].start)..group.ranges[0].end;
            if range.is_empty() {
                continue;
            }
            // Vue de la rue, une pièce a au fond d'autres fenêtres : une vitre n'en montre pas une
            // seconde, elles laissent seulement entrer la couleur du jour.
            let opening = group.layer == Layer::Opening;
            let far_pane = opening && place != self.here;
            // Vitres fermées, le panneau redevient ce que le jeu en a peint : une nappe blanche ou un
            // faux ciel. Celui qui n'a pas d'image n'a jamais été dessiné.
            if opening
                && !far_pane
                && (self.paned() || Arc::ptr_eq(&group.texture, &self.textures.default_bind_group()))
            {
                continue;
            }

            let index = if far_pane {
                usize::MAX - 1
            } else if group.layer == Layer::Water {
                PIPELINE_COUNT
            } else if let Some(system) = &group.particles {
                PIPELINE_COUNT + 1 + system.volume_rank().map_or(usize::from(group.blend == BlendMode::Additive), |rank| 4 + rank)
            } else if group.veil && group.layer == Layer::Translucent {
                PIPELINE_COUNT + 1 + usize::from(group.blend == BlendMode::Additive) + 2 * usize::from(!group.two_sided)
            } else {
                pipeline_index(group.blend, group.two_sided, group.layer.writes_depth())
            };
            if index != current_pipeline {
                // Le tri par Layer rassemble toutes les nappes, puis les transparences. Sans eau
                // ni particule visible, aucune copie et aucune interruption de la passe principale.
                if far_pane {
                    pass.set_pipeline(&self.windows.far);
                } else if index >= PIPELINE_COUNT {
                    if !resumed {
                        drop(pass);
                        pass = water::resume(encoder, targets);
                        pass.set_bind_group(0, frame, &[]);
                        if let Some([x, y, width, height]) = scissor {
                            pass.set_scissor_rect(x, y, width, height);
                        }
                        pass.set_vertex_buffer(1, self.instance_buffer.slice(..));
                        (current_texture, bound, matter) = (None, meshes::Bound::default(), 1);
                        resumed = true;
                    }
                    pass.set_pipeline(match index - PIPELINE_COUNT {
                        0 => traced.map_or(&self.water_pipeline, |(.., water)| water),
                        n => &self.particle_pipelines[n - 1],
                    });
                    pass.set_bind_group(3, &targets.water.bind, &[]);
                } else {
                    pass.set_pipeline(traced.map_or(&self.pipelines[index], |(plain, ..)| &plain[index]));
                }
                // La matière change de place avec les rayons : voir `shaders::traced_model_shader`.
                let rays = self.tracer.bind().filter(|_| traced.is_some() && index <= PIPELINE_COUNT);
                let slot = if rays.is_some() { trace::MATTER_SLOT } else { 1 };
                if slot != std::mem::replace(&mut matter, slot) {
                    current_texture = None;
                    if let Some(rays) = rays {
                        pass.set_bind_group(trace::SCENE_SLOT, rays, &[]);
                    }
                }
                // Les cartes d'ombre valent pour tout le décor, mais elles ne peuvent être
                // posées qu'une fois un pipeline de modèle en place : celui du ciel n'a que deux
                // groupes, et lui succéder invalide tout ce qui était lié au-delà du premier.
                pass.set_bind_group(2, read, &[]);
                current_pipeline = index;
            }

            if current_texture.is_none_or(|old| !Arc::ptr_eq(old, &group.texture)) {
                pass.set_bind_group(matter, group.texture.as_ref(), &[]);
                current_texture = Some(&group.texture);
            }

            stats.draw_calls += 1;
            stats.triangles += (group.num_indices / 3) * range.len() as u32;
            group.draw(&mut pass, &mut bound, range);
        }

        // Les gerbes passent après les nappes pour ne pas se réfracter elles-mêmes.
        if place == self.here {
            // L'anticrénelage compare l'image finie au décor plein pour savoir où des
            // transparences sont passées : il lui faut la copie même sans eau ni particule.
            if !resumed && targets.water.watched {
                drop(pass);
                pass = water::resume(encoder, targets);
                pass.set_vertex_buffer(1, self.instance_buffer.slice(..));
            }
            self.highlight.draw(&mut pass, frame, &self.groups, stats);
            // La brume s'arrête sur le décor : comme les fumées, elle en lit la profondeur.
            if !self.effects.mist.is_empty() {
                if !resumed && !targets.water.watched {
                    drop(pass);
                    pass = water::resume(encoder, targets);
                }
                let nothing = self.textures.default_bind_group();
                pass.set_pipeline(&self.particle_pipelines[4]);
                pass.set_bind_group(0, frame, &[]);
                pass.set_bind_group(1, nothing.as_ref(), &[]);
                pass.set_bind_group(2, read, &[]);
                pass.set_bind_group(3, &targets.water.bind, &[]);
                self.effects.mist.draw(&mut pass, stats);
            }
            // Par une porte ouverte, les gerbes de l'autre lieu attendent qu'il ait sa vraie profondeur.
            if !self.beyond.iter().any(|view| view.door.is_some()) {
                self.effects.draw(&mut pass, frame, stats);
            }
        }
    }

    /// Enchaîne les passes d'après-rendu et pose le résultat sur `output`.
    ///
    /// Le développement est le seul obligatoire : c'est lui qui fait passer la scène hors écran
    /// sur la fenêtre. Occlusion éteinte, ses deux passes de calcul et leur débruitage sautent
    /// purement et simplement — le shader de composition sait alors qu'il ne doit pas lire un
    /// tampon d'occlusion périmé. Bloom éteint, sa pyramide saute de même, et la passe finale
    /// n'ajoutera rien puisque sa force est nulle.
    fn encode_post(&self, encoder: &mut wgpu::CommandEncoder, targets: &Targets, output: Option<&wgpu::TextureView>) -> u32 {
        // (étiquette, pipeline, source, destination, ce qu'on fait de l'existant)
        let clear = wgpu::LoadOp::Clear(wgpu::Color::BLACK);
        let mut steps: Vec<(&str, &wgpu::RenderPipeline, &wgpu::BindGroup, &wgpu::TextureView, wgpu::LoadOp<wgpu::Color>)> =
            Vec::with_capacity(6 + 2 * targets.bloom.len());

        if self.ao_strength > 0.0 {
            steps.push(("Occlusion", &self.post.occlusion, &targets.occlusion_bind, &targets.occlusion[0], clear));
            steps.push(("Débruitage X", &self.post.blur[0], &targets.blur_bind[0], &targets.occlusion[1], clear));
            steps.push(("Débruitage Y", &self.post.blur[1], &targets.blur_bind[1], &targets.occlusion[0], clear));
        }
        let mut calls = 0;
        if self.air_shows() {
            self.encode_air(encoder, &targets.air.0, &targets.air.1);
            calls += 1;
        }
        if self.dust_shows() {
            self.encode_dust(encoder, &targets.dust.0, &targets.dust.1);
            calls += 1;
        }
        let mut turn = 0;
        if let Some(gathered) = targets.gathered.as_ref().filter(|_| self.active_rays() == trace::MOST) {
            calls += self.encode_gathering(encoder, gathered);
            turn = gathered.last();
        }
        let composed = targets.history.as_ref().map_or(&targets.image, |history| &history.fresh);
        steps.push(("Composition", &self.post.composite, &targets.composite_bind[turn], composed, clear));
        if let Some(history) = &targets.history {
            for (label, pipeline, bind, view, load) in steps.drain(..) {
                self.fullscreen(encoder, label, pipeline, bind, view, load);
                calls += 1;
            }
            calls += self.accumulate(encoder, targets, history);
        }
        // Une phase intermédiaire de capture ne garde que son historique.
        // Le bloom et le développement seraient écrasés par la phase suivante.
        let Some(output) = output else {
            debug_assert!(targets.history.is_some());
            return calls;
        };

        if self.bloom > 0.0 {
            // Descente : le seuil réduit l'image de moitié, puis chaque étage moyenne le
            // précédent. Le premier pas ne se distingue que par son pipeline — la source de
            // l'étage `n` est toujours le groupe de rang `n`, l'image occupant le rang zéro.
            for level in 0..targets.bloom.len() {
                let pipeline = match level {
                    0 => &self.post.bloom[SEUIL],
                    _ => &self.post.bloom[DESCENTE],
                };
                steps.push(("Bloom descente", pipeline, &targets.bloom_bind[level], &targets.bloom[level], clear));
            }
            // Remontée : chaque étage grossier s'ajoute à celui d'en dessous, jusqu'à ce que le
            // premier porte la somme de tous. Le mélange du pipeline fait l'addition, d'où le
            // chargement de l'existant au lieu d'un effacement.
            for level in (1..targets.bloom.len()).rev() {
                let source = &targets.bloom_bind[level + 1];
                let into = &targets.bloom[level - 1];
                steps.push(("Bloom remontée", &self.post.bloom[REMONTEE], source, into, wgpu::LoadOp::Load));
            }
        }

        if let Some(fsr) = &targets.fsr {
            steps.push(("Image FSR", &self.post.perceptual, &targets.tonemap_bind, &fsr.small, clear));
            steps.push(("FSR 1 EASU", &self.post.easu, &fsr.easu, &fsr.large, clear));
            steps.push(("FSR 1 RCAS", &self.post.rcas, &fsr.rcas, output, clear));
        } else {
            let develop = if targets.reduced { &self.post.linear } else { &self.post.tonemap };
            steps.push(("Développement", develop, &targets.tonemap_bind, output, clear));
        }

        for (label, pipeline, bind, view, load) in &steps {
            self.fullscreen(encoder, label, pipeline, bind, view, *load);
        }
        calls + steps.len() as u32
    }

    /// Une passe plein écran : trois sommets, deux groupes de liaison, aucun tampon.
    fn fullscreen(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        label: &str,
        pipeline: &wgpu::RenderPipeline,
        bind: &wgpu::BindGroup,
        view: &wgpu::TextureView,
        load: wgpu::LoadOp<wgpu::Color>,
    ) {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some(label),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                // Le triangle couvre l'écran entier : rien à conserver de l'image d'avant, sauf
                // pour la remontée du bloom, qui s'y ajoute.
                ops: wgpu::Operations { load, store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            occlusion_query_set: None,
            multiview_mask: None,
            timestamp_writes: None,
        });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &self.camera_bind_group, &[]);
        pass.set_bind_group(1, bind, &[]);
        pass.draw(0..3, 0..1);
    }

    /// Enregistre le calque 2D dans une seconde passe, par-dessus la scène.
    ///
    /// Une passe séparée plutôt qu'une continuation de la première : l'interface n'a ni test ni
    /// écriture de profondeur, et son ordre de dessin est celui de ses commandes.
    fn encode_interface(&self, encoder: &mut wgpu::CommandEncoder, color_view: &wgpu::TextureView) -> u32 {
        if self.interface.is_empty() {
            return 0;
        }
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Interface"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: color_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            occlusion_query_set: None,
            multiview_mask: None,
            timestamp_writes: None,
        });
        self.interface.encode(&mut pass)
    }

    /// La roulette peut disparaître bien avant la première vue du monde.
    pub fn time_next_image(&mut self, event: &'static str, start: std::time::Instant) {
        self.first_image = std::env::var_os("FNV_CHRONO_CHARGEMENT")
            .is_some_and(|v| v == "1")
            .then(|| (event, start, start.elapsed()));
    }

    /// Rend une image ne contenant que le calque 2D, sur fond noir.
    ///
    /// C'est ce qu'affiche l'écran de chargement : la scène est en cours de construction, ses lots
    /// arrivent un à un et le buffer d'instances n'est dimensionné qu'à la fin — la parcourir
    /// avant n'aurait pas de sens, et déborderait.
    pub fn render_interface_only(&mut self) -> Result<(), FrameError> {
        // Ne pas inclure le temps passé dans un menu qui masque la scène.
        self.first_image = None;
        let draw_calls = Self::present_ui(&self.surface, &self.device, &self.queue, &self.interface)?;
        // Le monde est toujours en mémoire mais aucun de ses triangles n'a été dessiné.
        self.stats = FrameStats { draw_calls, instances_total: self.stats.instances_total, ..Default::default() };
        Ok(())
    }

    /// De quoi redessiner l'attente sans le renderer, parti construire le monde.
    pub fn loading_screen(&self) -> LoadingScreen {
        LoadingScreen {
            lost: false,
            surface: self.surface.clone(),
            device: self.device.clone(),
            queue: self.queue.clone(),
            config: self.config.clone(),
            ui: self.interface.clone(),
            start: std::time::Instant::now(),
            frames: 0,
        }
    }

    /// Pour une capture, sans boucle d'événements : la roulette tourne ici pendant que la
    /// construction du monde se fait à côté.
    pub fn during_loading<T: Send>(&mut self, load: impl FnOnce(&mut Self) -> T + Send) -> T {
        use std::time::{Duration, Instant};
        let mut screen = self.loading_screen();
        std::thread::scope(|scope| {
            let worker = std::thread::Builder::new()
                .name("chargement".into())
                .stack_size(LOADING_STACK)
                .spawn_scoped(scope, move || load(self))
                .expect("création du fil de chargement");
            while !worker.is_finished() {
                let frame = Instant::now();
                screen.present();
                std::thread::sleep(Duration::from_secs_f64(1. / 60.).saturating_sub(frame.elapsed()));
            }
            println!("[Chargement] {} images de la roulette en {:.2?}.", screen.frames, screen.start.elapsed());
            worker.join().unwrap_or_else(|e| std::panic::resume_unwind(e))
        })
    }

    fn present_ui(
        surface: &wgpu::Surface<'_>, device: &wgpu::Device, queue: &wgpu::Queue, ui: &UiRenderer,
    ) -> Result<u32, FrameError> {
        let (output, suboptimal) = acquire(surface)?;
        let view = output.texture.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("Interface Encoder") });

        let calls = {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Interface seule"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                occlusion_query_set: None,
                multiview_mask: None,
                timestamp_writes: None,
            });
            ui.encode(&mut pass)
        };

        queue.submit(std::iter::once(encoder.finish()));
        queue.present(output);
        if suboptimal { Err(FrameError::Outdated) } else { Ok(calls) }
    }

    fn refresh_filter(&mut self) -> bool {
        let refused = self.temporal.upscaling && !self.fsr3_available();
        if refused {
            self.set_scale(self.scale, self.requested_smoothing);
        }
        refused
    }

    pub fn render(&mut self, preview: bool) -> Result<(), FrameError> {
        self.refresh_filter();
        let anew = self.targets.get().is_none();
        self.begin_phase((self.config.width, self.config.height), anew);
        self.cull_and_upload_instances(preview, 0.0);

        let (output, suboptimal) = acquire(&self.surface).inspect_err(|_| {
            self.lamps.not_drawn();
            self.far_shadow = None;
        })?;
        let view = output.texture.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("Render Encoder") });

        self.clouds.encode(&mut encoder);
        let shadow_calls = self.encode_shadows(&mut encoder);
        let targets = self.targets.get_or_init(|| self.make_targets(self.config.width, self.config.height));
        self.stats = self.encode_scene(&mut encoder, targets);
        self.stats.draw_calls += shadow_calls;
        self.stats.draw_calls += self.encode_post(&mut encoder, targets, Some(&view));
        self.stats.draw_calls += self.encode_interface(&mut encoder, &view);
        self.adaptation.encode(&self.device, &mut encoder, &targets.image);

        self.queue.submit(std::iter::once(encoder.finish()));
        self.adaptation.sent();
        self.adaptation.live = true;
        self.queue.present(output);
        if let Some((event, start, ready)) = self.first_image.take() {
            let sent = start.elapsed();
            // Le pilote peut livrer ce rappel plus tard. N'attendre ni le rappel ni l'écran.
            self.queue.on_submitted_work_done(move || {
                use std::io::Write;
                let ms = |d: std::time::Duration| d.as_secs_f64() * 1000.;
                let done = start.elapsed();
                let _ = writeln!(std::io::stdout(),
                    "[Chrono] {event} (ms), préparation {:.2}, présentation demandée {:.2}, rappel GPU {:.2}.",
                    ms(ready), ms(sent), ms(done));
            });
        }
        self.end_phase();
        if suboptimal { Err(FrameError::Outdated) } else { Ok(()) }
    }

    // Hors écran il n'y aura pas forcément d'image suivante. Si FSR 3 refuse
    // le calcul, refaire la prise entière sur des cibles neuves, une seule fois.
    fn with_fallback<T>(&mut self, mut draw: impl FnMut(&mut Self) -> Result<T, &'static str>) -> Result<T, &'static str> {
        self.refresh_filter();
        let first = draw(self);
        if first.is_err() && self.refresh_filter() {
            self.offscreen.check()?;
            return draw(self);
        }
        first
    }

    fn end_offscreen_phase(&mut self) -> Result<(), &'static str> {
        if self.temporal.upscaling && !self.fsr3_available() {
            return Err("échec du filtre FSR 3");
        }
        self.end_phase();
        Ok(())
    }

    /// Conserver le cadrage de la partie même si la lecture de la miniature
    /// ou la mesure échoue. Ne plus soumettre de travail à une carte perdue.
    fn outside_view<T>(
        &mut self, width: u32, height: u32,
        mut draw: impl FnMut(&mut Self) -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        self.offscreen.check()?;
        let previous = self.camera.aspect;
        self.camera.aspect = width as f32 / height as f32;
        self.write_camera_uniform();
        let result = self.with_fallback(|r| r.apart(&mut draw));
        self.camera.aspect = previous;
        if self.offscreen.check().is_ok() {
            self.write_camera_uniform();
        }
        result
    }

    /// Temps moyen par image, mesuré hors écran.
    ///
    /// Comparer deux réglages de niveau de détail demande un chiffre, pas une impression : sans
    /// ça on choisit une distance de bascule à l'intuition. Tout le travail d'une vraie image est
    /// refait à chaque tour — sélection des instances, envoi au GPU, encodage, dessin ; seule la
    /// présentation à l'écran manque.
    pub fn frame_time(&mut self, frames: u32, width: u32, height: u32) -> Result<std::time::Duration, &'static str> {
        let (width, height) = (width.max(1), height.max(1));
        self.outside_view(width, height, |r| r.measure(frames.max(1), width, height))
    }

    fn measure(&mut self, frames: u32, width: u32, height: u32) -> Result<std::time::Duration, &'static str> {
        let color = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Cible de mesure"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.config.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let color_view = color.create_view(&wgpu::TextureViewDescriptor::default());
        // Tout le chemin d'une vraie image, après-rendu compris : mesurer la scène seule
        // donnerait un chiffre qui ne correspond à rien de ce que le joueur voit.
        let targets = self.make_targets(width, height);

        use std::time::{Duration, Instant};

        // Un rappel par soumission, dans l'ordre de la file. Le canal sert
        // pour toute la série, y compris si le pilote finit deux images d'un coup.
        let (send, done) = std::sync::mpsc::channel();
        let run = |renderer: &mut Self| -> Result<_, &'static str> {
            let start = Instant::now();
            renderer.begin_phase((width, height), false);
            renderer.cull_and_upload_instances(false, 0.0);
            let selected = Instant::now();
            let mut encoder = renderer
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("Mesure") });
            renderer.clouds.encode(&mut encoder);
            let shadow_calls = renderer.encode_shadows(&mut encoder);
            renderer.stats = renderer.encode_scene(&mut encoder, &targets);
            renderer.stats.draw_calls += shadow_calls;
            renderer.stats.draw_calls += renderer.encode_post(&mut encoder, &targets, Some(&color_view));
            renderer.adaptation.encode(&renderer.device, &mut encoder, &targets.image);
            let commands = encoder.finish();
            let encoded = Instant::now();
            renderer.queue.submit(std::iter::once(commands));
            renderer.adaptation.sent();
            renderer.end_offscreen_phase()?;
            let send = send.clone();
            renderer.queue.on_submitted_work_done(move || {
                let _ = send.send(());
            });
            Ok([selected - start, encoded - selected, encoded.elapsed()])
        };

        // Une image d'échauffement : la première paie la montée des textures dans le cache GPU.
        run(self)?;
        self.offscreen.wait(&self.device, &done)?;

        // Le processeur et la carte travaillent en parallèle. Isoler les attentes
        // explicites évite de les imputer à l'encodage. La soumission peut elle
        // aussi bloquer dans le pilote. Ces durées ne mesurent pas le temps GPU.
        let mut costs = [Duration::ZERO; 3];
        let mut wait = Duration::ZERO;
        let mut peak = (Duration::ZERO, 1);
        let mut times = crate::bench::samples(frames);
        let mut intervals = crate::bench::samples(frames.saturating_sub(2));
        let start = Instant::now();
        let mut last = start;
        // Deux images en vol au plus, comme la chaîne d'affichage du jeu. Sans cette attente, mille
        // images s'empilaient d'un coup dans la file de la carte, qui ne répondait plus à personne.
        for frame in 1..=frames {
            if frame > 2 {
                let t = Instant::now();
                self.offscreen.wait(&self.device, &done)?;
                wait += t.elapsed();
            }
            let sample = run(self)?;
            let submitted = Instant::now();
            // Une fois la file remplie, l’intervalle entre deux envois montre
            // aussi les ralentissements quand la carte peine à suivre.
            if frame > 2 {
                intervals.push(submitted - last);
            }
            last = submitted;
            for (total, part) in costs.iter_mut().zip(sample) {
                *total += part;
            }
            let work = sample.iter().sum::<Duration>();
            // Même périmètre que le pic. Deux images peuvent finir ensemble,
            // donc une attente de la file ne se rapporte pas à une image précise.
            times.push(work);
            if work > peak.0 {
                peak = (work, frame);
            }
        }
        let t = Instant::now();
        for _ in 0..frames.min(2) {
            self.offscreen.wait(&self.device, &done)?;
        }
        wait += t.elapsed();
        let elapsed = start.elapsed();
        let average = |cost: Duration| cost.as_secs_f64() * 1000.0 / f64::from(frames);
        let [selection, encoding, submit] = costs.map(average);
        let scene = targets.layers.depth.texture().size();
        println!(
            "[Mesure] Scène {} × {} ({} %), sortie {width} × {height}.",
            scene.width, scene.height, self.scale.percent(),
        );
        println!(
            "[Mesure] Temps en ms/image, sélection et envoi {selection:.3}, encodage {encoding:.3}, \
             soumission {submit:.3}, attente explicite {:.3}. Pic hors attente explicite de {:.3} ms à l'image {}.",
            average(wait), peak.0.as_secs_f64() * 1000.0, peak.1,
        );
        crate::bench::report("Rendu hors écran, hors attente explicite", times);
        crate::bench::report("Intervalle entre soumissions, attente comprise", intervals);

        Ok(elapsed / frames)
    }

    /// Rend une image hors écran pour `--screenshot` et renvoie ses pixels RGBA8.
    pub fn render_to_image(&mut self, width: u32, height: u32) -> Result<Vec<u8>, &'static str> {
        self.render_still(width, height, false)
    }

    pub fn render_still(&mut self, width: u32, height: u32, preview: bool) -> Result<Vec<u8>, &'static str> {
        let (width, height) = (width.max(1), height.max(1));
        self.outside_view(width, height, |r| {
            let settings = (r.scale, r.temporal.enabled, r.temporal.upscaling);
            let shot = temporal::for_still(width, settings);
            (r.scale, r.temporal.enabled, r.temporal.upscaling) = shot;
            // Hors de la partie, une première phase sert à mesurer la lumière de l'image.
            let measured = r.adaptation.enabled && !r.adaptation.live;
            let phases = temporal::still_phases(width, height, shot).max(1 + u32::from(measured));
            let targets = r.make_targets(width, height);
            let result = r.capture(width, height, &targets, phases, preview);
            (r.scale, r.temporal.enabled, r.temporal.upscaling) = settings;
            result
        })
    }

    /// L'image suivante d'une suite, avec l'historique que les précédentes ont laissé : exactement
    /// ce qu'afficherait la fenêtre. C'est la seule façon de voir une traînée sur une capture.
    pub fn render_to_reel(&mut self, width: u32, height: u32) -> Result<Vec<u8>, &'static str> {
        self.offscreen.check()?;
        self.with_fallback(|r| {
            let (targets, phases) = r.reel.take().map_or_else(|| {
                r.temporal.restart();
                // La première image de la suite sort déjà à la bonne exposition.
                (r.make_targets(width, height), 1 + u32::from(r.adaptation.enabled && !r.adaptation.live))
            }, |targets| (targets, 1));
            let result = r.capture(width, height, &targets, phases, false);
            r.reel = Some(targets);
            result
        })
    }

    fn capture(&mut self, width: u32, height: u32, targets: &Targets, phases: u32, preview: bool) -> Result<Vec<u8>, &'static str> {
        // On réutilise le format de la surface pour que les pipelines déjà compilés
        // s'appliquent tels quels ; la conversion vers RGBA se fait à la lecture.
        let color = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Capture couleur"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.config.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let color_view = color.create_view(&wgpu::TextureViewDescriptor::default());
        let size = (width, height);
        self.begin_phase(size, false);
        // La sélection sert à toutes les phases de la capture. D'une phase à
        // l'autre la projection peut glisser d'un pixel sur la cible interne.
        let (w, h) = self.scale.size(width, height);
        let margin = if phases > 1 { 2.0 / w.min(h) as f32 } else { 0.0 };
        self.cull_and_upload_instances(preview, margin);

        // `copy_texture_to_buffer` exige des lignes alignées sur 256 octets, contrairement à
        // `write_texture` : on rembourre puis on retire le padding à la lecture.
        let unpadded_row = width * 4;
        let padded_row = unpadded_row.div_ceil(256) * 256;
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Capture staging"),
            size: (padded_row * height) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("Capture Encoder") });
        self.clouds.encode(&mut encoder);
        let shadow_calls = self.encode_shadows(&mut encoder);
        // La scène est figée : on la redessine à chaque phase, avec la même sélection.
        for phase in 1..phases {
            self.encode_scene(&mut encoder, targets);
            self.encode_post(&mut encoder, targets, targets.history.is_none().then_some(&color_view));
            if phase == 1 && !self.adaptation.live {
                self.adaptation.encode(&self.device, &mut encoder, &targets.image);
            }
            self.queue.submit(std::iter::once(encoder.finish()));
            self.accustom_now()?;
            self.end_offscreen_phase()?;
            self.begin_phase(size, false);
            self.write_camera_uniform();
            self.write_beyond_uniforms();
            self.gather_motion();
            encoder = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("Capture Encoder") });
        }
        self.stats = self.encode_scene(&mut encoder, targets);
        self.stats.draw_calls += shadow_calls;
        self.stats.draw_calls += self.encode_post(&mut encoder, targets, Some(&color_view));
        if phases == 1 {
            self.adaptation.encode(&self.device, &mut encoder, &targets.image);
        }
        // Une capture doit montrer ce que le joueur voit, menus compris.
        self.stats.draw_calls += self.encode_interface(&mut encoder, &color_view);
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &color,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_row),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        );
        self.queue.submit(std::iter::once(encoder.finish()));
        self.adaptation.sent();
        self.end_offscreen_phase()?;

        let slice = buffer.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        self.offscreen.wait(&self.device, &rx)?.map_err(|_| "lecture du tampon de capture impossible")?;

        let mapped = slice.get_mapped_range().map_err(|_| "accès au tampon de capture impossible")?;
        let bgra = self.config.format == wgpu::TextureFormat::Bgra8UnormSrgb
            || self.config.format == wgpu::TextureFormat::Bgra8Unorm;

        let mut pixels = Vec::with_capacity((unpadded_row * height) as usize);
        for row in 0..height {
            let start = (row * padded_row) as usize;
            let line = &mapped[start..start + unpadded_row as usize];
            if bgra {
                for px in line.chunks_exact(4) {
                    pixels.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
                }
            } else {
                pixels.extend_from_slice(line);
            }
        }

        drop(mapped);
        buffer.unmap();

        Ok(pixels)
    }
}

fn depth_state(writes_depth: bool) -> wgpu::DepthStencilState {
    wgpu::DepthStencilState {
        format: DEPTH_FORMAT,
        // Les surfaces vraiment translucides n'écrivent pas la profondeur : sinon la première
        // dessinée masquerait celles derrière elle, quel que soit leur ordre. Les découpes alpha,
        // elles, l'écrivent comme n'importe quel mur — voir `Layer`.
        depth_write_enabled: Some(writes_depth),
        // `LessEqual` et non `Less` pour celles qui n'écrivent pas : les couches peintes du
        // terrain partagent *exactement* les sommets de la texture de base qu'elles recouvrent,
        // donc exactement sa profondeur. Avec un test strict, aucune route ne passerait le test.
        depth_compare: Some(match writes_depth {
            true => wgpu::CompareFunction::Less,
            false => wgpu::CompareFunction::LessEqual,
        }),
        stencil: wgpu::StencilState::default(),
        bias: wgpu::DepthBiasState::default(),
    }
}

/// Les deux attachements de la passe de scène.
///
/// `writes_surface` dit si le lot **décrit une surface**. Le décor plein et les découpes alpha
/// oui : ce sont eux qui remplissent le tampon de profondeur, donc eux que l'occlusion ira
/// interroger. Le verre, la fumée et les halos non — ils se posent par-dessus sans rien cacher,
/// et la normale d'un panneau de fumée ne veut rien dire. On leur coupe l'écriture du second
/// attachement, ce qui leur fait hériter de la surface qu'ils voilent : une vitre devant un
/// recoin sombre s'assombrit avec lui, ce qui est exactement ce qu'on veut.
fn scene_targets(blend: wgpu::BlendState, writes_surface: bool) -> [Option<wgpu::ColorTargetState>; 2] {
    [
        Some(wgpu::ColorTargetState {
            format: SCENE_FORMAT,
            blend: Some(blend),
            write_mask: wgpu::ColorWrites::ALL,
        }),
        Some(wgpu::ColorTargetState {
            format: SURFACE_FORMAT,
            blend: Some(wgpu::BlendState::REPLACE),
            write_mask: match writes_surface {
                true => wgpu::ColorWrites::ALL,
                false => wgpu::ColorWrites::empty(),
            },
        }),
    ]
}

/// Un pipeline de particules et de voiles : profondeur lue sans être écrite, et le
/// quatrième groupe de liaisons de l'eau pour lire celle du décor.
fn make_particle_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    entry_point: &str,
    blend: BlendMode,
    two_sided: bool,
) -> wgpu::RenderPipeline {
    let additive = wgpu::BlendState {
        color: wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::SrcAlpha,
            dst_factor: wgpu::BlendFactor::One,
            operation: wgpu::BlendOperation::Add,
        },
        alpha: wgpu::BlendComponent::OVER,
    };
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("Particules douces"),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some(match entry_point {
                "fs_particle" => "vs_main",
                "fs_plume" => "vs_plume",
                _ => "vs_volume",
            }),
            compilation_options: Default::default(),
            buffers: &[Some(ModelVertex::desc()), Some(InstanceRaw::desc())],
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some(entry_point),
            compilation_options: Default::default(),
            targets: &scene_targets(
                match blend {
                    _ if entry_point == "fs_flame" => wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING,
                    BlendMode::Additive => additive,
                    _ => wgpu::BlendState::ALPHA_BLENDING,
                },
                false,
            ),
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            front_face: wgpu::FrontFace::Ccw,
            cull_mode: if two_sided { None } else { Some(wgpu::Face::Back) },
            ..Default::default()
        },
        // Un volume se mesure lui-même au décor : son quad passe par son milieu, et le sol en
        // couperait la moitié avancée.
        depth_stencil: Some(match entry_point {
            "fs_particle" => depth_state(false),
            _ => wgpu::DepthStencilState { depth_compare: Some(wgpu::CompareFunction::Always), ..depth_state(false) },
        }),
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

fn make_model_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    blend: BlendMode,
    two_sided: bool,
    writes_depth: bool,
    water: bool,
) -> wgpu::RenderPipeline {
    // En additif, la source s'ajoute au fond au lieu de le remplacer. Le facteur source reste
    // `SrcAlpha` : les textures d'effets modulent leur intensité par leur canal alpha, et un
    // facteur `One` ferait rayonner les zones censées être éteintes.
    let additive = wgpu::BlendState {
        color: wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::SrcAlpha,
            dst_factor: wgpu::BlendFactor::One,
            operation: wgpu::BlendOperation::Add,
        },
        alpha: wgpu::BlendComponent::OVER,
    };

    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(match blend {
            BlendMode::Opaque => "Model Pipeline (opaque)",
            BlendMode::Alpha => "Model Pipeline (alpha)",
            BlendMode::Additive => "Model Pipeline (additif)",
        }),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some(if water { "vs_water" } else { "vs_main" }),
            compilation_options: Default::default(),
            buffers: &[Some(ModelVertex::desc()), Some(InstanceRaw::desc())],
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some(if water { "fs_water" } else { "fs_main" }),
            compilation_options: Default::default(),
            targets: &scene_targets(
                match blend {
                    BlendMode::Opaque => wgpu::BlendState::REPLACE,
                    BlendMode::Alpha => wgpu::BlendState::ALPHA_BLENDING,
                    BlendMode::Additive => additive,
                },
                // L'eau compose déjà le fond. L'AO du fond ne doit pas
                // assombrir le reflet ni le soleil par-dessus.
                writes_depth || water,
            ),
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            front_face: wgpu::FrontFace::Ccw,
            cull_mode: if two_sided { None } else { Some(wgpu::Face::Back) },
            ..Default::default()
        },
        depth_stencil: Some(depth_state(writes_depth)),
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}
