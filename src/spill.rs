//! La lumière que les pièces laissent sortir, par leur porte ouverte et par leurs vitres.
//!
//! Le renderer sait éclairer un lieu par une ouverture ([`crate::render::spill`]). Ici se mesure ce qui y
//! passe : la lumière de la pièce, ses lampes qui voient l'ouverture, et où un mur les arrête. Quelques
//! dizaines de rayons par ouverture, qu'on ne relance qu'une fois toutes les demi-secondes : un script peut
//! éteindre une lampe.

use std::collections::HashMap;

use crate::render::spill::{self, Beam, Opening, Seen, Spill};
use crate::render::windows::{self, Seam};
use crate::{App, Scene};

type V3 = [f32; 3];

/// Le temps entre deux mesures, en secondes.
const REST: f32 = 0.5;
/// Le temps qu'une maison dont la pièce vient d'être lue met à s'allumer.
const LIGHTING: f32 = 1.5;
/// D'où les vitres d'une maison éclairent la rue, en unités. Leurs pièces ne sont lues que d'un peu plus loin.
const SEEN_FROM: f32 = 2.0 * windows::FACADE_SIGHT;
/// À quelle distance de l'ouverture, dans la pièce, on cherche ses lampes : après l'épaisseur du mur.
const INSIDE: f32 = 40.0;
/// Une lampe est dans son abat-jour, ou contre un plafond.
const SHADE: f32 = 35.0;

/// Ce qu'on a mesuré.
#[derive(Default)]
pub(crate) struct Glow {
    /// La porte ouverte et le lieu où l'on est, puis les deux sens du passage.
    door: Option<((u32, u32), Vec<Spill>)>,
    /// Les vitres de chaque maison, et de combien elles sont allumées.
    houses: HashMap<u32, House>,
    rest: f32,
}

struct House {
    openings: Vec<Opening>,
    lit: f32,
    age: f32,
}

fn step(a: V3, way: V3, t: f32) -> V3 {
    std::array::from_fn(|k| a[k] + way[k] * t)
}

/// Le chemin d'un point à un autre : sa direction, et sa longueur.
fn toward(a: V3, b: V3) -> (V3, f32) {
    let gap: V3 = std::array::from_fn(|k| b[k] - a[k]);
    let length = gap.iter().map(|g| g * g).sum::<f32>().sqrt().max(1e-3);
    (gap.map(|g| g / length), length)
}

/// Le milieu d'une ouverture et ses quatre coins, un peu en dedans.
fn spots(centre: V3, normal: V3, half: [f32; 2]) -> [V3; 5] {
    [[0.0, 0.0], [-0.7, -0.7], [0.7, -0.7], [-0.7, 0.7], [0.7, 0.7]].map(|[a, b]| {
        [centre[0] - normal[1] * half[0] * a, centre[1] + normal[0] * half[0] * a, centre[2] + half[1] * b]
    })
}

impl Scene {
    fn free(&self, cell: u32, from: V3, way: V3, range: f32) -> f32 {
        self.walls(cell).ray_surface(from, way, range, self.relief_of(cell)).map_or(range, |hit| hit.0)
    }

    /// Ce qui passe de `from` vers `into` par cette ouverture, donnée dans le repère de `into` et tournée vers
    /// lui. `seam` mène de l'un à l'autre.
    fn shine(&self, from: u32, into: u32, centre: V3, normal: V3, half: [f32; 2], seam: &Seam) -> Opening {
        let back = seam.reversed();
        let within = |p: V3, depth: f32| back.carry(step(p, normal, -depth));
        let spots = spots(centre, normal, half);
        let room = self.interiors.get(&from).filter(|mounted| mounted.relief.is_none());
        let (level, mut beams) = match room {
            Some(mounted) => {
                let share = |light: &crate::render::camera::SceneLight| {
                    let seen = spots.iter().filter(|&&spot| {
                        let start = within(spot, INSIDE);
                        let (way, far) = toward(start, light.position);
                        far < SHADE || self.free(from, start, way, far - SHADE) >= far - SHADE
                    });
                    seen.count() as f32 / spots.len() as f32
                };
                let at = within(centre, 0.0);
                let lights = self.lights_of(from);
                let close = lights.into_iter().filter(|light| toward(light.position, at).1 < light.radius + 200.0);
                let seen: Vec<Seen> = close.map(|light| (light, share(&light))).filter(|seen| seen.1 > 0.0).collect();
                let level = spill::received(&mounted.atmosphere, &seen, within(centre, 120.0));
                (Some(level), spill::beams(&seen, at, |p| seam.carry(p)))
            }
            None => {
                let sky = self.sky.atmosphere();
                let facing: f32 = (0..3).map(|k| seam.outward(sky.sun_direction)[k] * normal[k]).sum();
                let lit = spots.iter().filter(|&&spot| self.free(from, within(spot, 20.0), sky.sun_direction, 6000.0) >= 6000.0);
                let share = if facing < -0.02 { lit.count() as f32 / spots.len() as f32 } else { 0.0 };
                (None, spill::sun(&sky, share, within(centre, 0.0), |p| seam.carry(p)).into_iter().collect::<Vec<Beam>>())
            }
        };
        for beam in &mut beams {
            let stop = |&spot: &V3| {
                let (way, _) = toward(beam.at, spot);
                self.free(into, step(spot, way, 12.0), way, 3000.0) + 12.0
            };
            beam.reach = spots.iter().map(stop).fold(0.0, f32::max) + 15.0;
        }
        let ahead = |k: i32| {
            let (s, c) = (k as f32 * 0.35).sin_cos();
            let way = [normal[0] * c - normal[1] * s, normal[0] * s + normal[1] * c, 0.0];
            self.free(into, step(centre, normal, 12.0), way, 3000.0)
        };
        let reach = (-3..=3).map(ahead).fold(0.0, f32::max) + 60.0;
        Opening { centre, normal, half, level, beams, reach, open: 1.0 }
    }

