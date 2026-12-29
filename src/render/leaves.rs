//! De quel côté une porte s'ouvre, et en combien de battants.
//!
//! Le jeu ne le dit pas de ses portes de passage : figées, elles ne tournent jamais. La réponse est dans leur
//! forme. Une poignée fait saillie sur le panneau, tout près d'un bord : les gonds sont à l'autre. Restent
//! celles dont la poignée est peinte, les portes doubles modelées d'un bloc, et les ascenseurs, qui
//! coulissent : [`KNOWN`] les nomme, après les avoir toutes regardées de face (118 modèles).
//!
//! Une porte double d'un bloc se coupe ici en son milieu, à la lecture du modèle, pour que chaque moitié ait
//! son corps et ses gonds.

use std::collections::HashMap;

use crate::formats::nif::{CollisionMesh, NifModel, NifSubMesh};

/// Comment s'ouvre une porte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Manner {
    /// Un battant, dont les gonds sont du côté bas (`false`) ou haut (`true`) de son grand axe.
    Hinged(Option<bool>),
    /// Deux battants, gonds aux bords.
    Double,
    /// Un panneau qui rentre dans le mur.
    Slide,
    DoubleSlide,
    /// Un rideau qui monte.
    Rise,
}

impl Manner {
    pub fn is_double(self) -> bool {
        matches!(self, Self::Double | Self::DoubleSlide)
    }
}

/// Ce que la forme ne dit pas.
const KNOWN: [(&str, Manner); 29] = [
    ("hoteldoor01", Manner::Double),
    ("doorstorefrontdbl01", Manner::Double),
    ("offdoormetaldoublestatic", Manner::Double),
    ("offdoorbigmetal01exterior", Manner::Double),
    ("offdoorwooddoublestatic", Manner::Double),
    ("offdoorwooddoublebigstatic", Manner::Double),
    ("paradisefallsdoordouble01", Manner::Double),
    ("nv_hooverdamtowerdoor01", Manner::Double),
    ("nv_hooverdamtowerdoor01_int", Manner::Double),
    ("nv_nipton-town-hall_door", Manner::Double),
    ("ramshacklebusdoor02", Manner::Double),
    ("ultraluxdomedoor01", Manner::Double),
    ("cl_tentpanel", Manner::Double),
    ("lucky38door", Manner::DoubleSlide),
    ("hotelelevatordoor01", Manner::DoubleSlide),
    ("nvlucky38elevatordoor", Manner::DoubleSlide),
    ("hotelelevatordoor02", Manner::Slide),
    ("inddoorbg01", Manner::Rise),
    // Poignée ou charnières peintes.
    ("ghdoor", Manner::Hinged(Some(false))),
    ("wastelandhomeextdoor", Manner::Hinged(Some(false))),
    ("wastelandhomeextdoorint", Manner::Hinged(Some(false))),
    ("wastelandmarqueedoor01", Manner::Hinged(Some(false))),
    ("lamplightsouvenirdoor", Manner::Hinged(Some(false))),
    ("paradisefallsdoor01", Manner::Hinged(Some(false))),
    ("cavedoortocave", Manner::Hinged(Some(false))),
    ("doorstorefront02", Manner::Hinged(Some(false))),
    ("doorstorefront01", Manner::Hinged(Some(true))),
    ("nv_topsextdoor02", Manner::Hinged(Some(true))),
    ("offdoormetaldoor01exterior", Manner::Hinged(Some(true))),
];

fn known(path: &str) -> Option<Manner> {
    let file = path.rsplit(['\\', '/']).next()?;
    let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
    KNOWN.iter().find(|(name, _)| name.eq_ignore_ascii_case(stem)).map(|&(_, manner)| manner)
}

/// Comment s'ouvre une porte qui n'a pas de séquence.
pub fn manner(path: &str, parts: &[NifSubMesh]) -> Manner {
    known(path).unwrap_or_else(|| Manner::Hinged(handle(parts).map(|high| !high)))
}

/// Le petit axe horizontal de cette boîte, puis le grand.
pub fn axes(low: [f32; 3], high: [f32; 3]) -> (usize, usize) {
    if high[0] - low[0] < high[1] - low[1] { (0, 1) } else { (1, 0) }
}

fn bounds<'a>(points: impl Iterator<Item = &'a [f32; 3]>) -> ([f32; 3], [f32; 3]) {
    points.fold(([f32::MAX; 3], [f32::MIN; 3]), |(low, high), p| {
        (std::array::from_fn(|k| low[k].min(p[k])), std::array::from_fn(|k| high[k].max(p[k])))
    })
}

