//! Caler les vitres d'une façade sur la pièce qu'elles doivent montrer.
//!
//! Un intérieur n'a pas les dimensions de son bâtiment. Posé derrière la façade par ses seules
//! portes, il laisse souvent une vitre à cheval sur une cloison : sur les 2 265 fenêtres des
//! maisons de la carte, 115 seulement ont une vraie fenêtre de la pièce à moins de trois mètres.
//! Chez Doc, celle du porche montrait ainsi deux pièces et le vide noir qui les sépare.
//!
//! On cherche donc pour chaque fenêtre un petit déplacement d'où l'on ne voit **qu'une pièce, et
//! en entier**. Des rayons partent de la vitre dans toutes les directions d'où un passant peut
//! regarder. Les murs du jeu n'ont qu'une face : un rayon qui rencontre l'envers d'un mur sort
//! d'un vide entre deux pièces, et un rayon qui ne rencontre rien se perd dehors. Une fenêtre à
//! qui aucun déplacement ne convient garde la vitre que le jeu lui a peinte.

use rayon::prelude::*;

use super::camera::{vec3_cross, vec3_dot, vec3_normalize};
use super::windows::{Bay, Triangle};

/// Jusqu'où une fenêtre peut glisser dans chaque direction du sol, en unités.
const REACH: f32 = 300.0;
/// Pas de la recherche, pour une maison de taille ordinaire.
const STEP: f32 = 30.0;
/// Hauteurs essayées, en plus de celle que donnent les portes.
const LEVELS: [f32; 3] = [0.0, 48.0, -48.0];
/// Ce qu'on essaie au plus pour une maison : au-delà, le pas s'élargit.
const BUDGET: usize = 60_000;
/// L'épaisseur d'un mur : l'envers qu'on traverse en deçà est celui où la fenêtre est percée.
const WALL: f32 = 70.0;
/// Un mur plus proche que cela bouche la fenêtre.
const CLEARANCE: f32 = 60.0;
/// Part des regards qui peuvent se perdre : un trou de décor, le jour d'une porte.
const LOST: f32 = 0.15;
/// Combien de déplacements une maison peut avoir : chacun est une vue de plus à dessiner.
pub(super) const MAX_LOOKS: usize = 6;

struct Face {
    corner: [f32; 3],
    edges: [[f32; 3]; 2],
    two_sided: bool,
}

struct Node {
    low: [f32; 3],
    high: [f32; 3],
    /// Une feuille : son premier triangle et leur nombre. Un nœud : ses deux enfants, et zéro.
    first: u32,
    second: u32,
    count: u32,
}

/// Les faces opaques d'une pièce, rangées pour y lancer des rayons.
pub struct Sight {
    faces: Vec<Face>,
    nodes: Vec<Node>,
    /// Les fenêtres de la pièce elle-même.
    windows: Vec<Bay>,
}

fn minus(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|i| a[i] - b[i])
}

fn plus(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    std::array::from_fn(|i| a[i] + b[i] * t)
}

impl Sight {
    /// `triangles` porte pour chacun s'il se voit des deux côtés.
    pub fn new(triangles: Vec<(Triangle, bool)>, windows: Vec<Bay>) -> Self {
        let mut faces: Vec<Face> = triangles
            .into_iter()
            .map(|([a, b, c], two_sided)| Face { corner: a, edges: [minus(b, a), minus(c, a)], two_sided })
            .collect();
        let mut nodes = Vec::new();
        if !faces.is_empty() {
            let count = faces.len();
            split(&mut faces, 0, count, &mut nodes);
        }
        Self { faces, nodes, windows }
    }

    /// La première face rencontrée après `from` : sa distance, et si l'on en voit l'endroit.
    fn first(&self, origin: [f32; 3], way: [f32; 3], from: f32) -> Option<(f32, bool)> {
        let inverse = way.map(|w| 1.0 / if w.abs() < 1e-9 { 1e-9 } else { w });
        let mut best: Option<(f32, bool)> = None;
        let mut stack = [0u32; 64];
        let mut depth = usize::from(!self.nodes.is_empty());
        while depth > 0 {
            depth -= 1;
            let node = &self.nodes[stack[depth] as usize];
            let (mut enter, mut leave) = (from, best.map_or(f32::MAX, |b| b.0));
            for a in 0..3 {
                let (t, u) = ((node.low[a] - origin[a]) * inverse[a], (node.high[a] - origin[a]) * inverse[a]);
                enter = enter.max(t.min(u));
                leave = leave.min(t.max(u));
            }
            if enter > leave {
                continue;
            }
            if node.count == 0 {
                stack[depth] = node.first;
                stack[depth + 1] = node.second;
                depth += 2;
                continue;
            }
            for face in &self.faces[node.first as usize..(node.first + node.count) as usize] {
                let p = vec3_cross(way, face.edges[1]);
                let det = vec3_dot(face.edges[0], p);
                if det.abs() < 1e-7 {
                    continue;
                }
                let s = minus(origin, face.corner);
                let u = vec3_dot(s, p) / det;
                let q = vec3_cross(s, face.edges[0]);
                let v = vec3_dot(way, q) / det;
                if u < 0.0 || v < 0.0 || u + v > 1.0 {
                    continue;
                }
                let t = vec3_dot(face.edges[1], q) / det;
                if t > from && best.is_none_or(|b| t < b.0) {
                    best = Some((t, det > 0.0 || face.two_sided));
                }
            }
        }
        best
    }

