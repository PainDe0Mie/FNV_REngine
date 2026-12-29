//! La lumière indirecte : ce que le ciel, le sable et les murs se renvoient.
//!
//! Le jeu d'origine n'a qu'une couleur d'ambiance par météo ou par cellule, la même partout : le
//! dessous d'une carcasse, le fond d'une ruelle du Strip et le sommet d'une dune à l'ombre
//! recevaient exactement autant. Des **sondes** posées en grille autour du joueur mesurent ici ce
//! qui arrive de chaque côté, et chaque surface lit celles qui l'entourent.
//!
//! # Deux grilles emboîtées
//!
//! Toutes deux suivent l'œil. La fine a ses sondes à [`FINE`] unités et couvre la rue ou la pièce ;
//! la large, quatre fois plus lâche, couvre le quartier. Au-delà, l'ambiance du jeu reprend.
//!
//! # Hors de la carte graphique
//!
//! Chaque sonde lance ses rayons dans la coque solide du décor ([`crate::game::rays`]), dans un fil
//! à part. Ce qu'un rayon touche renvoie la couleur moyenne de ses textures, éclairée par l'astre,
//! par les lampes, et par ce que la passe **précédente** des sondes y avait trouvé : les rebonds
//! s'ajoutent ainsi d'une passe à l'autre sans coûter un rayon de plus. La carte graphique ne lit
//! qu'une texture d'un mégaoctet.
//!
//! # Le soleil par les fenêtres
//!
//! Une pièce du jeu est close : son soleil n'est qu'une lampe sans position. On sait pourtant où sont
//! ses fenêtres et de quel côté du monde elles donnent ([`super::windows`]). Pour chacune, une petite
//! carte dit jusqu'où un rayon parti de chaque point de la vitre va sans rien toucher. La tache au
//! sol, le faisceau dans l'air ([`super::air`]) et le rebond des sondes lisent tous les trois cette
//! carte : ils sont toujours d'accord.
//!
//! Les directions sont les mêmes pour toutes les sondes et à toutes les passes : rien ne grouille.

use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use std::sync::mpsc::{Receiver, Sender, channel};

use rayon::prelude::*;

use super::Renderer;
use super::camera::{FrameUniform, SceneLight, vec3_cross, vec3_dot, vec3_normalize};
use super::shaders::SUN_GAIN;
use super::windows::{Bay, Seam, Triangle, bays};
use crate::game::collision::CollisionWorld;
use crate::formats::nif::{BlendMode, NifSubMesh};
use crate::game::rays::{Hit, Paint, Stage};
use crate::game::terrain::HeightField;

type V3 = [f32; 3];

/// Fenêtres au soleil d'une pièce, et le côté de la carte de chacune.
pub(super) const PANES: usize = 8;
const PANE_SIDE: usize = 64;
/// Ce qui passe d'une vitre de la Mojave, et qu'une pièce exposée pour ses lampes supporte.
const GLASS: f32 = 0.32;
/// L'épaisseur du mur où la fenêtre est percée : la coque solide n'y a pas toujours de trou.
const WALL: f32 = 26.0;

/// Sondes de chaque grille : de quoi couvrir la largeur d'une rue et la hauteur d'un immeuble.
const GRID: [usize; 3] = [32, 32, 16];
const COUNT: usize = GRID[0] * GRID[1] * GRID[2];
const LEVELS: usize = 2;
/// Écart entre deux sondes de la grille fine : 1,8 m dehors, et moins dans une pièce, où une
/// cloison ne doit pas laisser passer la lumière de la voisine.
const FINE: [f32; 2] = [128.0, 80.0];
const COARSER: f32 = 4.0;
/// Jusqu'où vont les rayons de chaque grille.
const REACH: [f32; LEVELS] = [3500.0, 7000.0];
const RAYS: [usize; LEVELS] = [96, 48];
/// Un bit par direction sans impact. Le mot entier reste réservé aux sondes enfouies.
const BURIED: u128 = u128::MAX;
const _: () = assert!(RAYS[0] < 128 && RAYS[1] < 128);
/// Rayon du décor photographié autour de l'œil, et l'écart qui en demande une autre.
const STAGE: f32 = 9000.0;
const STRAY: f32 = 1500.0;
/// Passes après un changement : la première donne un rebond, les suivantes les autres.
const SETTLE: u32 = 4;
/// Une porte qui s'ouvre n'attend pas sa lumière plus longtemps.
const LONGEST_REST: Duration = Duration::from_millis(400);
/// Part de la nouvelle passe dans l'image : le reste vient de la précédente, et aucun changement
/// ne se voit d'un coup.
const FRESH: f32 = 0.5;

/// Les textures du jeu sont peintes sombres (médiane 0,08 en linéaire) pour une ambiance forte : à
/// leur valeur, un mur ne renverrait presque rien.
pub(super) const GENEROUS: f32 = 1.7;
/// Part de l'ambiance qu'une surface garde partout. Le ciel n'est pas la seule lumière que le jeu
/// range dans ce nombre, et l'ombre d'une ruelle ne doit jamais tomber au noir.
pub(super) const EVERYWHERE: f32 = 0.22;
/// Sous un toit, l'ambiance du plugin est la lumière que ses lampes n'expliquent pas. Les rebonds
/// en expliquent maintenant une part.
pub(super) const INDOORS: f32 = 0.74;

/// Ce qui arrive en un point : la moyenne de la lumière, puis ses trois penchants. L'éclairement
/// d'une surface vaut `moyenne + 2 (penchant · normale)`. Le quatrième nombre du premier est la
/// part du ciel visible.
type Probe = [[f32; 4]; 4];

fn add(a: V3, b: V3, t: f32) -> V3 {
    std::array::from_fn(|i| a[i] + b[i] * t)
}

fn gather(probe: &Probe, normal: V3) -> V3 {
    std::array::from_fn(|c| {
        let lean = probe[1][c] * normal[0] + probe[2][c] * normal[1] + probe[3][c] * normal[2];
        (probe[0][c] + 2.0 * lean).max(0.15 * probe[0][c])
    })
}

/// Tout ce qu'une passe doit savoir de la lumière du lieu.
#[derive(Clone, PartialEq)]
struct Light {
    /// Ambiance du moment, nuit comprise.
    sky: V3,
    star: V3,
    sunlight: V3,
    /// La lueur du couchant et l'azimut d'où elle vient.
    glow: V3,
    west: V3,
    /// Position, portée, couleur, atténuation.
    lamps: Vec<([f32; 4], [f32; 4])>,
    /// Les fenêtres par où l'astre entre, sous un toit.
    panes: Vec<Pane>,
    open: bool,
}

/// Une fenêtre au soleil, dans le repère de la pièce.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Pane {
    centre: V3,
    /// Vers la pièce.
    normal: V3,
    side: V3,
    /// Demi-largeur, demi-hauteur.
    half: [f32; 2],
}

