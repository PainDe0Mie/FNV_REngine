//! Les membres arrachés, vus et entendus : ce qui gicle, ce qui vole, ce qui reste au sol.
//!
//! Les règles sont dans [`crate::game::script`] (`maim`), la coupe des corps dans
//! `render::world::maim`, le sang dans `render::blood`. Ce module les relie : il dit quel membre un
//! coup a touché, et ce qu'il en sort selon la créature — du sang pour la chair, un jus verdâtre pour
//! les insectes, une lueur pour les irradiés, des étincelles pour les machines.

use std::f32::consts::TAU;
use std::sync::Arc;

use crate::formats::esm::vats::Part;
use crate::formats::nif::NifModel;
use crate::render::Fall;
use crate::render::effects::Effect;
use crate::render::world::maim::Tear;
use crate::{App, Scene};

type V3 = [f32; 3];

/// Ce dont un corps est fait, d'après sa matière (`NAM4`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Flesh {
    Blood,
    Ichor,
    Glow,
    Machine,
}

impl Flesh {
    fn of(kind: usize) -> Self {
        match kind {
            0 | 3..=5 | 9 => Self::Machine,
            10 => Self::Ichor,
            11 => Self::Glow,
            _ => Self::Blood,
        }
    }

    /// Couleur des gouttes et des taches, puis de la brume, où la lumière traverse davantage.
    fn colors(self) -> [V3; 2] {
        match self {
            Self::Ichor => [[0.115, 0.125, 0.020], [0.16, 0.17, 0.05]],
            Self::Glow => [[0.050, 0.170, 0.030], [0.09, 0.30, 0.06]],
            _ => [[0.105, 0.0035, 0.0025], [0.150, 0.0065, 0.0050]],
        }
    }
}

/// Une artère ouverte : elle suit son moignon tant qu'elle bat.
struct Jet {
    reference: u32,
    kind: u8,
    /// 0 pour le corps, 1 pour le membre.
    side: usize,
    flesh: Flesh,
    age: f32,
    /// Les gouttes dues, dont l'image n'a pas encore fait une entière.
    owed: f32,
    /// Où il était à l'image d'avant : le sang garde l'élan du corps qui tombe.
    was: Option<V3>,
    seed: u32,
}

/// Ce qui saigne encore.
#[derive(Default)]
pub(crate) struct Gore {
    jets: Vec<Jet>,
    /// Les flaques à étaler sous un moignon qui ne bouge plus : dans combien de temps, et lequel.
    pools: Vec<(f32, u32, u8, usize, Flesh)>,
    count: u32,
}

/// Durée d'un jet, et ses battements par seconde.
const BLEED: f32 = 2.8;
const PULSE: f32 = 1.9;
/// Gouttes par seconde au premier battement.
const FLOW: f32 = 170.0;
/// Le délai avant la flaque : le corps doit avoir fini de tomber.
const POOL: f32 = 2.2;

/// Un nombre dans [0, 1) qui ne dépend que de ses deux rangs.
fn roll(a: u32, b: u32) -> f32 {
    let mut x = a.wrapping_mul(0x9E37_79B9) ^ b.wrapping_mul(0x85EB_CA6B) ^ 0x51F1_5EED;
    x = (x ^ (x >> 15)).wrapping_mul(0x2C1B_3C6D);
    x = (x ^ (x >> 12)).wrapping_mul(0x297A_2D39);
    ((x ^ (x >> 15)) >> 8) as f32 / (1u32 << 24) as f32
}

fn unit(v: V3) -> V3 {
    let far = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if far > 1e-5 { v.map(|x| x / far) } else { [0.0, 0.0, 1.0] }
}

/// Une direction au hasard dans un cône autour de `way` : 0 tout droit, 1 dans toute la demi-sphère.
fn cone(way: V3, wide: f32, seed: u32, rank: u32) -> V3 {
    let up = if way[2].abs() < 0.9 { [0.0, 0.0, 1.0] } else { [1.0, 0.0, 0.0] };
    let x = unit([way[1] * up[2] - way[2] * up[1], way[2] * up[0] - way[0] * up[2], way[0] * up[1] - way[1] * up[0]]);
    let y = [way[1] * x[2] - way[2] * x[1], way[2] * x[0] - way[0] * x[2], way[0] * x[1] - way[1] * x[0]];
    let (sin, cos) = (roll(seed, rank) * TAU).sin_cos();
    let off = wide * roll(seed, rank + 1).sqrt();
    unit(std::array::from_fn(|k| way[k] + (x[k] * cos + y[k] * sin) * off))
}