    /// Le regard parti de la vitre tombe-t-il dans la pièce où elle est percée ?
    fn lands(&self, origin: [f32; 3], way: [f32; 3], inward: [f32; 3]) -> bool {
        let slant = vec3_dot(way, inward);
        let mut from = 0.0;
        // Un mur peut avoir plusieurs peaux : le cadre d'une fenêtre, un lambris.
        for _ in 0..6 {
            match self.first(origin, way, from) {
                None => return false,
                Some((t, true)) => return t * slant > CLEARANCE,
                Some((t, false)) if t * slant > WALL => return false,
                Some((t, false)) => from = t + 0.05,
            }
        }
        false
    }

    /// Un seul rayon suffit pour écarter les fenêtres sans plancher à hauteur d'appui.
    fn has_floor(&self, bay: &Bay, shift: [f32; 3]) -> bool {
        let inward = vec3_normalize([-bay.normal[0], -bay.normal[1], 0.0]);
        let step_in = plus(plus(bay.centre, shift, 1.0), inward, WALL + 20.0);
        matches!(self.first(step_in, [0.0, 0.0, -1.0], 0.0), Some((t, true)) if t < bay.half_height() + 220.0)
    }

    /// La part des regards perdus au-dessus d'un plancher, ou `None` au-delà de la limite.
    fn lost(&self, bay: &Bay, shift: [f32; 3], limit: f32) -> Option<f32> {
        let inward = vec3_normalize([-bay.normal[0], -bay.normal[1], 0.0]);
        let side = [-inward[1], inward[0], 0.0];
        let (half, tall) = (bay.half_width(), bay.half_height());
        let centre = plus(bay.centre, shift, 1.0);
        let mut lost = 0.0;
        let total = (SPOTS.len() * GLANCES.len()) as f32;
        for &(yaw, pitch) in &GLANCES {
            let way = vec3_normalize(std::array::from_fn(|i| {
                inward[i] + side[i] * yaw + if i == 2 { pitch } else { 0.0 }
            }));
            for &(x, z) in &SPOTS {
                let mut origin = plus(centre, side, x * half);
                origin[2] += z * tall;
                if !self.lands(origin, way, inward) {
                    lost += 1.0;
                    if lost > limit * total {
                        return None;
                    }
                }
            }
        }
        Some(lost / total)
    }

    /// Cette fenêtre, déplacée, recouvre-t-elle l'une de celles de la pièce ?
    fn matches(&self, bay: &Bay, shift: [f32; 3]) -> bool {
        let centre = plus(bay.centre, shift, 1.0);
        self.windows.iter().any(|w| {
            let gap = minus(w.centre, centre);
            vec3_dot(w.normal, bay.normal) < -0.94
                && vec3_dot(gap, bay.normal).abs() < WALL
                && gap[2].abs() < 60.0
                && vec3_dot(gap, [-bay.normal[1], bay.normal[0], 0.0]).abs() < 30.0
        })
    }