impl Pane {
    fn new(bay: &Bay) -> Option<Self> {
        let flat = (bay.normal[0].powi(2) + bay.normal[1].powi(2)).sqrt();
        // Une verrière demanderait son propre repère ; le jeu n'en a pas dans ses maisons.
        if flat < 0.9 || bay.half_width() < 4.0 || bay.half_height() < 4.0 {
            return None;
        }
        let normal = [bay.normal[0] / flat, bay.normal[1] / flat, 0.0];
        Some(Self {
            centre: bay.middle(),
            normal,
            side: [-normal[1], normal[0], 0.0],
            half: [bay.half_width(), bay.half_height()],
        })
    }

    fn area(&self) -> f32 {
        self.half[0] * self.half[1]
    }

    fn covers(&self, other: &Self) -> bool {
        let gap = add(other.centre, self.centre, -1.0);
        vec3_dot(self.normal, other.normal) > 0.5
            && vec3_dot(gap, self.normal).abs() < 60.0
            && vec3_dot(gap, self.side).abs() < self.half[0]
            && gap[2].abs() < self.half[1]
    }

    /// Jusqu'où va le soleil, derrière chaque point de la vitre.
    fn reach(&self, stage: &Stage, star: V3) -> Vec<f32> {
        let way = star.map(|v| -v);
        let start = WALL / vec3_dot(way, self.normal).max(0.05);
        (0..PANE_SIDE * PANE_SIDE)
            .into_par_iter()
            .with_min_len(64)
            .map(|i| {
                let at = |i: usize, half: f32| ((i as f32 + 0.5) / PANE_SIDE as f32 * 2.0 - 1.0) * half;
                let mut from = add(self.centre, self.side, at(i % PANE_SIDE, self.half[0]));
                from[2] += at(i / PANE_SIDE, self.half[1]);
                start + stage.first(add(from, way, start), way, 2500.0).map_or(2500.0, |hit| hit.distance)
            })
            .collect()
    }

    /// Le même calcul que `window_sun`, au texel le plus proche.
    fn lights(&self, reach: &[f32], star: V3, at: V3) -> bool {
        let gap = add(at, self.centre, -1.0);
        let inside = vec3_dot(gap, self.normal);
        if inside <= 0.0 {
            return false;
        }
        let far = inside / (-vec3_dot(star, self.normal)).max(0.02);
        let hit = add(gap, star, far);
        let (u, v) = (vec3_dot(hit, self.side) / self.half[0], hit[2] / self.half[1]);
        if u.abs() >= 1.0 || v.abs() >= 1.0 {
            return false;
        }
        // Juste en deçà de 1, l'arrondi de la somme peut déjà donner 1.
        let texel = |t: f32| (((t * 0.5 + 0.5) * PANE_SIDE as f32) as usize).min(PANE_SIDE - 1);
        far < reach[texel(v) * PANE_SIDE + texel(u)] + 6.0
    }
}

impl Light {
    /// Les deux lumières sont-elles assez proches pour garder les mêmes sondes ?
    fn near(&self, other: &Self) -> bool {
        let close = |a: V3, b: V3| (0..3).all(|i| (a[i] - b[i]).abs() < 0.01);
        self.open == other.open
            && self.lamps == other.lamps
            && self.panes == other.panes
            && close(self.sky, other.sky)
            && close(self.sunlight, other.sunlight)
            // Elle vaut jusqu'à trois fois l'ambiance, mais sur un quarantième du ciel.
            && close(self.glow.map(|c| c * 0.1), other.glow.map(|c| c * 0.1))
            // Un degré et demi : deux secondes de jeu.
            && (vec3_dot(self.star, other.star) > 0.99966 || self.sunlight.iter().all(|&c| c < 0.01))
    }

    fn beyond(&self, way: V3) -> V3 {
        if way[2] >= 0.0 || !self.open {
            // Le zénith éclaire plus que l'horizon ; le sol dégagé reçoit exactement l'ambiance.
            let slope = if self.open { 0.8 + 0.3 * way[2] } else { INDOORS };
            let toward = vec3_dot(way, self.west).max(0.0);
            let blaze = toward * toward * (-4.0 * way[2].max(0.0)).exp();
            return std::array::from_fn(|c| self.sky[c] * slope + self.glow[c] * blaze);
        }
        // Rien vers le bas : le désert continue au-delà de ce qui est chargé.
        let lit = self.star[2].max(0.0) * 0.8;
        let sand = [0.20, 0.155, 0.105];
        std::array::from_fn(|c| sand[c] * GENEROUS * (self.sky[c] + self.sunlight[c] * lit))
    }

    fn leaving(&self, stage: &Stage, beams: &[Vec<f32>], hit: &Hit, at: V3, before: Option<&Field>) -> V3 {
        let n = hit.normal;
        let mut received = before.and_then(|f| f.sample(at, n)).unwrap_or(self.sky.map(|c| c * 0.5));
        let facing = vec3_dot(n, self.star);
        if self.open && facing > 0.0 && self.sunlight.iter().any(|&c| c > 0.01) && !stage.blocked(at, self.star, 6000.0) {
            received = add(received, self.sunlight, facing);
        }
        if facing > 0.0 && self.panes.iter().zip(beams).any(|(pane, reach)| pane.lights(reach, self.star, at)) {
            received = add(received, self.sunlight, facing);
        }
        for (place, color) in &self.lamps {
            let to: V3 = std::array::from_fn(|i| place[i] - at[i]);
            let distance = vec3_dot(to, to).sqrt().max(1.0);
            if distance >= place[3] {
                continue;
            }
            let way = to.map(|v| v / distance);
            let lambert = vec3_dot(n, way);
            let share = (1.0 - (distance / place[3]).powi(2)).powf(color[3]) * lambert;
            // L'abat-jour ne fait pas d'ombre : on s'arrête avant l'ampoule.
            if lambert > 0.0 && share > 0.02 && !stage.blocked(at, way, distance - 48.0) {
                received = add(received, [color[0], color[1], color[2]], share);
            }
        }
        // Un recoin se cache à lui-même la part d'ambiance que rien n'explique.
        let near = if self.open { 1.0 } else { 0.65 + 0.35 * (hit.distance / 220.0).min(1.0) };
        let kept = if self.open { EVERYWHERE } else { INDOORS } * near;
        std::array::from_fn(|c| self.sky[c] * kept + (hit.tint[c] * GENEROUS).min(0.75) * received[c])
    }
}

/// Une grille : la position de sa première sonde et leur écart.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Lattice {
    /// En nombre d'écarts depuis l'origine du monde : deux grilles voisines partagent leurs sondes.
    corner: [i32; 3],
    step: f32,
}

impl Lattice {
    fn around(eye: V3, step: f32) -> Self {
        // L'œil un peu sous le milieu : on regarde plus souvent un immeuble qu'un puits.
        let below = [GRID[0] as i32 / 2, GRID[1] as i32 / 2, 6];
        Self { corner: std::array::from_fn(|a| (eye[a] / step).floor() as i32 - below[a]), step }
    }

    fn origin(&self) -> V3 {
        self.corner.map(|c| c as f32 * self.step)
    }

