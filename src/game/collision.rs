//! Ce contre quoi le personnage bute : les murs, les rochers, les carcasses de voitures.
//!
//! Le relief seul ne suffit pas à faire un lieu. Tant qu'on traverse le Prospector Saloon comme
//! un fantôme, Goodsprings n'est qu'un décor peint sur une colline — on ne peut ni y entrer, ni
//! en faire le tour, ni s'abriter derrière quoi que ce soit. C'est la différence entre un moteur
//! qui affiche la Mojave et un jeu qui s'y déroule.
//!
//! Le jeu décrit ses collisions en Havok, dans une partie du `.nif` qui n'a aucun sommet en commun
//! avec la géométrie visible : une coque plus grossière, sans texture ni normale, faite pour être
//! traversée par un algorithme et non regardée. `formats::nif` la ramène à une soupe de triangles
//! par modèle ; ce module la pose dans le monde et la fait pousser le joueur.
//!
//! **Le décor n'est jamais dupliqué.** Les 92 258 objets solides de la Mojave se partagent 1 816
//! coques ; les recopier dans le repère du monde ferait vingt millions de triangles, soit près
//! d'un gigaoctet. Chaque objet ne garde donc que le numéro de sa coque et sa pose, et c'est la
//! **requête** qu'on ramène dans le repère du modèle — l'inverse d'une similitude coûte trois
//! divisions.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use crate::formats::esm::CELL_SIZE;
use super::rays::{Paint, Solid, Tree};
use super::terrain::HeightField;

/// Distance le long du rayon, normale tournée vers son origine et matière
/// Havok du terrain. Une coque du décor se reconnaît à l'absence de matière.
pub type SurfaceHit = (f32, [f32; 3], Option<u8>);

/// Côté des cases de la grille de recherche, en unités du jeu.
///
/// Un quart de cellule. Assez fin pour qu'une case de désert vide ne contienne rien, assez large
/// pour qu'une maison n'occupe que quelques cases : le décor de la Mojave a une taille médiane de
/// quelques centaines d'unités, et un objet plus grand qu'une case ne coûte que les cases qu'il
/// recouvre vraiment.
const GRID_STEP: f32 = CELL_SIZE / 4.0;

/// Au-delà de cette pente, une surface est un mur : on s'y adosse, on ne s'y tient pas debout.
///
/// Quarante-six degrés, soit une composante verticale de 0,7 sur la normale. C'est ce qui sépare
/// un talus qu'on gravit d'un rocher qu'on contourne ; plus permissif, on marcherait sur les
/// façades, plus strict, on glisserait sur les rampes du jeu.
const WALKABLE_NORMAL_Z: f32 = 0.7;

/// Nombre de passes de dégagement par pas de simulation.
///
/// Une seule suffit contre un mur isolé. Il en faut plusieurs dans un coin, où sortir du premier
/// mur enfonce dans le second ; quatre stabilisent les angles droits du décor sans jamais se
/// remarquer.
const RESOLVE_PASSES: usize = 4;

/// Une coque de collision, dans le repère de son fichier.
pub(super) struct Shape {
    vertices: Vec<[f32; 3]>,
    triangles: Vec<[u32; 3]>,
    /// Rayon de la sphère englobante, centrée sur l'origine du fichier : sert à écarter d'un test
    /// un objet dont on est manifestement loin.
    radius: f32,
    /// Ce qu'elle renvoie de lumière. Voir [`super::rays`].
    pub(super) paint: Paint,
    tree: OnceLock<Tree>,
    blocks: OnceLock<Box<[FaceBlock]>>,
}

/// Bornes d'une suite de faces dans le repère du modèle.
type FaceBlock = [[f32; 3]; 2];

impl Shape {
    /// Les triangles voisins dans le fichier forment souvent un mur, un escalier
    /// ou un bout de sol. Garder leur ordre, y compris si deux appuis se valent.
    fn near_faces(&self, low: [f32; 3], high: [f32; 3]) -> impl Iterator<Item = &[u32; 3]> {
        const BATCH: usize = 16;
        let blocks = self.blocks.get_or_init(|| {
            self.triangles.chunks(BATCH).map(|faces| {
                let mut min = [f32::INFINITY; 3];
                let mut max = [f32::NEG_INFINITY; 3];
                for &index in faces.iter().flatten() {
                    let p = self.vertices[index as usize];
                    for i in 0..3 {
                        if p[i].is_finite() {
                            min[i] = min[i].min(p[i]);
                            max[i] = max[i].max(p[i]);
                        } else {
                            min[i] = f32::NEG_INFINITY;
                            max[i] = f32::INFINITY;
                        }
                    }
                }
                [min, max]
            }).collect()
        });
        self.triangles.chunks(BATCH).zip(blocks.iter()).filter_map(move |(faces, [min, max])| {
            if (0..3).any(|i| max[i] < low[i] || min[i] > high[i]) {
                return None;
            }
            Some(faces)
        }).flatten()
    }

    pub(super) fn tree(&self) -> &Tree {
        self.tree.get_or_init(|| Tree::new(&self.vertices, &self.triangles))
    }
}

/// Un objet solide posé dans le monde.
struct Body {
    shape: usize,
    position: [f32; 3],
    /// Rotation du placement, en lignes.
    rotation: [[f32; 3]; 3],
    scale: f32,
    /// Rayon de la coque une fois mise à l'échelle, autour de `position`.
    radius: f32,
    /// Un script l'a retiré de la scène : on passe au travers.
    absent: bool,
}

/// Le décor solide de la zone chargée.
#[derive(Default)]
pub struct CollisionWorld {
    shapes: Vec<Arc<Shape>>,
    bodies: Vec<Body>,
    /// Case de la grille -> objets qui la touchent.
    grid: HashMap<(i32, i32), Vec<u32>>,
    /// Avance chaque fois qu'un objet bouge, paraît ou s'en va.
    revision: u64,
    /// Une porte ouverte sur un autre lieu.
    gap: Option<Gap>,
}

/// Le passage d'une porte ouverte sur un autre lieu. Derrière elle, le décor d'ici n'est que le dos d'une
/// façade, ou le mur nu du jeu : seuls ses montants et son seuil comptent.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Gap {
    /// Le milieu du seuil, au sol.
    pub foot: [f32; 3],
    /// Vers le lieu d'où l'on vient, à l'horizontale.
    pub normal: [f32; 3],
    /// La demi-largeur du passage.
    pub half: f32,
}

impl Gap {
    /// Jusqu'où un corps peut dépasser le seuil : on change de lieu dès que son milieu le franchit.
    const DEPTH: f32 = 90.0;
    /// L'épaisseur du chambranle, de ce côté-ci : les murs n'y comptent plus.
    const FRAME: f32 = 14.0;

    /// Est-on dans le passage ? Rend la distance au seuil et l'écart à son milieu.
    fn holds(&self, [x, y, z]: [f32; 3], radius: f32) -> Option<(f32, f32)> {
        let (dx, dy) = (x - self.foot[0], y - self.foot[1]);
        let ahead = dx * self.normal[0] + dy * self.normal[1];
        let aside = dy * self.normal[0] - dx * self.normal[1];
        let inside = (-Self::DEPTH..radius + Self::FRAME).contains(&ahead) && aside.abs() < self.half && (z - self.foot[2]).abs() < 60.0;
        inside.then_some((ahead, aside))
    }