    /// Le déplacement de chaque fenêtre, ou `None` pour celles qui ne montreraient rien de juste.
    ///
    /// Les fenêtres d'une maison en partagent le moins possible : chaque déplacement distinct est
    /// une vue de plus à dessiner, et deux fenêtres voisines doivent montrer la même pièce d'un
    /// même tenant. On prend donc, tour à tour, celui qui en sert le plus.
    pub fn fit(&self, bays: &[Bay]) -> Vec<Option<[f32; 3]>> {
        let mut chosen = vec![None; bays.len()];
        if bays.is_empty() {
            return chosen;
        }
        let mut step = STEP;
        let across = |step: f32| (REACH / step) as i32;
        while (2 * across(step) + 1).pow(2) as usize * LEVELS.len() * bays.len() > BUDGET && step < REACH / 2.0 {
            step *= 1.25;
        }
        let n = across(step);
        let shifts: Vec<[f32; 3]> = LEVELS
            .iter()
            .flat_map(|&z| (-n..=n).flat_map(move |x| (-n..=n).map(move |y| [x as f32 * step, y as f32 * step, z])))
            .collect();
        // Avant de lancer les soixante regards, supposer qu'aucun ne se perd. Le plancher
        // et la présence d'une fenêtre en face donnent alors la meilleure note possible.
        let mut worth: Vec<Vec<Rating>> = shifts
            .par_iter()
            .map(|&shift| {
                bays.iter()
                    .map(|bay| {
                        if self.has_floor(bay, shift) {
                            Rating::Pending(0.5 * f32::from(self.matches(bay, shift)))
                        } else {
                            Rating::Known(0.0)
                        }
                    })
                    .collect()
            })
            .collect();
        for _ in 0..MAX_LOOKS {
            let best = best_shift(&mut worth, &shifts, &chosen, |k, i| self.lost(&bays[i], shifts[k], LOST));
            let mut changed = false;
            for (one, &w) in chosen.iter_mut().zip(&worth[best]) {
                if one.is_none() && w.value() > 0.0 {
                    *one = Some(shifts[best]);
                    changed = true;
                }
            }
            if !changed || chosen.iter().all(Option::is_some) {
                break;
            }
        }
        chosen
    }
}

#[derive(Clone, Copy)]
enum Rating {
    /// Le bonus seul, avant les rayons.
    Pending(f32),
    Known(f32),
}

impl Rating {
    fn value(self) -> f32 {
        match self {
            Self::Pending(bonus) => 1.0 + bonus,
            Self::Known(value) => value,
        }
    }
}

/// Commencer par les déplacements les plus prometteurs. Dès qu'un déplacement ne peut
/// plus gagner, ses autres fenêtres peuvent attendre le tour suivant.
fn best_shift(
    worth: &mut [Vec<Rating>],
    shifts: &[[f32; 3]],
    chosen: &[Option<[f32; 3]>],
    lost: impl Fn(usize, usize) -> Option<f32> + Sync,
) -> usize {
    // Comme max_by sur la grille, donner l'égalité au dernier déplacement.
    let compare = |a: &(f32, usize), b: &(f32, usize)| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1));
    let gain = |k: usize, row: &[Rating]| {
        // Refaire la même somme dans le même ordre pour conserver les arrondis.
        let served: f32 = row.iter().zip(chosen).filter(|(_, c)| c.is_none()).map(|(w, _)| w.value()).sum();
        (served - 0.45 * vec3_dot(shifts[k], shifts[k]).sqrt() / (REACH * 1.5), k)
    };
    let mut order: Vec<_> = worth.iter_mut().enumerate().map(|(k, row)| (gain(k, row), row)).collect();
    order.sort_unstable_by(|a, b| compare(&b.0, &a.0));
    let mut best = (f32::NEG_INFINITY, 0);
    for batch in order.chunks_mut(2 * rayon::current_num_threads()) {
        if !compare(&batch[0].0, &best).is_gt() {
            break;
        }
        let winner = batch.par_iter_mut().map(|(bound, row)| {
            let k = bound.1;
            // Certaines façades ont plus de mille ouvertures. Limiter le nombre de sommes
            // par ligne évite un coût quadratique. Entre deux sommes, la borne reste sûre.
            let batch = row.len().div_ceil(32);
            let mut changed = 0;
            for (i, choice) in chosen.iter().enumerate() {
                if choice.is_some() {
                    continue;
                }
                let Rating::Pending(bonus) = row[i] else { continue };
                if !compare(bound, &best).is_gt() {
                    return best;
                }
                let value = lost(k, i).map_or(0.0, |loss| 1.0 - 2.0 * loss + bonus);
                row[i] = Rating::Known(value);
                if value < 1.0 + bonus {
                    changed += 1;
                    if changed == batch {
                        *bound = gain(k, row);
                        changed = 0;
                    }
                }
            }
            if changed == 0 { *bound } else { gain(k, row) }
        }).max_by(compare).unwrap();
        if compare(&winner, &best).is_gt() {
            best = winner;
        }
    }
    best.1
}