    fn place(&self, index: usize) -> V3 {
        let cell = [index % GRID[0], index / GRID[0] % GRID[1], index / (GRID[0] * GRID[1])];
        std::array::from_fn(|a| (self.corner[a] + cell[a] as i32) as f32 * self.step)
    }

    /// Le rang de la même sonde dans une autre grille de même pas.
    fn same(&self, index: usize, other: &Self) -> Option<usize> {
        if self.step != other.step {
            return None;
        }
        let cell = [index % GRID[0], index / GRID[0] % GRID[1], index / (GRID[0] * GRID[1])];
        let there: [i32; 3] = std::array::from_fn(|a| self.corner[a] + cell[a] as i32 - other.corner[a]);
        let inside = (0..3).all(|a| (0..GRID[a] as i32).contains(&there[a]));
        inside.then(|| (there[2] as usize * GRID[1] + there[1] as usize) * GRID[0] + there[0] as usize)
    }
}

// Les directions et leur portée sont fixes dans chaque niveau. Garder les
// premiers impacts dans l'ordre des rayons, en sautant les directions libres.
// Une sonde conserve au plus 32 impacts, partagés entre les passes.
const KEPT: usize = 32;

#[derive(Default, Clone)]
struct Paths {
    clear: u128,
    hits: Option<Arc<[Hit]>>,
}

/// Ce que mesurent les sondes d'un lieu.
struct Field {
    place: u16,
    lattices: [Lattice; LEVELS],
    probes: [Vec<Probe>; LEVELS],
    // Une porte qui bouge remplace la photo. Ne pas retenir ses anciennes coques.
    stage: Weak<Stage>,
    paths: [Vec<Paths>; LEVELS],
    /// Les fenêtres au soleil, et jusqu'où il va derrière chacune.
    panes: Vec<Pane>,
    beams: Vec<Vec<f32>>,
}

impl Field {
    /// Seule la même sonde de la même photo peut reprendre les impacts d'une passe à l'autre.
    fn known(&self, stage: &Weak<Stage>, level: usize, grid: &Lattice, index: usize) -> Paths {
        if !self.stage.ptr_eq(stage) {
            return Paths::default();
        }
        grid.same(index, &self.lattices[level]).map(|i| self.paths[level][i].clone()).unwrap_or_default()
    }

    /// L'éclairement d'une surface, lu dans la grille la plus fine qui la contient.
    fn sample(&self, at: V3, normal: V3) -> Option<V3> {
        for (lattice, probes) in self.lattices.iter().zip(&self.probes) {
            let origin = lattice.origin();
            let p: V3 = std::array::from_fn(|a| (at[a] - origin[a]) / lattice.step + 0.4 * normal[a]);
            if (0..3).any(|a| p[a] < 0.0 || p[a] >= (GRID[a] - 1) as f32) {
                continue;
            }
            let cell = p.map(|v| v as usize);
            let mut out = [0.0; 3];
            for corner in 0..8 {
                let step = [corner & 1, corner >> 1 & 1, corner >> 2];
                let weight: f32 = (0..3)
                    .map(|a| {
                        let f = p[a] - cell[a] as f32;
                        if step[a] == 1 { f } else { 1.0 - f }
                    })
                    .product();
                let index = ((cell[2] + step[2]) * GRID[1] + cell[1] + step[1]) * GRID[0] + cell[0] + step[0];
                out = add(out, gather(&probes[index], normal), weight);
            }
            return Some(out);
        }
        None
    }
}

/// Directions réparties également sur la sphère, en spirale de Fibonacci.
fn directions(count: usize) -> Vec<V3> {
    let golden = std::f32::consts::PI * (3.0 - 5f32.sqrt());
    (0..count)
        .map(|i| {
            let z = 1.0 - (2 * i + 1) as f32 / count as f32;
            let (sin, cos) = (golden * i as f32).sin_cos();
            let flat = (1.0 - z * z).sqrt();
            [flat * cos, flat * sin, z]
        })
        .collect()
}

/// Ce qu'une sonde voit, ou rien si elle est enfouie : dans le sol, dans un rocher, dans un mur.
#[allow(clippy::too_many_arguments)]
fn look(
    stage: &Stage, light: &Light, beams: &[Vec<f32>], before: Option<&Field>, at: V3,
    ways: &[(V3, V3)], reach: f32, step: f32, mut paths: Paths, found: &mut Vec<Hit>,
) -> (Option<Probe>, Paths) {
    if paths.clear == BURIED || stage.buried(at) {
        return (None, Paths { clear: BURIED, hits: None });
    }
    let mut probe = [[0.0f32; 4]; 4];
    let mut previous = paths.hits.as_deref().unwrap_or_default().iter();
    found.clear();
    let (mut behind, mut cramped) = (0, 0);
    for (i, &(way, beyond)) in ways.iter().enumerate() {
        let bit = 1u128 << i;
        let hit = if paths.clear & bit != 0 {
            None
        } else {
            previous.next().copied().or_else(|| stage.first(at, way, reach))
        };
        let radiance = match hit {
            None => {
                paths.clear |= bit;
                probe[0][3] += 1.0;
                beyond
            }
            Some(hit) => {
                behind += usize::from(hit.back);
                cramped += usize::from(hit.distance < 0.25 * step);
                if behind * 3 > ways.len() || cramped * 2 > ways.len() {
                    return (None, Paths { clear: BURIED, hits: None });
                }
                if paths.hits.is_none() && found.len() < KEPT {
                    found.push(hit);
                }
                let spot = add(add(at, way, hit.distance), hit.normal, 2.0);
                light.leaving(stage, beams, &hit, spot, before)
            }
        };
        for c in 0..3 {
            probe[0][c] += radiance[c];
            for a in 0..3 {
                probe[a + 1][c] += radiance[c] * way[a];
            }
        }
    }
    if !found.is_empty() {
        paths.hits = Some(Arc::from(found.as_slice()));
    }
    (Some(probe.map(|row| row.map(|v| v / ways.len() as f32))), paths)
}

/// Une sonde enfouie prend la moyenne de ses voisines : une surface la lit encore à moitié.
fn fill(seen: Vec<Option<Probe>>, fallback: Probe) -> Vec<Probe> {
    let mut seen = seen;
    for _ in 0..3 {
        let next: Vec<Option<Probe>> = (0..seen.len())
            .into_par_iter()
            .map(|index| {
                if seen[index].is_some() {
                    return seen[index];
                }
                let cell = [index % GRID[0], index / GRID[0] % GRID[1], index / (GRID[0] * GRID[1])];
                let stride = [1, GRID[0], GRID[0] * GRID[1]];
                let (mut sum, mut count) = ([[0.0f32; 4]; 4], 0.0f32);
                for a in 0..3 {
                    let low = (cell[a] > 0).then(|| index - stride[a]);
                    let high = (cell[a] + 1 < GRID[a]).then(|| index + stride[a]);
                    for probe in [low, high].into_iter().flatten().filter_map(|i| seen[i]) {
                        count += 1.0;
                        for r in 0..4 {
                            for c in 0..4 {
                                sum[r][c] += probe[r][c];
                            }
                        }
                    }
                }
                (count > 0.0).then(|| sum.map(|row| row.map(|v| v / count)))
            })
            .collect();
        seen = next;
    }
    seen.into_iter().map(|probe| probe.unwrap_or(fallback)).collect()
}