    /// Les deux sens d'un passage ouvert.
    fn shine_door(&self, passage: &crate::passage::Passage) -> Vec<Spill> {
        let [here, there] = passage.sides();
        [(here, there), (there, here)].map(|((from, source), (into, door))| {
            let half = [door.half, door.height / 2.0];
            let centre = [door.foot[0], door.foot[1], door.foot[2] + half[1]];
            let opening = self.shine(from, into, centre, door.normal, half, &source.seam(&door));
            self.spill_of(from, into, vec![opening])
        }).into()
    }

    fn spill_of(&self, from: u32, into: u32, openings: Vec<Opening>) -> Spill {
        let air = self.interiors.get(&from).map_or_else(|| self.sky.atmosphere(), |mounted| mounted.atmosphere);
        Spill { place: self.interiors.get(&into).map_or(0, |mounted| mounted.location), air, openings }
    }

    fn shine_house(&self, facade: &windows::Facade) -> Vec<Opening> {
        let mut found: Vec<(Window, Seam)> = Vec::new();
        for look in facade.looks.iter().flatten() {
            let seam = look.seam.reversed();
            for bay in windows::bays(&look.openings).0 {
                let half = [bay.half_width(), bay.half_height()];
                let flat = bay.normal[0].hypot(bay.normal[1]);
                if flat < 0.9 || half[0] < 8.0 || half[1] < 8.0 {
                    continue;
                }
                let normal = [bay.normal[0] / flat, bay.normal[1] / flat, 0.0];
                let mut one = Window { centre: bay.middle(), normal, half };
                // Une fenêtre a plusieurs carreaux, et parfois deux plans presque confondus : une seule lumière
                // en sort.
                while let Some(other) = found.iter().position(|(other, _)| other.touches(&one)) {
                    one = one.with(&found.swap_remove(other).0);
                }
                found.push((one, seam));
            }
        }
        found.iter().map(|(one, seam)| self.shine(facade.cell, 0, one.centre, one.normal, one.half, seam)).collect()
    }
}

/// Une fenêtre entière, dans le monde.
struct Window {
    centre: V3,
    normal: V3,
    half: [f32; 2],
}

impl Window {
    /// Où est un point dans son plan, et de combien il en sort.
    fn at(&self, p: V3) -> [f32; 3] {
        let gap: V3 = std::array::from_fn(|k| p[k] - self.centre[k]);
        [gap[1] * self.normal[0] - gap[0] * self.normal[1], gap[2], gap[0] * self.normal[0] + gap[1] * self.normal[1]]
    }

    fn touches(&self, other: &Self) -> bool {
        const FRAME: f32 = 30.0;
        let [x, z, out] = self.at(other.centre);
        self.normal[0] * other.normal[0] + self.normal[1] * other.normal[1] > 0.98
            && out.abs() < 40.0
            && x.abs() < self.half[0] + other.half[0] + FRAME
            && z.abs() < self.half[1] + other.half[1] + FRAME
            // Deux fenêtres décalées ne font pas un rectangle.
            && (x.abs() < 15.0 || z.abs() < 15.0)
    }