    /// Retient un corps entre les montants.
    fn squeeze(&self, position: [f32; 3], radius: f32) -> [f32; 3] {
        let Some((ahead, aside)) = self.holds(position, radius) else { return position };
        // Le montant est une arête : on glisse autour en approchant, puis on file droit.
        let corner = self.half;
        let away = if ahead <= Self::FRAME { radius } else { (radius * radius - (ahead - Self::FRAME).powi(2)).max(0.0).sqrt() };
        let shift = aside.clamp(-(corner - away).max(0.0), (corner - away).max(0.0)) - aside;
        [position[0] - self.normal[1] * shift, position[1] + self.normal[0] * shift, position[2]]
    }
}

impl CollisionWorld {
    /// Enregistre une coque et renvoie son numéro, à donner ensuite à `place`.
    ///
    /// Renvoie `None` pour une coque vide : la végétation du jeu n'en a pas, et rien ne sert de
    /// lui réserver une place.
    pub fn add_shape(&mut self, vertices: &[[f32; 3]], triangles: &[[u32; 3]]) -> Option<usize> {
        if triangles.is_empty() || vertices.is_empty() {
            return None;
        }
        let radius = vertices
            .iter()
            .map(|v| (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt())
            .fold(0.0f32, f32::max);
        self.shapes.push(Arc::new(Shape {
            vertices: vertices.to_vec(),
            triangles: triangles.to_vec(),
            radius,
            paint: Paint::default(),
            tree: OnceLock::new(),
            blocks: OnceLock::new(),
        }));
        Some(self.shapes.len() - 1)
    }

    /// Donne sa couleur à une coque, à faire avant que quiconque n'en prenne une photo.
    pub fn paint(&mut self, shape: usize, paint: Paint) {
        if let Some(shape) = self.shapes.get_mut(shape).and_then(Arc::get_mut) {
            shape.paint = paint;
        }
    }

    /// Change dès que le décor n'est plus celui d'avant.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Ce qui arrête la lumière à moins de `reach` d'un point, pour [`super::rays::Stage`].
    pub fn solids_near(&self, at: [f32; 3], reach: f32) -> Vec<Solid> {
        let near = |body: &&Body| {
            let d2: f32 = (0..3).map(|a| (body.position[a] - at[a]).powi(2)).sum();
            !body.absent && d2 <= (body.radius + reach).powi(2) && self.shapes[body.shape].paint.opaque
        };
        let solid = |body: &Body| Solid {
            shape: self.shapes[body.shape].clone(),
            position: body.position,
            rotation: body.rotation,
            scale: body.scale,
        };
        self.bodies.iter().filter(near).map(solid).collect()
    }

    /// Pose une occurrence d'une coque dans le monde, et rend son numéro, à donner à
    /// [`CollisionWorld::shift`] pour la déplacer.
    pub fn place(&mut self, shape: usize, position: [f32; 3], rotation: [[f32; 3]; 3], scale: f32) -> u32 {
        let Some(source) = self.shapes.get(shape) else { return u32::MAX };
        let scale = if scale.abs() < 1e-4 { 1.0 } else { scale };
        // La racine puis la mise à l'échelle peuvent arrondir le rayon vers
        // le bas. Garder les coins dans la sphère, seuls les triangles tranchent.
        let radius = source.radius * scale.abs() * (1.0 + 2.0 * f32::EPSILON);
        let index = self.bodies.len() as u32;
        self.revision += 1;
        self.bodies.push(Body { shape, position, rotation, scale, radius, absent: false });

        let (lo, hi) = cell_range(position, radius);
        for gx in lo.0..=hi.0 {
            for gy in lo.1..=hi.1 {
                self.grid.entry((gx, gy)).or_default().push(index);
            }
        }
        index
    }

    /// Change la pose d'un objet : le battant d'une porte qui s'ouvre, un couvercle qu'on lève.
    ///
    /// La grille n'est retouchée que si l'objet change de cases, ce qui n'arrive presque jamais à
    /// un battant qui tourne sur ses gonds.
    pub fn shift(&mut self, index: u32, position: [f32; 3], rotation: [[f32; 3]; 3]) {
        let Some(body) = self.bodies.get_mut(index as usize) else { return };
        self.revision += u64::from(body.position != position || body.rotation != rotation);
        let (old, new) = (cell_range(body.position, body.radius), cell_range(position, body.radius));
        body.position = position;
        body.rotation = rotation;
        if old == new {
            return;
        }
        for gx in old.0.0..=old.1.0 {
            for gy in old.0.1..=old.1.1 {
                if let Some(cell) = self.grid.get_mut(&(gx, gy)) {
                    cell.retain(|&i| i != index);
                }
            }
        }
        for gx in new.0.0..=new.1.0 {
            for gy in new.0.1..=new.1.1 {
                self.grid.entry((gx, gy)).or_default().push(index);
            }
        }
    }

    /// Retire un objet du décor, ou l'y remet.
    pub fn set_present(&mut self, index: u32, present: bool) {
        if let Some(body) = self.bodies.get_mut(index as usize) {
            self.revision += u64::from(body.absent == present);
            body.absent = !present;
        }
    }

    pub fn body_count(&self) -> usize {
        self.bodies.len()
    }

    pub fn shape_count(&self) -> usize {
        self.shapes.len()
    }

    pub fn triangle_count(&self) -> usize {
        self.shapes.iter().map(|s| s.triangles.len()).sum()
    }

    /// Dégage la capsule du personnage hors du décor et dit ce qu'elle a rencontré.
    ///
    /// Le personnage est une capsule verticale : un cylindre de rayon `radius` et de hauteur
    /// `height`, arrondi aux deux bouts. C'est la forme qui glisse le long d'un mur sans
    /// s'accrocher aux arêtes, et dont le bas arrondi franchit une marche basse sans qu'on ait
    /// besoin de la traiter à part.
    ///
    /// Le dégagement ne connaît que la position d'arrivée. Pour ne pas passer de l'autre
    /// côté d'un mur mince entre deux contacts, le joueur découpe les longs déplacements
    /// horizontaux en pas plus courts que le rayon de la capsule.
    pub fn resolve(&self, feet: [f32; 3], radius: f32, height: f32) -> Contact {
        let passing = self.gap.filter(|gap| gap.holds(feet, radius).is_some());
        let mut position = passing.map_or(feet, |gap| gap.squeeze(feet, radius));
        if let Some(gap) = passing.filter(|gap| gap.holds(position, radius).is_some_and(|(ahead, _)| ahead <= 0.0)) {
            let grounded = position[2] <= gap.foot[2];
            position[2] = position[2].max(gap.foot[2]);
            return Contact { position, grounded, ..Contact::default() };
        }
        let mut contact = Contact::default();
        let mut vertical = true;
        if self.bodies.is_empty() {
            return Contact { position, ..contact };
        }

        // La capsule dépasse à peine du rayon de recherche : un objet plus loin que ça ne peut
        // pas la toucher, quelle que soit sa forme.
        let reach = radius + height;
        for _ in 0..RESOLVE_PASSES {
            let mut push = [0.0f32; 3];
            let (mut deepest, mut lift) = (0.0, 0.0);
            let mut touched = false;
            self.for_each_nearby(position, reach, |shape, body| {
                let (a, b) = capsule_core(position, radius, height);
                if let Some((normal, depth)) = penetration::<false>(shape, body, a, b, radius) {
                    // Devant une porte ouverte, le mur et son battant laissent passer.
                    if passing.is_some() && normal[2] <= WALKABLE_NORMAL_Z {
                        return;
                    }
                    touched = true;
                    // Une paroi à peine penchée pousse aussi un peu vers le bas.
                    contact.ceiling |= normal[2] < -WALKABLE_NORMAL_Z;
                    if normal[2] > WALKABLE_NORMAL_Z {
                        contact.grounded = true;
                        // Sur une surface praticable, on ressort **à la verticale** au lieu de
                        // suivre la normale. Sortir en biais suffirait à faire dériver un
                        // personnage immobile : la pesanteur l'enfonce d'un cheveu à chaque
                        // image, et chaque dégagement le décalerait d'autant sur le côté. Mesuré
                        // sur la véranda du saloon de Goodsprings, ce glissement valait un sixième
                        // d'unité par seconde — invisible sur une image, dix unités par minute.
                        // Comme entre les triangles d'une même coque, retenir l'appui
                        // le plus profond. Au raccord de deux dalles, l'arête voisine
                        // peut demander plus de hauteur que la dalle sous les pieds.
                        let rise = depth / normal[2];
                        if depth > deepest || (depth == deepest && rise > lift) {
                            deepest = depth;
                            lift = rise;
                        }
                    } else {
                        vertical = false;
                        for k in 0..3 {
                            push[k] += normal[k] * depth;
                        }
                    }
                }
            });
            if !touched {
                break;
            }
            // Sur une arête, la normale change dès que les pieds remontent.
            // Garder la distance horizontale au point qui les touche et retrouver
            // la sphère par Pythagore. Les passes suivantes accompagnent le
            // glissement du contact sur une pente. Garder la projection ordinaire
            // si un mur ou un plafond a aussi déplacé le personnage.
            if vertical && lift > deepest {
                let z = (radius - deepest) * (deepest / lift);
                let delta = deepest * (2. * radius - deepest);
                lift = delta / ((z * z + delta).sqrt() + z);
            }
            push[2] += lift;
            for k in 0..3 {
                position[k] += push[k];
            }
        }

        Contact { position, ..contact }
    }

    /// Ouvre un passage dans un mur, ou le referme.
    pub fn set_gap(&mut self, gap: Option<Gap>) {
        self.gap = gap;
    }

    /// Le contact le plus profond entre une sphère et le décor : par où sortir, et de combien.
    ///
    /// C'est la requête des corps rigides, qui ne dégagent pas une capsule debout mais interrogent
    /// le décor en huit points — les coins de leur boîte. Une capsule dont les deux extrémités se
    /// confondent *est* une sphère : tout le travail de `penetration` sert donc tel quel, et il n'y
    /// a pas deux façons de tester le décor dans le moteur, ce qui serait la meilleure façon de les
    /// voir diverger.
    ///
    /// À la différence de `resolve`, rien n'est corrigé ici et le contact le plus profond est
    /// renvoyé seul : c'est le solveur d'impulsions qui décide quoi en faire, car un rebond dépend
    /// de la vitesse au point de contact, que ce module ne connaît pas.
    pub fn sphere_contact(&self, at: [f32; 3], radius: f32) -> Option<([f32; 3], f32)> {
        self.vertical_contact::<false>(at, radius, 0.)
    }

    pub(super) const SUPPORT_EPSILON: f32 = 1.0 / 32.0;

    /// Le terrain est à portée, mais une arête peut encore barrer la descente.
    /// Vérifier la portion de capsule ajoutée entre les deux hauteurs du pied.
    pub(super) fn land_support(&self, [x, y, z]: [f32; 3], floor: f32, radius: f32) -> Option<f32> {
        let start = [x, y, floor + radius];
        let Some(hit) = self.vertical_contact::<false>(start, radius, z - floor) else {
            return Some(floor);
        };
        // Au ras d'un mur, le dégagement précédent peut être inférieur
        // au pas des coordonnées. Ne pas faire perdre le sol pour cet arrondi.
        if hit.1 <= Self::SUPPORT_EPSILON {
            return Some(floor);
        }
        self.confirm_support([x, y, floor], radius, hit).filter(|&h| h >= floor)
    }

    /// En descente, seule la sphère au pied de la capsule cherche un appui.
    /// La sonder un peu sous la hauteur trouvée confirme le contact et écarte
    /// les bords qui la repousseraient sur le côté ou la laisseraient en l'air.
    pub(super) fn support(&self, [x, y, bottom]: [f32; 3], radius: f32) -> Option<f32> {
        let hit = self.vertical_contact::<true>([x, y, bottom + radius], radius, 0.)?;
        self.confirm_support([x, y, bottom], radius, hit)
    }

    fn confirm_support(
        &self, [x, y, bottom]: [f32; 3], radius: f32, (normal, depth): ([f32; 3], f32),
    ) -> Option<f32> {
        let check = Self::SUPPORT_EPSILON;
        // Au bord d'une marche, la normale tourne pendant la remontée.
        // Retrouver la sphère au point de contact par Pythagore. La hauteur
        // proposée doit encore être confirmée par un appui praticable.
        let edge = |up: f32, depth: f32| {
            let z = (radius - depth) * up;
            let delta = depth * (2. * radius - depth);
            let above = (z * z + delta).sqrt();
            (up > 0. && above > WALKABLE_NORMAL_Z * radius).then(|| delta / (above + z))
        };
        let contact = |z| self.sphere_contact([x, y, z + radius - check], radius);
        let mut z = bottom + if normal[2] > WALKABLE_NORMAL_Z {
            depth / normal[2]
        } else {
            edge(normal[2], depth)?
        };
        for pass in 1..RESOLVE_PASSES {
            let mut probe = contact(z);
            if pass == 1 && probe.is_none() && normal[2] > WALKABLE_NORMAL_Z && normal[2] < 1. {
                // La projection sur le plan tangent a dépassé l'arête.
                z = bottom + edge(normal[2], depth)?;
                probe = contact(z);
            }
            let (normal, depth) = probe?;
            if normal[2] > WALKABLE_NORMAL_Z && depth <= 2. * check * normal[2] {
                return Some(z + (depth / normal[2] - check));
            }
            z += edge(normal[2], depth)? - check;
        }
        None
    }

    fn vertical_contact<const SUPPORT: bool>(
        &self, at: [f32; 3], radius: f32, rise: f32,
    ) -> Option<([f32; 3], f32)> {
        let top = [at[0], at[1], at[2] + rise];
        let mut best: Option<([f32; 3], f32)> = None;
        self.for_each_nearby(at, radius + rise, |shape, body| {
            if let Some((normal, depth)) = penetration::<SUPPORT>(shape, body, at, top, radius) {
                if best.is_none_or(|(_, d)| depth > d) {
                    best = Some((normal, depth));
                }
            }
        });
        best
    }

    /// La distance à laquelle un rayon rencontre le décor, s'il le rencontre avant `range`.
    ///
    /// C'est ce qui arrête une balle : sans lui, on toucherait la bouteille derrière le mur. Le
    /// rayon est ramené dans le repère de chaque coque proche, comme la capsule du personnage,
    /// puis confronté à ses triangles par le test de Möller et Trumbore ; les deux faces
    /// comptent, une coque Havok n'ayant pas de dos.
    pub fn ray(&self, origin: [f32; 3], direction: [f32; 3], range: f32) -> Option<f32> {
        self.ray_surface(origin, direction, range, None).map(|hit| hit.0)
    }

    /// Où un rayon touche un objet précis, s'il le touche : le battant d'une porte, et non le vide
    /// qu'elle laisse en s'ouvrant.
    pub fn ray_body(&self, index: u32, origin: [f32; 3], direction: [f32; 3], range: f32) -> Option<f32> {
        let body = self.bodies.get(index as usize).filter(|body| !body.absent)?;
        let mut best = None;
        ray_shape(&self.shapes[body.shape], body, origin, direction, range, &mut best);
        best.map(|hit| hit.0)
    }

    /// Première surface rencontrée dans une direction unitaire. Passer le relief seulement en extérieur.
    /// Quand une crête arrête le tir, inutile de visiter les objets derrière.
    pub fn ray_surface(
        &self,
        origin: [f32; 3],
        direction: [f32; 3],
        range: f32,
        ground: Option<&HeightField>,
    ) -> Option<SurfaceHit> {
        if range < 0. || !range.is_finite() || origin.iter().chain(&direction).any(|x| !x.is_finite()) {
            return None;
        }
        let mut best = ground.and_then(|field| field.ray(origin, direction, range));
        let range = best.map_or(range, |hit| hit.0);
        let centre: [f32; 3] = std::array::from_fn(|k| origin[k] + direction[k] * range * 0.5);
        self.for_each_nearby(centre, range * 0.5, |shape, body| {
            ray_shape(shape, body, origin, direction, range, &mut best);
        });
        best
    }

    /// Relève les triangles qui passent à moins de `reach` de `at`, dans le monde.
    ///
    /// Pour ce qui interroge le même coin de décor des centaines de fois de suite : un corps qui tombe
    /// palpe une quarantaine de points, huit fois par image, et rouvrir chaque coque à chaque fois
    /// coûterait cent fois la chute.
    pub fn triangles_near(&self, at: [f32; 3], reach: f32, out: &mut Vec<[[f32; 3]; 3]>) {
        self.for_each_nearby(at, reach, |shape, body| {
            let placed = |v: [f32; 3]| -> [f32; 3] {
                std::array::from_fn(|r| dot(body.rotation[r], v) * body.scale + body.position[r])
            };
            for triangle in &shape.triangles {
                let corners = triangle.map(|i| placed(shape.vertices[i as usize]));
                let close = (0..3).all(|a| {
                    let (low, high) = corners.iter().fold((f32::MAX, f32::MIN), |(l, h), c| (l.min(c[a]), h.max(c[a])));
                    low <= at[a] + reach && high >= at[a] - reach
                });
                if close {
                    out.push(corners);
                }
            }
        });
    }

    /// Résume quelles coques entourent un point et dans quelle pose. Deux résumés égaux : les
    /// triangles relevés là valent toujours.
    pub(super) fn outline_near(&self, at: [f32; 3], reach: f32) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut state = DefaultHasher::new();
        self.for_each_nearby(at, reach, |_, body| {
            body.shape.hash(&mut state);
            body.scale.to_bits().hash(&mut state);
            body.position.map(f32::to_bits).hash(&mut state);
            body.rotation.map(|row| row.map(f32::to_bits)).hash(&mut state);
        });
        state.finish()
    }

