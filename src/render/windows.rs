//! Voir dehors par les fenêtres d'une pièce, et dans la pièce depuis la rue.
//!
//! **Pourquoi pas les pièces posées dans la carte.** Un intérieur du jeu n'a pas les dimensions du
//! bâtiment qui le porte. Sur les 81 couples de portes d'un même intérieur qui gardent la même
//! orientation dedans et dehors, l'écart médian est de 165 unités, soit plus de deux mètres : posée
//! dans sa façade, la pièce en crèverait les murs. Chaque lieu garde donc son repère, et la vitre
//! devient un trou qui montre l'autre.
//!
//! **Où se trouve une pièce dans le monde.** Ses portes le disent : chacune existe en double, une
//! dedans et une dehors. [`Seam`] en tire le déplacement qui amène l'une sur l'autre, en moyennant
//! celles qui s'accordent.
//!
//! **Ce qu'est une fenêtre.** Les modèles du jeu sont tous bâtis de la même façon : un cadre, une
//! vitre translucide, et juste derrière elle un panneau de deux triangles, blanc, sans texture ou
//! peint d'un faux ciel. C'est ce panneau, et lui seul, qu'on remplace. Le cadre, la crasse et les
//! reflets de la vitre restent ceux du jeu.
//!
//! **Le dessin.** Le dehors est rendu dans ses propres cibles, avec la caméra portée de l'autre
//! côté. Les deux caméras ne diffèrent que par un déplacement rigide, donc leurs profondeurs se
//! comparent directement : un fragment du dehors plus proche que le panneau est entre l'œil et la
//! vitre, et il est rejeté. C'est ce qui ôte la façade du bâtiment sans avoir à la reconnaître.
//!
//! **Dans l'autre sens.** Depuis la rue, le même passage se prend à rebours. Les murs des pièces
//! ne se voient que de l'intérieur : la caméra portée dedans les traverse, et tombe sur les
//! meubles. Les façades, elles, n'ont pas de panneau à remplacer ; elles ont une vitre, dont le
//! verre laisse voir la pièce et dont le cadre, la crasse et les fêlures restent ([`glass_flags`]).

use std::collections::HashMap;
use std::f32::consts::{FRAC_PI_2, PI, TAU};

use super::camera::{Camera, Frustum, FrameUniform, Mat4, SceneLight};
use super::shaders::{self, InstanceRaw, ModelVertex};
use super::doorway::Doorway;
use super::sightline::{MAX_LOOKS, Sight};
use wgpu::util::DeviceExt;

use super::{DEPTH_FORMAT, SCENE_FORMAT, SURFACE_FORMAT};
use crate::formats::{esm, nif};
use crate::game::sky::Atmosphere;

/// Écart d'orientation toléré entre deux portes d'une même façade, en radians : dix degrés.
const SAME_TURN: f32 = 0.175;
/// Écart de position toléré entre deux portes qui s'accordent, en unités.
const SAME_PLACE: f32 = 600.0;

/// Le passage d'une pièce au monde extérieur : un tour autour de la verticale, puis un transport.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Seam {
    /// À ajouter au lacet de la caméra, en radians.
    turn: f32,
    inside: [f32; 3],
    outside: [f32; 3],
}

fn wrap(angle: f32) -> f32 {
    (angle + PI).rem_euclid(TAU) - PI
}

/// Tourne un point autour de la verticale, dans le sens direct.
fn spin([x, y, z]: [f32; 3], angle: f32) -> [f32; 3] {
    let (s, c) = angle.sin_cos();
    [x * c - y * s, x * s + y * c, z]
}

fn minus(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|i| a[i] - b[i])
}

impl Seam {
    /// Le même point, vu du monde extérieur.
    pub fn carry(&self, point: [f32; 3]) -> [f32; 3] {
        let moved = spin(minus(point, self.inside), self.turn);
        std::array::from_fn(|i| moved[i] + self.outside[i])
    }

    /// Une direction du monde extérieur, vue de la pièce.
    pub fn inward(&self, way: [f32; 3]) -> [f32; 3] {
        spin(way, -self.turn)
    }

    /// Et l'inverse : une direction de la pièce, vue du monde extérieur.
    pub fn outward(&self, way: [f32; 3]) -> [f32; 3] {
        spin(way, self.turn)
    }

    /// De combien le lacet change en passant.
    pub fn turn(&self) -> f32 {
        self.turn
    }

    /// Le passage qui amène `inside` sur `outside` en tournant d'autant.
    pub fn between(inside: [f32; 3], outside: [f32; 3], turn: f32) -> Self {
        Self { turn: wrap(turn), inside, outside }
    }

    /// Le passage à rebours, du monde extérieur vers la pièce.
    pub fn reversed(&self) -> Self {
        Self { turn: -self.turn, inside: self.outside, outside: self.inside }
    }

    /// Ce que dit un seul couple de portes.
    ///
    /// Les repères d'arrivée des `XTEL` sont posés à la main : ils donnent le sens du passage, mais
    /// à quelques degrés près. L'orientation des portes elles-mêmes est exacte, à un nombre entier
    /// de quarts de tour près, puisque chaque modèle a son avant à lui. On prend donc la seconde,
    /// et le repère choisit le quart de tour — sauf quand ils se contredisent, 42 fois sur 389.
    fn from_doors(inner: Door, outer: Door) -> Self {
        // Les rotations du jeu tournent dans le sens des aiguilles d'une montre. On sort dos à la
        // direction dans laquelle on est entré, d'où le demi-tour.
        let mark = inner.arrival + PI - outer.arrival;
        let raw = outer.heading - inner.heading;
        let snapped = raw + (wrap(mark - raw) / FRAC_PI_2).round() * FRAC_PI_2;
        let clockwise = if wrap(mark - snapped).abs() < SAME_TURN { snapped } else { mark };
        Self { turn: wrap(-clockwise), inside: inner.centre, outside: outer.centre }
    }

    fn agrees(&self, other: &Self) -> bool {
        let gap = minus(self.carry(other.inside), other.outside);
        wrap(self.turn - other.turn).abs() < SAME_TURN
            && gap.iter().map(|g| g * g).sum::<f32>().sqrt() < SAME_PLACE
    }

    /// Le plus grand groupe de portes qui s'accordent, puis leur moyenne.
    fn blend(all: &[Self]) -> Option<Self> {
        let group = all
            .iter()
            .map(|one| all.iter().filter(|other| one.agrees(other)).collect::<Vec<_>>())
            .reduce(|best, next| if next.len() > best.len() { next } else { best })?;
        let n = group.len() as f32;
        let mean = |pick: fn(&Self) -> [f32; 3]| {
            std::array::from_fn(|i| group.iter().map(|s| pick(s)[i]).sum::<f32>() / n)
        };
        let (s, c) = group.iter().fold((0.0, 0.0), |(s, c), g| (s + g.turn.sin(), c + g.turn.cos()));
        Some(Self { turn: s.atan2(c), inside: mean(|s| s.inside), outside: mean(|s| s.outside) })
    }

    /// Le passage d'une pièce au dehors, ou `None` si aucune de ses portes ne donne sur le monde
    /// chargé : une cave, un étage, ou un bâtiment d'un autre monde. Le plugin range ensemble les
    /// références de tous ses mondes, et Freeside a ses propres coordonnées : sans `world`, la
    /// maison du King donnerait sur un coin de désert.
    pub fn find(contents: &esm::EsmContents, interior: &esm::Interior, world: u32) -> Option<Self> {
        Self::among(contents, interior, &outer_doors(contents, world))
    }

