//! La lumière qui passe d'un lieu à l'autre.
//!
//! Chaque lieu a son repère et ses lampes : la nuit, une porte ouverte sur une pièce éclairée laissait le
//! porche noir, et une fenêtre allumée n'éclairait rien. Une ouverture devient donc une surface lumineuse du
//! lieu où elle donne. Deux choses en sortent :
//!
//! - la **lueur** de la pièce, celle de ses murs éclairés : un rectangle uniforme, dont l'éclairement se
//!   calcule exactement (`spilled`, dans `spill.wgsl`) ;
//! - ses **lampes**, celles qui voient l'ouverture : elles la projettent au sol, avec sa forme.
//!
//! Les deux lieux ne sont pas exposés de même. Ce qui passe est ramené au rapport des deux expositions,
//! comme l'image qu'on voit par la porte : la flaque et la pièce ont la même lumière.
//!
//! Une vitre éclaire de même. Rien de cela ne porte d'ombre : quelqu'un sur le seuil ne coupe pas la lumière.

use super::Renderer;
use super::camera::{Camera, FrameUniform, SceneLight};
use super::night;
use super::shaders::SUN_GAIN;
use crate::game::sky::Atmosphere;

type V3 = [f32; 3];

/// Ouvertures et lampes qu'une image retient.
pub const RECTS: usize = 8;
pub const BEAMS: usize = 12;
/// Lampes gardées par ouverture.
const PER_OPENING: usize = 4;
/// Ce que vaut la lueur d'une pièce pour ce que ses murs reçoivent. Un mur n'en renvoie que le quart ; mais la
/// nuit du jeu est bien plus claire que la vraie, et à sa valeur exacte la flaque sous une fenêtre éclairée
/// n'ajoutait qu'un cinquième au sable : on ne la voyait pas. Ainsi le pas de la porte vaut le sol de la pièce.
/// Le jour n'a pas cette excuse, et garde la valeur d'un mur clair.
const WALLS: [f32; 2] = [0.42, 2.0];
/// L'exposant de la part d'une ouverture dans ce que voit un point. À un, trois mètres devant une porte ouverte
/// le sable ne gagnait que 5 % la nuit : le jeu éclaire ses nuits bien plus que les vraies pour qu'on y voie, et
/// ses lampes portent aussi plus loin que les vraies. À 0,7, il gagne trois fois plus, et le seuil un quart.
pub const SPREAD: f32 = 0.7;
/// De combien une lampe porte plus loin par une ouverture : la sienne s'arrête souvent au mur de sa pièce, et
/// la tache qu'elle pose dehors se couperait sur le pas de la porte.
const FARTHER: f32 = 1.6;
/// Éclairement, en unités de l'image, sous lequel une lueur ne se voit plus, même la nuit.
const FAINT: f32 = 0.015;
const FARTHEST: f32 = 1000.0;

/// Une lampe vue par une ouverture, dans le repère du lieu éclairé.
#[derive(Debug, Clone, Copy)]
pub struct Beam {
    pub at: V3,
    pub color: V3,
    /// Sa portée et son atténuation, celles des lampes du jeu : la clarté est la même des deux côtés du seuil.
    pub radius: f32,
    pub falloff: f32,
    /// Jusqu'où elle va derrière l'ouverture, avant le mur ou le sol qui l'arrête.
    pub reach: f32,
}

/// Une ouverture par où un autre lieu éclaire celui-ci.
#[derive(Debug, Clone)]
pub struct Opening {
    pub centre: V3,
    /// Vers le lieu éclairé, à l'horizontale.
    pub normal: V3,
    /// Demi-largeur, demi-hauteur.
    pub half: [f32; 2],
    /// Ce que la pièce reçoit près d'elle. `None` : c'est le dehors, et son ciel qu'on voit.
    pub level: Option<V3>,
    pub beams: Vec<Beam>,
    /// Le mur le plus lointain qu'on voie d'elle : sa lueur ne passe pas dans la pièce d'à côté.
    pub reach: f32,
    /// De 0, fermée, à 1.
    pub open: f32,
}

/// Ce qui éclaire un lieu depuis un autre.
#[derive(Clone)]
pub struct Spill {
    /// Le lieu éclairé.
    pub place: u16,
    /// L'air de celui d'où vient la lumière.
    pub air: Atmosphere,
    pub openings: Vec<Opening>,
}

pub(super) fn shader() -> String {
    format!("const SPREAD: f32 = {SPREAD:?};\n{}", include_str!("spill.wgsl"))
}

/// Une lampe et la part qu'on en voit d'une ouverture.
pub type Seen = (SceneLight, f32);