/// Les membres d'un corps : ceux de sa race, ou de sa créature.
fn parts_of(scene: &Scene, who: u32) -> &[Part] {
    let body = scene.contents.resolved_actor(scene.machine.base_of(who)).map(|actor| actor.body_data);
    body.and_then(|body| scene.contents.body_parts.get(&body)).map_or(&[], Vec::as_slice)
}

impl App {
    fn flesh_of(&self, who: u32) -> Flesh {
        Flesh::of(self.scene.contents.impacts.body(self.scene.machine.base_of(who)))
    }

    /// Un coup vient de blesser ou de tuer `who` : ce membre peut y rester.
    pub(crate) fn maim(&mut self, who: u32, part: &Part, weapon: u32) {
        let contents = self.scene.contents.clone();
        let body = contents.resolved_actor(self.scene.machine.base_of(who)).map(|actor| actor.body_data);
        let parts = body.and_then(|body| contents.body_parts.get(&body)).map_or(&[][..], Vec::as_slice);
        self.scene.machine.maim(who, parts, part, weapon);
    }

    /// Les scripts peuvent retirer un corps avant que la scène ait eu le temps de le cacher.
    pub(crate) fn corpse_visible(&self, who: u32) -> bool {
        let machine = &self.scene.machine;
        !self.hidden.contains(&who) && machine.is_present(who) && machine.is_at(who, self.scene.here) && !machine.is_veiled(who)
    }

    /// Un coup sur un mort. `known` : le membre touché, si l'appelant le connaît ; sinon, celui que le
    /// regard rencontre sur le corps tombé.
    pub(crate) fn desecrate(&mut self, who: u32, eye: V3, way: V3, known: Option<&Part>, weapon: u32, force: f32) {
        if !self.corpse_visible(who) {
            return;
        }
        let contents = self.scene.contents.clone();
        let parts = parts_of(&self.scene, who).to_vec();
        let cast = self.scene.cast_seen();
        let hit = cast.and_then(|cast| cast.corpse_struck(eye, way, 20_000.0, |form| form == who));
        let struck = hit.and_then(|(_, _, bone)| cast?.limb_of(who, bone, &parts));
        if let Some(part) = struck.or(known) {
            self.scene.machine.desecrate(who, &parts, part, weapon, force);
        }
        // Une créature sans fiche de membre reçoit tout de même le choc, au point touché sur
        // sa propre poupée. Un autre corps sur la trajectoire n'en donne jamais la distance.
        if let Some((_, far, _)) = hit {
            let damage = contents.weapons.get(&weapon).map_or(8.0, |w| w.damage) * force;
            self.shove(who, std::array::from_fn(|k| eye[k] + way[k] * far), way, weapon, damage);
        }
    }

    /// La console : la machine vérifie la cible et le membre avant le coup fatal.
    pub(crate) fn tear_off(&mut self, who: u32, kind: u8, burst: bool) -> Result<(), String> {
        let parts = parts_of(&self.scene, who).to_vec();
        self.scene.machine.tear(who, self.scene.here, &parts, kind, burst)
    }

    /// Le sang d'un coup qui n'arrache rien : `way` est la direction du coup.
    pub(crate) fn wound_at(&mut self, who: u32, at: V3, way: V3) {
        let flesh = self.flesh_of(who);
        let (seen, toward) = (self.felt(at), self.felt_way(way));
        let Some(renderer) = self.renderer.as_mut() else { return };
        if flesh == Flesh::Machine {
            return renderer.emit_with_mark(Effect::Metal, seen, toward.map(|v| -v), false);
        }
        self.gore.count = self.gore.count.wrapping_add(1);
        let seed = self.gore.count.wrapping_mul(7919);
        // Une petite bouffée vers le tireur, et la gerbe qui sort de l'autre côté.
        let back = way.map(|v| -v);
        let mist = flesh.colors()[1];
        let blood = renderer.blood();
        blood.mist(seen, toward.map(|v| -v * 55.0), [2.0, 11.0], mist, 0.42, 0.4, roll(seed, 1));
        let out: V3 = std::array::from_fn(|k| at[k] + way[k] * 14.0);
        let leaves = std::array::from_fn(|k| seen[k] + toward[k] * 14.0);
        blood.mist(leaves, toward.map(|v| v * 150.0), [2.5, 15.0], mist, 0.38, 0.5, roll(seed, 2));
        self.spray(at, back, [0.0; 3], 5, 0.7, [40.0, 120.0], 0.19, flesh, seed ^ 0x11);
        self.spray(out, way, [0.0; 3], 11, 0.45, [110.0, 330.0], 0.23, flesh, seed ^ 0x22);
    }