struct Job {
    place: u16,
    lattices: [Lattice; LEVELS],
    stage: Arc<Stage>,
    light: Light,
    before: Option<Arc<Field>>,
}

fn run(job: &Job) -> Field {
    let before = job.before.as_deref().filter(|field| field.place == job.place);
    // Loin de tout, une sonde enfouie rend l'ambiance du jeu.
    let mut plain = [[0.0; 4]; 4];
    for c in 0..3 {
        plain[0][c] = job.light.sky[c] * 0.5;
        plain[3][c] = job.light.sky[c] * 0.15;
    }
    let beams: Vec<Vec<f32>> = job.light.panes.iter().map(|pane| pane.reach(&job.stage, job.light.star)).collect();
    let stage = Arc::downgrade(&job.stage);
    let mut paths = std::array::from_fn(|_| Vec::new());
    let probes = std::array::from_fn(|level| {
        let lattice = &job.lattices[level];
        // Le ciel change d'une passe à l'autre mais reste le même pour toutes les sondes.
        let ways: Vec<_> = directions(RAYS[level]).into_iter().map(|d| (d, job.light.beyond(d))).collect();
        let (seen, traced) = (0..COUNT)
            .into_par_iter()
            .with_min_len(32)
            .map_init(Vec::new, |found, index| {
                let known = before.map(|field| field.known(&stage, level, lattice, index)).unwrap_or_default();
                look(&job.stage, &job.light, &beams, before, lattice.place(index), &ways, REACH[level], lattice.step, known, found)
            })
            .unzip();
        paths[level] = traced;
        let mut fresh = fill(seen, plain);
        if let Some(before) = before {
            let old = &before.probes[level];
            fresh.par_iter_mut().enumerate().for_each(|(index, probe)| {
                let Some(there) = lattice.same(index, &before.lattices[level]) else { return };
                for r in 0..4 {
                    for c in 0..4 {
                        probe[r][c] = old[there][r][c] + (probe[r][c] - old[there][r][c]) * FRESH;
                    }
                }
            });
        }
        fresh
    });
    Field { place: job.place, lattices: job.lattices, probes, stage, paths, panes: job.light.panes.clone(), beams }
}

/// Un nombre à virgule de seize bits, pour la texture.
fn half(value: f32) -> u16 {
    let bits = value.to_bits();
    let sign = (bits >> 16 & 0x8000) as u16;
    let magnitude = bits & 0x7fff_ffff;
    // Sous 2^-14, un seizième de millième de l'ambiance : zéro suffit.
    if magnitude < 0x3880_0000 {
        return sign;
    }
    sign | ((magnitude.min(0x477f_e000) - 0x3800_0000) >> 13) as u16
}

/// Les textures d'un lieu passent à l'autre quand on franchit une porte ouverte.
const SWAPPED: wgpu::TextureUsages =
    wgpu::TextureUsages::TEXTURE_BINDING.union(wgpu::TextureUsages::COPY_DST).union(wgpu::TextureUsages::COPY_SRC);

/// Les sondes et le fil qui les tient à jour.
pub(super) struct Bounce {
    pub(super) enabled: bool,
    texture: wgpu::Texture,
    pub(super) view: wgpu::TextureView,
    panes: wgpu::Texture,
    pub(super) panes_view: wgpu::TextureView,
    /// Les fenêtres du lieu, et l'astre tel qu'il est à cette image : sa direction dans le repère de la
    /// pièce et sa couleur.
    glass: (u16, Vec<Pane>),
    star: Option<(V3, V3)>,
    jobs: Sender<Job>,
    done: Receiver<Field>,
    busy: bool,
    field: Option<Arc<Field>>,
    /// Le décor photographié : le lieu, sa révision, le centre.
    stage: Option<(u16, u64, V3, Arc<Stage>)>,
    /// La lumière et les grilles de la dernière passe demandée, et combien il en reste à faire.
    asked: Option<(Light, [Lattice; LEVELS])>,
    left: u32,
    /// Départ de la passe en cours, et fin du repos qui suit la précédente.
    sent: Instant,
    rest: Instant,
}