    fn among(contents: &esm::EsmContents, interior: &esm::Interior, outside: &[&esm::Reference]) -> Option<Self> {
        let mut inner: HashMap<u32, (&esm::Reference, esm::Teleport)> = HashMap::new();
        for door in &interior.references {
            if let Some(way) = door.teleport {
                inner.insert(way.door, (door, way));
            }
        }
        if inner.is_empty() {
            return None;
        }
        let place = |door: &esm::Reference, way: esm::Teleport| {
            let centre = contents.door_centres.get(&door.base_id).copied().unwrap_or_default();
            // La hauteur est celle du seuil : le milieu d'un battant dépend de sa taille, et les
            // deux portes d'un passage n'ont pas toujours la même.
            let across = spin([centre[0], centre[1], 0.0], -door.rotation[2]);
            Door {
                centre: std::array::from_fn(|i| door.position[i] + across[i]),
                heading: door.rotation[2],
                arrival: way.rotation[2],
            }
        };
        let mut seams = Vec::new();
        for outer in outside {
            let (Some(back), Some(&(door, way))) = (outer.teleport, inner.get(&outer.form_id)) else { continue };
            seams.push(Self::from_doors(place(door, way), place(outer, back)));
        }
        Self::blend(&seams)
    }
}

/// Les portes du monde `world` qui mènent quelque part.
fn outer_doors(contents: &esm::EsmContents, world: u32) -> Vec<&esm::Reference> {
    contents.references.iter().filter(|r| r.worldspace == world && r.teleport.is_some()).collect()
}

/// Une porte de passage : son milieu au sol, son orientation, et celle qu'elle donne à l'arrivée.
#[derive(Debug, Clone, Copy)]
struct Door {
    centre: [f32; 3],
    heading: f32,
    arrival: f32,
}

/// L'image d'un sous-maillage, en minuscules. Au montage, le chemin de la diffuse est suivi de ceux
/// du relief et des reflets, séparés par des barres : seul le premier compte.
fn image(part: &nif::NifSubMesh) -> Option<String> {
    let path = part.material.diffuse.as_deref()?.split('|').next()?;
    (!path.is_empty()).then(|| path.to_lowercase())
}

/// La nappe blanche et sans éclairage que les artistes du jeu mettent derrière une vitre — mais
/// aussi dans une ampoule ou une enseigne.
fn is_white(part: &nif::NifSubMesh) -> bool {
    part.material.unlit
        && part.material.blend == nif::BlendMode::Opaque
        && image(part).is_some_and(|path| path.ends_with("barracks\\white.dds"))
}

/// Les panneaux d'un modèle donnent-ils sur le dehors ?
///
/// Il a une vitre, ou il n'est fait que d'une nappe blanche qui fait le tour d'une pièce
/// (`UshomIntLight01`, `Barracks01IntLight`) : celle-là se pose à part, derrière les murs percés.
/// Sans ce tri, les plafonniers du Tops et la lueur plate de la porte de l'abri 22 devenaient des
/// fenêtres.
pub fn is_glazed(parts: &[nif::NifSubMesh]) -> bool {
    let glass = |part: &nif::NifSubMesh| {
        part.material.blend == nif::BlendMode::Alpha
            && image(part).is_some_and(|path| path.ends_with("gla.dds") || path.contains("glass"))
    };
    parts.iter().any(glass) || !parts.is_empty() && parts.iter().all(|part| is_white(part) && !is_flat(part))
}

/// Ce sous-maillage est-il le panneau qui figure le dehors derrière une vitre ?
pub fn is_backdrop(part: &nif::NifSubMesh, glazed: bool) -> bool {
    if part.material.blend != nif::BlendMode::Opaque {
        return false;
    }
    match image(part) {
        None => glazed && is_flat(part),
        // Le faux ciel des usines et des cabanes n'a pas de vitre : le mur est percé.
        Some(path) => part.material.unlit && path.ends_with("wastelandfakesky01.dds") || glazed && is_white(part),
    }
}

/// Les drapeaux d'un sous-maillage qui est la vitre d'une façade, ou `None`.
///
/// Les façades du jeu ont deux sortes de vitres. Les unes ont une vraie transparence, même quand
/// leur matériau est opaque (`nv_storeglass`, `apartmentpre01gla`, `jtownwindow`) : c'est leur
/// alpha qui dit où est le verre. Les autres sont une image pleine, jaune, cadre compris
/// (`craftsmanwindow_e` chez Doc, `motel_window_e` à Novac). Les grands murs-rideaux
/// (`windowbank04`) ne sont ni l'un ni l'autre et restent peints ; l'appelant les écarte en
/// vérifiant que la texture a bien un alpha.
pub fn glass_flags(part: &nif::NifSubMesh) -> Option<u32> {
    let path = image(part)?;
    let (folder, name) = path.rsplit_once('\\')?;
    if part.material.unlit
        || part.material.blend == nif::BlendMode::Additive
        || !(folder.contains("\\architecture") || folder.contains("\\dungeons\\office"))
    {
        return None;
    }
    match name {
        _ if name.ends_with("window_e.dds") => Some(shaders::MATERIAL_PAINTED),
        _ if ["gla", "window", "storefront"].iter().any(|mark| name.contains(mark)) => Some(0),
        _ => None,
    }
}

/// Une maison dont la rue peut voir l'intérieur.
pub struct Facade {
    /// Le FormID de sa cellule close.
    pub cell: u32,
    /// Du monde extérieur vers la pièce.
    pub way: Seam,
    /// La sphère de chacune de ses vitres, dans le monde.
    pub panes: Vec<([f32; 3], f32)>,
    /// Ses vitres calées sur la pièce. `None` tant qu'on ne les a pas étudiées.
    pub looks: Option<Vec<Look>>,
}

/// L'emprise d'une pièce, déduite de ce qui y est posé.
struct Footprint {
    cell: u32,
    way: Seam,
    low: [f32; 3],
    high: [f32; 3],
}

impl Footprint {
    /// À quel point une vitre du monde est dans cette pièce : 1 au milieu, 0 au bord, élargi de
    /// ce qu'une façade dépasse de ses meubles.
    fn holds(&self, pane: [f32; 3]) -> Option<f32> {
        let at = self.way.carry(pane);
        if at[2] < self.low[2] - 60.0 || at[2] > self.high[2] + 200.0 {
            return None;
        }
        let depth = (0..2)
            .map(|a| {
                let half = (self.high[a] - self.low[a]) / 2.0 + FACADE_REACH;
                1.0 - (at[a] - (self.high[a] + self.low[a]) / 2.0).abs() / half
            })
            .fold(f32::MAX, f32::min);
        (depth > 0.0).then_some(depth)
    }
}

/// De combien une vitre peut se trouver hors de l'emprise des meubles de sa pièce, en unités.
const FACADE_REACH: f32 = 250.0;

/// Les dossiers des décors souterrains.
const UNDERGROUND: [&str; 6] = ["\\utility", "\\sewer", "\\metro", "\\cave", "\\mine", "\\vault"];