    /// Lance des gouttes, et calcule où chacune tombera.
    #[allow(clippy::too_many_arguments)]
    fn spray(&mut self, at: V3, way: V3, drift: V3, count: u32, wide: f32, speed: [f32; 2], width: f32, flesh: Flesh, seed: u32) {
        let color = flesh.colors()[0];
        let (solid, ground) = (self.scene.solid(), self.scene.relief());
        let falls: Vec<(Fall, f32, u32)> = (0..count)
            .map(|n| {
                let rank = n * 8;
                // Beaucoup de lentes, quelques-unes très rapides.
                let fast = speed[0] + (speed[1] - speed[0]) * roll(seed, rank + 3).powi(2);
                let out = cone(way, wide, seed, rank);
                let velocity = std::array::from_fn(|k| drift[k] + out[k] * fast);
                (Fall::trace(solid, ground, at, velocity), width * (0.45 + 1.1 * roll(seed, rank + 4)), rank)
            })
            .collect();
        let back = self.way_back();
        let Some(renderer) = self.renderer.as_mut() else { return };
        for (fall, width, rank) in falls {
            let fall = match &back {
                Some(back) => fall.carried(back),
                None => fall,
            };
            // Une goutte sur deux laisse une tache qui se voie.
            let stain = if roll(seed, rank + 5) < 0.55 { width * (9.0 + 16.0 * roll(seed, rank + 6)) } else { 0.0 };
            let shade = 0.75 + 0.5 * roll(seed, rank + 7);
            renderer.blood().drop(fall, width, stain, color.map(|v| v * shade), roll(seed, rank + 2));
        }
    }

    /// Fait gicler ce qui vient d'être arraché, et couler ce qui saigne encore. À appeler une fois par
    /// image, quand les morts ont été posés.
    pub(crate) fn tick_gore(&mut self, dt: f32) {
        // Ceux des lieux qu'on ne voit plus ne saignent plus.
        let seen = [Some(self.scene.here), self.crossing().map(|crossing| crossing.cell)];
        let machine = &self.scene.machine;
        let there = |who: u32| seen.iter().flatten().any(|&place| machine.is_at(who, place));
        self.gore.jets.retain(|jet| there(jet.reference));
        self.gore.pools.retain(|pool| there(pool.1));
        self.gush(dt);
        self.on_far_side(|app| app.gush(dt));
    }

    /// Une bouffée de sang ou de fumée, là où le joueur la voit.
    #[allow(clippy::too_many_arguments)]
    fn puff(&mut self, at: V3, drift: V3, size: [f32; 2], color: V3, opacity: f32, life: f32, seed: f32) {
        let (at, drift) = (self.felt(at), self.felt_way(drift));
        if let Some(renderer) = self.renderer.as_mut() {
            renderer.blood().mist(at, drift, size, color, opacity, life, seed);
        }
    }