impl Bounce {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Sondes de lumière"),
            // Les quatre composantes d'une sonde côte à côte, les deux grilles l'une sur l'autre.
            size: wgpu::Extent3d {
                width: 4 * GRID[0] as u32,
                height: GRID[1] as u32,
                depth_or_array_layers: (LEVELS * GRID[2]) as u32,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D3,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: SWAPPED,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let panes = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Soleil par les fenêtres"),
            size: wgpu::Extent3d {
                width: (PANES * PANE_SIDE) as u32,
                height: PANE_SIDE as u32,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R16Float,
            usage: SWAPPED,
            view_formats: &[],
        });
        let panes_view = panes.create_view(&wgpu::TextureViewDescriptor::default());
        let (jobs, orders) = channel::<Job>();
        let (results, done) = channel();
        // À part du bassin commun : les textures et les maillages du jeu ne doivent pas attendre.
        let threads = (std::thread::available_parallelism().map_or(4, usize::from) / 4).clamp(1, 5);
        std::thread::Builder::new()
            .name("sondes".into())
            .spawn(move || {
                let Ok(pool) = rayon::ThreadPoolBuilder::new().num_threads(threads).build() else { return };
                while let Ok(job) = orders.recv() {
                    if results.send(pool.install(|| run(&job))).is_err() {
                        return;
                    }
                }
            })
            .ok();
        Self {
            enabled: true,
            texture,
            view,
            panes,
            panes_view,
            glass: (0, Vec::new()),
            star: None,
            jobs,
            done,
            busy: false,
            field: None,
            stage: None,
            asked: None,
            left: 0,
            sent: Instant::now(),
            rest: Instant::now(),
        }
    }

    pub(super) fn layout(binding: u32) -> wgpu::BindGroupLayoutEntry {
        wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                multisampled: false,
                view_dimension: wgpu::TextureViewDimension::D3,
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
            },
            count: None,
        }
    }

    /// La scène s'en va : ce que les sondes y ont vu aussi.
    pub(super) fn forget(&mut self) {
        self.field = None;
        self.stage = None;
        self.asked = None;
        // La prochaine scène peut attribuer le même numéro à une autre pièce.
        self.glass = (0, Vec::new());
        self.star = None;
    }

    pub(super) fn write(&self, uniform: &mut FrameUniform, place: u16) {
        let Some(field) = self.field.as_ref().filter(|f| self.enabled && f.place == place) else { return };
        for (row, lattice) in uniform.probes.iter_mut().zip(&field.lattices) {
            let [x, y, z] = lattice.origin();
            *row = [x, y, z, lattice.step];
        }
        uniform.probes[2][0] = 1.0;
        if let Some((star, color)) = self.star {
            uniform.phase[2] = field.panes.len() as f32;
            uniform.panes[0] = [color[0], color[1], color[2], 0.0];
            uniform.panes[1] = [star[0], star[1], star[2], 0.0];
            for (slot, pane) in uniform.panes[2..].chunks_exact_mut(3).zip(&field.panes) {
                let wide = |v: V3, w: f32| [v[0], v[1], v[2], w];
                slot[0] = wide(pane.centre, pane.half[1]);
                slot[1] = wide(pane.side, pane.half[0]);
                slot[2] = wide(pane.normal, 0.0);
            }
        }
    }

    /// Le soleil qui entre dans ce lieu par ses fenêtres.
    fn sun(&mut self, place: u16, windows: Sunlit) {
        self.star = None;
        let Some((seam, openings, sky)) = windows else { return };
        if self.glass.0 != place {
            let mut panes: Vec<Pane> = bays(openings).0.iter().filter_map(Pane::new).collect();
            // Un rideau courbe ou un châssis se découpe en plusieurs plans presque confondus : la même
            // lumière entrerait par chacun. On garde le plus grand.
            panes.sort_by(|a, b| b.area().total_cmp(&a.area()));
            let mut kept: Vec<Pane> = Vec::new();
            for pane in panes {
                if !kept.iter().any(|other| other.covers(&pane)) {
                    kept.push(pane);
                }
            }
            self.glass = (place, kept);
        }
        let power = super::night::Lighting::new(sky).sun;
        let star = seam.inward(vec3_normalize(sky.sun_direction));
        if power > 0.02 && !self.glass.1.is_empty() {
            self.star = Some((star, sky.sunbeam.map(|c| c * power * SUN_GAIN * GLASS)));
        }
    }

    /// Reçoit la passe finie, et photographie le décor autour de l'œil s'il a changé. Rend `true` s'il est
    /// temps d'en demander une autre. `at_once` : celle d'un lieu où l'on arrive passe avant le repos.
    fn follow(&mut self, queue: &wgpu::Queue, place: u16, eye: V3, solid: &CollisionWorld, ground: Option<&HeightField>, at_once: bool) -> bool {
        if !self.enabled {
            return false;
        }
        self.receive(queue, false);
        if self.busy {
            return false;
        }
        let arrived = at_once && self.field.as_ref().is_none_or(|field| field.place != place);
        if !arrived && Instant::now() < self.rest {
            return false;
        }
        let revision = solid.revision();
        let kept = self.stage.as_ref().is_some_and(|(p, r, centre, _)| {
            *p == place && *r == revision && (0..3).all(|a| (centre[a] - eye[a]).abs() < STRAY)
        });
        if !kept {
            let stage = Arc::new(Stage::new(solid.solids_near(eye, STAGE), ground, eye, STAGE));
            // Une porte qui s'ouvre change la lumière sans que rien d'autre n'ait bougé.
            self.left = SETTLE;
            self.stage = Some((place, revision, eye, stage));
        }
        true
    }

    /// Demande une passe, et attend celle d'un lieu dont on ne sait encore rien si `wait` le veut.
    fn go(&mut self, queue: &wgpu::Queue, eye: V3, light: Light, wait: bool) {
        self.ask(eye, light);
        let unknown = self.field.as_ref().is_none_or(|field| self.stage.as_ref().is_some_and(|stage| stage.0 != field.place));
        if wait && unknown && self.busy {
            self.receive(queue, true);
        }
    }

    fn receive(&mut self, queue: &wgpu::Queue, wait: bool) {
        let result = match wait {
            true => self.done.recv().ok(),
            false => self.done.try_recv().ok(),
        };
        let Some(field) = result else { return };
        self.busy = false;
        // Le soleil avance sans cesse : dehors, les passes s'enchaînaient et tenaient cinq cœurs à
        // plein régime, au détriment de l'image. Autant de repos que de travail suffit à le suivre.
        let now = Instant::now();
        self.rest = now + now.duration_since(self.sent).min(LONGEST_REST);
        // Une passe lancée pour un lieu qu'on a quitté.
        if self.stage.as_ref().is_none_or(|stage| stage.0 != field.place) {
            return;
        }
        let mut texels = vec![[0u16; 4]; 4 * LEVELS * COUNT];
        for (level, probes) in field.probes.iter().enumerate() {
            for (index, probe) in probes.iter().enumerate() {
                let row = level * COUNT + index / GRID[0] * GRID[0];
                for (part, value) in probe.iter().enumerate() {
                    texels[4 * row + part * GRID[0] + index % GRID[0]] = value.map(half);
                }
            }
        }
        queue.write_texture(
            self.texture.as_image_copy(),
            bytemuck::cast_slice(&texels),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4 * GRID[0] as u32 * 8),
                rows_per_image: Some(GRID[1] as u32),
            },
            self.texture.size(),
        );
        if !field.beams.is_empty() {
            let mut texels = vec![0u16; PANES * PANE_SIDE * PANE_SIDE];
            for (rank, beam) in field.beams.iter().enumerate() {
                for (i, &reach) in beam.iter().enumerate() {
                    texels[(i / PANE_SIDE * PANES + rank) * PANE_SIDE + i % PANE_SIDE] = half(reach);
                }
            }
            queue.write_texture(
                self.panes.as_image_copy(),
                bytemuck::cast_slice(&texels),
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some((PANES * PANE_SIDE * 2) as u32),
                    rows_per_image: None,
                },
                self.panes.size(),
            );
        }
        self.field = Some(Arc::new(field));
    }

    fn ask(&mut self, eye: V3, light: Light) {
        let Some((place, _, _, stage)) = &self.stage else { return };
        let fine = FINE[usize::from(!light.open)];
        let wanted = [Lattice::around(eye, fine), Lattice::around(eye, fine * COARSER)];
        let lattices = match &self.asked {
            // Une grille ne suit l'œil qu'au bout de deux pas : la même sonde sert plus longtemps.
            Some((_, old)) => std::array::from_fn(|i| {
                let near = (0..3).all(|a| (wanted[i].corner[a] - old[i].corner[a]).abs() < 2);
                if near && wanted[i].step == old[i].step { old[i] } else { wanted[i] }
            }),
            None => wanted,
        };
        let same = self.asked.as_ref().is_some_and(|(l, g)| light.near(l) && *g == lattices);
        if !same {
            self.left = SETTLE;
            self.asked = Some((light.clone(), lattices));
        }
        if self.left == 0 {
            return;
        }
        let job = Job { place: *place, lattices, stage: stage.clone(), light, before: self.field.clone() };
        if self.jobs.send(job).is_ok() {
            self.left -= 1;
            self.busy = true;
            self.sent = Instant::now();
        }
    }
}

/// Ce qui laisse entrer le soleil dans une pièce : le passage vers le dehors, ses vitres, et le ciel.
pub type Sunlit<'a> = Option<(&'a Seam, &'a [Triangle], &'a crate::game::sky::Atmosphere)>;