/// Une pièce bâtie d'un décor souterrain : égout, grotte ou abri. Une plaque dans la rue suffit à
/// la placer sous un quartier entier, dont elle prendrait les vitrines.
fn is_underground(contents: &esm::EsmContents, interior: &esm::Interior) -> bool {
    let buried = interior.references.iter().filter(|r| {
        contents.base_objects.get(&r.base_id).is_some_and(|base| {
            let model = base.model.to_lowercase();
            UNDERGROUND.iter().any(|folder| model.contains(folder))
        })
    });
    buried.count() * 5 > interior.references.len()
}

/// Rend à chaque maison ses vitres. `glass` est la liste de celles que le monde a posées.
///
/// Rien dans le plugin ne relie une fenêtre à une pièce : on ramène chaque vitre dans le repère
/// des pièces qui donnent sur le monde, et elle va à celle dont elle est le plus au milieu.
pub fn facades(contents: &esm::EsmContents, world: u32, glass: &[([f32; 3], f32)]) -> Vec<Facade> {
    let doors = outer_doors(contents, world);
    let rooms: Vec<Footprint> = contents
        .interiors
        .iter()
        .filter(|(_, interior)| !interior.open && !is_underground(contents, interior))
        .filter_map(|(&cell, interior)| {
            let way = Seam::among(contents, interior, &doors)?.reversed();
            let (mut low, mut high) = ([f32::MAX; 3], [f32::MIN; 3]);
            for reference in &interior.references {
                for a in 0..3 {
                    low[a] = low[a].min(reference.position[a]);
                    high[a] = high[a].max(reference.position[a]);
                }
            }
            Some(Footprint { cell, way, low, high })
        })
        .collect();
    let mut found: HashMap<u32, Facade> = HashMap::new();
    for &(centre, radius) in glass {
        let best = rooms
            .iter()
            .filter_map(|room| Some((room.holds(centre)?, room)))
            .max_by(|a, b| a.0.total_cmp(&b.0).then(b.1.cell.cmp(&a.1.cell)));
        if let Some((_, room)) = best {
            found
                .entry(room.cell)
                .or_insert_with(|| Facade { cell: room.cell, way: room.way, panes: Vec::new(), looks: None })
                .panes
                .push((centre, radius));
        }
    }
    let mut found: Vec<Facade> = found.into_values().collect();
    found.sort_by_key(|facade| facade.cell);
    found
}

impl Facade {
    /// La distance de l'œil à la plus proche de ses vitres.
    pub fn distance(&self, eye: [f32; 3]) -> f32 {
        self.panes
            .iter()
            .map(|&(centre, radius)| (length(minus(centre, eye)) - radius).max(0.0))
            .fold(f32::MAX, f32::min)
    }

    /// L'une de ses vitres est-elle dans le champ ?
    pub fn in_view(&self, frustum: &Frustum) -> bool {
        self.panes.iter().any(|&(centre, radius)| frustum.intersects_sphere(centre, radius))
    }
}

fn length(v: [f32; 3]) -> f32 {
    v.iter().map(|x| x * x).sum::<f32>().sqrt()
}

/// En deçà de cette distance d'une vitre, on commence à voir la pièce derrière elle.
///
/// Trente mètres environ : plus loin, une vitre fait quelques pixels et la rue ne gagne rien à
/// dessiner un second décor.
pub const FACADE_SIGHT: f32 = 2200.0;

