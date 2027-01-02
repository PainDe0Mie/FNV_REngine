//! Ce qui pend et qui flotte : les pans d'un manteau, une robe, une jupe, des cheveux longs.
//!
//! Le jeu coud ses vêtements aux os des cuisses : un manteau de ranger marche comme un pantalon, et s'arrête net avec
//! les jambes. Ici, ce qui descend sous la taille est suivi par une grille de points (`COLS` par `ROWS`) qui
//! enveloppe les jambes. Les points ont un poids et un élan, dans le monde : ils traînent quand on part, dépassent
//! quand on s'arrête, prennent le vent et s'écartent devant une cuisse. Le maillage garde sa forme d'origine et ne
//! reçoit que l'écart entre la grille et l'endroit où le jeu l'aurait mise.
//!
//! Les 1 002 modèles de tenues comptent 84 formes qui pendent ainsi (manteaux, robes, jupes de la Légion,
//! blouses). Aucune ne se nomme : elles se reconnaissent à leur géométrie, voir [`Pattern::cut`].
//!
//! Une chevelure, elle, tient d'un bloc à la tête. Aucune du jeu ne descend plus bas que le cou : six mèches
//! sur ressort, tout autour, suffisent.

use std::collections::{HashMap, HashSet};

use rayon::prelude::*;

use super::shaders::ModelVertex;
use super::world::{Hold, Part, Rig};
use crate::formats::nif::{NifTransform, SkinBinding};
use crate::game::animation;

type V3 = [f32; 3];

const COLS: usize = 24;
const ROWS: usize = 8;
const NODES: usize = COLS * ROWS;
/// La taille, en unités au-dessus des pieds, dans la posture où les vêtements sont rangés : le tissu y tient au corps.
const WAIST: f32 = 68.0;
/// Une pièce pend si elle entoure les jambes sous cette hauteur, sans les toucher : plus loin de l'axe que
/// `CLEAR`, et sur `SPAN` seizièmes de tour au moins. Un pantalon passe à moins de quatre unités de l'axe.
const LOW: f32 = 58.0;
const CLEAR: f32 = 7.0;
const SPAN: usize = 9;
/// Un bouton ou une boucle suit le tissu qui passe à cette distance.
const SEWN: f32 = 1.6;

/// Plus loin du joueur, l'écart ne se voit plus.
pub(super) const NEAR: f32 = 2200.0;
/// Le pas de calcul, et combien une image en compte au plus.
const STEP: f32 = 1.0 / 90.0;
const MOST_STEPS: usize = 6;
/// Un point qui saute de plus que cela a été téléporté : il repart au repos.
const JUMP: f32 = 90.0;
/// Ce que le tissu pèse contre l'envie de retomber droit, en haut puis en bas, en radians par seconde.
const STIFF: [f32; 2] = [15.0, 5.6];
/// Ce que l'air et la trame du tissu prennent à sa vitesse, par seconde.
const AIR: f32 = 1.5;
const WEAVE: f32 = 3.5;
/// Ce qu'un tissu qui pend ignore des cuisses tant qu'elles ne le poussent pas.
const LOOSE: f32 = 0.65;
/// Le plus grand écart à la pose du jeu, en part de la hauteur de tissu au-dessus du point.
const REACH: f32 = 0.45;
/// Ce qu'une cuisse, en le poussant, donne d'élan au tissu. Tout entier, il claquait en pointes à chaque foulée.
const KICK: f32 = 0.65;
/// Ce qu'un point prend à ses voisins de la même hauteur : un cuir ne fait pas de pli d'un seul point de large.
const EVEN: f32 = 0.5;
/// Rayon d'une cuisse, d'un genou, d'une cheville.
const LEG: [f32; 3] = [8.0, 6.0, 4.5];

/// Six mèches, leur raideur, et le plus grand écart de leur pointe.
const LOCKS: usize = 6;
const SPRING: f32 = 13.0;
const DRAG: f32 = 4.5;
const LOCK_REACH: f32 = 3.2;
/// Sous le sommet du crâne : où une chevelure commence à être libre, et où elle l'est tout à fait.
const ROOTS: [f32; 2] = [6.0, 17.0];