    fn gush(&mut self, dt: f32) {
        let here = self.scene.here;
        let tears = self.scene.cast_here().map(|cast| cast.take_tears()).unwrap_or_default();
        for tear in tears {
            self.burst_open(tear);
        }
        let mut jets = std::mem::take(&mut self.gore.jets);
        jets.retain_mut(|jet| {
            if !self.scene.machine.is_at(jet.reference, here) {
                return true;
            }
            jet.age += dt;
            let left = 1.0 - jet.age / BLEED;
            let Some(stumps) = self.scene.cast_seen().map(|cast| cast.stumps(jet.reference, jet.kind)) else { return false };
            let Some((at, way)) = stumps[jet.side].filter(|_| left > 0.0) else { return false };
            // Le cœur pousse par à-coups, de moins en moins fort ; un membre, lui, ne fait que se vider.
            let beat = match jet.side {
                0 => 0.25 + 0.75 * (jet.age * PULSE * TAU).sin().max(0.0).powf(0.6),
                _ => 0.35,
            };
            let force = beat * left.powf(0.7);
            let drift = jet.was.filter(|_| dt > 1e-4).map_or([0.0; 3], |was| std::array::from_fn(|k| ((at[k] - was[k]) / dt).clamp(-500.0, 500.0)));
            jet.was = Some(at);
            jet.owed += FLOW * force * dt;
            let count = jet.owed.floor();
            jet.owed -= count;
            if count > 0.0 {
                jet.seed = jet.seed.wrapping_add(0x9E37);
                self.spray(at, way, drift, count as u32, 0.13, [70.0 * force + 20.0, 230.0 * force + 40.0], 0.40, jet.flesh, jet.seed);
                if roll(jet.seed, 77) < 0.25 {
                    let color = jet.flesh.colors()[1];
                    let out = std::array::from_fn(|k| drift[k] + way[k] * 90.0 * force);
                    self.puff(at, out, [2.0, 9.0], color, 0.35 * force, 0.4, roll(jet.seed, 78));
                }
            }
            true
        });
        self.gore.jets.extend(jets);

        let mut pools = std::mem::take(&mut self.gore.pools);
        pools.retain_mut(|(wait, who, kind, side, flesh)| {
            if !self.scene.machine.is_at(*who, here) {
                return true;
            }
            *wait -= dt;
            if *wait > 0.0 {
                return true;
            }
            let stump = self.scene.cast_seen().and_then(|cast| cast.stumps(*who, *kind)[*side]);
            let Some((at, _)) = stump else { return false };
            let above = [at[0], at[1], at[2] + 12.0];
            let floor = self.scene.solid().ray_surface(above, [0.0, 0.0, -1.0], 60.0, self.scene.relief());
            let stain = floor.map(|(far, normal, _)| (self.felt([at[0], at[1], above[2] - far]), self.felt_way(normal)));
            if let (Some((spot, normal)), Some(renderer)) = (stain, self.renderer.as_mut()) {
                let seed = roll(*who, u32::from(*kind) * 2 + *side as u32);
                let size = if *side == 0 { 20.0 } else { 11.0 } * (0.8 + 0.5 * seed);
                renderer.blood().stain(spot, normal, size, 7.0, flesh.colors()[0], seed);
            }
            false
        });
        self.gore.pools.extend(pools);
    }

    /// Un membre quitte le corps.
    fn burst_open(&mut self, tear: Tear) {
        let Tear { reference, kind, burst, at, way } = tear;
        let flesh = self.flesh_of(reference);
        self.gore.count = self.gore.count.wrapping_add(1);
        let seed = self.gore.count.wrapping_mul(104_729);
        let whole = kind == 0;

        if flesh == Flesh::Machine {
            let (seen, toward) = (self.felt(at), self.felt_way(way));
            if let Some(renderer) = self.renderer.as_mut() {
                renderer.emit_with_mark(Effect::Metal, seen, toward, false);
                let smoke = [0.10, 0.10, 0.10];
                self.puff(at, way.map(|v| v * 60.0), [5.0, 34.0], smoke, 0.7, 1.4, roll(seed, 1));
            }
        } else {
            let color = flesh.colors()[1];
            // Un nuage au point de rupture, et des bouffées qui partent avec les morceaux.
            let (count, grown) = match (whole, burst) {
                (true, _) => (10, 46.0),
                (_, true) => (6, 27.0),
                _ => (3, 16.0),
            };
            {
                self.puff(at, [0.0, 0.0, 25.0], [6.0, grown], color, if burst { 0.62 } else { 0.45 }, 0.8, roll(seed, 2));
                for n in 0..count {
                    let rank = 100 + n * 8;
                    let fast = 90.0 + 260.0 * roll(seed, rank + 3);
                    let out = cone(way, if burst { 1.6 } else { 0.7 }, seed, rank);
                    let size = grown * (0.3 + 0.4 * roll(seed, rank + 4));
                    let life = 0.4 + 0.45 * roll(seed, rank + 5);
                    self.puff(at, out.map(|v| v * fast), [2.0, size], color, 0.42, life, roll(seed, rank + 6));
                }
            }
            let drops = if whole { 120 } else if burst { 80 } else { 42 };
            self.spray(at, way, [0.0; 3], drops, if burst { 1.5 } else { 0.65 }, [60.0, 430.0], 0.30, flesh, seed ^ 0x5A5A);
            for side in 0..if burst { 1 } else { 2 } {
                if !whole {
                    self.gore.jets.push(Jet { reference, kind, side, flesh, age: 0.0, owed: 0.0, was: None, seed: seed ^ (side as u32 + 1) });
                    self.gore.pools.push((POOL + side as f32 * 0.6, reference, kind, side, flesh));
                }
            }
        }
        self.scatter_bits(tear, seed);

        let named = |name: &str| self.scene.contents.forms_by_name.get(name).copied().unwrap_or(0);
        let sound = match (flesh, burst) {
            (Flesh::Machine, _) => 0,
            (_, true) => named("fxflinderbodybloodspout"),
            (_, false) => named("fxmeleehandfleshtear"),
        };
        self.sound_at(sound, at);
    }