/// D'où partent les regards, en demi-largeurs et demi-hauteurs de la fenêtre.
const SPOTS: [(f32, f32); 5] = [(0.0, 0.0), (-0.85, -0.8), (0.85, -0.8), (-0.85, 0.8), (0.85, 0.8)];
/// Où ils vont : la tangente du lacet, puis celle du site. Le plus parlant d'abord, pour écarter
/// un mauvais déplacement en quelques rayons.
const GLANCES: [(f32, f32); 12] = [
    (0.0, 0.0), (-0.8, -0.1), (0.8, -0.1), (0.0, -0.4), (0.0, 0.3), (-0.4, 0.2),
    (0.4, 0.2), (-1.4, 0.0), (1.4, 0.0), (-0.5, -0.4), (0.5, -0.4), (0.2, 0.0),
];

/// Range `faces[start..end]` sous un nœud, et rend son numéro.
fn split(faces: &mut [Face], start: usize, end: usize, nodes: &mut Vec<Node>) -> u32 {
    let (mut low, mut high) = ([f32::MAX; 3], [f32::MIN; 3]);
    let middle = |f: &Face, a: usize| f.corner[a] + (f.edges[0][a] + f.edges[1][a]) / 3.0;
    let (mut near, mut far) = (low, high);
    for face in &faces[start..end] {
        for a in 0..3 {
            for p in [0.0, face.edges[0][a], face.edges[1][a]] {
                low[a] = low[a].min(face.corner[a] + p);
                high[a] = high[a].max(face.corner[a] + p);
            }
            near[a] = near[a].min(middle(face, a));
            far[a] = far[a].max(middle(face, a));
        }
    }
    let id = nodes.len() as u32;
    nodes.push(Node { low, high, first: start as u32, second: 0, count: (end - start) as u32 });
    if end - start > 6 {
        let axis = (0..3).max_by(|&a, &b| (far[a] - near[a]).total_cmp(&(far[b] - near[b]))).unwrap_or(0);
        let half = (end - start) / 2;
        faces[start..end].select_nth_unstable_by(half, |a, b| middle(a, axis).total_cmp(&middle(b, axis)));
        let first = split(faces, start, start + half, nodes);
        let second = split(faces, start + half, end, nodes);
        nodes[id as usize] = Node { low, high, first, second, count: 0 };
    }
    id
}

#[cfg(test)]
mod tests {
    use super::super::windows::bays;
    use super::*;

    /// Les six murs d'une pièce, tournés vers l'intérieur.
    fn room(low: [f32; 3], high: [f32; 3]) -> Vec<(Triangle, bool)> {
        let mut out = Vec::new();
        let centre: [f32; 3] = std::array::from_fn(|a| (low[a] + high[a]) / 2.0);
        for axis in 0..3 {
            for level in [low[axis], high[axis]] {
                let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
                let at = |a: f32, b: f32| {
                    let mut p = [0.0; 3];
                    (p[axis], p[u], p[v]) = (level, a, b);
                    p
                };
                let quad = [at(low[u], low[v]), at(high[u], low[v]), at(high[u], high[v]), at(low[u], high[v])];
                for [a, b, c] in [[quad[0], quad[1], quad[2]], [quad[0], quad[2], quad[3]]] {
                    let normal = vec3_cross(minus(b, a), minus(c, a));
                    let faces_in = vec3_dot(normal, minus(centre, a)) > 0.0;
                    out.push((if faces_in { [a, b, c] } else { [a, c, b] }, false));
                }
            }
        }
        out
    }

    /// Une vitre de cent unités sur cent, dans le mur `y = 0`, vue du côté des `y` négatifs.
    fn pane(x: f32) -> Vec<Bay> {
        let at = |dx: f32, z: f32| [x + dx, 0.0, z];
        let quad = [at(-50.0, 60.0), at(50.0, 60.0), at(50.0, 160.0), at(-50.0, 160.0)];
        bays(&[[quad[0], quad[1], quad[2]], [quad[0], quad[2], quad[3]]]).0
    }

    #[test]
    fn a_window_across_a_partition_slides_into_one_room() {
        // Deux pièces séparées par une cloison creuse de vingt unités, autour de x = 0.
        let mut walls = room([-600.0, 5.0, 0.0], [-10.0, 500.0, 250.0]);
        walls.extend(room([10.0, 5.0, 0.0], [600.0, 500.0, 250.0]));
        let sight = Sight::new(walls, Vec::new());
        let bay = pane(-15.0);
        assert_eq!(bay.len(), 1);
        assert!(bay[0].normal[1] < -0.99, "{:?}", bay[0].normal);
        assert!(sight.lost(&bay[0], [0.0; 3], LOST).is_none(), "à cheval sur la cloison");
        let shift = sight.fit(&bay)[0].expect("une pièce est juste à côté");
        assert!(shift[0] < -30.0 && shift[0] > -150.0, "{shift:?}");
        assert_eq!(shift[2], 0.0);
        // En face d'une pièce, rien ne bouge.
        assert_eq!(sight.fit(&pane(-300.0)), [Some([0.0; 3])]);
        // Loin de tout, la vitre reste celle du jeu.
        assert_eq!(sight.fit(&pane(3000.0)), [None]);
    }