    /// Appelle `visit` pour chaque objet dont la sphère englobante touche celle de la requête.
    fn for_each_nearby(&self, at: [f32; 3], reach: f32, mut visit: impl FnMut(&Shape, &Body)) {
        let (lo, hi) = cell_range(at, reach);
        // Un grand objet occupe un rectangle de cases. Seule la première case commune
        // aux deux rectangles le visite, même après le déplacement d'une porte.
        for gx in lo.0..=hi.0 {
            for gy in lo.1..=hi.1 {
                let Some(cell) = self.grid.get(&(gx, gy)) else { continue };
                for &index in cell {
                    let body = &self.bodies[index as usize];
                    let span = body.radius + reach;
                    let d2: f32 = (0..3).map(|a| (body.position[a] - at[a]).powi(2)).sum();
                    if d2 <= span * span && !body.absent {
                        if (gx, gy) != lo {
                            let first = cell_range(body.position, body.radius).0;
                            if gx != lo.0.max(first.0) || gy != lo.1.max(first.1) {
                                continue;
                            }
                        }
                        visit(&self.shapes[body.shape], body);
                    }
                }
            }
        }
    }
}

/// Confronte un rayon à une coque posée, et garde dans `best` la surface la plus proche.
fn ray_shape(
    shape: &Shape,
    body: &Body,
    origin: [f32; 3],
    direction: [f32; 3],
    range: f32,
    best: &mut Option<SurfaceHit>,
) {
    // La sphère englobante d'abord : la plupart des objets proches du segment ne sont
    // pas sur sa route.
    let to: [f32; 3] = std::array::from_fn(|k| body.position[k] - origin[k]);
    let along = (to[0] * direction[0] + to[1] * direction[1] + to[2] * direction[2]).clamp(0.0, range);
    let gap: f32 = (0..3).map(|k| (to[k] - direction[k] * along).powi(2)).sum();
    if gap > body.radius * body.radius {
        return;
    }
    let scale = body.scale.abs().max(1e-4);
    let d = [origin[0] - body.position[0], origin[1] - body.position[1], origin[2] - body.position[2]];
    let local = |v: [f32; 3]| -> [f32; 3] {
        std::array::from_fn(|r| body.rotation[0][r] * v[0] + body.rotation[1][r] * v[1] + body.rotation[2][r] * v[2])
    };
    let o = local(d).map(|v| v / scale);
    let dir = local(direction);
    for tri in &shape.triangles {
        let [a, b, c] = tri.map(|i| shape.vertices[i as usize]);
        if let Some(t) = ray_triangle(o, dir, a, b, c) {
            let t = t * scale;
            if t <= range && best.is_none_or(|hit| t < hit.0) {
                let n = face_normal(a, b, c, dir);
                *best = Some((t, body.rotation.map(|row| dot(row, n)), shape.paint.matter));
            }
        }
    }
}