/// Le bord où se trouve la poignée : `true` du côté haut du grand axe.
///
/// Sur chaque face, le panneau est à la profondeur où s'étend le plus de surface. Ce qui en dépasse à
/// hauteur de main, ramassé en un seul endroit près d'un bord, est la poignée. Une barre antipanique, une
/// grille ou des planches clouées s'étalent, et ne disent rien. Le cadre de certains modèles dépasse aussi :
/// on recommence alors sans les bords.
fn handle(parts: &[NifSubMesh]) -> Option<bool> {
    let (low, high) = bounds(parts.iter().flat_map(|part| &part.positions));
    let (thin, wide) = axes(low, high);
    let share = |p: f32, k: usize| (p - low[k]) / (high[k] - low[k]).max(1e-3);
    // Milieu, normale non réduite.
    let faces: Vec<([f32; 3], [f32; 3])> = parts.iter().flat_map(|part| {
        part.indices.chunks_exact(3).map(|t| {
            let [a, b, c] = [0, 1, 2].map(|i| part.positions[t[i] as usize]);
            let edge = |p: [f32; 3]| -> [f32; 3] { std::array::from_fn(|k| p[k] - a[k]) };
            (std::array::from_fn(|k| (a[k] + b[k] + c[k]) / 3.0), super::camera::vec3_cross(edge(b), edge(c)))
        })
    }).collect();
    let area = |n: [f32; 3]| (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
    for margin in [0.0, 0.065] {
        for side in [1.0f32, -1.0] {
            let mut flat: Vec<(f32, f32)> =
                faces.iter().filter(|(_, n)| n[thin] * side > 0.9 * area(*n) && area(*n) > 0.0).map(|(c, n)| (c[thin] * side, area(*n))).collect();
            flat.sort_by(|a, b| a.0.total_cmp(&b.0));
            let total: f32 = flat.iter().map(|f| f.1).sum();
            let mut sum = 0.0;
            let Some(&(panel, _)) = flat.iter().find(|f| { sum += f.1; sum >= 0.6 * total }) else { continue };
            let out = faces.iter().filter(|(c, _)| {
                c[thin] * side > panel + 0.7 && (0.3..0.62).contains(&share(c[2], 2)) && (margin..=1.0 - margin).contains(&share(c[wide], wide))
            });
            let (mut weight, mut first, mut second) = (0.0, 0.0, 0.0);
            for (c, n) in out {
                let (w, u) = (area(*n), share(c[wide], wide));
                (weight, first, second) = (weight + w, first + w * u, second + w * u * u);
            }
            if weight <= 0.0 {
                continue;
            }
            let middle = first / weight;
            let spread = (second / weight - middle * middle).max(0.0).sqrt();
            if spread < 0.06 && !(0.2..=0.8).contains(&middle) {
                return Some(middle > 0.5);
            }
        }
    }
    None
}

/// Coupe en deux une porte double modelée d'un bloc. Chaque sous-maillage en donne deux, celui du côté bas
/// du grand axe puis l'autre, même vide : leur rang dit donc leur battant.
pub fn part(model: &mut NifModel, path: &str) {
    if !known(path).is_some_and(Manner::is_double) {
        return;
    }
    let (low, high) = bounds(model.submeshes.iter().flat_map(|part| &part.positions));
    let (thin, wide) = axes(low, high);
    let middle = (low[wide] + high[wide]) / 2.0;
    model.submeshes = std::mem::take(&mut model.submeshes)
        .into_iter()
        .flat_map(|part| [false, true].map(|upper| cut(&part, thin, wide, middle, upper)))
        .collect();
}

/// Les corps solides des deux moitiés.
pub fn part_solid(solid: &CollisionMesh, low: [f32; 3], high: [f32; 3]) -> [CollisionMesh; 2] {
    let (_, wide) = axes(low, high);
    let middle = (low[wide] + high[wide]) / 2.0;
    [false, true].map(|upper| {
        let mut half = CollisionMesh { vertices: Vec::new(), triangles: Vec::new(), motion: solid.motion };
        for triangle in &solid.triangles {
            let corners = triangle.map(|i| solid.vertices[i as usize]);
            let kept = clip(&corners, |p| if upper { p[wide] - middle } else { middle - p[wide] }, |a, b, t| std::array::from_fn(|k| a[k] + (b[k] - a[k]) * t));
            let base = half.vertices.len() as u32;
            half.triangles.extend((2..kept.len() as u32).map(|i| [base, base + i - 1, base + i]));
            half.vertices.extend(kept);
        }
        half
    })
}

/// La part d'un polygone convexe où `inside` est positif.
fn clip<V: Copy>(corners: &[V], inside: impl Fn(&V) -> f32, between: impl Fn(&V, &V, f32) -> V) -> Vec<V> {
    let mut kept = Vec::with_capacity(corners.len() + 1);
    for (i, a) in corners.iter().enumerate() {
        let b = &corners[(i + 1) % corners.len()];
        let (da, db) = (inside(a), inside(b));
        if da >= 0.0 {
            kept.push(*a);
        }
        if (da > 0.0 && db < 0.0) || (da < 0.0 && db > 0.0) {
            kept.push(between(a, b, da / (da - db)));
        }
    }
    if kept.len() < 3 { Vec::new() } else { kept }
}

#[derive(Clone, Copy)]
struct Corner {
    at: [f32; 3],
    normal: [f32; 3],
    uv: [f32; 2],
    color: [u8; 4],
}

fn cut(part: &NifSubMesh, thin: usize, wide: usize, middle: f32, upper: bool) -> NifSubMesh {
    let corner = |i: u32| {
        let i = i as usize;
        Corner {
            at: part.positions[i],
            normal: part.normals.get(i).copied().unwrap_or([0.0, 0.0, 1.0]),
            uv: part.uvs.get(i).copied().unwrap_or_default(),
            color: part.colors.get(i).copied().unwrap_or([255; 4]),
        }
    };
    let between = |a: &Corner, b: &Corner, t: f32| Corner {
        at: std::array::from_fn(|k| if k == wide { middle } else { a.at[k] + (b.at[k] - a.at[k]) * t }),
        normal: super::camera::vec3_normalize(std::array::from_fn(|k| a.normal[k] + (b.normal[k] - a.normal[k]) * t)),
        uv: std::array::from_fn(|k| a.uv[k] + (b.uv[k] - a.uv[k]) * t),
        color: std::array::from_fn(|k| (a.color[k] as f32 + (b.color[k] as f32 - a.color[k] as f32) * t) as u8),
    };
    let mut half = NifSubMesh {
        positions: Vec::new(), normals: Vec::new(), uvs: Vec::new(), colors: Vec::new(), indices: Vec::new(), sections: Vec::new(),
        ..part.clone()
    };
    let mut ranks: HashMap<[u32; 8], u32> = HashMap::new();
    let mut add = |half: &mut NifSubMesh, c: &Corner| {
        let bits = [c.at[0], c.at[1], c.at[2], c.normal[0], c.normal[1], c.normal[2], c.uv[0], c.uv[1]].map(f32::to_bits);
        *ranks.entry(bits).or_insert_with(|| {
            half.positions.push(c.at);
            half.normals.push(c.normal);
            half.uvs.push(c.uv);
            if !part.colors.is_empty() {
                half.colors.push(c.color);
            }
            half.positions.len() as u32 - 1
        })
    };
    let mut edge: Vec<Corner> = Vec::new();
    for t in part.indices.chunks_exact(3) {
        let kept = clip(&[corner(t[0]), corner(t[1]), corner(t[2])], |c| if upper { c.at[wide] - middle } else { middle - c.at[wide] }, between);
        edge.extend(kept.iter().filter(|c| c.at[wide] == middle));
        let ranks: Vec<u32> = kept.iter().map(|c| add(&mut half, c)).collect();
        for i in 2..ranks.len() {
            half.indices.extend([ranks[0], ranks[i - 1], ranks[i]]);
        }
    }
    // Le chant du battant, à l'endroit de la coupe : sans lui, on verrait qu'il est creux.
    let spread = |k: usize| edge.iter().map(|c| c.at[k]).fold((f32::MAX, f32::MIN), |(a, b), v| (a.min(v), b.max(v)));
    let ((back, front), (foot, head)) = (spread(thin), spread(2));
    if edge.len() >= 4 && front - back > 0.3 && head - foot > 1.0 {
        let near = |z: f32| *edge.iter().min_by(|a, b| {
            let gap = |c: &Corner| (c.at[2] - z).abs() + 0.1 * (front - c.at[thin]);
            gap(a).total_cmp(&gap(b))
        }).unwrap();
        let mut normal = [0.0; 3];
        normal[wide] = if upper { -1.0 } else { 1.0 };
        let mut ring = Vec::with_capacity(4);
        for (z, depth, shift) in [(foot, back, 0.02), (foot, front, 0.0), (head, front, 0.0), (head, back, 0.02)] {
            let mut c = near(z);
            (c.at[thin], c.at[2], c.normal) = (depth, z, normal);
            c.uv[0] += shift;
            ring.push(c);
        }
        let [a, b, c] = [0, 1, 2].map(|i| ring[i].at);
        let side = |p: [f32; 3]| -> [f32; 3] { std::array::from_fn(|k| p[k] - a[k]) };
        if super::camera::vec3_cross(side(b), side(c))[wide] * normal[wide] < 0.0 {
            ring.reverse();
        }
        let ranks: Vec<u32> = ring.iter().map(|c| add(&mut half, c)).collect();
        half.indices.extend([ranks[0], ranks[1], ranks[2], ranks[0], ranks[2], ranks[3]]);
    }
    half
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Un pavé, faces vers l'extérieur.
    fn block(low: [f32; 3], high: [f32; 3]) -> NifSubMesh {
        let mut sub = NifSubMesh::default();
        for axis in 0..3 {
            let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
            for (at, outward) in [(low, -1.0f32), (high, 1.0)] {
                let base = sub.positions.len() as u32;
                for (a, b) in [(0, 0), (1, 0), (1, 1), (0, 1)] {
                    let mut p = [0.0; 3];
                    p[axis] = at[axis];
                    p[u] = if a == 0 { low[u] } else { high[u] };
                    p[v] = if b == 0 { low[v] } else { high[v] };
                    let mut n = [0.0; 3];
                    n[axis] = outward;
                    sub.positions.push(p);
                    sub.normals.push(n);
                    sub.uvs.push([a as f32, b as f32]);
                }
                let order = if outward > 0.0 { [0, 1, 2, 0, 2, 3] } else { [0, 2, 1, 0, 3, 2] };
                sub.indices.extend(order.map(|i| base + i));
            }
        }
        sub
    }

    #[test]
    fn the_hinges_are_opposite_the_handle() {
        let panel = block([0.0, 0.0, 0.0], [4.0, 120.0, 174.0]);
        let knob = |y: f32| block([4.0, y, 80.0], [9.0, y + 6.0, 86.0]);
        assert_eq!(manner("x\\d.nif", &[panel.clone(), knob(106.0)]), Manner::Hinged(Some(false)));
        assert_eq!(manner("x\\d.nif", &[panel.clone(), knob(8.0)]), Manner::Hinged(Some(true)));
        assert_eq!(manner("x\\d.nif", &[panel.clone(), block([4.0, 10.0, 80.0], [9.0, 110.0, 86.0])]), Manner::Hinged(None), "une barre antipanique");
        assert_eq!(manner("x\\d.nif", &[panel]), Manner::Hinged(None));
        assert_eq!(manner("A\\GhDoor.NIF", &[]), Manner::Hinged(Some(false)));
    }

    /// Coupées, les deux moitiés referment le même volume, chacune avec son chant.
    #[test]
    fn a_double_door_becomes_two_closed_leaves() {
        let mut model = NifModel { submeshes: vec![block([0.0, -100.0, 0.0], [6.0, 100.0, 170.0])], ..Default::default() };
        part(&mut model, "architecture\\HotelDoor01.NIF");
        assert_eq!(model.submeshes.len(), 2);
        let volume = |sub: &NifSubMesh| -> f32 {
            sub.indices.chunks_exact(3).map(|t| {
                let [a, b, c] = [0, 1, 2].map(|i| sub.positions[t[i] as usize]);
                super::super::camera::vec3_dot(a, super::super::camera::vec3_cross(b, c)) / 6.0
            }).sum()
        };
        for (half, side) in model.submeshes.iter().zip([-1.0f32, 1.0]) {
            assert!((volume(half) - 102_000.0).abs() < 1.0, "{}", volume(half));
            assert!(half.positions.iter().all(|p| p[1] * side >= 0.0));
            assert_eq!(half.positions.len(), half.normals.len());
        }
        let untouched = model.submeshes.len();
        part(&mut model, "architecture\\autre.nif");
        assert_eq!(model.submeshes.len(), untouched);
    }
}
