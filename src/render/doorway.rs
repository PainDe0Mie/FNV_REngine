//! Une porte ouverte sur un autre lieu.
//!
//! **Le principe.** Une pièce du jeu ne tient pas dans son bâtiment (voir [`super::windows`]) : on ne peut
//! pas la poser derrière la porte. Chaque lieu garde son repère, et la porte devient un trou dans le
//! premier, par où se voit le second, comme par une fenêtre. Deux différences avec elle : le passage est
//! celui de **cette** porte et de sa jumelle, donc exact, et non la moyenne des portes de la maison ; et
//! l'on s'en approche jusqu'à le franchir.
//!
//! **Franchir.** Les deux caméras ne diffèrent que d'un déplacement rigide. Changer de lieu à l'instant où
//! l'œil traverse le plan de la porte ne change donc pas l'image. Encore faut-il qu'elle soit juste tout
//! contre ce plan : à moins de huit unités, le plan proche coupe la porte, et l'on verrait le mur derrière
//! elle. Au lieu de la porte, on dessine donc une boîte plus grande, enfoncée derrière elle. Chaque pixel y
//! retrouve par le calcul où son rayon perce le plan, et se donne cette profondeur-là, ou celle du plan
//! proche s'il l'a déjà dépassée.
//!
//! **Le battant.** Il tourne souvent vers l'autre lieu, où celui d'ici n'existe pas. Le sien se dessine donc
//! par-dessus le trou, ramené au plan de la porte (`fs_leaf`).

use super::camera::{vec3_dot, Camera};
use super::windows::{Seam, Triangle};
use crate::formats::nif::NifTransform;

/// Une ouverture verticale dans un mur, vue d'un de ses deux côtés.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Doorway {
    /// Le milieu du seuil, au sol.
    pub foot: [f32; 3],
    /// Vers le lieu d'où l'on regarde, à l'horizontale.
    pub normal: [f32; 3],
    /// Sa demi-largeur.
    pub half: f32,
    pub height: f32,
}

/// Les portes par lesquelles on passe debout, en unités : ni les trappes, ni les échelles, ni les plaques
/// d'égout. Le plus grand battant du jeu, au Lucky 38, en fait 676.
const WIDTHS: std::ops::RangeInclusive<f32> = 55.0..=700.0;
const HEIGHTS: std::ops::RangeInclusive<f32> = 105.0..=480.0;
/// L'épaisseur au-delà de laquelle ce n'est plus un battant, mais un bout de tunnel ou une tente.
const THICKEST: f32 = 60.0;
/// De combien la boîte dessinée déborde de la porte, et s'enfonce derrière elle.
const RECESS: f32 = 40.0;
/// L'épaisseur du mur de l'autre lieu qu'on efface autour de sa porte, quand la nôtre est plus grande.
const WALL: f32 = 26.0;

impl Doorway {
    /// L'ouverture que ferme un battant, vue du côté de `from`. `None` si ce n'est pas une porte par où
    /// l'on passe debout.
    pub fn of((placed, low, high): (NifTransform, [f32; 3], [f32; 3]), from: [f32; 3]) -> Option<Self> {
        // Une porte penchée n'est pas dans un mur.
        if placed.rotation[2][2] < 0.999 {
            return None;
        }
        let size: [f32; 3] = std::array::from_fn(|k| (high[k] - low[k]) * placed.scale);
        let thin = usize::from(size[1] < size[0]);
        let (thick, wide) = (size[thin], size[1 - thin]);
        if thick > THICKEST || !WIDTHS.contains(&wide) || !HEIGHTS.contains(&size[2]) {
            return None;
        }
        let mut foot: [f32; 3] = std::array::from_fn(|k| (low[k] + high[k]) / 2.0);
        foot[2] = low[2];
        let foot = placed.apply_point(foot);
        let mut axis = [0.0; 3];
        axis[thin] = 1.0;
        let axis = placed.apply_normal(axis);
        let ahead = (0..2).map(|k| (from[k] - foot[k]) * axis[k]).sum::<f32>();
        let normal = [axis[0] * ahead.signum(), axis[1] * ahead.signum(), 0.0];
        // Le trou est à fleur du battant fermé, qu'il cache : poignée comprise.
        let front = thick / 2.0 + 1.0;
        Some(Self { foot: std::array::from_fn(|k| foot[k] + normal[k] * front), normal, half: wide / 2.0, height: size[2] })
    }