/// Les lampes qui comptent pour une ouverture, `at` étant son milieu dans leur repère, et `carry` le passage
/// vers le lieu éclairé.
pub fn beams(seen: &[Seen], at: V3, carry: impl Fn(V3) -> V3) -> Vec<Beam> {
    let mut found: Vec<(f32, Beam)> = seen.iter().filter_map(|(light, share)| {
        let far = super::distance2(light.position, at);
        let left = 1.0 - far / (light.radius * light.radius);
        let power = left.max(0.0).powf(light.falloff) * share;
        let color = light.color.map(|c| c * share);
        (power > 0.01).then(|| (power * luma(light.color), Beam { at: carry(light.position), color, radius: light.radius * FARTHER, falloff: light.falloff, reach: 0.0 }))
    }).collect();
    found.sort_by(|a, b| b.0.total_cmp(&a.0));
    // Une lampe six fois plus faible que la première se perd dans sa tache.
    let least = found.first().map_or(0.0, |one| one.0 / 6.0);
    found.retain(|one| one.0 >= least);
    found.into_iter().take(PER_OPENING).map(|(_, beam)| beam).collect()
}

/// Ce que reçoit un point d'une pièce, de quelque côté qu'il soit tourné.
pub fn received(air: &Atmosphere, seen: &[Seen], at: V3) -> V3 {
    let mut told = FrameUniform::new();
    told.update_sky(air);
    let mut total = std::array::from_fn(|k| told.ambient[k] * super::bounce::INDOORS);
    for (light, share) in seen {
        let left = 1.0 - super::distance2(light.position, at) / (light.radius * light.radius);
        let power = 0.5 * left.max(0.0).powf(light.falloff) * share;
        (0..3).for_each(|k| total[k] += light.color[k] * power);
    }
    total
}

fn luma(c: V3) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

/// Le soleil par une ouverture : une lampe très loin. `at` est le milieu de l'ouverture, dans le repère du
/// dehors, et `share` ce qu'il en éclaire.
pub fn sun(sky: &Atmosphere, share: f32, at: V3, carry: impl Fn(V3) -> V3) -> Option<Beam> {
    const AWAY: f32 = 20_000.0;
    let power = night::Lighting::new(sky).sun * SUN_GAIN * share;
    let there = std::array::from_fn(|k| at[k] + sky.sun_direction[k] * AWAY);
    (power > 0.02).then(|| Beam { at: carry(there), color: sky.sunbeam.map(|c| c * power), radius: 100.0 * AWAY, falloff: 1.0, reach: 0.0 })
}

/// Ce que montre une porte ouverte sur le dehors : moitié ciel au ras de l'horizon, moitié sable.
fn outdoors(sky: &Atmosphere) -> V3 {
    const SAND: f32 = 0.28;
    let mut told = FrameUniform::new();
    told.update_sky(sky);
    let light = night::Lighting::new(sky);
    light.apply(&mut told, sky);
    let sun = light.sun * SUN_GAIN * sky.sun_direction[2].max(0.0);
    std::array::from_fn(|k| 0.5 * told.horizon[k] + 0.5 * SAND * (told.ambient[k] + told.sunlight[k] * sun))
}

/// Range dans l'uniforme les ouvertures qui éclairent le plus autour de l'œil. `gain` dit, de chaque lieu,
/// le rapport de son exposition à celle d'ici ; `sky` est l'air d'ici, et `in_view` dit si une sphère est à
/// l'écran.
fn write(frame: &mut FrameUniform, spills: &[&Spill], sky: &Atmosphere, eye: V3, gain: impl Fn(&Atmosphere) -> f32, in_view: impl Fn(V3, f32) -> bool) {
    /// Sous cette part de ce que le lieu reçoit déjà, une lueur ne se voit pas. Le soleil compte pour ce
    /// qu'en gardent les ombres claires : en plein jour, rien n'est calculé.
    const LOST: f32 = 0.05;
    const SUNNY: f32 = 0.6;
    let light = night::Lighting::new(sky);
    let rgb = |v: [f32; 4]| luma([v[0], v[1], v[2]]);
    let outside = if sky.key.is_none() { SUNNY * rgb(frame.sunlight) * light.sun * SUN_GAIN } else { 0.0 };
    let lost = LOST * rgb(frame.ambient) + outside;
    let walls = WALLS[0] + (WALLS[1] - WALLS[0]) * if sky.key.is_some() { 1.0 } else { light.darkness() };
    let mut all: Vec<(f32, V3, f32, &Opening)> = Vec::new();
    for spill in spills {
        let gain = gain(&spill.air);
        let beyond = spill.openings.iter().any(|o| o.level.is_none()).then(|| outdoors(&spill.air));
        for one in spill.openings.iter().filter(|one| one.open > 0.0) {
            let glow = match (one.level, beyond) {
                (Some(level), _) => level.map(|c| c * walls),
                (None, beyond) => beyond.unwrap_or_default(),
            };
            let glow = glow.map(|c| c * gain * one.open);
            let seen = (luma(glow) / lost.max(1e-6) - 1.0).clamp(0.0, 1.0);
            if seen <= 0.0 {
                continue;
            }
            let glow = glow.map(|c| c * seen);
            let area = 4.0 * one.half[0] * one.half[1];
            let weight = luma(glow) * area / (super::distance2(one.centre, eye) + 40_000.0);
            all.push((weight, glow, gain * one.open * seen, one));
        }
    }
    all.sort_by(|a, b| b.0.total_cmp(&a.0));
    // La dernière retenue s'efface à mesure que sa rivale approche : aucune ne s'allume d'un coup.
    let next = all.get(RECTS).map_or(0.0, |one| one.0);
    let (mut rank, mut count) = (0, 0);
    for (weight, glow, gain, one) in all.iter().take(RECTS) {
        let fade = if next > 0.0 { (4.0 * (weight / next - 1.0)).clamp(0.0, 1.0) } else { 1.0 };
        let area = 4.0 * one.half[0] * one.half[1];
        let reach = (area / std::f32::consts::PI).sqrt() * (luma(*glow) / FAINT).powf(0.5 / SPREAD);
        let reach = reach.min(FARTHEST).min(one.reach).max(1.0);
        // Hors du champ, elle garde sa place : tourner la tête n'en allume ni n'en éteint aucune.
        if fade <= 0.0 || !in_view(one.centre, one.beams.iter().map(|beam| beam.reach.min(4000.0)).fold(reach, f32::max)) {
            continue;
        }
        let [x, y, z] = one.centre;
        frame.spill_rects[3 * rank] = [x, y, z, reach];
        frame.spill_rects[3 * rank + 1] = [one.normal[0], one.normal[1], 0.0, one.half[0]];
        frame.spill_rects[3 * rank + 2] = [glow[0] * fade, glow[1] * fade, glow[2] * fade, one.half[1]];
        for beam in &one.beams {
            if count == BEAMS {
                break;
            }
            let [x, y, z] = beam.at;
            let color = beam.color.map(|c| c * gain * fade);
            frame.spill_beams[2 * count] = [x, y, z, beam.reach];
            // Le rang de l'ouverture, et l'atténuation dans la fraction.
            let shape = rank as f32 + (beam.falloff / 8.0).clamp(0.01, 0.99);
            frame.spill_beams[2 * count + 1] = [color[0], color[1], color[2], shape];
            frame.spill_radii[count / 4][count % 4] = beam.radius;
            count += 1;
        }
        rank += 1;
    }
    frame.spill_count = [rank as f32, count as f32, 0.0, 0.0];
}