fn add(a: V3, b: V3) -> V3 {
    std::array::from_fn(|i| a[i] + b[i])
}

fn sub(a: V3, b: V3) -> V3 {
    std::array::from_fn(|i| a[i] - b[i])
}

fn mul(a: V3, by: f32) -> V3 {
    a.map(|v| v * by)
}

fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn len(a: V3) -> f32 {
    dot(a, a).sqrt()
}

fn mix(a: V3, b: V3, t: f32) -> V3 {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}

fn smooth(from: f32, to: f32, v: f32) -> f32 {
    let t = ((v - from) / (to - from)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Une direction du modèle, rendue au repère que `frame` a quitté.
fn back(frame: &NifTransform, v: V3) -> V3 {
    std::array::from_fn(|i| (0..3).map(|r| frame.rotation[r][i] * v[r]).sum::<f32>() / frame.scale.max(1e-3))
}

fn shorten(v: V3, most: f32) -> V3 {
    let l = len(v);
    if l > most { mul(v, most / l) } else { v }
}

/// Le patron d'une pièce qui pend : sa grille, et ce que chaque sommet en suit.
struct Pattern {
    nodes: Vec<V3>,
    /// Les os qui tirent chaque point, moyennés sur les sommets qu'il porte.
    skin: SkinBinding,
    live: [bool; NODES],
    /// Un point tient à son voisin de droite : une fente du manteau les sépare.
    joined: [bool; NODES],
    /// Combien de tissu au-dessus de chaque point, et où il en est entre la taille et l'ourlet.
    below: [f32; NODES],
    depth: [f32; NODES],
    /// Sommet, points suivis, et pour combien.
    follow: Vec<(u32, [u8; 4], [f32; 4])>,
}

/// Regroupe les sommets que des triangles relient, ceux d'une couture comptant pour un.
fn pieces(positions: &[V3], indices: &[u32]) -> Vec<u32> {
    let mut seen = HashMap::new();
    let mut root: Vec<u32> = positions.iter().enumerate()
        .map(|(i, p)| *seen.entry(p.map(|v| (v * 100.0).round() as i32)).or_insert(i as u32)).collect();
    fn top(root: &mut [u32], mut i: u32) -> u32 {
        while root[i as usize] != i {
            root[i as usize] = root[root[i as usize] as usize];
            i = root[i as usize];
        }
        i
    }
    for &[a, b, c] in indices.as_chunks::<3>().0 {
        for other in [b, c] {
            let (x, y) = (top(&mut root, a), top(&mut root, other));
            root[x.max(y) as usize] = x.min(y);
        }
    }
    (0..positions.len() as u32).map(|i| top(&mut root, i)).collect()
}

/// Le tour d'un point autour de l'axe du corps, de 0 à `COLS`.
fn turn(p: V3, axis: f32) -> f32 {
    ((p[1] - axis).atan2(p[0]) / std::f32::consts::TAU).rem_euclid(1.0) * COLS as f32 % COLS as f32
}

impl Pattern {
    /// `None` : rien ne pend dans cette forme.
    fn cut(positions: &[V3], indices: &[u32], skin: &SkinBinding) -> Option<Pattern> {
        if positions.len() != skin.bone_of.len() || indices.iter().any(|&i| i as usize >= positions.len()) {
            return None;
        }
        let pieces = pieces(positions, indices);
        let mut groups: HashMap<u32, Vec<u32>> = HashMap::new();
        for (i, &piece) in pieces.iter().enumerate() {
            groups.entry(piece).or_default().push(i as u32);
        }
        let at = |i: u32| positions[i as usize];
        let hangs = |group: &[u32]| {
            let low: Vec<V3> = group.iter().map(|&i| at(i)).filter(|p| p[2] < LOW).collect();
            if low.len() < 20 || !group.iter().any(|&i| at(i)[2] > LOW + 2.0) {
                return false;
            }
            let mut away: Vec<f32> = low.iter().map(|p| p[0].hypot(p[1])).collect();
            away.sort_by(f32::total_cmp);
            let around: HashSet<usize> = low.iter().map(|&p| (turn(p, 0.0) * 16.0 / COLS as f32) as usize).collect();
            away[away.len() * 8 / 100] > CLEAR && around.len() >= SPAN
        };
        let mut chosen: HashSet<u32> = groups.iter().filter(|(_, group)| hangs(group)).map(|(&piece, _)| piece).collect();
        if chosen.is_empty() {
            return None;
        }
        // Les boutons, les boucles et les poches cousus dessus.
        let cell = |p: V3| p.map(|v| (v / SEWN).floor() as i32);
        let fabric: HashSet<[i32; 3]> = pieces.iter().zip(positions)
            .filter(|(piece, p)| chosen.contains(piece) && p[2] < WAIST + 4.0).map(|(_, &p)| cell(p)).collect();
        for (&piece, group) in &groups {
            let low = group.iter().filter(|&&i| at(i)[2] < WAIST).count();
            if low == 0 || chosen.contains(&piece) {
                continue;
            }
            let near = group.iter().filter(|&&i| {
                let [x, y, z] = cell(at(i));
                (0..27).any(|k| fabric.contains(&[x + k % 3 - 1, y + k / 3 % 3 - 1, z + k / 9 - 1]))
            });
            if near.count() * 10 >= group.len() * 8 {
                chosen.insert(piece);
            }
        }

        let hanging: Vec<u32> = (0..positions.len() as u32)
            .filter(|&i| chosen.contains(&pieces[i as usize]) && at(i)[2] < WAIST).collect();
        let hem = hanging.iter().map(|&i| at(i)[2]).fold(f32::MAX, f32::min);
        let axis = hanging.iter().map(|&i| at(i)[1]).sum::<f32>() / hanging.len().max(1) as f32;
        let row = |p: V3| ((WAIST - p[2]) / (WAIST - hem).max(1.0)).clamp(0.0, 1.0) * (ROWS - 1) as f32;
        let mut follow = Vec::with_capacity(hanging.len());
        let mut sums = vec![([0.0f32; 3], 0.0f32); NODES];
        let mut pulls = vec![vec![0.0f32; skin.bones.len()]; NODES];
        for &i in &hanging {
            let p = at(i);
            let (c, r) = (turn(p, axis), row(p));
            let (c0, r0) = (c as usize % COLS, (r as usize).min(ROWS - 2));
            let (u, v) = (c - c.floor(), r - r0 as f32);
            let c1 = (c0 + 1) % COLS;
            let nodes = [r0 * COLS + c0, r0 * COLS + c1, (r0 + 1) * COLS + c0, (r0 + 1) * COLS + c1];
            let shares = [(1.0 - u) * (1.0 - v), u * (1.0 - v), (1.0 - u) * v, u * v];
            for (&node, &share) in nodes.iter().zip(&shares) {
                sums[node].0 = add(sums[node].0, mul(p, share));
                sums[node].1 += share;
                for (&bone, &weight) in skin.bone_of[i as usize].iter().zip(&skin.weight_of[i as usize]) {
                    if let Some(pull) = pulls[node].get_mut(bone as usize).filter(|_| weight > 0.0) {
                        *pull += weight * share;
                    }
                }
            }
            follow.push((i, nodes.map(|n| n as u8), shares));
        }

        let mut joined = [false; NODES];
        for &[a, b, c] in indices.as_chunks::<3>().0 {
            for (a, b) in [(a, b), (b, c), (c, a)] {
                let hangs = chosen.contains(&pieces[a as usize]);
                let (a, b) = (at(a), at(b));
                if !hangs || a[2] >= WAIST || b[2] >= WAIST {
                    continue;
                }
                let (mut from, to) = (turn(a, axis), turn(b, axis));
                let mut way = (to - from + COLS as f32 * 1.5) % COLS as f32 - COLS as f32 * 0.5;
                if way < 0.0 {
                    (from, way) = (to, -way);
                }
                let rows = [row(a).round() as usize, row(b).round() as usize];
                // Un triangle qui enjambe le milieu entre deux colonnes les coud l'une à l'autre.
                for k in 0..=way.ceil() as usize {
                    let seam = from.floor() + k as f32 + 0.5;
                    if seam >= from && seam <= from + way {
                        for row in rows {
                            joined[row * COLS + (seam as usize) % COLS] = true;
                        }
                    }
                }
            }
        }

        let live: [bool; NODES] = std::array::from_fn(|n| sums[n].1 > 0.0);
        let nodes: Vec<V3> = sums.iter().map(|&(sum, share)| mul(sum, 1.0 / share.max(1e-6))).collect();
        let mut binding = SkinBinding { bones: skin.bones.clone(), inverse_bind: skin.inverse_bind.clone(), ..Default::default() };
        for pull in &pulls {
            let mut order: Vec<usize> = (0..pull.len()).collect();
            order.sort_by(|&a, &b| pull[b].total_cmp(&pull[a]));
            let total: f32 = order.iter().take(4).map(|&b| pull[b]).sum::<f32>().max(1e-6);
            binding.bone_of.push(std::array::from_fn(|k| order.get(k).map_or(0, |&b| b as u8)));
            binding.weight_of.push(std::array::from_fn(|k| order.get(k).map_or(0.0, |&b| pull[b] / total)));
        }
        let below: [f32; NODES] = std::array::from_fn(|n| (WAIST - nodes[n][2]).max(0.0));
        let depth = below.map(|b| (b / (WAIST - hem).max(1.0)).clamp(0.0, 1.0));
        Some(Pattern { nodes, skin: binding, live, joined, below, depth, follow })
    }
}

/// Ce qui pousse le tissu d'un habitant, dans le monde.
pub(super) struct Body {
    /// La place du corps dans le monde.
    pub frame: NifTransform,
    /// La vitesse de l'air.
    pub wind: V3,
    /// Debout : le tissu pend. À zéro, il reste où le jeu le coud — assis, accroupi, mort.
    pub free: f32,
}

/// Ce que le vent souffle là où se tient `at` : une force, et des rafales qui passent d'un habitant à l'autre.
/// L'amplitude est celle du jeu pour l'herbe, de quelques unités par temps calme à plus de cent en pleine tempête.
pub(super) fn breeze([x, y, amplitude, clock]: [f32; 4], at: V3) -> V3 {
    let along = (at[0] * x + at[1] * y) * 0.004;
    let gust = 0.55 + 0.3 * (clock * 1.1 - along).sin() + 0.15 * (clock * 2.7 - along * 2.3 + at[0] * 0.01).sin();
    let side = 0.25 * (clock * 1.7 + at[1] * 0.01).sin();
    let force = (amplitude * 1.6).min(170.0) * gust;
    [(x - y * side) * force, (y + x * side) * force, 0.0]
}

/// Debout, les cuisses tombent vers le sol ; assis ou accroupi, elles sont couchées.
pub(super) fn upright(rig: &Rig, world: &[NifTransform]) -> f32 {
    let Some(legs) = rig.anatomy.as_ref().map(|anatomy| anatomy.leg_bones()) else { return 0.0 };
    let down = |[thigh, calf, _]: [usize; 3]| {
        let way = sub(world[calf].translation, world[thigh].translation);
        -way[2] / len(way).max(1e-3)
    };
    smooth(0.25, 0.6, down(legs[0]).min(down(legs[1])))
}

/// L'état d'une pièce portée par quelqu'un.
struct Cloth {
    at: Vec<V3>,
    speed: Vec<V3>,
    goal: Vec<V3>,
    /// Ce que vaut `Body::free` une fois adouci : s'asseoir ou tomber replie le tissu sans à-coup.
    free: f32,
    /// L'écart à la pose du jeu, dans le repère du modèle, et ce qu'il fait aux normales : voir `lean`.
    shift: Vec<V3>,
    lean: Vec<[V3; 4]>,
}

impl Cloth {
    fn new() -> Self {
        Self { at: Vec::new(), speed: vec![[0.0; 3]; NODES], goal: Vec::new(), free: 1.0, shift: vec![[0.0; 3]; NODES], lean: vec![[[0.0; 3]; 4]; NODES] }
    }

    fn step(&mut self, pattern: &Pattern, rig: &Rig, world: &[NifTransform], body: &Body, dt: f32) {
        let Some(legs) = rig.anatomy.as_ref().map(|anatomy| anatomy.leg_bones()) else { return };
        let palette = animation::palette(&pattern.skin, &rig.skeleton, world);
        // Où le jeu met chaque point, puis où il pendrait si seul le bassin le portait.
        let mut sewn = pattern.nodes.clone();
        animation::deform_each(&pattern.nodes, &[], &pattern.skin, &palette, |n, at, _| sewn[n] = at);
        let hips = pattern.skin.bones.iter().position(|bone| bone.eq_ignore_ascii_case("Bip01 Pelvis"))
            .and_then(|bone| palette.get(bone));
        self.free += (body.free - self.free).clamp(-4.0 * dt, 4.0 * dt);
        let size = body.frame.scale.max(1e-3);
        let sewn_out: Vec<V3> = sewn.iter().map(|&p| body.frame.apply_point(p)).collect();
        let hung: Vec<V3> = (0..NODES).map(|n| {
            let straight = hips.map_or(sewn[n], |hips| hips.apply_point(pattern.nodes[n]));
            let share = LOOSE * self.free * smooth(0.0, 0.5, pattern.depth[n]);
            body.frame.apply_point(mix(sewn[n], straight, share))
        }).collect();
        let bones: [[V3; 3]; 2] = legs.map(|leg| leg.map(|bone| body.frame.apply_point(world[bone].translation)));
        let floor = body.frame.translation[2] + 1.0;

        let lost = self.at.len() != NODES || (0..NODES).any(|n| pattern.live[n] && len(sub(hung[n], self.goal[n])) > JUMP);
        if lost {
            (self.at, self.goal) = (hung.clone(), hung.clone());
            self.speed.iter_mut().for_each(|v| *v = [0.0; 3]);
        }
        if dt > 0.0 {
            // La place que la cuisse laisse au tissu dans la pose du jeu : le pousser plus loin le gonflerait.
            let room: Vec<[f32; 4]> = sewn_out.iter().map(|&p| {
                std::array::from_fn(|k| {
                    let (away, radius) = shin(bones[k / 2], k % 2, p);
                    len(away).min(radius * size)
                })
            }).collect();
            let steps = ((dt / STEP).ceil() as usize).clamp(1, MOST_STEPS);
            let h = (dt / steps as f32).min(1.0 / 40.0);
            let drift: Vec<V3> = hung.iter().zip(&self.goal).map(|(&to, &from)| mul(sub(to, from), 1.0 / dt.max(1e-3))).collect();
            for step in 1..=steps {
                let t = step as f32 / steps as f32;
                let before = self.at.clone();
                for n in (0..NODES).filter(|&n| pattern.live[n]) {
                    let goal = mix(self.goal[n], hung[n], t);
                    if n < COLS {
                        self.at[n] = goal;
                        continue;
                    }
                    let stiff = STIFF[0] + (STIFF[1] - STIFF[0]) * pattern.depth[n];
                    let pull = mul(sub(goal, self.at[n]), stiff * stiff);
                    let weave = mul(sub(drift[n], self.speed[n]), WEAVE);
                    let air = mul(sub(body.wind, self.speed[n]), AIR);
                    self.speed[n] = add(self.speed[n], mul(add(pull, add(weave, air)), h));
                    self.at[n] = add(self.at[n], mul(self.speed[n], h));
                }
                for _ in 0..2 {
                    self.hold(pattern, size);
                    for n in (COLS..NODES).filter(|&n| pattern.live[n]) {
                        for k in 0..4 {
                            let (away, _) = shin(bones[k / 2], k % 2, self.at[n]);
                            let far = len(away);
                            if far < room[n][k] && far > 1e-3 {
                                self.at[n] = add(self.at[n], mul(away, (room[n][k] - far) / far));
                            }
                        }
                        self.at[n][2] = self.at[n][2].max(floor.min(sewn_out[n][2]));
                    }
                }
                for n in (COLS..NODES).filter(|&n| pattern.live[n]) {
                    let goal = mix(self.goal[n], hung[n], t);
                    self.at[n] = add(goal, shorten(sub(self.at[n], goal), REACH * pattern.below[n] * size));
                    self.speed[n] = mix(self.speed[n], mul(sub(self.at[n], before[n]), 1.0 / h), KICK);
                }
            }
            self.goal = hung;
        }
        for n in 0..NODES {
            self.shift[n] = match pattern.live[n] {
                true => mul(back(&body.frame, sub(self.at[n], sewn_out[n])), self.free),
                false => [0.0; 3],
            };
        }
        let raw = self.shift.clone();
        for n in (COLS..NODES).filter(|&n| pattern.live[n]) {
            let (left, right) = beside(n);
            let pick = |other: usize, tied: bool| raw[if tied && pattern.live[other] { other } else { n }];
            let around = mul(add(pick(left, pattern.joined[left]), pick(right, pattern.joined[n])), 0.5);
            self.shift[n] = mix(raw[n], around, EVEN);
        }
        self.tilt(pattern, &sewn);
    }

    /// Un tissu ne s'étire pas : ni le long du corps, ni d'une colonne à l'autre là où il est cousu.
    fn hold(&mut self, pattern: &Pattern, size: f32) {
        for n in COLS..NODES {
            let above = n - COLS;
            if pattern.live[n] && pattern.live[above] {
                let most = len(sub(pattern.nodes[n], pattern.nodes[above])) * 1.03 * size;
                let way = sub(self.at[n], self.at[above]);
                self.at[n] = add(self.at[above], shorten(way, most));
            }
            let (_, next) = beside(n);
            if pattern.joined[n] && pattern.live[n] && pattern.live[next] {
                let most = len(sub(pattern.nodes[n], pattern.nodes[next])) * 1.12 * size;
                let way = sub(self.at[next], self.at[n]);
                let over = len(way) - most;
                if over > 0.0 {
                    let half = mul(way, 0.5 * over / len(way));
                    self.at[n] = add(self.at[n], half);
                    self.at[next] = sub(self.at[next], half);
                }
            }
        }
    }

    /// Comment le décalage change d'un point au suivant, le long du tissu et en travers : une normale `n` y devient
    /// `n - bas * (penteBas . n) - côté * (penteCôté . n)`.
    fn tilt(&mut self, pattern: &Pattern, sewn: &[V3]) {
        let slope = |a: usize, b: usize| {
            let way = sub(sewn[b], sewn[a]);
            let far = len(way);
            match a != b && far > 0.3 {
                true => (mul(way, 1.0 / far), mul(sub(self.shift[b], self.shift[a]), 1.0 / far)),
                false => ([0.0; 3], [0.0; 3]),
            }
        };
        let lean = (0..NODES).map(|n| {
            let or = |other: usize, tied: bool| if tied && pattern.live[other] { other } else { n };
            let up = if n >= COLS { or(n - COLS, true) } else { n };
            let down = if n + COLS < NODES { or(n + COLS, true) } else { n };
            let (left, right) = beside(n);
            let (along, fall) = slope(up, down);
            let (across, wave) = slope(or(left, pattern.joined[left]), or(right, pattern.joined[n]));
            [along, fall, across, wave]
        }).collect();
        self.lean = lean;
    }

    fn drape(&self, pattern: &Pattern, out: &mut [ModelVertex]) {
        for (vertex, nodes, shares) in &pattern.follow {
            let Some(slot) = out.get_mut(*vertex as usize) else { continue };
            let (mut shift, mut turned) = ([0.0; 3], slot.normal);
            for (&node, &share) in nodes.iter().zip(shares) {
                let node = node as usize;
                shift = add(shift, mul(self.shift[node], share));
                let [along, fall, across, wave] = self.lean[node];
                turned = sub(turned, mul(along, dot(fall, slot.normal) * share));
                turned = sub(turned, mul(across, dot(wave, slot.normal) * share));
            }
            slot.position = add(slot.position, shift);
            let size = len(turned);
            if size > 1e-3 {
                slot.normal = mul(turned, 1.0 / size);
            }
        }
    }
}

/// Les deux voisins d'un point, à sa hauteur.
fn beside(n: usize) -> (usize, usize) {
    let row = n - n % COLS;
    (row + (n + COLS - 1) % COLS, row + (n + 1) % COLS)
}

/// De l'os d'une jambe à `p`, au plus court, et l'épaisseur de la jambe à cet endroit : la cuisse, puis le mollet.
fn shin(joints: [V3; 3], part: usize, p: V3) -> (V3, f32) {
    let (from, to) = (joints[part], joints[part + 1]);
    let way = sub(to, from);
    let t = (dot(sub(p, from), way) / dot(way, way).max(1e-3)).clamp(0.0, 1.0);
    (sub(p, add(from, mul(way, t))), LEG[part] + (LEG[part + 1] - LEG[part]) * t)
}

/// Une chevelure : ce que chaque sommet suit des mèches voisines, et où elles pendent.
struct Mane {
    follow: Vec<(u32, [u8; 2], [f32; 2])>,
    tips: [V3; LOCKS],
}

impl Mane {
    /// `vertices` portent leur hauteur au-dessus du crâne (voir `hairline`) ; un sommet plein n'en a pas.
    fn cut(positions: &[V3], vertices: &[ModelVertex]) -> Option<Mane> {
        let top = positions.iter().map(|p| p[2]).fold(f32::MIN, f32::max);
        let count = positions.len().max(1) as f32;
        let middle = [0, 1].map(|a| positions.iter().map(|p| p[a]).sum::<f32>() / count);
        let mut follow = Vec::new();
        let mut sums = [([0.0f32; 3], 1e-6f32); LOCKS];
        for (i, (p, vertex)) in positions.iter().zip(vertices).enumerate() {
            let height = if vertex.color[3] == 255 { 0.0 } else { f32::from(vertex.color[3]) / 254.0 };
            let free = smooth(ROOTS[0], ROOTS[1], top - p[2]) * (0.25 + 0.75 * height) * smooth(0.06, 0.3, height);
            if free < 0.02 {
                continue;
            }
            let around = ((p[1] - middle[1]).atan2(p[0] - middle[0]) / std::f32::consts::TAU).rem_euclid(1.0) * LOCKS as f32;
            let (lock, t) = (around as usize % LOCKS, around.fract());
            let next = (lock + 1) % LOCKS;
            for (lock, share) in [(lock, 1.0 - t), (next, t)] {
                sums[lock].0 = add(sums[lock].0, mul(*p, share));
                sums[lock].1 += share;
            }
            follow.push((i as u32, [lock as u8, next as u8], [(1.0 - t) * free, t * free]));
        }
        (!follow.is_empty()).then(|| Mane { follow, tips: sums.map(|(sum, share)| mul(sum, 1.0 / share)) })
    }
}

#[derive(Default)]
struct Locks {
    at: Option<[V3; LOCKS]>,
    speed: [V3; LOCKS],
    shift: [V3; LOCKS],
}

impl Locks {
    fn step(&mut self, mane: &Mane, head: &NifTransform, body: &Body, dt: f32) {
        let placed = NifTransform::combine(&body.frame, head);
        let goal = mane.tips.map(|tip| placed.apply_point(tip));
        let from = match self.at {
            Some(at) if (0..LOCKS).all(|k| len(sub(at[k], goal[k])) < JUMP) => at,
            _ => {
                self.speed = [[0.0; 3]; LOCKS];
                goal
            }
        };
        let steps = ((dt / STEP).ceil() as usize).clamp(1, MOST_STEPS);
        let h = (dt / steps as f32).min(1.0 / 40.0);
        let most = LOCK_REACH * body.frame.scale;
        self.at = Some(std::array::from_fn(|k| {
            let mut at = from[k];
            for _ in 0..steps {
                let pull = mul(sub(goal[k], at), SPRING * SPRING);
                let drag = mul(self.speed[k], DRAG);
                let air = mul(body.wind, 2.2);
                self.speed[k] = add(self.speed[k], mul(add(sub(pull, drag), air), h));
                at = add(at, mul(self.speed[k], h));
                let held = add(goal[k], shorten(sub(at, goal[k]), most));
                if held != at {
                    // Au bout de sa course, la mèche suit la tête au lieu de garder son élan.
                    self.speed[k] = mul(self.speed[k], 0.8);
                }
                at = held;
            }
            self.shift[k] = back(&body.frame, sub(at, goal[k]));
            at
        }));
    }

    fn drape(&self, mane: &Mane, head: &NifTransform, out: &mut [ModelVertex]) {
        for (vertex, locks, shares) in &mane.follow {
            let Some(slot) = out.get_mut(*vertex as usize) else { continue };
            let mut shift = add(mul(self.shift[locks[0] as usize], shares[0]), mul(self.shift[locks[1] as usize], shares[1]));
            // Vers le crâne, il n'y a pas la place.
            let mut out_of = sub(slot.position, head.translation);
            out_of[2] = 0.0;
            let out_of = mul(out_of, 1.0 / len(out_of).max(1e-3));
            let inward = dot(shift, out_of).min(0.0);
            shift = sub(shift, mul(out_of, inward * 0.8));
            slot.position = add(slot.position, shift);
        }
    }
}

enum Cut {
    Cloth(Box<Pattern>),
    Hair(Mane),
}

enum Worn {
    Cloth(Cloth),
    Hair(Locks),
}

/// Tout ce qui flotte dans une scène, par porteur et par morceau de corps.
#[derive(Default)]
pub(super) struct Drapery {
    cuts: HashMap<usize, Option<Cut>>,
    worn: HashMap<(u32, usize), Worn>,
}

/// Une pièce à faire bouger : qui, quel morceau, et la pose de son corps.
pub(super) struct Job<'a> {
    pub who: u32,
    pub number: usize,
    pub part: &'a Part,
    pub rig: &'a Rig,
    pub world: &'a [NifTransform],
    pub body: &'a Body,
}

impl Drapery {
    /// La géométrie de ce morceau a changé.
    pub fn forget(&mut self, part: usize) {
        self.cuts.remove(&part);
        self.worn.retain(|&(_, worn), _| worn != part);
    }

    pub fn clear(&mut self) {
        self.cuts.clear();
        self.worn.clear();
    }

    /// Fait avancer les pièces données, et oublie celles des absents.
    pub fn step(&mut self, jobs: &[Job], dt: f32) {
        for job in jobs {
            self.cuts.entry(job.number).or_insert_with(|| match &job.part.hold {
                Hold::Skin(skin) => Pattern::cut(&job.part.positions, &job.part.indices, skin).map(|cut| Cut::Cloth(Box::new(cut))),
                Hold::Bone(_) if super::materials::is_hair(job.part.flags) => Mane::cut(&job.part.positions, &job.part.vertices).map(Cut::Hair),
                _ => None,
            });
        }
        let mut before = std::mem::take(&mut self.worn);
        let mut moving: Vec<(&Job, &Cut, Worn)> = jobs.iter().filter_map(|job| {
            let cut = self.cuts.get(&job.number)?.as_ref()?;
            let worn = before.remove(&(job.who, job.number)).unwrap_or_else(|| match cut {
                Cut::Cloth(_) => Worn::Cloth(Cloth::new()),
                Cut::Hair(_) => Worn::Hair(Locks::default()),
            });
            Some((job, cut, worn))
        }).collect();
        moving.par_iter_mut().for_each(|(job, cut, worn)| match (cut, worn) {
            (Cut::Cloth(pattern), Worn::Cloth(cloth)) => cloth.step(pattern, job.rig, job.world, job.body, dt),
            (Cut::Hair(mane), Worn::Hair(locks)) => locks.step(mane, &job.rig.frame(job.world, &job.part.hold), job.body, dt),
            _ => {}
        });
        self.worn = moving.into_iter().map(|(job, _, worn)| ((job.who, job.number), worn)).collect();
    }

    /// Pose l'écart du moment sur un morceau déjà déformé par ses os.
    pub fn drape(&self, who: u32, number: usize, part: &Part, rig: &Rig, world: &[NifTransform], out: &mut [ModelVertex]) {
        match (self.cuts.get(&number), self.worn.get(&(who, number))) {
            (Some(Some(Cut::Cloth(pattern))), Some(Worn::Cloth(cloth))) => cloth.drape(pattern, out),
            (Some(Some(Cut::Hair(mane))), Some(Worn::Hair(locks))) => locks.drape(mane, &rig.frame(world, &part.hold), out),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests;