    /// Le grand axe du seuil. En passant de l'autre côté, il se retourne.
    pub fn across(&self) -> [f32; 3] {
        [-self.normal[1], self.normal[0], 0.0]
    }

    /// L'ouverture en deux triangles, un peu débordée : ce qui retient les corps que personne ne porte
    /// d'un lieu à l'autre.
    pub fn pane(&self) -> [[[f32; 3]; 3]; 2] {
        let across = self.across();
        let corner = |side: f32, up: f32| -> [f32; 3] {
            let p: [f32; 3] = std::array::from_fn(|k| self.foot[k] + across[k] * side * (self.half + 20.0));
            [p[0], p[1], p[2] + up]
        };
        let (a, b, c, d) = (corner(-1.0, -40.0), corner(1.0, -40.0), corner(1.0, self.height + 20.0), corner(-1.0, self.height + 20.0));
        [[a, b, c], [a, c, d]]
    }

    /// De combien un point est devant la porte ; négatif, il l'a franchie.
    pub fn side(&self, p: [f32; 3]) -> f32 {
        (0..2).map(|k| (p[k] - self.foot[k]) * self.normal[k]).sum()
    }

    /// De combien un point est à côté de son milieu.
    pub fn along(&self, p: [f32; 3]) -> f32 {
        let across = self.across();
        (0..2).map(|k| (p[k] - self.foot[k]) * across[k]).sum()
    }

    /// À quelle distance ce rayon la perce, de l'endroit vers l'envers.
    pub fn pierced(&self, eye: [f32; 3], way: [f32; 3]) -> Option<f32> {
        let toward = -(way[0] * self.normal[0] + way[1] * self.normal[1]);
        let reach = self.side(eye) / toward;
        if toward <= 1e-4 || reach < 0.0 {
            return None;
        }
        let at: [f32; 3] = std::array::from_fn(|k| eye[k] + way[k] * reach);
        let inside = self.along(at).abs() <= self.half && (0.0..=self.height).contains(&(at[2] - self.foot[2]));
        inside.then_some(reach)
    }

    /// Ce déplacement passe-t-il la porte, dans le sens de l'entrée ?
    pub fn crossed(&self, before: [f32; 3], now: [f32; 3]) -> bool {
        let (a, b) = (self.side(before), self.side(now));
        if a < 0.0 || b >= 0.0 {
            return false;
        }
        let t = a / (a - b);
        let at: [f32; 3] = std::array::from_fn(|k| before[k] + (now[k] - before[k]) * t);
        self.along(at).abs() <= self.half && (0.0..=self.height).contains(&(at[2] - self.foot[2]))
    }

    /// Le passage d'ici à l'autre côté : on y entre dos à sa porte.
    pub fn seam(&self, other: &Self) -> Seam {
        let heading = |v: [f32; 3]| v[1].atan2(v[0]);
        Seam::between(self.foot, other.foot, heading(other.normal) - heading(self.normal) + std::f32::consts::PI)
    }

    /// La boîte à dessiner, faces tournées vers l'intérieur : tout rayon qui passe la porte en ressort par
    /// une face et une seule.
    pub fn recess(&self) -> Vec<Triangle> {
        let across = self.across();
        let (wide, low, high) = (self.half + RECESS, -RECESS, self.height + RECESS);
        let at = |a: f32, back: f32, z: f32| -> [f32; 3] {
            let p: [f32; 3] = std::array::from_fn(|k| self.foot[k] + across[k] * a - self.normal[k] * back);
            [p[0], p[1], p[2] + z]
        };
        let faces = [
            [at(wide, RECESS, low), at(-wide, RECESS, low), at(-wide, RECESS, high), at(wide, RECESS, high)],
            [at(wide, 0.0, low), at(wide, RECESS, low), at(wide, RECESS, high), at(wide, 0.0, high)],
            [at(-wide, RECESS, low), at(-wide, 0.0, low), at(-wide, 0.0, high), at(-wide, RECESS, high)],
            [at(wide, 0.0, low), at(-wide, 0.0, low), at(-wide, RECESS, low), at(wide, RECESS, low)],
            [at(wide, RECESS, high), at(-wide, RECESS, high), at(-wide, 0.0, high), at(wide, 0.0, high)],
        ];
        let middle = at(0.0, RECESS / 2.0, self.height / 2.0);
        let inward = |t: Triangle| {
            let edge = |i: usize| -> [f32; 3] { std::array::from_fn(|k| t[i][k] - t[0][k]) };
            let normal = super::camera::vec3_cross(edge(1), edge(2));
            let to: [f32; 3] = std::array::from_fn(|k| middle[k] - t[0][k]);
            if vec3_dot(normal, to) > 0.0 { t } else { [t[0], t[2], t[1]] }
        };
        faces.iter().flat_map(|&[a, b, c, d]| [inward([a, b, c]), inward([a, c, d])]).collect()
    }