/// L'ouverture des vitres d'une maison à une distance donnée : pleine à mi-chemin, nulle au bout.
pub fn openness(distance: f32) -> f32 {
    let t = ((FACADE_SIGHT - distance) / (FACADE_SIGHT * 0.4)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Tous les sommets sont-ils dans le plan du premier triangle, à une unité près ?
fn is_flat(part: &nif::NifSubMesh) -> bool {
    let at = |i: u32| part.positions.get(i as usize).copied().unwrap_or_default();
    let normal = part.indices.chunks_exact(3).find_map(|t| {
        let (u, v) = (minus(at(t[1]), at(t[0])), minus(at(t[2]), at(t[0])));
        let n = super::camera::vec3_cross(u, v);
        (n.iter().map(|x| x * x).sum::<f32>() > 1e-3).then(|| super::camera::vec3_normalize(n))
    });
    let (Some(normal), Some(&origin)) = (normal, part.positions.first()) else { return false };
    part.positions.iter().all(|&p| super::camera::vec3_dot(minus(p, origin), normal).abs() < 1.0)
}

/// Un triangle, sommet par sommet.
pub type Triangle = [[f32; 3]; 3];

/// Une fenêtre : les triangles d'un même plan qui se touchent presque.
#[derive(Debug, Clone, PartialEq)]
pub struct Bay {
    pub centre: [f32; 3],
    /// Vers le côté d'où on la voit.
    pub normal: [f32; 3],
    low: [f32; 3],
    high: [f32; 3],
}

impl Bay {
    pub fn middle(&self) -> [f32; 3] {
        std::array::from_fn(|a| (self.low[a] + self.high[a]) / 2.0)
    }

    pub fn half_width(&self) -> f32 {
        (self.high[0] - self.low[0]).hypot(self.high[1] - self.low[1]) / 2.0
    }

    pub fn half_height(&self) -> f32 {
        (self.high[2] - self.low[2]) / 2.0
    }
}

/// Ce qui sépare au plus deux carreaux d'une même fenêtre, en unités : l'épaisseur d'un montant.
/// En hauteur ils doivent se recouvrir : la lucarne de Doc commence une unité au-dessus de la
/// fenêtre de son porche.
const MULLION: [f32; 3] = [24.0, 24.0, -2.0];

/// Rassemble des triangles en fenêtres. Rend aussi, pour chaque triangle, le rang de la sienne.
pub fn bays(triangles: &[Triangle]) -> (Vec<Bay>, Vec<usize>) {
    use super::camera::{vec3_cross, vec3_dot, vec3_normalize};
    let mut found: Vec<(Bay, Vec<usize>)> = Vec::new();
    for (rank, t) in triangles.iter().enumerate() {
        let normal = vec3_cross(minus(t[1], t[0]), minus(t[2], t[0]));
        if length(normal) < 1e-3 {
            continue;
        }
        let normal = vec3_normalize(normal);
        let low = std::array::from_fn(|a| t[0][a].min(t[1][a]).min(t[2][a]));
        let high = std::array::from_fn(|a| t[0][a].max(t[1][a]).max(t[2][a]));
        let mut one = (Bay { centre: t[0], normal, low, high }, vec![rank]);
        // Un triangle peut en relier plusieurs, qui n'en font alors plus qu'une.
        let mut k = 0;
        while k < found.len() {
            let other = &found[k].0;
            let close = (0..3).all(|a| other.low[a] - MULLION[a] <= one.0.high[a] && one.0.low[a] <= other.high[a] + MULLION[a]);
            let flush = vec3_dot(other.normal, normal) > 0.98
                && vec3_dot(minus(other.centre, t[0]), normal).abs() < 12.0;
            if close && flush {
                let (other, ranks) = found.swap_remove(k);
                for a in 0..3 {
                    one.0.low[a] = one.0.low[a].min(other.low[a]);
                    one.0.high[a] = one.0.high[a].max(other.high[a]);
                }
                one.1.extend(ranks);
                k = 0;
            } else {
                k += 1;
            }
        }
        found.push(one);
    }
    let mut owner = vec![usize::MAX; triangles.len()];
    let bays = found
        .into_iter()
        .enumerate()
        .map(|(rank, (mut bay, ranks))| {
            ranks.iter().for_each(|&t| owner[t] = rank);
            bay.centre = std::array::from_fn(|a| (bay.low[a] + bay.high[a]) / 2.0);
            bay
        })
        .collect();
    (bays, owner)
}

/// Des vitres qui montrent l'autre lieu par un même passage.
#[derive(Clone)]
pub struct Look {
    /// D'ici vers le lieu montré.
    pub seam: Seam,
    /// Les vitres, triangle par triangle, dans le repère d'où l'on regarde.
    pub openings: Vec<Triangle>,
    /// Ce n'est pas une vitre, mais la porte ouverte par où l'on passe.
    pub door: Option<Doorway>,
}

impl Look {
    /// L'autre lieu, vu par une porte ouverte.
    pub fn through(door: Doorway, other: &Doorway) -> Self {
        Self { seam: door.seam(other), openings: door.recess(), door: Some(door) }
    }
}

/// Cale les vitres d'une façade sur sa pièce, et les range par passage. Celles à qui aucun ne
/// convient n'y sont pas : elles gardent la vitre que le jeu leur a peinte.
pub fn looks(sight: &Sight, way: Seam, glass: &[Triangle]) -> Vec<Look> {
    let carried: Vec<Triangle> = glass.iter().map(|t| t.map(|p| way.carry(p))).collect();
    let (bays, owner) = bays(&carried);
    let shifts = sight.fit(&bays);
    let mut looks: Vec<([f32; 3], Look)> = Vec::new();
    for (triangle, &bay) in glass.iter().zip(&owner) {
        let Some(shift) = shifts.get(bay).copied().flatten() else { continue };
        let slot = looks.iter().position(|(other, _)| *other == shift).unwrap_or_else(|| {
            let seam = Seam { outside: std::array::from_fn(|i| way.outside[i] + shift[i]), ..way };
            looks.push((shift, Look { seam, openings: Vec::new(), door: None }));
            looks.len() - 1
        });
        looks[slot].1.openings.push(*triangle);
    }
    looks.into_iter().map(|(_, look)| look).collect()
}

/// Ce qu'on voit par les fenêtres : le dehors depuis une pièce, ou une pièce depuis la rue.
#[derive(Clone)]
pub struct Outlook {
    /// Le lieu montré : 0 pour le dehors, le numéro de la pièce sinon.
    pub place: u16,
    /// Les fenêtres, rangées par passage. Une pièce n'en a qu'un vers le dehors.
    pub looks: Vec<Look>,
    pub atmosphere: Atmosphere,
    /// Les lampes du lieu montré.
    pub lights: Vec<SceneLight>,
    /// De 0, la vitre telle que le jeu l'a peinte, à 1.
    pub amount: f32,
}

/// La caméra portée dehors, et la part de l'écran que couvrent les fenêtres.
pub(super) struct View {
    pub camera: Camera,
    pub frustum: Frustum,
    /// Gauche, bas, droite, haut, de −1 à 1.
    rect: [f32; 4],
    /// Le rang de ses vitres dans [`Outlook::looks`].
    pub look: usize,
    /// La porte par où l'on voit, telle que cette vue la situe.
    pub door: Option<[[f32; 4]; 4]>,
    /// La distance de l'œil à la plus proche d'entre elles.
    nearest: f32,
}

/// De combien la façade peut se trouver au-delà de la vitre, en unités.
///
/// Les pièces ne tombent pas exactement dans leur bâtiment. Quand la façade est au-delà du panneau,
/// son envers bouche la fenêtre ; on l'efface donc plus loin que le reste. Cette marge ne vaut que
/// pour elle : un passant ou un tonneau contre la vitre restent visibles.
pub(super) const SHELL_MARGIN: f32 = 320.0;
/// Rayon en deçà duquel un objet n'est pas un morceau de façade.
const SHELL_SIZE: f32 = 180.0;

impl Outlook {
    /// Cet objet du dehors fait-il partie du bâtiment ? Il enveloppe alors l'une des fenêtres.
    pub(super) fn shell(&self) -> impl Fn([f32; 3], f32) -> bool + use<> {
        let panes: Vec<[f32; 3]> = self
            .looks
            .iter()
            .filter(|look| look.door.is_none())
            .flat_map(|look| look.openings.iter().map(move |t| (look.seam, t)))
            .map(|(seam, t)| seam.carry(std::array::from_fn(|i| (t[0][i] + t[1][i] + t[2][i]) / 3.0)))
            .collect();
        move |centre, radius| {
            radius > SHELL_SIZE
                && panes.iter().any(|&p| minus(p, centre).iter().map(|d| d * d).sum::<f32>() < radius * radius)
        }
    }

    /// Une vue par passage dont une fenêtre est à l'écran, de la plus lointaine à la plus proche.
    /// Aucune quand on ne voit pas de fenêtre : le dehors ne coûte alors rien.
    ///
    /// `panes` : les vitres montrent-elles l'autre lieu ? Une porte ouverte, elle, le montre toujours.
    pub(super) fn views(&self, eye: &Camera, panes: bool) -> Vec<View> {
        let shows = |look: &usize| self.looks[*look].door.is_some() || panes && self.amount > 0.0;
        let mut views: Vec<View> = (0..self.looks.len()).filter(shows).filter_map(|look| self.view(eye, look)).collect();
        views.sort_by(|a, b| b.nearest.total_cmp(&a.nearest));
        views
    }

    fn view(&self, eye: &Camera, index: usize) -> Option<View> {
        let look = &self.looks[index];
        // Une vitre vue de dos ne montre rien, et n'est pas dessinée. Une porte non plus, mais la boîte qui
        // la remplace se voit tout entière.
        if look.door.is_some_and(|door| door.side(eye.position) <= 0.0) {
            return None;
        }
        let mut nearest = f32::MAX;
        let facing = look.openings.iter().filter(|[a, b, c]| look.door.is_some() || {
            let normal = super::camera::vec3_cross(minus(*b, *a), minus(*c, *a));
            super::camera::vec3_dot(normal, minus(eye.position, *a)) > 0.0
        });
        let facing = facing.inspect(|t| {
            nearest = t.iter().fold(nearest, |near, &p| near.min(length(minus(p, eye.position))));
        });
        let rect = screen_rect(&eye.build_view_projection_matrix(), eye.znear, facing)?;
        if let Some(door) = look.door {
            nearest = door.side(eye.position);
        }
        let mut camera = eye.clone();
        camera.position = look.seam.carry(eye.position);
        camera.yaw += look.seam.turn;
        camera.set_fog(&self.atmosphere);
        if self.place != 0 {
            // La brume d'une pièce ne commence qu'à sa vitre : la rue n'en a pas.
            camera.fog_start += nearest;
            camera.fog_end += nearest;
        }
        let frustum = Frustum::from_view_projection(&crop(&camera.build_view_projection_matrix(), rect));
        let door = look.door.map(|door| door.beyond(&look.seam, eye));
        Some(View { camera, frustum, rect, look: index, nearest, door })
    }
}

impl View {
    /// Le rectangle des fenêtres en pixels, élargi d'un pixel de chaque côté.
    pub fn scissor(&self, width: u32, height: u32) -> [u32; 4] {
        let [left, bottom, right, top] = self.rect;
        let at = |ndc: f32, size: u32| (ndc * 0.5 + 0.5) * size as f32;
        let x0 = (at(left, width) - 1.0).max(0.0) as u32;
        let y0 = (at(-top, height) - 1.0).max(0.0) as u32;
        let x1 = ((at(right, width) + 2.0).max(0.0) as u32).min(width);
        let y1 = ((at(-bottom, height) + 2.0).max(0.0) as u32).min(height);
        [x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0)]
    }
}

/// Le rectangle qui contient tous les triangles visibles, ou `None` s'il n'y en a aucun.
///
/// Un triangle à cheval sur le plan de l'œil se coupe avant d'être projeté : diviser par une
/// profondeur nulle ou négative renverrait la fenêtre qu'on frôle de l'autre côté de l'écran.
fn screen_rect<'a>(m: &Mat4, near: f32, triangles: impl IntoIterator<Item = &'a Triangle>) -> Option<[f32; 4]> {
    let mut all: Option<[f32; 4]> = None;
    for triangle in triangles {
        let clip = triangle.map(|p| {
            let row = |r: usize| m[r] * p[0] + m[4 + r] * p[1] + m[8 + r] * p[2] + m[12 + r];
            [row(0), row(1), row(3)]
        });
        let mut rect = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        let mut keep = |[x, y, w]: [f32; 3]| {
            let (x, y) = (x / w, y / w);
            rect = [rect[0].min(x), rect[1].min(y), rect[2].max(x), rect[3].max(y)];
        };
        for i in 0..3 {
            let (a, b) = (clip[i], clip[(i + 1) % 3]);
            if a[2] >= near {
                keep(a);
            }
            if (a[2] >= near) != (b[2] >= near) {
                let t = (near - a[2]) / (b[2] - a[2]);
                keep(std::array::from_fn(|k| a[k] + (b[k] - a[k]) * t));
            }
        }
        let rect = [rect[0].max(-1.0), rect[1].max(-1.0), rect[2].min(1.0), rect[3].min(1.0)];
        if rect[0] < rect[2] && rect[1] < rect[3] {
            all = Some(all.map_or(rect, |a| {
                [a[0].min(rect[0]), a[1].min(rect[1]), a[2].max(rect[2]), a[3].max(rect[3])]
            }));
        }
    }
    all
}