    fn with(&self, other: &Self) -> Self {
        let at = self.at(other.centre);
        let span = |k: usize| ((-self.half[k]).min(at[k] - other.half[k]), self.half[k].max(at[k] + other.half[k]));
        let ((left, right), (low, high)) = (span(0), span(1));
        let (x, z) = ((left + right) / 2.0, (low + high) / 2.0);
        let centre = [self.centre[0] - self.normal[1] * x, self.centre[1] + self.normal[0] * x, self.centre[2] + z];
        Self { centre, normal: self.normal, half: [(right - left) / 2.0, (high - low) / 2.0] }
    }
}

impl App {
    /// Mesure et transmet la lumière qui passe d'un lieu à l'autre. `wait` : une capture n'attend pas qu'une
    /// maison s'allume.
    pub(crate) fn tick_spill(&mut self, dt: f32, wait: bool) {
        let Some(renderer) = self.renderer.as_mut() else { return };
        let mut glow = std::mem::take(&mut self.glow);
        glow.rest -= dt;
        let due = wait || glow.rest <= 0.0;
        if due {
            glow.rest = REST;
        }

        // --- La porte ouverte ---
        let was_open = glow.door.is_some();
        glow.door = self.passage.as_ref().map(|passage| {
            let key = (passage.sides()[0].0, passage.sides()[1].0);
            let mut spills = match glow.door.take() {
                Some((kept, spills)) if kept == key && !due => spills,
                _ => self.scene.shine_door(passage),
            };
            let open = passage.openness(&self.scene);
            spills.iter_mut().flat_map(|spill| &mut spill.openings).for_each(|one| one.open = open);
            (key, spills)
        });
        if let Some((_, spills)) = &glow.door {
            renderer.spill_door(spills.clone());
        } else if was_open {
            renderer.spill_door(Vec::new());
        }

        // --- Les vitres ---
        // D'une pièce, la rue garde celles qu'elle avait.
        if self.scene.here == 0 {
            let eye = renderer.camera().position;
            let shows = self.menu.options.display.current.interiors;
            let facades = self.scene.street.facades().iter().filter(|_| shows);
            let near: HashMap<u32, (&windows::Facade, f32)> = facades
                .filter(|facade| facade.looks.as_ref().is_some_and(|looks| !looks.is_empty()) && self.scene.interiors.contains_key(&facade.cell))
                .map(|facade| (facade.cell, (facade, facade.distance(eye))))
                .filter(|(_, (_, distance))| *distance < SEEN_FROM)
                .collect();
            glow.houses.retain(|cell, _| near.contains_key(cell));
            for (cell, (facade, distance)) in &near {
                let target = ((SEEN_FROM - distance) / (0.25 * SEEN_FROM)).clamp(0.0, 1.0);
                let house = glow.houses.entry(*cell).or_insert_with(|| House { openings: self.scene.shine_house(facade), lit: 0.0, age: 0.0 });
                house.age += dt;
                house.lit = if wait { target } else { house.lit + (target - house.lit).clamp(-dt / LIGHTING, dt / LIGHTING) };
                house.openings.iter_mut().for_each(|one| one.open = house.lit);
            }
            // Une seule maison mesurée à la fois, celle qui l'est depuis le plus longtemps.
            if due
                && let Some((cell, house)) = glow.houses.iter_mut().max_by(|a, b| a.1.age.total_cmp(&b.1.age))
                && let Some((facade, _)) = near.get(cell)
            {
                house.openings = self.scene.shine_house(facade);
                house.openings.iter_mut().for_each(|one| one.open = house.lit);
                house.age = 0.0;
            }
            let spills = glow.houses.iter().map(|(cell, house)| self.scene.spill_of(*cell, 0, house.openings.clone())).collect();
            renderer.spill_windows(spills);
        }
        self.glow = glow;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_panes_of_a_window_make_a_single_light() {
        let pane = |x: f32, z: f32| Window { centre: [x, 0.0, z], normal: [0.0, -1.0, 0.0], half: [39.0, 24.0] };
        let (low, high) = (pane(0.0, 100.0), pane(0.0, 150.0));
        assert!(low.touches(&high));
        let whole = low.with(&high);
        assert_eq!((whole.centre, whole.half), ([0.0, 0.0, 125.0], [39.0, 49.0]));
        let wide = whole.with(&Window { centre: [90.0, 0.0, 125.0], normal: [0.0, -1.0, 0.0], half: [39.0, 49.0] });
        assert_eq!((wide.centre, wide.half), ([45.0, 0.0, 125.0], [84.0, 49.0]));
        assert!(!low.touches(&pane(400.0, 100.0)), "une autre fenêtre du même mur");
        assert!(!low.touches(&pane(70.0, 150.0)), "en escalier");
    }
}