    #[test]
    fn the_last_tie_wins_and_a_skipped_window_can_win_the_next_round() {
        use Rating::{Known, Pending};
        // Plus d'un lot, même sur une machine à beaucoup de cœurs.
        let count = 2 * rayon::current_num_threads() + 8;
        let mut shifts = vec![[300.0, 0.0, 0.0]; count];
        shifts[..3].copy_from_slice(&[[-30.0, 0.0, 0.0], [30.0, 0.0, 0.0], [90.0, 0.0, 0.0]]);
        let mut worth = vec![vec![Pending(0.0), Known(0.0), Pending(0.0)]; count];
        // Les deux premiers se valent. Le troisième promet plus mais sa deuxième baie est bouchée.
        worth[0] = vec![Pending(0.0), Pending(0.0), Known(0.0)];
        worth[1] = worth[0].clone();
        worth[2] = vec![Pending(0.5), Pending(0.0), Known(0.0)];
        worth[3] = vec![Known(0.0), Known(0.0), Pending(0.5)];
        let lost = |k, i| (k != 2 || i != 1).then_some(0.0);
        let first = best_shift(&mut worth, &shifts, &[None; 3], lost);
        assert_eq!(first, 1);
        assert!(matches!(worth[3][2], Pending(_)));
        let chosen = [Some(shifts[first]), Some(shifts[first]), None];
        assert_eq!(best_shift(&mut worth, &shifts, &chosen, lost), 3);
    }

    #[test]
    fn the_last_partial_sum_counts_on_a_large_facade() {
        // 65 fenêtres : trois pertes par somme. La dernière, seule, départage deux poses.
        let shifts = [[0.0; 3]; 2];
        let mut worth = vec![vec![Rating::Pending(0.0); 65]; 2];
        let chosen = vec![None; 65];
        assert_eq!(best_shift(&mut worth, &shifts, &chosen, |k, i| {
            if i == 64 && k == 1 { None } else { Some(0.0) }
        }), 0);
    }

    #[test]
    fn rejecting_losing_shifts_agrees_with_trying_every_ray() {
        let mut walls = room([-600.0, 5.0, 0.0], [-10.0, 500.0, 250.0]);
        walls.extend(room([10.0, 5.0, 0.0], [600.0, 500.0, 250.0]));
        let mut windows = pane(-150.0);
        windows[0].normal[1] = 1.0;
        let sight = Sight::new(walls, windows);
        let bays: Vec<_> = [-460.0, -35.0, 10.0, 590.0, 920.0].into_iter().flat_map(pane).collect();
        let shifts: Vec<_> = (-10..=10).map(|x| [x as f32 * STEP, 0.0, 0.0]).collect();
        let mut worth: Vec<Vec<_>> = shifts.iter().map(|&s| bays.iter().map(|b| {
            Rating::Pending(0.5 * f32::from(sight.matches(b, s)))
        }).collect()).collect();
        let test = |k: usize, i: usize| {
            sight.has_floor(&bays[i], shifts[k]).then(|| sight.lost(&bays[i], shifts[k], LOST)).flatten()
        };
        let full: Vec<Vec<f32>> = shifts.iter().enumerate().map(|(k, &s)| bays.iter().enumerate().map(|(i, b)| {
            test(k, i).map_or(0.0, |loss| 1.0 - 2.0 * loss + 0.5 * f32::from(sight.matches(b, s)))
        }).collect()).collect();
        let mut chosen = vec![None; bays.len()];
        for _ in 0..MAX_LOOKS {
            let gain = |k: usize| {
                let served: f32 = full[k].iter().zip(&chosen).filter(|(_, c)| c.is_none()).map(|(w, _)| w).sum();
                served - 0.45 * vec3_dot(shifts[k], shifts[k]).sqrt() / (REACH * 1.5)
            };
            let expected = (0..shifts.len()).max_by(|&a, &b| gain(a).total_cmp(&gain(b))).unwrap();
            let best = best_shift(&mut worth, &shifts, &chosen, test);
            assert_eq!(best, expected);
            for (i, one) in chosen.iter_mut().enumerate().filter(|(_, c)| c.is_none()) {
                assert_eq!(worth[best][i].value(), full[best][i]);
                if full[best][i] > 0.0 {
                    *one = Some(shifts[best]);
                }
            }
        }
    }
}