/// Resserre une projection sur un rectangle de l'écran.
fn crop(m: &Mat4, [left, bottom, right, top]: [f32; 4]) -> Mat4 {
    let mut out = *m;
    for column in 0..4 {
        let at = column * 4;
        let w = m[at + 3];
        out[at] = (2.0 * m[at] - (left + right) * w) / (right - left);
        out[at + 1] = (2.0 * m[at + 1] - (bottom + top) * w) / (top - bottom);
    }
    out
}

/// Ce que le renderer garde pour dessiner à travers les vitres.
pub(super) struct Windows {
    /// La profondeur des panneaux, sans étage de fragments.
    pub mask: wgpu::RenderPipeline,
    /// Le noir derrière les vitres d'une vue, qui efface aussi ce qu'une vue plus lointaine y a mis.
    pub backing: wgpu::RenderPipeline,
    /// Le panneau, peint de l'image du dehors.
    pub pane: wgpu::RenderPipeline,
    /// La vitre d'une façade, dont le verre laisse voir la pièce.
    pub glass: wgpu::RenderPipeline,
    /// Une fenêtre du fond, dans une pièce qu'on voit de la rue.
    pub far: wgpu::RenderPipeline,
    /// Les mêmes pour une porte ouverte : son masque, son fond noir, et l'image de l'autre lieu.
    pub doorway: [wgpu::RenderPipeline; 3],
    /// Ce qu'on voit derrière elle reprend sa vraie profondeur, une fois le décor d'ici posé.
    pub threshold: wgpu::RenderPipeline,
    /// Son battant, passé de l'autre côté.
    pub leaf: wgpu::RenderPipeline,
    /// L'uniforme de chaque vue.
    pub frames: Vec<(wgpu::Buffer, wgpu::BindGroup)>,
    /// Les triangles des vitres, passage après passage, et la plage de chacun.
    panes: Option<(wgpu::Buffer, Vec<std::ops::Range<u32>>)>,
}

impl Windows {
    pub fn new(
        device: &wgpu::Device,
        shader: &wgpu::ShaderModule,
        frame: &wgpu::BindGroupLayout,
        plain: &wgpu::PipelineLayout,
        layered: &wgpu::PipelineLayout,
        seen: &wgpu::BindGroupLayout,
        bind: impl Fn(&wgpu::Buffer) -> wgpu::BindGroup,
    ) -> Self {
        let build = |label, layout, entry_point: &'static str| {
            let targets = [SCENE_FORMAT, SURFACE_FORMAT].map(|format| Some(wgpu::ColorTargetState::from(format)));
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(layout),
                vertex: wgpu::VertexState {
                    module: shader,
                    entry_point: Some("vs_main"),
                    compilation_options: Default::default(),
                    buffers: &[Some(ModelVertex::desc()), Some(InstanceRaw::desc())],
                },
                fragment: Some(wgpu::FragmentState {
                    module: shader,
                    entry_point: Some(entry_point),
                    compilation_options: Default::default(),
                    targets: &targets,
                }),
                primitive: wgpu::PrimitiveState {
                    cull_mode: Some(wgpu::Face::Back),
                    ..Default::default()
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH_FORMAT,
                    depth_write_enabled: Some(true),
                    depth_compare: Some(wgpu::CompareFunction::Less),
                    stencil: wgpu::StencilState::default(),
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        // Les vitres seules, déjà dans le monde : ni modèle, ni texture, ni ombre.
        let bare = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Triangles des vitres"),
            bind_group_layouts: &[Some(frame)],
            immediate_size: 0,
        });
        let flat = |label, entry_point, painted: bool| {
            let targets = [SCENE_FORMAT, SURFACE_FORMAT].map(|format| Some(wgpu::ColorTargetState::from(format)));
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&bare),
                vertex: wgpu::VertexState {
                    module: shader,
                    entry_point: Some(entry_point),
                    compilation_options: Default::default(),
                    buffers: &[Some(wgpu::VertexBufferLayout {
                        array_stride: 12,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &wgpu::vertex_attr_array![0 => Float32x3],
                    })],
                },
                fragment: painted.then_some(wgpu::FragmentState {
                    module: shader,
                    entry_point: Some("fs_backing"),
                    compilation_options: Default::default(),
                    targets: &targets,
                }),
                primitive: wgpu::PrimitiveState { cull_mode: Some(wgpu::Face::Back), ..Default::default() },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH_FORMAT,
                    depth_write_enabled: Some(true),
                    depth_compare: Some(if painted { wgpu::CompareFunction::Always } else { wgpu::CompareFunction::Less }),
                    stencil: wgpu::StencilState::default(),
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        // Une porte ouverte écrit la profondeur de son plan, pas celle de la boîte qu'on dessine.
        let doorway = |label, layout, entry_point: &'static str, painted: &[wgpu::TextureFormat], depth_compare| {
            let targets: Vec<_> = painted.iter().map(|&format| Some(wgpu::ColorTargetState::from(format))).collect();
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(layout),
                vertex: wgpu::VertexState {
                    module: shader,
                    entry_point: Some("vs_doorway"),
                    compilation_options: Default::default(),
                    buffers: &[Some(wgpu::VertexBufferLayout {
                        array_stride: 12,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &wgpu::vertex_attr_array![0 => Float32x3],
                    })],
                },
                fragment: Some(wgpu::FragmentState {
                    module: shader,
                    entry_point: Some(entry_point),
                    compilation_options: Default::default(),
                    targets: &targets,
                }),
                primitive: wgpu::PrimitiveState { cull_mode: Some(wgpu::Face::Back), ..Default::default() },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH_FORMAT,
                    depth_write_enabled: Some(true),
                    depth_compare: Some(depth_compare),
                    stencil: wgpu::StencilState::default(),
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let merged = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Fond de la porte"),
            bind_group_layouts: &[Some(frame), Some(seen), Some(seen)],
            immediate_size: 0,
        });
        let threshold = doorway("Fond de la porte", &merged, "fs_doorway_merge", &[SURFACE_FORMAT], wgpu::CompareFunction::Always);
        let both = [SCENE_FORMAT, SURFACE_FORMAT];
        let doorway = [
            doorway("Masque de la porte", &bare, "fs_doorway_mask", &[], wgpu::CompareFunction::Less),
            doorway("Fond de la porte", &bare, "fs_doorway_backing", &both, wgpu::CompareFunction::Always),
            doorway("Porte ouverte", layered, "fs_doorway", &both, wgpu::CompareFunction::Less),
        ];
        // Une vue par passage calé, et une pour la porte.
        let frames = (0..=MAX_LOOKS).map(|_| {
            let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Uniforme du dehors"),
                size: std::mem::size_of::<FrameUniform>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let bind = bind(&buffer);
            (buffer, bind)
        });
        Self {
            mask: flat("Masque des fenêtres", "vs_opening", false),
            backing: flat("Fond des fenêtres", "vs_backing", true),
            pane: build("Fenêtres", layered, "fs_pane"),
            glass: build("Vitres des façades", layered, "fs_glass"),
            far: build("Fenêtres du fond", plain, "fs_far_pane"),
            leaf: build("Battant ouvert", layered, "fs_leaf"),
            doorway,
            threshold,
            frames: frames.collect(),
            panes: None,
        }
    }

    /// Téléverse les vitres qu'on ouvre.
    pub fn load(&mut self, device: &wgpu::Device, looks: &[Look]) {
        let mut ranges = Vec::with_capacity(looks.len());
        let mut points: Vec<[f32; 3]> = Vec::new();
        for look in looks {
            let start = points.len() as u32;
            points.extend(look.openings.iter().flatten());
            ranges.push(start..points.len() as u32);
        }
        let buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Vitres ouvertes"),
            contents: bytemuck::cast_slice(&points),
            usage: wgpu::BufferUsages::VERTEX,
        });
        self.panes = Some((buffer, ranges));
    }

    /// Dessine les vitres d'un passage avec le pipeline en place.
    pub fn draw<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>, look: usize) {
        if let Some((buffer, ranges)) = &self.panes
            && let Some(range) = ranges.get(look)
        {
            pass.set_vertex_buffer(0, buffer.slice(..));
            pass.draw(range.clone(), 0..1);
        }
    }
}