    /// Ce qu'en lit le shader, relativement à l'œil : à cent mille unités de l'origine, un `f32` ne
    /// distingue plus le centième, et la porte tremblerait quand on la touche.
    pub(super) fn uniform(&self, eye: [f32; 3]) -> [[f32; 4]; 4] {
        let ([x, y, _], [u, v, _]) = (self.normal, self.across());
        let floor = self.foot[2] - eye[2];
        [[x, y, 0.0, self.side(eye)], [u, v, 0.0, self.along(eye)], [self.half, floor, floor + self.height, WALL], [0.0; 4]]
    }

    /// La même, vue de l'autre lieu où la caméra a été portée.
    pub(super) fn beyond(&self, seam: &Seam, eye: &Camera) -> [[f32; 4]; 4] {
        let mut told = self.uniform(eye.position);
        for row in &mut told[..2] {
            let turned = seam.outward([row[0], row[1], 0.0]);
            (row[0], row[1]) = (turned[0], turned[1]);
        }
        told
    }
}

/// Les shaders des portes, ajoutés à celui des modèles.
pub(super) const SHADER: &str = r#"
struct Threshold {
    @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
};

struct ThresholdOutput {
    @location(0) color: vec4<f32>,
    @location(1) surface: vec4<f32>,
    @builtin(frag_depth) depth: f32,
};

@vertex
fn vs_doorway(@location(0) position: vec3<f32>) -> Threshold {
    return Threshold(frame.view_proj * vec4<f32>(position, 1.0), position);
}

/// Où le rayon qui mène à ce point perce le plan de la porte, en part du chemin depuis l'œil ; négatif s'il
/// passe à côté.
fn doorway_hit(world: vec3<f32>) -> f32 {
    let ray = world - frame.camera_pos.xyz;
    let toward = -dot(ray.xy, frame.door[0].xy);
    if (frame.door[0].w <= 0.0 || toward <= 0.0) { return -1.0; }
    let t = frame.door[0].w / toward;
    let along = frame.door[1].w + dot(ray.xy, frame.door[1].xy) * t;
    let up = ray.z * t;
    let size = frame.door[2];
    if (abs(along) > size.x || up < size.y || up > size.z) { return -1.0; }
    return t;
}

/// La profondeur du plan de la porte sur ce rayon, comme l'écrirait la projection.
fn doorway_depth(world: vec3<f32>, t: f32) -> f32 {
    let reach = t * dot(world - frame.camera_pos.xyz, frame.camera_forward.xyz);
    let nf = frame.view_params.xy;
    // Collé à la porte, on est en deçà du plan proche : garder de quoi passer devant elle au battant.
    return max(nf.y / (nf.y - nf.x) * (1.0 - nf.x / max(reach, nf.x)), 1.0e-3);
}

@fragment
fn fs_doorway_mask(in: Threshold) -> @builtin(frag_depth) f32 {
    let t = doorway_hit(in.world);
    if (t < 0.0) { discard; }
    return doorway_depth(in.world, t);
}

@fragment
fn fs_doorway_backing(in: Threshold) -> ThresholdOutput {
    if (doorway_hit(in.world) < 0.0) { discard; }
    return ThresholdOutput(vec4<f32>(0.0, 0.0, 0.0, 1.0), vec4<f32>(0.0), 1.0);
}

@fragment
fn fs_doorway(in: Threshold) -> ThresholdOutput {
    let t = doorway_hit(in.world);
    if (t < 0.0) { discard; }
    return ThresholdOutput(vec4<f32>(seen_through(in.clip), 1.0), vec4<f32>(0.0), doorway_depth(in.world, t));
}