impl Renderer {
    /// Tient les sondes à jour autour de l'œil. À appeler à chaque image, avec le décor du lieu.
    ///
    /// En arrivant dans un lieu la première passe est attendue : la pièce s'éclairerait sinon une
    /// demi-seconde après qu'on y est entré.
    pub fn light_around(&mut self, solid: &CollisionWorld, ground: Option<&HeightField>) {
        if self.bounce.follow(&self.queue, self.here, self.camera.position, solid, ground, true) {
            let light = light_of(&self.bounce, &self.atmosphere, &self.lights, self.open_air, self.camera.position);
            self.bounce.go(&self.queue, self.camera.position, light, true);
        }
    }

    /// La même, pour le lieu qu'on voit par une porte ouverte : on y entrera sans que rien ne change. Le
    /// battant met une seconde à s'ouvrir, et la première passe quelques centièmes : personne n'attend.
    pub fn light_beyond(&mut self, sun: Sunlit, solid: &CollisionWorld, ground: Option<&HeightField>, wait: bool) {
        let Some(passage) = &self.passage else { return };
        let Some(eye) = passage.looks.first().map(|look| look.seam.carry(self.camera.position)) else { return };
        let bounce = &mut self.bounce_beyond;
        bounce.sun(passage.place, sun);
        if bounce.follow(&self.queue, passage.place, eye, solid, ground, false) {
            let light = light_of(bounce, &passage.atmosphere, &passage.lights, passage.place == 0, eye);
            bounce.go(&self.queue, eye, light, false);
        }
        while wait && bounce.enabled && bounce.stage.is_some() {
            if !bounce.busy {
                let light = light_of(bounce, &passage.atmosphere, &passage.lights, passage.place == 0, eye);
                bounce.ask(eye, light);
                if !bounce.busy {
                    break;
                }
            }
            bounce.receive(&self.queue, true);
            if bounce.busy {
                break;
            }
        }
    }

    /// On passe la porte : chaque lieu garde sa lumière, et change de place dans les cartes que lisent les
    /// shaders.
    pub(super) fn swap_lights(&mut self) {
        let (here, beyond) = (&mut self.bounce, &mut self.bounce_beyond);
        std::mem::swap(here, beyond);
        // Les images restent où leurs lecteurs les ont liées : ce sont leurs contenus qui s'échangent.
        std::mem::swap(&mut here.texture, &mut beyond.texture);
        std::mem::swap(&mut here.view, &mut beyond.view);
        std::mem::swap(&mut here.panes, &mut beyond.panes);
        std::mem::swap(&mut here.panes_view, &mut beyond.panes_view);
        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("Échange des sondes") });
        for (a, b) in [(&here.texture, &beyond.texture), (&here.panes, &beyond.panes)] {
            let spare = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("Échange des sondes"),
                size: a.size(),
                mip_level_count: 1,
                sample_count: 1,
                dimension: a.dimension(),
                format: a.format(),
                usage: SWAPPED,
                view_formats: &[],
            });
            for (from, to) in [(a, &spare), (b, a), (&spare, b)] {
                encoder.copy_texture_to_texture(from.as_image_copy(), to.as_image_copy(), a.size());
            }
        }
        self.queue.submit([encoder.finish()]);
    }

    /// Le soleil du dehors, pour une pièce qui a des fenêtres. `None` là où rien n'entre.
    pub fn sun_outside(&mut self, windows: Sunlit) {
        self.bounce.sun(self.here, windows);
    }

    /// Finit les passes en cours, pour une image qui n'aura pas de suivante.
    pub fn settle_light(&mut self) {
        while self.bounce.enabled && self.bounce.stage.as_ref().is_some_and(|stage| stage.0 == self.here) {
            if !self.bounce.busy {
                let light = light_of(&self.bounce, &self.atmosphere, &self.lights, self.open_air, self.camera.position);
                self.bounce.ask(self.camera.position, light);
                if !self.bounce.busy {
                    break;
                }
            }
            self.bounce.receive(&self.queue, true);
            if self.bounce.busy {
                // Le fil n'est plus là : l'ambiance du jeu suffira.
                self.set_bounce(false);
            }
        }
    }

    /// Ce qu'un modèle renvoie de lumière : la moyenne de ses textures, chacune selon sa surface.
    /// Celui dont l'essentiel est ajouré ou transparent n'arrête pas la lumière.
    pub(super) fn paint_of<'a>(&self, parts: impl Iterator<Item = &'a NifSubMesh>) -> Paint {
        let (mut solid, mut total, mut tint, mut known) = (0.0f32, 0.0f32, [0.0f32; 3], 0.0f32);
        let mut shells = 0;
        for part in parts {
            shells |= part.material.matters;
            let area: f32 = part
                .indices
                .chunks_exact(3)
                .map(|t| {
                    let [a, b, c] = [t[0], t[1], t[2]].map(|i| part.positions[i as usize]);
                    let n = vec3_cross(add(b, a, -1.0), add(c, a, -1.0));
                    0.5 * vec3_dot(n, n).sqrt()
                })
                .sum();
            total += area;
            let read = part.material.diffuse.as_deref().and_then(|key| self.textures.tint(key));
            // Bien des murs du jeu demandent un mélange que leur texture, pleine, n'emploie pas.
            let cut = part.material.blend != BlendMode::Opaque || part.material.alpha_threshold.is_some();
            if part.material.alpha < 1.0 || (cut && read.is_none_or(|(_, holes)| holes)) {
                continue;
            }
            solid += area;
            if let Some((color, _)) = read {
                known += area;
                tint = add(tint, color, area);
            }
        }
        Paint {
            tint: if known > 0.0 { tint.map(|v| v / known) } else { Paint::default().tint },
            opaque: solid >= 0.5 * total && total > 0.0,
            matter: crate::game::rays::matter_of(shells),
        }
    }

    pub fn set_bounce(&mut self, on: bool) {
        if self.bounce.enabled != on && self.gatherer.is_some() {
            // Ne pas accumuler sur une image datant d'avant la coupure.
            self.temporal.restart();
        }
        self.bounce.enabled = on;
        self.bounce_beyond.enabled = on;
    }
}

/// Lecture des sondes dans le shader.