    /// Jette les morceaux que le plugin donne à ce membre.
    fn scatter_bits(&mut self, tear: Tear, seed: u32) {
        let contents = self.scene.contents.clone();
        let Some(part) = parts_of(&self.scene, tear.reference).iter().find(|part| part.kind == tear.kind).cloned() else { return };
        let (list, count) = if tear.burst { part.gore.burst_bits } else { part.gore.severed_bits };
        let mut paths: Vec<String> = Vec::new();
        if tear.burst && !part.gore.inside.is_empty() {
            paths.push(part.gore.inside.clone());
        }
        if let Some(bits) = contents.debris.get(&list) {
            // Chacun à sa chance, qui ne somment pas à cent.
            let total: f32 = bits.iter().map(|(chance, _)| f32::from(*chance)).sum();
            for n in 0..count {
                let mut left = roll(seed, 500 + n) * total;
                let drawn = bits.iter().find(|(chance, _)| {
                    left -= f32::from(*chance);
                    left <= 0.0
                });
                paths.extend(drawn.map(|(_, path)| path.clone()));
            }
        }
        let models: Vec<Arc<NifModel>> = paths.iter().filter_map(|path| self.broken_model(path)).collect();
        if models.is_empty() {
            return;
        }
        let placed: Vec<(&NifModel, [[f32; 4]; 4])> = models
            .iter()
            .enumerate()
            .map(|(n, model)| {
                let n = n as u32;
                let (sin, cos) = (roll(seed, 700 + n) * TAU).sin_cos();
                let off = |k: u32| (roll(seed, 720 + n * 3 + k) - 0.5) * 9.0;
                let spot = [at_plus(tear, 0) + off(0), at_plus(tear, 1) + off(1), at_plus(tear, 2) + off(2)];
                (&**model, [[cos, sin, 0.0, 0.0], [-sin, cos, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [spot[0], spot[1], spot[2], 1.0]])
            })
            .collect();
        let (Some(vfs), Some(renderer)) = (self.vfs.clone(), self.renderer.as_mut()) else { return };
        let push = tear.way.map(|v| v * 150.0);
        self.scene.wreckage().0.scatter(renderer, &vfs, &contents, &placed, tear.at, push);
    }
}

/// Un peu en avant du moignon, pour que rien ne naisse dans le corps.
fn at_plus(tear: Tear, axis: usize) -> f32 {
    tear.at[axis] + tear.way[axis] * 6.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cone_stays_around_its_axis() {
        for way in [[0.0, 0.0, 1.0], [1.0, 0.0, 0.0], unit([0.3, -0.8, 0.2])] {
            for n in 0..200 {
                let out = cone(way, 0.5, 42, n * 3);
                let cos: f32 = (0..3).map(|k| out[k] * way[k]).sum();
                assert!(cos > 0.88 && (out.iter().map(|v| v * v).sum::<f32>() - 1.0).abs() < 1e-3, "{way:?} {out:?}");
            }
        }
    }

    #[test]
    fn a_robot_does_not_bleed() {
        assert_eq!(Flesh::of(crate::formats::esm::impact::FLESH), Flesh::Blood);
        assert_eq!(Flesh::of(9), Flesh::Machine);
        assert_eq!(Flesh::of(10), Flesh::Ichor);
    }

    #[test]
    fn a_corpse_can_be_removed_by_the_scene_or_by_a_script() {
        let mut app = App::new(crate::Options::default());
        let who = 0x1234;
        assert!(app.corpse_visible(who));
        app.hidden.insert(who);
        assert!(!app.corpse_visible(who));
        app.hidden.remove(&who);
        assert!(app.corpse_visible(who));
        app.scene.machine.register_object(who, false);
        assert!(!app.corpse_visible(who));
    }
}