@group(1) @binding(0) var kept_depth: texture_depth_2d;
@group(1) @binding(1) var beyond_surface: texture_2d<f32>;
@group(2) @binding(0) var beyond_depth: texture_depth_2d;

struct Merged {
    @location(0) surface: vec4<f32>,
    @builtin(frag_depth) depth: f32,
};

@fragment
fn fs_doorway_merge(in: Threshold) -> Merged {
    let t = doorway_hit(in.world);
    if (t < 0.0) { discard; }
    let at = vec2<i32>(in.clip.xy);
    // Quelque chose d'ici est passé devant la porte : son battant, une rambarde, quelqu'un.
    if (textureLoad(kept_depth, at, 0) < doorway_depth(in.world, t) - 2.0e-6) { discard; }
    var surface = textureLoad(beyond_surface, at, 0);
    let n = unfold_normal(surface.xy);
    let turn = vec2<f32>(frame.door[0].z, frame.door[1].z);
    surface = vec4<f32>(fold_normal(vec3<f32>(n.x * turn.x + n.y * turn.y, n.y * turn.x - n.x * turn.y, n.z)), surface.zw);
    return Merged(surface, textureLoad(beyond_depth, at, 0));
}

// Le battant d'ici, même passé de l'autre côté : il se voit alors par la porte seulement, à la profondeur
// de celle-ci. Ce qui l'en éloigne ne compte plus que pour un cheveu, qui garde ses pièces en ordre.
//
// Chaque lieu a son battant, au même endroit, chacun sous sa lumière. Celui d'ici s'efface devant l'autre à
// mesure qu'il s'ouvre : noir à l'ombre du porche, il s'éclairerait sinon d'un coup quand on entre.
@fragment
fn fs_leaf(in: VertexOutput) -> ThresholdOutput {
    let out = shade_model(in);
    let ray = in.world_position - frame.camera_pos.xyz;
    let past = -(frame.door[0].w + dot(ray.xy, frame.door[0].xy));
    var depth = in.clip_position.z;
    if (past > 0.0) {
        let t = doorway_hit(in.world_position);
        if (t < 0.0) { discard; }
        let behind = saturate((1.0 - t) * length(ray) / 600.0);
        depth = doorway_depth(in.world_position, t) * (1.0 - 2.0e-4 * (1.0 - 0.9 * behind));
        let inside = frame.door[3].x;
        if (inside >= 1.0) { discard; }
        return ThresholdOutput(vec4<f32>(mix(out.color.rgb, seen_through(in.clip_position), inside), 1.0), out.surface, depth);
    }
    return ThresholdOutput(vec4<f32>(out.color.rgb, 1.0), out.surface, depth);
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn turned(angle: f32, at: [f32; 3]) -> NifTransform {
        NifTransform { rotation: super::super::shaders::placement_rotation([0.0, 0.0, angle]), translation: at, scale: 1.0 }
    }

    fn near(a: [f32; 3], b: [f32; 3]) -> bool {
        (0..3).all(|k| (a[k] - b[k]).abs() < 0.02)
    }

    /// Entrer tout droit fait sortir tout droit de l'autre côté, au même endroit du seuil.
    #[test]
    fn walking_in_comes_out_the_other_side_facing_away() {
        let here = Doorway::of((turned(0.4, [-70_000.0, 3_600.0, 8_400.0]), [-3.0, -45.0, -72.0], [3.0, 45.0, 72.0]), [-70_100.0, 3_600.0, 8_400.0]).unwrap();
        let there = Doorway::of((turned(2.0, [640.0, -72.0, 2_350.0]), [-48.0, -4.0, 0.0], [48.0, 5.0, 159.0]), [700.0, -300.0, 2_350.0]).unwrap();
        let seam = here.seam(&there);
        assert!(near(seam.carry(here.foot), there.foot));
        for (s, a) in [(50.0, 0.0), (0.0, 20.0), (-30.0, -12.0)] {
            let across = here.across();
            let p = std::array::from_fn(|k| here.foot[k] + here.normal[k] * s + across[k] * a);
            let q = seam.carry(p);
            assert!((there.side(q) + s).abs() < 0.02, "{s} {}", there.side(q));
            assert!((there.along(q) + a).abs() < 0.02);
            // Et l'on revient au même point.
            assert!(near(there.seam(&here).carry(q), p));
        }
        // Le regard tourne avec : vers la porte d'ici, c'est dos à celle de là-bas.
        let ahead = seam.outward(here.normal.map(|v| -v));
        assert!(near(ahead, there.normal));
    }

    #[test]
    fn only_a_step_through_the_opening_crosses_it() {
        let door = Doorway { foot: [0.0; 3], normal: [1.0, 0.0, 0.0], half: 45.0, height: 144.0 };
        assert!(door.crossed([3.0, 10.0, 119.0], [-0.5, 10.0, 119.0]));
        assert!(!door.crossed([3.0, 10.0, 119.0], [0.5, 10.0, 119.0]));
        assert!(!door.crossed([-3.0, 10.0, 119.0], [3.0, 10.0, 119.0]), "on en sort par l'autre passage");
        assert!(!door.crossed([3.0, 60.0, 119.0], [-3.0, 60.0, 119.0]), "à côté");
        assert_eq!(door.pierced([30.0, 10.0, 119.0], [-1.0, 0.0, 0.0]), Some(30.0));
        assert_eq!(door.pierced([30.0, 10.0, 119.0], [1.0, 0.0, 0.0]), None, "on lui tourne le dos");
        assert_eq!(door.pierced([30.0, 60.0, 119.0], [-1.0, 0.0, 0.0]), None, "le mur d'à côté");
        assert!(!door.crossed([3.0, 0.0, 200.0], [-3.0, 0.0, 200.0]), "par-dessus");
    }

    #[test]
    fn hatches_and_tunnels_are_not_doors() {
        let of = |low, high| Doorway::of((turned(0.0, [0.0; 3]), low, high), [100.0, 100.0, 0.0]);
        assert!(of([-45.0, -45.0, 0.0], [45.0, 45.0, 1.0]).is_none(), "une plaque d'égout");
        assert!(of([-16.0, -4.0, -43.0], [16.0, 3.0, 44.0]).is_none(), "une échelle");
        assert!(of([-220.0, -179.0, -182.0], [178.0, 191.0, 81.0]).is_none(), "un bout de tunnel");
        let door = of([-11.0, 0.0, 1.0], [5.0, 129.0, 176.0]).unwrap();
        assert_eq!((door.half, door.height, door.normal), (64.5, 175.0, [1.0, 0.0, 0.0]));
    }

    /// Tout rayon qui passe la porte rencontre une face de la boîte tournée vers lui, et une seule.
    #[test]
    fn every_ray_through_the_door_leaves_the_recess_once() {
        let door = Doorway { foot: [10.0, 20.0, 30.0], normal: [0.6, 0.8, 0.0], half: 40.0, height: 140.0 };
        let across = door.across();
        let faces = door.recess();
        let eye_at = |s: f32, a: f32| -> [f32; 3] { std::array::from_fn(|k| door.foot[k] + door.normal[k] * s + across[k] * a + if k == 2 { 119.0 } else { 0.0 }) };
        for (s, a) in [(0.05, 0.0), (0.05, 28.0), (60.0, -70.0), (300.0, 10.0)] {
            let eye = eye_at(s, a);
            for i in 0..100 {
                let (u, v) = ((i % 10) as f32 / 9.0 * 1.9 - 0.95, (i / 10) as f32 / 9.0 * 0.9 + 0.05);
                let through: [f32; 3] = std::array::from_fn(|k| door.foot[k] + across[k] * u * door.half + if k == 2 { v * door.height } else { 0.0 });
                let ray: [f32; 3] = std::array::from_fn(|k| through[k] - eye[k]);
                let hits = faces.iter().filter(|t| {
                    let edge = |i: usize| -> [f32; 3] { std::array::from_fn(|k| t[i][k] - t[0][k]) };
                    let normal = super::super::camera::vec3_cross(edge(1), edge(2));
                    vec3_dot(normal, ray) < 0.0 && crate::game::collision::ray_triangle(eye, ray, t[0], t[1], t[2]).is_some_and(|t| t > 1.0)
                });
                // Une arête commune à deux triangles peut compter pour les deux.
                let hits = hits.count();
                assert!((1..=2).contains(&hits), "œil {s} {a}, rayon {i} : {hits}");
            }
        }
    }

    /// Toutes les portes de passage du jeu : combien s'ouvrent, et celles de Goodsprings en font partie. À
    /// chacune, on arrive bien devant, et le battant à qui l'on a donné des gonds finit de côté.
    #[test]
    #[ignore = "nécessite les données de Fallout: New Vegas"]
    fn the_doors_of_the_game_open_on_both_sides() {
        use super::super::fixtures::load_mechanisms;
        use std::collections::{BTreeSet, HashMap, HashSet};
        let vfs = crate::vfs::VirtualFileSystem::mount(crate::vfs::installed_data()).unwrap();
        let esm = crate::formats::esm::load(&vfs.data_path().join(crate::DEFAULT_ESM)).unwrap();
        let all = esm.references.iter().map(|r| (0, r));
        let all = all.chain(esm.interiors.iter().flat_map(|(&cell, room)| room.references.iter().map(move |r| (cell, r))));
        let doors: HashMap<u32, (u32, &crate::formats::esm::Reference)> =
            all.filter(|(_, r)| r.teleport.is_some()).map(|(cell, r)| (r.form_id, (cell, r))).collect();
        let model = |base: u32| esm.base_objects.get(&base).filter(|b| &b.kind == b"DOOR").map(|b| b.model.clone());
        let paths: BTreeSet<String> = doors.values().filter_map(|(_, r)| model(r.base_id)).collect();
        let paths: HashSet<String> = paths.into_iter().collect();
        let mechanisms = load_mechanisms(&vfs, paths.iter(), &paths);
        println!("{} modèles de portes de passage, {} s'ouvrent", paths.len(), mechanisms.len());

        let opening = |r: &crate::formats::esm::Reference, from: [f32; 3]| {
            let (low, high) = mechanisms.get(&model(r.base_id)?)?.leaf_box()?;
            let placed = NifTransform { rotation: super::super::shaders::placement_rotation(r.rotation), translation: r.position, scale: r.scale };
            Doorway::of((placed, low, high), from)
        };
        let (mut agreeing, mut crossing) = (0, 0);
        let (mut fine, mut total, mut home, mut refused) = (0, 0, Vec::new(), HashMap::<String, usize>::new());
        for (cell, door) in doors.values().filter(|(cell, _)| *cell != 0) {
            let way = door.teleport.unwrap();
            let Some(&(_, twin)) = doors.get(&way.door) else { continue };
            total += 1;
            let here = opening(door, twin.teleport.unwrap().position);
            let there = opening(twin, way.position);
            let room = &esm.interiors[cell].editor_id;
            let (Some(here), Some(there)) = (here, there) else {
                *refused.entry(model(door.base_id).unwrap_or_default()).or_default() += 1;
                if room.starts_with("GS") {
                    println!("  {room} {:08X} refusée", door.form_id);
                }
                continue;
            };
            fine += 1;
            // Les gonds de chaque côté, ramenés d'ici : la même porte les a au même bord.
            let hinge = |r: &crate::formats::esm::Reference| {
                let at = mechanisms.get(&model(r.base_id)?)?.hinge_at()?;
                Some(NifTransform { rotation: super::super::shaders::placement_rotation(r.rotation), translation: r.position, scale: r.scale }.apply_point(at))
            };
            match (hinge(door), hinge(twin)) {
                (Some(a), Some(b)) if here.along(a) * there.along(b) < 0.0 => agreeing += 1,
                (Some(_), Some(_)) => crossing += 1,
                _ => {}
            }
            if room.starts_with("GS") {
                // On arrive devant l'autre porte, à portée de pas.
                let ahead = there.side(way.position);
                println!("  {room} {:08X} -> {:08X} : {:.0}×{:.0} et {:.0}×{:.0}, on arrive à {ahead:.0}, de côté {:.0}",
                    door.form_id, twin.form_id, here.half * 2.0, here.height, there.half * 2.0, there.height, there.along(way.position));
                assert!(ahead > 0.0);
                home.push(room.clone());
            }
        }
        let mut refused: Vec<_> = refused.into_iter().collect();
        refused.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
        println!("Gonds du même côté dehors et dedans : {agreeing}, opposés : {crossing}.");
        println!("{fine} passages sur {total}. Les autres :");
        refused.iter().take(12).for_each(|(path, count)| println!("  {count:>4} {path}"));
        assert!(fine * 10 > total * 7, "{fine} sur {total}");
        for room in ["GSProspectorSaloonInterior", "GSDocMitchellHouse", "GSGeneralStore"] {
            assert!(home.iter().any(|name| name == room), "{room}");
        }
    }
}