/// Ce qui éclaire un lieu autour de l'œil.
fn light_of(bounce: &Bounce, sky: &crate::game::sky::Atmosphere, lights: &[SceneLight], open: bool, eye: V3) -> Light {
    let mut uniform = FrameUniform::new();
    uniform.update_sky(sky);
    super::night::Lighting::new(sky).apply(&mut uniform, sky);
    let rgb = |v: [f32; 4]| [v[0], v[1], v[2]];
    let (day, night) = (uniform.sun_direction[3], uniform.sunlight[3]);
    let (star, power) = match day >= night {
        true => (rgb(uniform.sun_direction), day),
        false => (rgb(uniform.moon), night),
    };
    let mut panes = Vec::new();
    let (star, inside) = match bounce.star.filter(|_| !open) {
        Some((star, color)) => {
            panes.extend(bounce.glass.1.iter().filter(|p| vec3_dot(p.normal, star) < -0.06).copied());
            // Une grande baie au fond de la salle compte plus qu'une lucarne à côté.
            let weight = |p: &Pane| p.area() / (super::distance2(p.centre, eye) + 250_000.0);
            panes.sort_by(|a, b| weight(b).total_cmp(&weight(a)));
            panes.truncate(PANES);
            (star, color)
        }
        None => (vec3_normalize(star), [0.0; 3]),
    };
    // Une flamme vacille : ses rebonds suivent sa moyenne.
    let lamp = |l: &SceneLight| {
        let [x, y, z] = l.position;
        ([x, y, z, l.radius], [l.color[0], l.color[1], l.color[2], l.falloff])
    };
    let reach = |l: &&SceneLight| super::distance2(l.position, eye) < (l.radius + 4000.0).powi(2);
    Light {
        sky: rgb(uniform.ambient),
        glow: if open { super::night::glow(&uniform) } else { [0.0; 3] },
        west: vec3_normalize([uniform.sun_direction[0], uniform.sun_direction[1], 0.0]),
        star,
        sunlight: if open { rgb(uniform.sunlight).map(|c| c * power * SUN_GAIN) } else { inside },
        panes,
        lamps: lights.iter().filter(reach).map(lamp).collect(),
        open,
    }
}

pub(super) fn reader_shader() -> String {
    format!(
        "const GLOW: f32 = {:?};\nconst PROBE_GRID: vec3<f32> = vec3<f32>({:?}, {:?}, {:?});\n{}\n{}",
        super::night::GLOW,
        GRID[0] as f32, GRID[1] as f32, GRID[2] as f32,
        include_str!("bounce.wgsl"),
        panes_shader(),
    )
}