/// Les triangles d'un panneau, posés dans la pièce.
pub fn world_triangles(part: &nif::NifSubMesh, model: &[[f32; 4]; 4]) -> Vec<Triangle> {
    triangles(part).iter().map(|t| t.map(|p| super::world::transform_point(model, p))).collect()
}

/// Les triangles d'un sous-maillage, dans son propre repère.
pub fn triangles(part: &nif::NifSubMesh) -> Vec<Triangle> {
    let at = |i: u32| part.positions.get(i as usize).copied();
    part.indices.chunks_exact(3).filter_map(|t| Some([at(t[0])?, at(t[1])?, at(t[2])?])).collect()
}

/// Les shaders des vitres, ajoutés à celui des modèles.
///
/// `opening.x` porte deux choses selon la vue : dans celle du joueur, le rapport des deux
/// expositions — l'image du lieu montré doit sortir du développement comme si on y était ; dans
/// celle qui passe la vitre, −1, qui demande de rejeter ce qui se trouve en deçà.
pub(super) const PANE_SHADER: &str = r#"
fn seen_through(clip: vec4<f32>) -> vec3<f32> {
    return textureLoad(water_scene, vec2<i32>(clip.xy), 0).rgb * frame.opening.x;
}

@fragment
fn fs_pane(in: VertexOutput) -> SceneOutput {
    var out: SceneOutput;
    out.color = vec4<f32>(seen_through(in.clip_position), 1.0);
    out.surface = vec4<f32>(0.0);
    return out;
}

@fragment
fn fs_far_pane(in: VertexOutput) -> SceneOutput {
    beyond_opening(in.clip_position, in.flags);
    var out: SceneOutput;
    // Le désert en bas, le bleu qui se creuse en haut : une couleur unie faisait de chaque
    // fenêtre une plaque lumineuse.
    let height = normalize(in.world_position - frame.camera_pos.xyz).z;
    let air = frame.opening.yzw;
    let sky = air * mix(vec3<f32>(0.80, 0.90, 1.0), vec3<f32>(0.22, 0.38, 0.72), smoothstep(0.0, 0.6, height));
    let land = air * mix(vec3<f32>(0.42, 0.35, 0.27), vec3<f32>(0.26, 0.21, 0.16), smoothstep(0.0, 0.5, -height));
    out.color = vec4<f32>(mix(land, sky, smoothstep(-0.02, 0.03, height)), 1.0);
    out.surface = vec4<f32>(0.0);
    return out;
}

@vertex
fn vs_opening(@location(0) position: vec3<f32>) -> @builtin(position) vec4<f32> {
    return frame.view_proj * vec4<f32>(position, 1.0);
}

// Au fond de l'image, quelle que soit la distance : la pièce se dessinera devant.
@vertex
fn vs_backing(@location(0) position: vec3<f32>) -> @builtin(position) vec4<f32> {
    return (frame.view_proj * vec4<f32>(position, 1.0)).xyww;
}

@fragment
fn fs_backing() -> SceneOutput {
    return SceneOutput(vec4<f32>(0.0, 0.0, 0.0, 1.0), vec4<f32>(0.0));
}