impl Renderer {
    /// Ce qui passe par la porte ouverte, dans les deux sens.
    pub fn spill_door(&mut self, spills: Vec<Spill>) {
        self.spill_door = spills;
    }

    /// Ce qui sort des vitres des maisons.
    pub fn spill_windows(&mut self, spills: Vec<Spill>) {
        self.spill_windows = spills;
    }

    pub(super) fn write_spill(&self, frame: &mut FrameUniform, place: u16, sky: &Atmosphere, camera: &Camera) {
        let lit: Vec<&Spill> = self.spill_door.iter().chain(&self.spill_windows).filter(|spill| spill.place == place).collect();
        if lit.is_empty() {
            return;
        }
        let exposure = |air: &Atmosphere| self.exposure(air, night::Lighting::new(air)).max(1e-4);
        let here = exposure(sky);
        let frustum = camera.frustum();
        write(frame, &lit, sky, camera.position, |air| exposure(air) / here, |at, radius| frustum.intersects_sphere(at, radius));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lamp(at: V3) -> SceneLight {
        SceneLight { position: at, radius: 400.0, color: [1.0, 0.8, 0.5], falloff: 1.0, flicker: 0.0, flicker_speed: 0.0, phase: 0.0, form: 1 }
    }

    #[test]
    fn only_lamps_that_reach_the_opening_shine_through_it() {
        let door = [0.0, 0.0, 70.0];
        let seen = [(lamp([-100.0, 0.0, 150.0]), 1.0), (lamp([-500.0, 0.0, 150.0]), 1.0), (lamp([-120.0, 0.0, 150.0]), 0.0)];
        let through = beams(&seen, door, |p| [p[0] + 1000.0, p[1], p[2]]);
        assert_eq!(through.len(), 1);
        assert_eq!(through[0].at, [900.0, 0.0, 150.0]);
        assert_eq!(through[0].color, [1.0, 0.8, 0.5]);
    }

    /// La neuvième ouverture n'est pas retenue, et la huitième s'efface quand elles se valent.
    #[test]
    fn the_last_opening_kept_fades_as_its_rival_draws_near() {
        let air = Atmosphere::default();
        let window = |x: f32| Opening { centre: [x, 0.0, 0.0], normal: [0.0, 1.0, 0.0], half: [30.0, 40.0], level: Some([1.0; 3]), beams: Vec::new(), reach: 1000.0, open: 1.0 };
        let brightness = |last: f32| {
            let mut openings: Vec<Opening> = (0..8).map(|i| window(i as f32)).collect();
            openings.push(window(last));
            let mut frame = FrameUniform::new();
            write(&mut frame, &[&Spill { place: 0, air, openings }], &Atmosphere { key: Some(1.0), ..air }, [0.0; 3], |_| 1.0, |_, _| true);
            (frame.spill_count[0] as usize, frame.spill_rects[3 * (RECTS - 1) + 2][0])
        };
        assert_eq!(brightness(8.0).0, RECTS);
        assert!(brightness(8.0).1 < 0.05 * WALLS[1]);
        assert_eq!(brightness(900.0), (RECTS, WALLS[1]));
    }
}