/// Le soleil des fenêtres, que l'air éclairé lit aussi.
pub(super) fn panes_shader() -> String {
    format!("const PANE_SIDE: f32 = {:?};\n{}", PANE_SIDE as f32, include_str!("panes.wgsl"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const EYE: V3 = [0.0, 0.0, 300.0];

    fn noon() -> Light {
        Light { sky: [0.4, 0.5, 0.6], star: [0.0, 0.0, 1.0], sunlight: [1.5, 1.4, 1.2], glow: [0.0; 3], west: [-1.0, 0.0, 0.0], lamps: Vec::new(), panes: Vec::new(), open: true }
    }

    fn slab(world: &mut CollisionWorld, low: V3, high: V3) {
        let vertices: Vec<V3> =
            (0..8).map(|i| std::array::from_fn(|a| if i >> a & 1 == 0 { low[a] } else { high[a] })).collect();
        let quads = [[0, 2, 3, 1], [4, 5, 7, 6], [0, 1, 5, 4], [2, 6, 7, 3], [0, 4, 6, 2], [1, 3, 7, 5]];
        let faces: Vec<[u32; 3]> = quads.iter().flat_map(|q| [[q[0], q[1], q[2]], [q[0], q[2], q[3]]]).collect();
        let shape = world.add_shape(&vertices, &faces).unwrap();
        world.place(shape, [0.0; 3], [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]], 1.0);
    }

    fn passes(world: &CollisionWorld, light: Light, count: usize) -> Field {
        let stage = Arc::new(Stage::new(world.solids_near(EYE, STAGE), None, EYE, STAGE));
        let lattices = [Lattice::around(EYE, FINE[0]), Lattice::around(EYE, FINE[0] * COARSER)];
        let mut before = None;
        for _ in 0..count {
            before = Some(Arc::new(run(&Job { place: 0, lattices, stage: stage.clone(), light: light.clone(), before })));
        }
        Arc::into_inner(before.unwrap()).unwrap()
    }

    /// Un sol dégagé doit recevoir ce que le jeu lui donnait : c'est là-dessus que l'exposition et
    /// toutes les textures ont été réglées.
    #[test]
    fn open_ground_keeps_the_light_of_the_game() {
        let mut world = CollisionWorld::default();
        slab(&mut world, [-9000.0, -9000.0, -400.0], [9000.0, 9000.0, 0.0]);
        let field = passes(&world, noon(), 3);
        let up = field.sample([0.0, 0.0, 1.0], [0.0, 0.0, 1.0]).unwrap();
        for c in 0..3 {
            assert!((up[c] / noon().sky[c] - 1.0).abs() < 0.12, "{up:?}");
        }
        // Le dessous d'un rocher reçoit le sable : plus chaud que le ciel.
        let down = field.sample([0.0, 0.0, 200.0], [0.0, 0.0, -1.0]).unwrap();
        assert!(down[0] / down[2] > 1.4 * noon().sky[0] / noon().sky[2], "{down:?}");
    }

    #[test]
    fn a_roof_darkens_and_its_edge_does_not() {
        let mut world = CollisionWorld::default();
        slab(&mut world, [-9000.0, -9000.0, -400.0], [9000.0, 9000.0, 0.0]);
        slab(&mut world, [-900.0, -900.0, 280.0], [900.0, 900.0, 330.0]);
        let field = passes(&world, noon(), 3);
        let light = |x: f32| field.sample([x, 0.0, 1.0], [0.0, 0.0, 1.0]).unwrap()[1];
        assert!(light(0.0) < 0.6 * light(1500.0), "{} contre {}", light(0.0), light(1500.0));
        assert!(light(0.0) > 0.15 * light(1500.0), "jamais noir : {}", light(0.0));
        assert!(light(700.0) > light(0.0));
    }

    #[test]
    #[ignore = "nécessite un adaptateur graphique, même logiciel"]
    fn a_room_number_can_be_reused_with_different_windows() {
        let gpu = crate::render::Gpu::take().unwrap();
        let device = &gpu.device;
        let mut light = Bounce::new(&device);
        light.glass = (1, vec![Pane {
            centre: [0.; 3],
            normal: [1., 0., 0.],
            side: [0., 1., 0.],
            half: [40., 60.],
        }]);
        light.star = Some(([-1., 0., 0.], [1.; 3]));
        light.forget();
        assert_ne!(light.glass.0, 1, "la nouvelle pièce 1 doit refaire son masque");
        assert!(light.glass.1.is_empty());
        assert!(light.star.is_none());
    }

    /// Une pièce fermée, percée à l'ouest : le soleil n'y pose qu'une tache, là où la vitre le dit, et
    /// un meuble devant la fenêtre l'arrête.
    #[test]
    fn the_sun_enters_by_the_window_and_stops_at_the_furniture() {
        let mut world = CollisionWorld::default();
        slab(&mut world, [-300.0, -300.0, -20.0], [300.0, 300.0, 0.0]);
        slab(&mut world, [-320.0, -300.0, 0.0], [-300.0, 300.0, 250.0]);
        slab(&mut world, [-150.0, 0.0, 0.0], [-130.0, 200.0, 250.0]);
        let stage = Stage::new(world.solids_near([0.0; 3], 2000.0), None, [0.0; 3], 2000.0);
        let pane = Pane {
            centre: [-300.0, 0.0, 150.0],
            normal: [1.0, 0.0, 0.0],
            side: [0.0, 1.0, 0.0],
            half: [60.0, 40.0],
        };
        let star = vec3_normalize([-1.0, 0.0, 0.5]);
        let reach = pane.reach(&stage, star);
        let lit = |x: f32, y: f32| pane.lights(&reach, star, [x, y, 1.0]);
        // Le milieu de la vitre, 150 unités plus haut, se pose 300 unités plus loin.
        assert!(lit(0.0, -30.0), "la tache est au sol, en face");
        assert!(!lit(0.0, 30.0), "le meuble porte son ombre");
        assert!(!lit(0.0, -90.0), "à côté de la vitre");
        assert!(!lit(-250.0, -30.0), "sous la fenêtre");
    }

    fn square_pane() -> Pane {
        let [a, b, c, d] = [[0.0, -64.0, -64.0], [0.0, 64.0, -64.0], [0.0, 64.0, 64.0], [0.0, -64.0, 64.0]];
        let (windows, _) = bays(&[[a, b, c], [a, c, d]]);
        let pane = Pane::new(&windows[0]).unwrap();
        assert_eq!(pane.half, [64.0; 2]);
        pane
    }

    #[test]
    fn sunlight_just_below_the_top_stays_in_the_last_row() {
        let pane = square_pane();
        let mut reach = vec![40.0; PANE_SIDE * PANE_SIDE];
        reach[(PANE_SIDE - 1) * PANE_SIDE + PANE_SIDE / 2] = 100.0;
        // La vitre est à 80 unités le long de ce rayon, soit 48 plus haut.
        let lit = |z| pane.lights(&reach, [-0.8, 0.0, 0.6], [64.0, 0.0, z - 48.0]);
        assert!(!lit(64.0));
        assert!(lit(64.0f32.next_down()));
    }

    #[test]
    fn sunlight_at_the_right_does_not_read_the_next_row() {
        let pane = square_pane();
        let mut reach = vec![40.0; PANE_SIDE * PANE_SIDE];
        let next = (PANE_SIDE / 2 + 1) * PANE_SIDE;
        let edge = [64.0, 64.0f32.next_down(), -48.0];
        let sun = [-0.8, 0.0, 0.6];
        reach[next - 1] = 100.0;
        assert!(pane.lights(&reach, sun, edge));
        reach.swap(next - 1, next);
        assert!(!pane.lights(&reach, sun, edge));
    }

    #[test]
    fn a_grid_that_moves_keeps_its_probes() {
        let old = Lattice::around([-70_500.0, 1000.0, 8500.0], 128.0);
        let new = Lattice::around([-70_500.0 + 400.0, 1000.0, 8500.0], 128.0);
        let mut kept = 0;
        for index in 0..COUNT {
            if let Some(there) = new.same(index, &old) {
                assert_eq!(new.place(index), old.place(there));
                kept += 1;
            }
        }
        assert_eq!(kept, COUNT / GRID[0] * (GRID[0] - 3));
    }

    #[test]
    fn a_clear_direction_belongs_to_one_snapshot_and_one_probe() {
        let stage = Arc::new(Stage::new(Vec::new(), None, EYE, STAGE));
        let grid = Lattice::around(EYE, FINE[0]);
        let mut shifted = grid;
        shifted.corner[0] -= 1;
        let mut field = Field {
            place: 1, lattices: [grid; LEVELS], probes: Default::default(), panes: Vec::new(), beams: Vec::new(),
            stage: Arc::downgrade(&stage), paths: Default::default(),
        };
        let light = noon();
        let ways: Vec<_> = directions(RAYS[0]).into_iter().map(|d| (d, light.beyond(d))).collect();
        let (original, sky) = look(&stage, &light, &[], None, grid.place(0), &ways, REACH[0], grid.step, Paths::default(), &mut Vec::new());
        assert_eq!(sky.clear, (1u128 << RAYS[0]) - 1);
        assert!(sky.hits.is_none());
        field.paths[0].push(sky.clone());
        let same = Arc::downgrade(&stage);
        assert_eq!(field.known(&same, 0, &shifted, 0).clear, 0);
        let known = field.known(&same, 0, &shifted, 1);
        assert_eq!(known.clear, sky.clear);
        let mut dusk = light;
        dusk.sky = [0.1; 3];
        let ways: Vec<_> = directions(RAYS[0]).into_iter().map(|d| (d, dusk.beyond(d))).collect();
        let scan = |mask| look(&stage, &dusk, &[], None, shifted.place(1), &ways, REACH[0], shifted.step, mask, &mut Vec::new());
        let (lit, used) = scan(known);
        let (again, fresh) = scan(Paths::default());
        assert_eq!(lit, again);
        assert_eq!(used.clear, fresh.clear);
        assert_ne!(lit, original);
        drop(stage);
        assert!(field.stage.upgrade().is_none());
        let next = Arc::new(Stage::new(Vec::new(), None, EYE, STAGE));
        assert_eq!(field.known(&Arc::downgrade(&next), 0, &shifted, 1).clear, 0);
    }

    #[test]
    fn reused_surfaces_keep_their_order_and_are_lit_again() {
        let mut world = CollisionWorld::default();
        slab(&mut world, [-9000., -9000., -400.], [9000., 9000., 0.]);
        let stage = Arc::new(Stage::new(world.solids_near(EYE, STAGE), None, EYE, STAGE));
        let scan = |light: &Light, paths| {
            let ways: Vec<_> = directions(RAYS[0]).into_iter().map(|d| (d, light.beyond(d))).collect();
            look(&stage, light, &[], None, EYE, &ways, REACH[0], FINE[0], paths, &mut Vec::new())
        };
        let (day, paths) = scan(&noon(), Paths::default());
        let kept = paths.hits.as_ref().unwrap();
        assert_eq!(kept.len(), KEPT);
        let mut dusk = noon();
        dusk.sky = [0.1; 3];
        dusk.sunlight = [0.; 3];
        // Chaque direction doit reprendre son propre point, même sur une surface unie.
        dusk.lamps.push(([140., 50., 500., 3000.], [1., 0.3, 0.6, 1.]));
        let (direct, fresh) = scan(&dusk, Paths::default());
        let (reused, shared) = scan(&dusk, paths.clone());
        assert_eq!(direct, reused);
        assert_ne!(reused, day);
        assert_eq!(shared.clear, fresh.clear);
        assert!(Arc::ptr_eq(kept, shared.hits.as_ref().unwrap()));
    }

    #[test]
    fn halves_read_back() {
        let read = |h: u16| {
            let (e, m) = ((h >> 10 & 31) as i32, (h & 1023) as f32);
            let v = if e == 0 { 0.0 } else { (1.0 + m / 1024.0) * 2f32.powi(e - 15) };
            if h & 0x8000 == 0 { v } else { -v }
        };
        for v in [0.0, 1.0, -0.37, 0.004, 12.5, -3.0] {
            assert!((read(half(v)) - v).abs() <= v.abs() / 1000.0, "{v}");
        }
        assert!(read(half(1e9)) < 65_536.0);
    }
}