// La vitre d'une façade : ce qu'elle a de verre montre la pièce, le reste garde son éclairage.
@fragment
fn fs_glass(in: VertexOutput) -> SceneOutput {
    let texel = textureSample(t_diffuse, s_diffuse, in.uv);
    // Un trou dans le carreau montre la pièce, pas le vide de la façade.
    var whole = in;
    whole.alpha_threshold = 0.0;
    var out = shade_model(whole);
    // La crasse des carreaux est peinte à sept dixièmes d'opacité : au carré, elle voile la
    // pièce sans la cacher.
    var clear = 1.0 - texel.a * texel.a;
    if ((in.flags & FLAG_PAINTED) != 0u) {
        // Le verre peint est jaune, son cadre est gris.
        let high = max(texel.r, max(texel.g, texel.b));
        let low = min(texel.r, min(texel.g, texel.b));
        clear = 0.9 * smoothstep(0.45, 0.7, (high - low) / max(high, 1e-3));
    }
    // Une fenêtre à qui la pièce ne convient pas n'a rien reçu : elle reste celle du jeu.
    let beyond = textureLoad(water_scene, vec2<i32>(in.clip_position.xy), 0);
    clear *= frame.opening.y * step(0.5, beyond.a);
    // Le ciel dans le carreau, d'autant plus qu'on le regarde de biais. Sans lui, une vitre
    // propre passait pour un trou dans le mur.
    let eye = normalize(frame.camera_pos.xyz - in.world_position);
    let n = normalize(in.world_normal);
    let slant = 1.0 - clamp(abs(dot(n, eye)), 0.0, 1.0);
    let mirror = 0.05 + 0.75 * pow(slant, 5.0);
    let up = reflect(-eye, n).z;
    let sky = mix(frame.horizon.rgb * 0.35, mix(frame.horizon.rgb, frame.sky_upper.rgb, smoothstep(0.0, 0.7, up)), smoothstep(-0.05, 0.05, up));
    let room = beyond.rgb * frame.opening.x * 0.85;
    out.color = vec4<f32>(mix(out.color.rgb, mix(room, sky, mirror), clear), 1.0);
    out.surface.w *= 1.0 - clear;
    return out;
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: [f32; 3], b: [f32; 3], tolerance: f32) -> bool {
        minus(a, b).iter().all(|d| d.abs() < tolerance)
    }

    fn door(centre: [f32; 3], heading: f32, arrival: f32) -> Door {
        Door { centre, heading: heading.to_radians(), arrival: arrival.to_radians() }
    }

    #[test]
    fn a_seam_lays_the_inner_door_on_the_outer_one_and_turns_the_view_with_it() {
        // Dehors, la même pièce est tournée d'un quart de tour horaire. On entre vers le nord du
        // plan de la pièce, soit vers l'est dehors, et l'on en ressort donc face à l'ouest.
        let seam = Seam::from_doors(door([10.0, 20.0, 5.0], 0.0, 270.0), door([100.0, 200.0, 50.0], 90.0, 0.0));
        assert!(near(seam.carry([10.0, 20.0, 5.0]), [100.0, 200.0, 50.0], 1e-3));
        // Un pas vers le nord devient un pas vers l'est, à la même hauteur.
        assert!(near(seam.carry([10.0, 21.0, 6.0]), [101.0, 200.0, 51.0], 1e-3));
        assert!((seam.turn + FRAC_PI_2).abs() < 1e-4, "{}", seam.turn);
    }

    #[test]
    fn a_marker_a_few_degrees_off_does_not_tilt_the_view() {
        let seam = Seam::from_doors(door([0.0; 3], 0.0, 176.0), door([0.0; 3], 0.0, 0.0));
        assert!(seam.turn.abs() < 1e-4, "{}", seam.turn);
    }

    #[test]
    fn the_odd_door_out_does_not_weigh_on_the_others() {
        let at = |x: f32, turn: f32, out: f32| Seam { turn, inside: [x, 0.0, 0.0], outside: [out, 0.0, 0.0] };
        // Deux portes à cent unités près, et une trappe qui débouche à l'autre bout de la carte.
        let seam = Seam::blend(&[at(0.0, 2.0, 90_000.0), at(0.0, 0.0, 1000.0), at(500.0, 0.0, 1600.0)]).unwrap();
        assert!(near(seam.carry([250.0, 0.0, 0.0]), [1300.0, 0.0, 0.0], 1e-2));
        assert_eq!(Seam::blend(&[]), None);
    }

    #[test]
    fn only_the_part_of_the_screen_behind_a_window_is_drawn() {
        let mut camera = Camera::spawn([0.0; 3], 1.0, 1000.0);
        camera.fovy = FRAC_PI_2;
        let m = camera.build_view_projection_matrix();
        // Regard vers +X : la droite de l'écran est −Y. Un panneau à cent unités, dans le quart
        // supérieur gauche.
        let pane = [[100.0, 0.0, 0.0], [100.0, 50.0, 0.0], [100.0, 0.0, 50.0]];
        let rect = screen_rect(&m, camera.znear, [&pane]).unwrap();
        for (got, want) in rect.iter().zip([-0.5, 0.0, 0.0, 0.5]) {
            assert!((got - want).abs() < 1e-3, "{rect:?}");
        }
        // Derrière l'œil : rien à dessiner.
        assert!(screen_rect(&m, camera.znear, [&pane.map(|[x, y, z]| [-x, y, z])]).is_none());
        // À cheval sur l'œil : la partie devant lui compte, sans se retourner.
        let beside = [[-100.0, 20.0, -5.0], [100.0, 20.0, -5.0], [100.0, 20.0, 5.0]];
        let rect = screen_rect(&m, camera.znear, [&beside]).unwrap();
        assert!(rect[0] <= -0.99 && rect[2] < 0.0, "{rect:?}");

        // Le tronc resserré garde ce qu'on voit par la fenêtre et écarte le reste.
        let frustum = Frustum::from_view_projection(&crop(&m, [-0.5, 0.0, 0.0, 0.5]));
        assert!(frustum.intersects_sphere([400.0, 100.0, 100.0], 1.0));
        assert!(!frustum.intersects_sphere([400.0, -100.0, 100.0], 1.0));
        assert!(!frustum.intersects_sphere([400.0, 100.0, -100.0], 1.0));
    }

    #[test]
    fn a_window_backdrop_is_the_flat_plain_sheet_behind_the_glass() {
        let part = |diffuse: Option<&str>, blend, unlit, corner: f32| {
            let mut part = nif::NifSubMesh {
                positions: vec![[0.0; 3], [10.0, 0.0, 0.0], [10.0, 0.0, 10.0], [0.0, corner, 10.0]],
                indices: vec![0, 1, 2, 0, 2, 3],
                ..Default::default()
            };
            part.material.diffuse = diffuse.map(str::to_string);
            part.material.blend = blend;
            part.material.unlit = unlit;
            part
        };
        use nif::BlendMode::{Alpha, Opaque};
        // Le chemin tel que le montage le reçoit, relief compris.
        let glass = part(Some(r"textures\Architecture\ApartmentPre01gla.dds|textures\ApartmentPre01gla_n.dds"), Alpha, false, 0.0);
        let bare = part(None, Opaque, false, 0.0);
        assert!(is_glazed(&[bare.clone(), glass.clone()]) && !is_glazed(&[bare.clone()]));
        assert!(is_backdrop(&bare, true) && !is_backdrop(&bare, false));
        assert!(!is_backdrop(&part(None, Opaque, false, 5.0), true), "un volume n'est pas un panneau");
        assert!(!is_backdrop(&glass, true));
        let white = r"textures\architecture\barracks\white.dds";
        let sheet = part(Some(white), Opaque, true, 0.0);
        assert!(is_glazed(&[sheet.clone(), glass]) && is_backdrop(&sheet, true));
        assert!(!is_glazed(&[sheet.clone(), bare]), "une ampoule n'est pas une fenêtre");
        assert!(!is_glazed(&[sheet]), "ni une lueur plate");
        assert!(is_glazed(&[part(Some(white), Opaque, true, 5.0)]), "la nappe qui ceint une pièce, si");
        assert!(!is_backdrop(&part(Some(white), Opaque, false, 0.0), true), "un mur blanc reste un mur");
    }

    #[test]
    #[ignore]
    fn the_houses_of_goodsprings_look_out_on_goodsprings() {
        let vfs = crate::vfs::VirtualFileSystem::mount(crate::vfs::installed_data()).unwrap();
        let esm = esm::load(&vfs.data_path().join(crate::DEFAULT_ESM)).unwrap();
        let world = esm.worldspace_by_editor_id("WastelandNV").unwrap().form_id;
        let mut found = 0;
        for interior in esm.interiors.values() {
            let Some(seam) = Seam::find(&esm, interior, world) else { continue };
            found += 1;
            if interior.editor_id == "GSProspectorSaloonInterior" {
                // Ses quatre portes s'accordent à 276 unités près au pire : la moyenne ne laisse
                // à aucune plus de deux mètres et demi.
                for door in &interior.references {
                    let Some(outer) = door.teleport.and_then(|t| esm.references.iter().find(|r| r.form_id == t.door))
                    else { continue };
                    let gap = minus(seam.carry(door.position), outer.position);
                    assert!(gap[0].hypot(gap[1]) < 260.0, "0x{:X} {gap:?}", door.form_id);
                }
                assert!(wrap(seam.turn).abs() < 0.05, "{}", seam.turn);
            }
        }
        assert!(found > 150, "{found} intérieurs donnent sur la carte");

        // Les pièces à fenêtres, et leurs panneaux.
        let mut meshes: HashMap<String, Vec<nif::NifSubMesh>> = HashMap::new();
        let mut read = |base: u32| -> Vec<nif::NifSubMesh> {
            let Some(base) = esm.base_objects.get(&base) else { return Vec::new() };
            let parse = || Some(nif::parse(&vfs.read_mesh(&base.model).ok()?).ok()?.submeshes);
            meshes.entry(base.model.clone()).or_insert_with(|| parse().unwrap_or_default()).clone()
        };
        let mut rooms = 0;
        let mut windows = 0;
        for interior in esm.interiors.values().filter(|room| Seam::find(&esm, room, world).is_some()) {
            let count = |r: &esm::Reference| {
                let parts = read(r.base_id);
                let glazed = is_glazed(&parts);
                parts.iter().filter(|part| is_backdrop(part, glazed)).count()
            };
            let openings: usize = interior.references.iter().map(count).sum();
            rooms += usize::from(openings > 0);
            windows += openings;
        }
        assert!(rooms >= 60 && windows >= 400, "{rooms} pièces, {windows} fenêtres");

        // Et les maisons dont la rue voit l'intérieur.
        let mut glass = Vec::new();
        let near = |r: &&esm::Reference| r.worldspace == world && !r.initially_disabled;
        let mut kinds: HashMap<u32, Vec<nif::NifSubMesh>> = HashMap::new();
        for r in esm.references.iter().filter(near) {
            let panes = kinds.entry(r.base_id).or_insert_with(|| {
                read(r.base_id).into_iter().filter(|part| glass_flags(part).is_some()).collect()
            });
            for part in panes.iter() {
                let (centre, radius) = crate::render::world::submesh_bounding_sphere(part);
                let model = shaders::create_instance_raw(r.position, r.rotation, r.scale, 0.0, 0).model_matrix;
                glass.push((crate::render::world::transform_point(&model, centre), radius * r.scale));
            }
        }
        let houses = facades(&esm, world, &glass);
        let named = |name: &str| houses.iter().any(|h| esm.interiors[&h.cell].editor_id == name);
        assert!(houses.len() >= 40, "{} maisons", houses.len());
        for name in ["GSProspectorSaloonInterior", "GSDocMitchellHouse", "GSGeneralStore", "JacobstownLodge", "NovacMotelLobby"] {
            assert!(named(name), "{name} n'a pas trouvé ses vitres");
        }

        // Leurs vitres se calent sur une pièce entière, avec peu de passages.
        for (name, least, most) in [
            ("GSDocMitchellHouse", 5, 4),
            ("GSProspectorSaloonInterior", 12, 3),
            ("NelsonHouse04", 6, 2),
            ("NovacAndysRoom", 4, 1),
        ] {
            let house = houses.iter().find(|h| esm.interiors[&h.cell].editor_id == name).unwrap();
            let mut panes = Vec::new();
            for r in esm.references.iter().filter(near) {
                let model = shaders::create_instance_raw(r.position, r.rotation, r.scale, 0.0, 0).model_matrix;
                for part in kinds.get(&r.base_id).into_iter().flatten() {
                    let (centre, radius) = crate::render::world::submesh_bounding_sphere(part);
                    if house.panes.contains(&(crate::render::world::transform_point(&model, centre), radius * r.scale)) {
                        panes.extend(world_triangles(part, &model));
                    }
                }
            }
            // La rue peut recevoir à la fois la pièce et ses vitres, ou les vitres seules.
            let room = (name == "GSProspectorSaloonInterior").then(|| {
                crate::render::interior::prepare(&vfs, &esm, None, house.cell, world, &Default::default(), true).unwrap()
            });
            let sight = crate::render::interior::sight(&vfs, &esm, house.cell, room.as_ref()).unwrap();
            let looks = looks(&sight, house.way, &panes);
            let fitted: usize = looks.iter().map(|look| bays(&look.openings).0.len()).sum();
            assert!(fitted >= least && looks.len() <= most, "{name} : {fitted} fenêtres, {} passages", looks.len());
        }
        assert!(!named("OVNorthSewers01") && !named("OVWestSewers03"), "un égout n'a pas de vitrine");
    }

    #[test]
    fn a_facade_pane_goes_to_the_room_it_is_most_inside_of() {
        let room = |cell, x: f32| Footprint {
            cell,
            way: Seam { turn: 0.0, inside: [0.0; 3], outside: [0.0; 3] },
            low: [x - 300.0, -300.0, 0.0],
            high: [x + 300.0, 300.0, 200.0],
        };
        let (saloon, store) = (room(1, 0.0), room(2, 900.0));
        // Entre les deux maisons, sur le mur du saloon.
        let wall = [320.0, 0.0, 100.0];
        assert!(saloon.holds(wall).unwrap() > store.holds(wall).unwrap_or(0.0));
        assert!(saloon.holds([0.0, 0.0, 900.0]).is_none(), "l'étage d'une autre maison");
        assert!(saloon.holds([2000.0, 0.0, 100.0]).is_none());
        // Le passage à rebours défait l'aller.
        let seam = Seam { turn: 0.7, inside: [10.0, 20.0, 5.0], outside: [100.0, 200.0, 50.0] };
        assert!(near(seam.reversed().carry(seam.carry([31.0, -7.0, 9.0])), [31.0, -7.0, 9.0], 1e-3));
    }

    #[test]
    fn only_real_or_painted_glass_opens_on_a_room() {
        let part = |path: &str, blend, unlit| {
            let mut part = nif::NifSubMesh::default();
            part.material.diffuse = Some(path.to_string());
            part.material.blend = blend;
            part.material.unlit = unlit;
            part
        };
        use nif::BlendMode::{Additive, Alpha, Opaque};
        let flags = |path, blend, unlit| glass_flags(&part(path, blend, unlit));
        assert_eq!(flags(r"textures\architecture\goodsprings\NV_StoreGlass.dds|x_n.dds", Opaque, false), Some(0));
        assert_eq!(flags(r"textures\architecture\generic\apartmentpre01gla.dds", Alpha, false), Some(0));
        assert_eq!(flags(r"textures\architecture\westside\craftsmanwindow_e.dds", Opaque, false), Some(shaders::MATERIAL_PAINTED));
        assert_eq!(flags(r"textures\clutter\cafeteria\drinkingglass01.dds", Alpha, false), None);
        assert_eq!(flags(r"textures\architecture\primm\windowem.dds", Alpha, true), None, "une lueur n'est pas une vitre");
        assert_eq!(flags(r"textures\architecture\primm\window.dds", Additive, false), None);
        assert_eq!(flags(r"textures\architecture\noso\brick.dds", Opaque, false), None);
    }
}