/// Ce que le dégagement a trouvé.
#[derive(Debug, Default, Clone, Copy)]
pub struct Contact {
    /// La position des pieds une fois sortie du décor.
    pub position: [f32; 3],
    /// `true` si le personnage repose sur une surface assez plate pour s'y tenir.
    pub grounded: bool,
    /// Une surface assez horizontale a rencontré la capsule par le haut.
    pub ceiling: bool,
}

/// Le triangle touché n'est pas dégénéré. Une coque se tire des deux côtés,
/// les éclats doivent repartir du côté du tireur quel que soit son enroulement.
pub(super) fn face_normal(a: [f32; 3], b: [f32; 3], c: [f32; 3], dir: [f32; 3]) -> [f32; 3] {
    let n = cross(sub(b, a), sub(c, a));
    let factor = dot(n, n).sqrt().recip().copysign(-dot(n, dir));
    n.map(|v| v * factor)
}

/// Möller et Trumbore : la distance le long du rayon à laquelle il traverse le triangle.
pub(crate) fn ray_triangle(origin: [f32; 3], direction: [f32; 3], a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> Option<f32> {
    let sub = |p: [f32; 3], q: [f32; 3]| [p[0] - q[0], p[1] - q[1], p[2] - q[2]];
    let cross = |p: [f32; 3], q: [f32; 3]| [p[1] * q[2] - p[2] * q[1], p[2] * q[0] - p[0] * q[2], p[0] * q[1] - p[1] * q[0]];
    let dot = |p: [f32; 3], q: [f32; 3]| p[0] * q[0] + p[1] * q[1] + p[2] * q[2];
    let (e1, e2) = (sub(b, a), sub(c, a));
    let p = cross(direction, e2);
    let det = dot(e1, p);
    if det.abs() < 1e-8 {
        return None;
    }
    let inv = 1.0 / det;
    let s = sub(origin, a);
    let u = dot(s, p) * inv;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = cross(s, e1);
    let v = dot(direction, q) * inv;
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    let t = dot(e2, q) * inv;
    (t >= 0.0).then_some(t)
}

/// Les deux extrémités du segment intérieur de la capsule.
fn capsule_core(feet: [f32; 3], radius: f32, height: f32) -> ([f32; 3], [f32; 3]) {
    let top = (height - radius).max(radius);
    (
        [feet[0], feet[1], feet[2] + radius],
        [feet[0], feet[1], feet[2] + top],
    )
}

/// Cases de la grille qu'une sphère recouvre.
fn cell_range(at: [f32; 3], radius: f32) -> ((i32, i32), (i32, i32)) {
    let low = |v: f32| ((v - radius) / GRID_STEP).floor() as i32;
    let high = |v: f32| ((v + radius) / GRID_STEP).floor() as i32;
    ((low(at[0]), low(at[1])), (high(at[0]), high(at[1])))
}

/// Cherche de combien la capsule s'enfonce dans une coque, et dans quelle direction en sortir.
///
/// Le travail se fait dans le repère du **modèle**, où les triangles sont écrits : y ramener les
/// deux points de la capsule coûte deux produits matrice-vecteur, contre un par sommet dans
/// l'autre sens. La normale trouvée est ensuite renvoyée dans le monde.
///
/// Quand plusieurs triangles touchent la capsule — un coin de mur, une arête — c'est le plus
/// profond qui gagne. Sommer les dégagements les ferait se cumuler et éjecterait le personnage ;
/// la boucle de `resolve` s'occupe des autres à la passe suivante.
fn penetration<const SUPPORT: bool>(
    shape: &Shape,
    body: &Body,
    a: [f32; 3],
    b: [f32; 3],
    radius: f32,
) -> Option<([f32; 3], f32)> {
    let scale = body.scale.abs().max(1e-4);
    let local = |p: [f32; 3]| {
        let d = [
            p[0] - body.position[0],
            p[1] - body.position[1],
            p[2] - body.position[2],
        ];
        // Transposée = inverse pour une rotation ; l'échelle se défait par division.
        std::array::from_fn(|r| {
            (body.rotation[0][r] * d[0] + body.rotation[1][r] * d[1] + body.rotation[2][r] * d[2])
                / scale
        })
    };
    let la: [f32; 3] = local(a);
    let lb: [f32; 3] = local(b);
    let local_radius = radius / scale;

    // Une grande pièce tient parfois en une seule coque. Un triangle entier d'un
    // même côté de la boîte de la capsule ne peut pas la toucher.
    let low: [f32; 3] = std::array::from_fn(|i| la[i].min(lb[i]) - local_radius);
    let high: [f32; 3] = std::array::from_fn(|i| la[i].max(lb[i]) + local_radius);
    let mut best: Option<([f32; 3], f32)> = None;
    for tri in shape.near_faces(low, high) {
        let p = [
            shape.vertices[tri[0] as usize],
            shape.vertices[tri[1] as usize],
            shape.vertices[tri[2] as usize],
        ];
        if (0..3).any(|i| p.iter().all(|v| v[i] < low[i]) || p.iter().all(|v| v[i] > high[i])) {
            continue;
        }
        let Some((normal, depth)) = capsule_triangle(la, lb, local_radius, &p) else { continue };
        // Une paroi de la même coque peut toucher davantage la sonde
        // que le sol. Comparer les appuis seuls, dans le repère du monde.
        if SUPPORT && dot(body.rotation[2], normal) <= WALKABLE_NORMAL_Z {
            continue;
        }
        if best.is_none_or(|(_, d)| depth > d) {
            best = Some((normal, depth));
        }
    }

    let (normal, depth) = best?;
    // Retour au monde : la rotation seule pour la direction, l'échelle pour la profondeur.
    let world_normal = [
        body.rotation[0][0] * normal[0] + body.rotation[0][1] * normal[1] + body.rotation[0][2] * normal[2],
        body.rotation[1][0] * normal[0] + body.rotation[1][1] * normal[1] + body.rotation[1][2] * normal[2],
        body.rotation[2][0] * normal[0] + body.rotation[2][1] * normal[1] + body.rotation[2][2] * normal[2],
    ];
    Some((world_normal, depth * scale))
}

/// Enfoncement d'une capsule dans un triangle : direction de sortie et profondeur.
///
/// Le principe : trouver le point du triangle le plus proche de l'axe de la capsule, puis le
/// point de l'axe le plus proche de celui-là. Si les deux sont plus près que le rayon, la capsule
/// mord le triangle, et le vecteur qui les sépare dit par où sortir.
///
/// Ce n'est pas la distance exacte entre un segment et un triangle — l'exacte demande de traiter
/// séparément les trois arêtes — mais l'écart ne se manifeste que sur des configurations très
/// obliques, et la boucle de dégagement de `resolve` le rattrape à la passe suivante.
fn capsule_triangle(
    a: [f32; 3],
    b: [f32; 3],
    radius: f32,
    tri: &[[f32; 3]; 3],
) -> Option<([f32; 3], f32)> {
    let ab = sub(tri[1], tri[0]);
    let ac = sub(tri[2], tri[0]);
    let normal = cross(ab, ac);
    let area = dot(normal, normal);
    if area < 1e-12 {
        return None; // triangle dégénéré : le fichier en contient quelques-uns
    }

    // Où l'axe de la capsule croise le plan du triangle, borné au segment. C'est le point de
    // référence : pour un mur vertical et une capsule debout, il tombe à la bonne hauteur.
    let axis = sub(b, a);
    let denominator = dot(normal, axis);
    let reference = match denominator.abs() < 1e-6 {
        // Axe parallèle au plan : n'importe quel point de l'axe est à la même distance, on prend
        // celui du milieu.
        true => [(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5, (a[2] + b[2]) * 0.5],
        false => {
            let t = (dot(normal, sub(tri[0], a)) / denominator).clamp(0.0, 1.0);
            [a[0] + axis[0] * t, a[1] + axis[1] * t, a[2] + axis[2] * t]
        }
    };

    let on_triangle = closest_on_triangle(reference, tri, ab, ac, normal, area);
    // Sur un axe vertical, la hauteur du point se reporte directement.
    // La retrouver par une division puis une multiplication donnait une
    // petite poussée verticale contre un mur parfaitement droit.
    let on_axis = if axis[0] == 0. && axis[1] == 0. {
        [a[0], a[1], on_triangle[2].max(a[2].min(b[2])).min(a[2].max(b[2]))]
    } else {
        closest_on_segment(a, b, on_triangle)
    };

    let away = sub(on_axis, on_triangle);
    let distance = dot(away, away).sqrt();
    if distance >= radius {
        return None;
    }

    // Capsule pile sur la surface : on sort du côté d'où elle vient, que la normale du triangle
    // indique. Sans ce repli, la division par zéro ferait un `NaN` qui téléporterait le joueur.
    let direction = match distance > 1e-5 {
        true => [away[0] / distance, away[1] / distance, away[2] / distance],
        false => {
            let length = area.sqrt();
            let n = [normal[0] / length, normal[1] / length, normal[2] / length];
            match dot(sub(on_axis, tri[0]), n) < 0.0 {
                true => [-n[0], -n[1], -n[2]],
                false => n,
            }
        }
    };
    Some((direction, radius - distance))
}

/// Point d'un triangle le plus proche de `p`, par coordonnées barycentriques bornées.
fn closest_on_triangle(
    p: [f32; 3],
    tri: &[[f32; 3]; 3],
    ab: [f32; 3],
    ac: [f32; 3],
    normal: [f32; 3],
    area: f32,
) -> [f32; 3] {
    // Projection sur le plan, puis coordonnées barycentriques par aires signées.
    let distance = dot(sub(p, tri[0]), normal) / area;
    let flat: [f32; 3] = std::array::from_fn(|k| p[k] - normal[k] * distance);

    let v = sub(flat, tri[0]);
    let u = dot(cross(v, ac), normal) / area;
    let w = dot(cross(ab, v), normal) / area;

    if u >= 0.0 && w >= 0.0 && u + w <= 1.0 {
        return flat;
    }

    // Hors du triangle : le plus proche est sur l'une des trois arêtes.
    let mut best = closest_on_segment(tri[0], tri[1], p);
    let mut best_d2 = distance2(best, p);
    for (from, to) in [(tri[1], tri[2]), (tri[2], tri[0])] {
        let candidate = closest_on_segment(from, to, p);
        let d2 = distance2(candidate, p);
        if d2 < best_d2 {
            best = candidate;
            best_d2 = d2;
        }
    }
    best
}

fn closest_on_segment(a: [f32; 3], b: [f32; 3], p: [f32; 3]) -> [f32; 3] {
    let ab = sub(b, a);
    let length2 = dot(ab, ab);
    if length2 < 1e-12 {
        return a;
    }
    let t = (dot(sub(p, a), ab) / length2).clamp(0.0, 1.0);
    [a[0] + ab[0] * t, a[1] + ab[1] * t, a[2] + ab[2] * t]
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn distance2(a: [f32; 3], b: [f32; 3]) -> f32 {
    dot(sub(a, b), sub(a, b))
}

#[cfg(test)]
mod tests {
    use super::*;

    const IDENTITY: [[f32; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    const RADIUS: f32 = 20.0;
    const HEIGHT: f32 = 120.0;

    /// Un carré horizontal de `size` de côté, centré sur l'origine, à l'altitude `z`.
    fn floor(size: f32, z: f32) -> (Vec<[f32; 3]>, Vec<[u32; 3]>) {
        let h = size * 0.5;
        (
            vec![[-h, -h, z], [h, -h, z], [h, h, z], [-h, h, z]],
            vec![[0, 1, 2], [0, 2, 3]],
        )
    }

    #[test]
    fn pressing_against_a_vertical_panel_cannot_move_the_feet_up_or_down() {
        let mut scene = CollisionWorld::default();
        let panel = [[0., -1024., -64.], [0., 1024., -64.], [0., 0., 448.]];
        let id = scene.add_shape(&panel, &[[0, 1, 2]]).unwrap();
        scene.place(id, [0.; 3], IDENTITY, 1.);
        let radius = crate::game::player::BODY_RADIUS;
        let height = crate::game::player::BODY_HEIGHT;
        for x in [-12., -4., 4., 12.] {
            for z in [0., 0.125, 32.] {
                let contact = scene.resolve([x, 0., z], radius, height);
                assert_eq!(contact.position, [x.signum() * radius, 0., z]);
                assert!(!contact.grounded);
            }
        }
    }

    /// Un mur vertical dans le plan x = 0, face à -X.
    fn wall(size: f32) -> (Vec<[f32; 3]>, Vec<[u32; 3]>) {
        let h = size * 0.5;
        (
            vec![[0.0, -h, 0.0], [0.0, h, 0.0], [0.0, h, size], [0.0, -h, size]],
            vec![[0, 1, 2], [0, 2, 3]],
        )
    }

    #[test]
    fn a_shape_spanning_cells_is_visited_once_even_after_a_move() {
        let mut world = CollisionWorld::default();
        let (vertices, triangles) = floor(2.0 * GRID_STEP, 0.0);
        let shape = world.add_shape(&vertices, &triangles).unwrap();
        let door = world.place(shape, [-GRID_STEP, 0., 0.], IDENTITY, 1.);
        let other = world.place(shape, [GRID_STEP, 0., 0.], IDENTITY, 1.);
        let nearby = |world: &CollisionWorld| {
            let mut xs = Vec::new();
            world.for_each_nearby([0.; 3], 2.0 * GRID_STEP, |_, body| xs.push(body.position[0]));
            xs
        };
        assert_eq!(nearby(&world), [-GRID_STEP, GRID_STEP]);
        world.shift(door, [2.0 * GRID_STEP, -GRID_STEP, 0.], IDENTITY);
        assert_eq!(nearby(&world), [GRID_STEP, 2.0 * GRID_STEP]);
        world.set_present(other, false);
        assert_eq!(nearby(&world), [2.0 * GRID_STEP]);
    }

    /// Le même carré, incliné de `slope` en X : une rampe encore praticable.
    fn ramp(size: f32, slope: f32) -> (Vec<[f32; 3]>, Vec<[u32; 3]>) {
        let h = size * 0.5;
        (
            vec![
                [-h, -h, -h * slope],
                [h, -h, h * slope],
                [h, h, h * slope],
                [-h, h, -h * slope],
            ],
            vec![[0, 1, 2], [0, 2, 3]],
        )
    }

    #[test]
    fn a_body_taken_off_stage_no_longer_stops_anyone() {
        let mut world = world_with(wall(400.0), [0.0; 3]);
        let ray = |world: &CollisionWorld| world.ray([-50.0, 0.0, 60.0], [1.0, 0.0, 0.0], 100.0);
        assert!(ray(&world).is_some());
        world.set_present(0, false);
        assert!(ray(&world).is_none() && world.ray_body(0, [-50.0, 0.0, 60.0], [1.0, 0.0, 0.0], 100.0).is_none());
        world.set_present(0, true);
        assert!(ray(&world).is_some());
    }

    fn world_with(shape: (Vec<[f32; 3]>, Vec<[u32; 3]>), at: [f32; 3]) -> CollisionWorld {
        let mut world = CollisionWorld::default();
        let id = world.add_shape(&shape.0, &shape.1).expect("coque non vide");
        world.place(id, at, IDENTITY, 1.0);
        world
    }

    #[test]
    fn whole_and_partial_blocks_are_built_on_first_contact() {
        let v = [[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]];
        for n in [1, 15, 16, 17] {
            let mut world = CollisionWorld::default();
            let id = world.add_shape(&v, &vec![[0, 1, 2]; n]).unwrap();
            let shape = &world.shapes[id];
            assert!(shape.blocks.get().is_none());
            assert_eq!(shape.near_faces([2.; 3], [3.; 3]).count(), 0);
            assert_eq!(shape.blocks.get().unwrap().len(), n.div_ceil(16));
            assert_eq!(shape.near_faces([0.; 3], [0.; 3]).count(), n);
        }
    }

    #[test]
    fn contact_keeps_the_last_face_and_both_sides_of_a_joint() {
        let mut world = CollisionWorld::default();
        let mut points = Vec::new();
        let mut faces = Vec::new();
        for n in 0..97 {
            let x = n as f32 * 128.;
            let a = points.len() as u32;
            points.extend([[x, -64., 0.], [x, 64., 0.], [x + 128., 0., 0.]]);
            faces.push([a, a + 1, a + 2]);
        }
        let id = world.add_shape(&points, &faces).unwrap();
        let shape = &world.shapes[id];
        let x = 96. * 128.;
        let seam = [x, 0., 0.];
        let group: Vec<_> = shape.near_faces(seam, seam).copied().collect();
        assert!(group.len() < faces.len());
        assert!(faces.ends_with(&group));
        assert!(group.ends_with(&faces[95..]));
        world.place(id, [-x, 0., 0.], IDENTITY, 1.);
        let (_, depth) = world.sphere_contact([32., 0., 5.], 8.).unwrap();
        assert_eq!(depth, 3.);
    }

    #[test]
    fn equal_contacts_keep_the_first_normal_even_across_blocks() {
        let v = [
            [1., -4., -4.], [1., 4., -4.], [1., 0., 4.],
            [-4., 1., -4.], [4., 1., -4.], [0., 1., 4.], [80.; 3],
        ];
        let hit = |a, b| {
            let mut t = vec![[6; 3]; 65];
            t[15] = a;
            t[64] = b;
            let world = world_with((v.to_vec(), t), [0.; 3]);
            world.sphere_contact([0.; 3], 2.)
        };
        let (x, y) = ([0, 1, 2], [3, 4, 5]);
        assert_eq!(hit(x, y), Some(([-1., 0., 0.], 1.)));
        assert_eq!(hit(y, x), Some(([0., -1., 0.], 1.)));
        assert_eq!(hit([6; 3], y), Some(([0., -1., 0.], 1.)));
    }

    /// Un mur posé à x = 500, tourné et grossi : le rayon le rencontre là où il est dans le monde,
    /// et pas derrière lui.
    #[test]
    fn a_ray_stops_at_a_placed_wall() {
        let mut world = CollisionWorld::default();
        let id = world.add_shape(&wall(200.0).0, &wall(200.0).1).unwrap();
        // Un quart de tour autour de Z : le mur du plan x = 0 passe dans le plan y = 0.
        let quarter = crate::render::shaders::placement_rotation([0.0, 0.0, std::f32::consts::FRAC_PI_2]);
        world.place(id, [0.0, 500.0, 0.0], quarter, 2.0);
        let hit = world.ray([0.0, 0.0, 50.0], [0.0, 1.0, 0.0], 2000.0).expect("le mur arrête le rayon");
        assert!((hit - 500.0).abs() < 0.01, "touché à {hit}");
        for side in [-1., 1.] {
            let eye = [0., 500. - side * 300., 50.];
            let (d, n, material) = world.ray_surface(eye, [0., side, 0.], 350., None).unwrap();
            assert!((d - 300.).abs() < 0.01);
            assert!((n[1] + side).abs() < 1e-5, "{n:?}");
            assert_eq!(material, None);
        }
        assert_eq!(world.ray([0.0, 0.0, 50.0], [0.0, -1.0, 0.0], 2000.0), None, "rien dans l'autre sens");
        assert_eq!(world.ray([0.0, 0.0, 50.0], [0.0, 1.0, 0.0], 400.0), None, "hors de portée");
    }

    #[test]
    fn a_ridge_hides_the_wall_only_outdoors() {
        use crate::formats::esm::LAND_GRID;
        let mut field = HeightField::default();
        let mut ridge = [[0.; LAND_GRID]; LAND_GRID];
        for row in &mut ridge {
            row[1] = 128.;
        }
        field.insert((0, 0), &ridge);
        field.set_materials((0, 0), [9, 0, 2, 5]);
        let eye = [16., 40., 64.];
        let dir = [1., 0., 0.];
        let behind = world_with(wall(200.), [300., 40., 0.]);
        let (d, n, m) = behind.ray_surface(eye, dir, 500., Some(&field)).unwrap();
        assert_eq!((d, m), (48., Some(9)));
        assert!(n[0] < -0.7 && n[2] > 0.7);
        assert!((behind.ray(eye, dir, 500.).unwrap() - 284.).abs() < 0.01);
        assert!(behind.ray_surface(eye, dir, 47., Some(&field)).is_none());
        let before = world_with(wall(200.), [32., 40., 0.]);
        let (d, _, m) = before.ray_surface(eye, dir, 500., Some(&field)).unwrap();
        assert!((d - 16.).abs() < 0.01 && m.is_none());
    }

    #[test]
    fn a_bad_ray_cannot_start_a_grid_walk() {
        use crate::formats::esm::LAND_GRID;
        let scene = CollisionWorld::default();
        let mut field = HeightField::default();
        field.insert((0, 0), &[[0.; LAND_GRID]; LAND_GRID]);
        for value in [f32::INFINITY, f32::NEG_INFINITY, f32::NAN] {
            let dir = [1., 0., 0.];
            assert!(scene.ray_surface([value; 3], dir, 100., Some(&field)).is_none());
            assert!(scene.ray_surface([0.; 3], [value; 3], 100., Some(&field)).is_none());
            assert!(scene.ray_surface([0.; 3], dir, value, Some(&field)).is_none());
        }
    }

    /// Sur une pente praticable, un personnage que la pesanteur renfonce sans cesse ne doit pas
    /// dériver latéralement : c'est le glissement qu'on voyait sur la véranda du saloon.
    #[test]
    fn a_walkable_slope_does_not_drag_a_standing_walker() {
        let world = world_with(ramp(400.0, 0.3), [0.0; 3]);
        let mut feet = [0.0, 0.0, 0.0];
        for _ in 0..600 {
            feet[2] -= 0.02; // l'enfoncement d'une image de chute libre
            feet = world.resolve(feet, RADIUS, HEIGHT).position;
        }
        assert!(feet[0].abs() < 0.5, "dérive en X de {} unités", feet[0]);
        assert!(feet[1].abs() < 0.5, "dérive en Y de {} unités", feet[1]);
    }

    #[test]
    fn an_empty_world_lets_everything_through() {
        let world = CollisionWorld::default();
        let contact = world.resolve([10.0, 20.0, 30.0], RADIUS, HEIGHT);
        assert_eq!(contact.position, [10.0, 20.0, 30.0]);
        assert!(!contact.grounded);
    }

    /// Une coque vide — la végétation du jeu — ne doit pas même occuper une place.
    #[test]
    fn the_bounding_sphere_keeps_the_corners_of_a_square_wall() {
        let wall = [[0., -32., -32.], [0., 32., -32.], [0., 32., 32.], [0., -32., 32.]];
        let dir = [1., 0., 0.];
        for scale in [0.5, 1., 2.] {
            let mut world = CollisionWorld::default();
            let shape = world.add_shape(&wall, &[[0, 1, 2], [0, 2, 3]]).unwrap();
            let body = world.place(shape, [128., 0., 0.], IDENTITY, scale);
            let edge = 32. * scale;
            for y in [-edge, edge] {
                for z in [-edge, edge] {
                    let from = [0., y, z];
                    assert_eq!(world.ray_body(body, from, dir, 128.), Some(128.));
                    assert_eq!(world.ray(from, dir, 128.), Some(128.));
                    assert_eq!(world.ray(from, dir, 128f32.next_down()), None);
                    assert_eq!(world.ray([0., y, z * 1.01], dir, 128.), None);
                }
            }
        }
    }

    #[test]
    fn vegetation_registers_no_shape() {
        let mut world = CollisionWorld::default();
        assert!(world.add_shape(&[], &[]).is_none());
        assert!(world.add_shape(&[[0.0; 3]], &[]).is_none());
        assert_eq!(world.shape_count(), 0);
    }

    /// Des pieds enfoncés sous un plancher doivent remonter dessus, et s'y savoir posés.
    #[test]
    fn the_floor_pushes_the_feet_back_up() {
        let world = world_with(floor(400.0, 0.0), [0.0; 3]);
        let contact = world.resolve([0.0, 0.0, -15.0], RADIUS, HEIGHT);
        assert!(contact.grounded, "un plancher est une surface praticable");
        assert!(
            (contact.position[2] - 0.0).abs() < 0.5,
            "les pieds doivent se poser sur le plancher, pas à {}",
            contact.position[2]
        );
        assert!(contact.position[0].abs() < 0.01, "sans dérive latérale");
    }

    #[test]
    fn resting_on_the_lip_of_a_step_does_not_bounce() {
        let world = world_with(floor(400., 0.), [0.; 3]);
        // Le pied repose sur l'arête à onze unités du bord.
        let z = (RADIUS * RADIUS - 11. * 11.).sqrt() - RADIUS;
        let contact = world.resolve([211., 13., z - 4.], RADIUS, HEIGHT);
        assert!(contact.grounded);
        assert_eq!(contact.position[..2], [211., 13.]);
        assert!((contact.position[2] - z).abs() < 0.001, "{contact:?}");
        assert!(world.resolve([211., 13., contact.position[2] - 0.0625], RADIUS, HEIGHT).grounded);
    }

    #[test]
    fn adjoining_slopes_do_not_kick_the_walker_up_at_the_seam() {
        let mut world = world_with(ramp(400.0, 0.75), [-200.0, 0.0, -150.0]);
        world.place(0, [200.0, 0.0, 150.0], IDENTITY, 1.0);
        // À cheval sur le raccord, le bord de droite touche aussi la capsule.
        // Comme sur une seule rampe, les pieds reposent à 0,75 × (-12) + 5.
        let contact = world.resolve([-12.0, 0.0, -8.0], RADIUS, HEIGHT);
        assert!(contact.grounded);
        assert_eq!(contact.position[..2], [-12.0, 0.0]);
        assert!((contact.position[2] + 4.0).abs() < 0.001, "{contact:?}");
    }

    #[test]
    fn crossing_floors_keep_the_higher_support() {
        let mut world = world_with(floor(400.0, 4.0), [0.0; 3]);
        let (vertices, triangles) = ramp(400.0, 0.75);
        let id = world.add_shape(&vertices, &triangles).unwrap();
        world.place(id, [0.0; 3], IDENTITY, 1.0);
        // Le bas arrondi de la capsule repose cinq unités au-dessus de cette rampe.
        for (x, z) in [(-4.0, 4.0), (0.0, 5.0), (4.0, 8.0)] {
            let contact = world.resolve([x, 0.0, -1.0], RADIUS, HEIGHT);
            assert!(contact.grounded);
            assert_eq!(contact.position[..2], [x, 0.0]);
            assert!((contact.position[2] - z).abs() < 0.001, "x={x}, {contact:?}");
        }
    }

    /// Le cas qui donne son nom à la tâche : marcher dans un mur ne doit pas le traverser.
    ///
    /// Le dégagement sort toujours **par le côté le plus proche**, et non par celui d'où l'on
    /// vient — il ne connaît pas le trajet, seulement la position. Ce n'est pas une approximation
    /// gênante : à cinq unités par pas en marche et vingt en course rapide, on ne franchit jamais
    /// le milieu d'une capsule de vingt de rayon en une image, donc le côté le plus proche est
    /// toujours celui d'où l'on vient.
    #[test]
    fn a_wall_stops_the_walker_sideways() {
        let world = world_with(wall(400.0), [0.0; 3]);
        // Le marcheur venait de -X et vient d'entamer le mur de six unités.
        let contact = world.resolve([-14.0, 0.0, 0.0], RADIUS, HEIGHT);
        assert!(!contact.grounded, "un mur vertical ne doit surtout pas compter comme un sol");
        assert!(
            contact.position[0] <= -RADIUS + 0.5,
            "le marcheur doit être recraché à distance de rayon, pas laissé à x = {}",
            contact.position[0]
        );
    }

    /// L'échelle et la rotation du placement doivent être prises en compte : la même coque posée
    /// deux fois différemment n'arrête pas au même endroit.
    #[test]
    fn placement_scale_and_rotation_are_honoured() {
        let mut world = CollisionWorld::default();
        let (v, t) = floor(100.0, 0.0);
        let id = world.add_shape(&v, &t).unwrap();
        // Deux fois plus grand, et posé cent unités plus haut.
        world.place(id, [0.0, 0.0, 100.0], IDENTITY, 2.0);

        // À 60 unités de l'axe, on est hors du plancher d'origine (50) mais dans l'agrandi (100).
        let contact = world.resolve([60.0, 0.0, 90.0], RADIUS, HEIGHT);
        assert!(contact.grounded, "l'échelle doit élargir le plancher");
        assert!((contact.position[2] - 100.0).abs() < 0.5, "z = {}", contact.position[2]);
    }

    /// Un objet loin de la capsule ne doit pas être testé — c'est ce qui rend la grille utile.
    #[test]
    fn distant_bodies_are_not_reached() {
        let world = world_with(floor(400.0, 0.0), [0.0; 3]);
        let far = world.resolve([50_000.0, 0.0, -15.0], RADIUS, HEIGHT);
        assert_eq!(far.position, [50_000.0, 0.0, -15.0]);
        assert!(!far.grounded);
    }

    /// Un coin, où sortir d'un mur enfonce dans l'autre : les passes successives doivent en venir
    /// à bout au lieu de laisser le personnage dans la pierre.
    #[test]
    fn a_corner_resolves_on_both_walls() {
        let mut world = CollisionWorld::default();
        let (v, t) = wall(400.0);
        let id = world.add_shape(&v, &t).unwrap();
        world.place(id, [0.0; 3], IDENTITY, 1.0);
        // Le même mur tourné d'un quart de tour : son plan devient y = 0.
        let quarter = [[0.0, -1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]];
        world.place(id, [0.0; 3], quarter, 1.0);

        let contact = world.resolve([-14.0, -14.0, 10.0], RADIUS, HEIGHT);
        assert!(contact.position[0] <= -RADIUS + 1.0, "x = {}", contact.position[0]);
        assert!(contact.position[1] <= -RADIUS + 1.0, "y = {}", contact.position[1]);
    }
}
