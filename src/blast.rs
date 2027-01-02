//! Ce qui explose : les explosions que les scripts posent (`PlaceAtMe`), les grenades, les mines et les
//! roquettes.
//!
//! Le souffle décroît en ligne droite du centre au bord, et s'arrête aux murs sauf si le record dit le
//! contraire. Il blesse, pousse les corps et les objets libres, brise le verre, et fait partir les
//! autres charges qu'il touche.

use crate::arms::Struck;
use crate::formats::esm::explosion::Charge;
use crate::formats::esm::Standing;
use crate::game::physics::Stuff;
use crate::hostiles::raise;
use crate::render::effects::Effect;
use crate::render::windows::Seam;
use crate::{App, Mode};

type V3 = [f32; 3];

/// La taille d'un homme : le souffle le prend par le point de son corps le plus proche.
const TALL: f32 = 110.0;
/// Entre le bip d'une mine et son explosion.
const WARNING: f32 = 0.7;
/// Une mine posée s'arme : sans ce délai, elle sauterait sous qui vient de la poser.
const ARMING: f32 = 1.5;
/// Au plus tant d'objets de verre brisés par un souffle : chacun prend un emplacement de débris.
const SHATTERED: usize = 6;
/// Ce que pousse un point de force d'explosion, dans l'unité de `corpses` : la grenade (force 100 à 400)
/// envoie un corps à deux ou trois mètres.
const PUSH: f32 = 81.0 * 1.6;
/// Vitesse la plus grande qu'un souffle donne à un objet libre.
const FLUNG: f32 = 620.0;
/// Entre deux bouffées de la traînée d'une roquette.
const TRAIL: f32 = 0.025;

/// Un projectile explosif en route, ou qui attend.
#[derive(Debug, Clone)]
pub(crate) struct Live {
    charge: Charge,
    by: u32,
    weapon: u32,
    place: u32,
    /// Son corps parmi les débris du lieu, s'il rebondit.
    body: Option<std::sync::Arc<u32>>,
    from: V3,
    at: V3,
    age: f32,
    /// Le moment de son choc, pour ce qui file droit.
    lands: f32,
    /// Le temps qui lui reste une fois réveillée.
    left: Option<f32>,
    /// Celui que la roquette frappe de plein fouet.
    struck: u32,
    puff: f32,
    /// La fin de sa course, de l'autre côté d'une porte ouverte.
    then: Option<Box<Live>>,
}

fn sub(a: V3, b: V3) -> V3 {
    std::array::from_fn(|k| a[k] - b[k])
}

fn length(v: V3) -> f32 {
    v.iter().map(|x| x * x).sum::<f32>().sqrt()
}

/// Le point du corps debout en `feet` le plus proche de `at`.
fn nearest(feet: V3, at: V3) -> V3 {
    [feet[0], feet[1], at[2].clamp(feet[2] + 10.0, feet[2] + TALL)]
}

/// La part du souffle qui arrive à cette distance.
fn share(distance: f32, radius: f32) -> f32 {
    if radius <= 0.0 { 0.0 } else { (1.0 - distance / radius).clamp(0.0, 1.0) }
}

/// La vitesse qui mène de `from` à `to` sous cette pesanteur, à `speed` près.
fn lob(from: V3, to: V3, speed: f32, gravity: f32) -> V3 {
    let way = sub(to, from);
    let time = (length([way[0], way[1], 0.0]) / speed.max(1.0)).max(0.35);
    [way[0] / time, way[1] / time, way[2] / time + 0.5 * gravity * time]
}

impl App {
    /// Une explosion que quelqu'un, ou personne, a provoquée. `struck` a pris le projectile lui-même.
    pub(crate) fn detonate(&mut self, explosion: u32, at: V3, by: u32, weapon: u32, struck: u32) {
        let data = self.scene.contents.clone();
        let Some(blast) = data.explosions.get(&explosion) else { return };
        println!("[Explosion] {explosion:08X} en {at:.0?} : {} points, rayon {}.", blast.damage, blast.radius);
        let burst = self.felt(at);
        if let Some(renderer) = self.renderer.as_mut() {
            renderer.explode(burst, blast.radius, blast.look);
        }
        for sound in blast.sounds {
            self.sound_at(sound, at);
        }
        let eye = raise(self.player.feet);
        let seen = share(length(sub(eye, at)), blast.image_radius);
        if blast.image != 0 && seen > 0.0 {
            self.scene.machine.show_effect(blast.image, seen);
        }
        if by == self.scene.machine.player_form() {
            self.make_noise(0);
        }

        // Un peu au-dessus du sol : partie d'une mine à plat, la vue buterait sur le moindre relief.
        let heart = [at[0], at[1], at[2] + 14.0];
        let player = self.scene.machine.player_form();
        let all = self.residents().into_iter().map(|who| (who, false)).chain(self.across().into_iter().map(|who| (who, true)));
        for ((form, feet), across) in all.collect::<Vec<_>>() {
            let point = nearest(feet, heart);
            let strength = share(length(sub(point, heart)), blast.radius);
            // Le rayon ne vaut que pour le souffle. Certains projectiles infligent
            // tous leurs dégâts au choc, avec une explosion seulement visuelle.
            let direct = form == struck && weapon != 0 && !across && {
                let sag = self.scene.cast_seen().map_or(0.0, |cast| cast.sag(form));
                crate::arms::still_hit([feet[0], feet[1], feet[2] - sag], at)
            };
            if (!direct && strength <= 0.0) || !across && !self.corpse_visible(form)
                || (across || !blast.through) && !self.sees_past(heart, raise(feet), across) && !self.sees_past(heart, point, across)
            {
                continue;
            }
            let way = [feet[0] - heart[0], feet[1] - heart[1], (point[2] - heart[2]).max(20.0) + 25.0];
            let far = length(way).max(1.0);
            let force = blast.force * strength * PUSH;
            let push = way.map(|v| v / far * force);
            let impact = if direct && self.scene.machine.can_target(form) {
                if by == player {
                    self.scene.machine.hit(form, by, weapon)
                } else {
                    let damage = data.weapons.get(&weapon).map_or(0.0, |w| w.damage);
                    self.scene.machine.strike(form, by, weapon, damage)
                }
            } else {
                0.0
            };
            // Une seule décision, sur le coup fatal. Ne pas envoyer un deuxième OnHit
            // si le projectile a tué la cible avant l'arrivée du souffle.
            if impact > 0.0 && self.scene.machine.is_dead(form) {
                self.blow_apart(form, at, weapon);
            } else if strength > 0.0 && blast.damage > 0.0 && self.scene.machine.can_target(form)
                && self.scene.machine.strike(form, by, weapon, blast.damage * strength) > 0.0
                && self.scene.machine.is_dead(form) && !across
            {
                self.blow_apart(form, point, weapon);
            }
            if strength <= 0.0 {
                continue;
            }
            if let Some((cast, seam)) = self.cast_by(form) {
                let (point, push, way) = match seam {
                    Some(seam) => (seam.carry(point), seam.outward(push), seam.outward(way)),
                    None => (point, push, way),
                };
                cast.shove(form, point, push);
                cast.jolt(form, point, way.map(|v| v / far), (blast.damage * strength / crate::corpses::JOLTING).min(2.0));
            }
        }
        self.blast_player(blast.damage, blast.force, blast.radius, blast.through, heart);
        if let Some(fallout) = blast.fallout {
            self.scene.machine.irradiate(burst, fallout);
        }
        self.blast_objects(blast.force, blast.radius, heart);
        if blast.damage > 0.0 {
            self.blast_wrecks(blast.damage, heart, blast.through, &|far| share(far, blast.radius));
        }
        // Ce qui attendait à côté part aussi, l'un après l'autre.
        if blast.damage > 0.0 {
            let here = self.scene.here;
            for live in self.charges.iter_mut().filter(|c| c.body.is_some() && c.place == here && c.left.is_none()) {
                let far = length(sub(live.at, at));
                if far < blast.radius * 0.6 {
                    live.left = Some(0.08 + far / 4_000.0);
                }
            }
        }
    }

    /// Ce qu'un souffle arrache à qui il vient de tuer : la partie du corps la plus proche, au hasard du
    /// plugin.
    fn blow_apart(&mut self, who: u32, point: V3, weapon: u32) {
        let data = self.scene.contents.clone();
        let body = data.resolved_actor(self.scene.machine.base_of(who)).map(|actor| actor.body_data);
        let Some(parts) = body.and_then(|body| data.body_parts.get(&body)) else { return };
        let mut best: Option<(f32, String)> = None;
        if let Some(cast) = self.scene.cast_here() {
            cast.visit_bones(point, |form, position| {
                for part in parts.iter().filter(|_| form == who) {
                    let Some(at) = position(&part.bone) else { continue };
                    let far = length(sub(at, point));
                    if best.as_ref().is_none_or(|(near, _)| far < *near) {
                        best = Some((far, part.bone.clone()));
                    }
                }
            });
        }
        if let Some(part) = best.and_then(|(_, bone)| parts.iter().find(|part| part.bone == bone)) {
            self.maim(who, part, weapon);
        }
    }

    fn blast_player(&mut self, damage: f32, force: f32, radius: f32, through: bool, heart: V3) {
        if self.player.mode != Mode::FirstPerson || self.character.health <= 0.0 {
            return;
        }
        let feet = self.player.feet;
        let point = nearest(feet, heart);
        let strength = share(length(sub(point, heart)), radius);
        let across = self.player_across();
        if strength <= 0.0 || damage <= 0.0 || (across || !through) && !self.sees_past(heart, raise(feet), across) {
            return;
        }
        let (heart, feet, point) = (self.felt(heart), self.felt(feet), self.felt(point));
        let way = sub(raise(feet), heart);
        let far = length(way).max(1.0);
        let push = way.map(|v| v / far * force * strength * PUSH);
        self.avatar.shove(point, push);
        let mut lost = self.scene.machine.through_player_armor(damage * strength);
        self.scene.machine.wear_armor((damage * strength - lost).max(0.0));
        if self.playback.is_some() {
            lost *= self.scene.contents.setting("fVATSPlayerDamageMult", 0.75);
        }
        self.avatar.poise.jolt(point, way.map(|v| v / far), lost / crate::corpses::JOLTING);
        self.hud_events.hit(heart, feet);
        self.character.health = (self.character.health - lost).max(0.0);
        println!("[Explosion] Vous perdez {lost:.1} PV, il vous en reste {}.", self.character.health);
        self.scene.machine.sync_health(self.character.level, self.character.health, self.character.max_health);
    }

    /// Les objets libres s'envolent, et le verre casse.
    fn blast_objects(&mut self, force: f32, radius: f32, heart: V3) {
        if force <= 0.0 {
            return;
        }
        let near: Vec<(u32, V3, f32)> = {
            let physics = self.scene.loose();
            (0..physics.body_count() as u32)
                .filter(|&body| !physics.is_retired(body))
                .map(|body| (body, physics.bounding_sphere(body).0))
                .map(|(body, centre)| (body, centre, share(length(sub(centre, heart)), radius)))
                .filter(|&(_, _, strength)| strength > 0.0)
                .collect()
        };
        let mut broken = 0;
        for (body, centre, strength) in near {
            if !self.in_sight(heart, centre) {
                continue;
            }
            let way = sub(centre, heart);
            let far = length(way).max(1.0);
            let way = way.map(|v| v / far);
            if broken < SHATTERED && self.scene.loose().stuff(body).is_some_and(Stuff::brittle) {
                broken += 1;
                self.knock(&Struck::Loose(body, far), centre, way, 0);
                continue;
            }
            let physics = self.scene.loose_mut();
            let mass = physics.mass(body);
            // Une caisse part moins vite qu'une boîte de conserve.
            let speed = (force * strength * 14.0 / mass.max(1.0).sqrt()).min(FLUNG);
            let push = [way[0] * speed * mass, way[1] * speed * mass, (way[2].max(0.0) + 0.45) * speed * mass];
            let under = [centre[0] - way[0] * 2.0, centre[1] - way[1] * 2.0, centre[2] - 2.0];
            physics.impulse(body, under, push);
        }
    }

    /// Lance une grenade, pose une mine, ou envoie une roquette vers `goal`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn launch(&mut self, projectile: u32, weapon: u32, by: u32, from: V3, velocity: V3, goal: V3, struck: u32) -> bool {
        let data = self.scene.contents.clone();
        let Some(charge) = data.charges.get(&projectile) else { return false };
        let mut live = Live {
            charge: charge.clone(), by, weapon, place: self.scene.here, body: None, from, at: goal, age: 0.0,
            lands: length(sub(goal, from)) / charge.speed.max(1.0), left: None, struck, puff: 0.0, then: None,
        };
        if charge.lobbed {
            live.at = from;
            let Some(model) = self.broken_model(&charge.model) else { return false };
            let (Some(vfs), Some(renderer)) = (self.vfs.clone(), self.renderer.as_mut()) else { return false };
            live.body = self.scene.wreckage().0.toss(renderer, &vfs, &data, &model, from, velocity, charge.proximity > 1.0);
            if live.body.is_none() {
                return false;
            }
        }
        if let Some((sill, cell, seam)) = self.sill_between(from, goal).filter(|_| !charge.lobbed) {
            // Elle passe la porte ouverte : une course jusqu'au seuil, une autre de là au but.
            let speed = charge.speed.max(1.0);
            live.lands = length(sub(sill, from)) / speed;
            let rest = Live {
                place: cell, from: seam.carry(sill), at: seam.carry(goal), lands: length(sub(goal, sill)) / speed, ..live.clone()
            };
            (live.at, live.then) = (sill, Some(Box::new(rest)));
        }
        self.charges.push(live);
        true
    }

    /// Où ce trajet passe la porte ouverte, et le lieu où il continue.
    fn sill_between(&self, from: V3, goal: V3) -> Option<(V3, u32, Seam)> {
        let crossing = self.crossing()?;
        let far = length(sub(goal, from));
        let way = sub(goal, from).map(|v| v / far.max(1e-3));
        let reach = crossing.door.pierced(from, way).filter(|&reach| reach < far)?;
        Some((std::array::from_fn(|k| from[k] + way[k] * reach), crossing.cell, crossing.onward))
    }

    /// Une grenade passe la porte ouverte : le même jet reprend de l'autre côté.
    fn hand_over(&mut self, live: &mut Live, before: V3) {
        let Some((cell, seam)) = self.crossing().filter(|c| c.door.crossed(before, live.at)).map(|c| (c.cell, c.onward)) else { return };
        let data = self.scene.contents.clone();
        let Some(model) = self.broken_model(&live.charge.model) else { return };
        let (Some(vfs), Some(renderer), Some(body)) = (self.vfs.clone(), self.renderer.as_mut(), live.body.clone()) else { return };
        let Some(velocity) = self.scene.wreckage().0.velocity(&body) else { return };
        let (here, at) = (self.scene.here, seam.carry(live.at));
        self.scene.here = cell;
        let next = self.scene.wreckage().0.toss(renderer, &vfs, &data, &model, at, seam.outward(velocity), live.charge.proximity > 1.0);
        self.scene.here = here;
        // Plus de place là-bas : elle rebondit où elle est.
        if let Some(next) = next {
            self.scene.wreckage().0.vanish(renderer, &body);
            (live.body, live.at, live.place) = (Some(next), at, cell);
            println!("[Explosion] La charge passe la porte.");
        }
    }

    /// Le détonateur : tout ce que `who` a posé et qui l'attendait part.
    pub(crate) fn set_off(&mut self, who: u32) {
        let mut delay = 0.0;
        for live in self.charges.iter_mut().filter(|c| c.by == who && c.charge.remote && c.left.is_none()) {
            live.left = Some(delay);
            delay += 0.12;
        }
    }

    /// `PlaceAtMe` d'un projectile : une mine sur le sol, une grenade dégoupillée.
    pub(crate) fn lay(&mut self, projectile: u32, at: V3) {
        self.launch(projectile, 0, 0, [at[0], at[1], at[2] + 6.0], [0.0; 3], at, 0);
    }

    /// La grenade d'un habitant part vers `aim`, ou sa roquette. `false` s'il n'en a pas.
    pub(crate) fn launch_at(&mut self, by: u32, weapon: u32, from: V3, aim: V3, struck: u32) -> bool {
        let data = &self.scene.contents;
        let Some(arm) = data.weapons.get(&weapon) else { return false };
        let projectile = arm.projectile;
        let Some(charge) = data.charges.get(&projectile) else { return false };
        let velocity = lob(from, aim, charge.speed, self.scene.loose().gravity().abs() * charge.gravity);
        self.launch(projectile, weapon, by, from, velocity, aim, struck)
    }

    /// Les charges en vol ou en attente.
    pub(crate) fn tick_charges(&mut self, dt: f32) {
        // Ce qui vole dans un lieu qu'on ne voit plus n'y arrive pas.
        let seen = [Some(self.scene.here), self.crossing().map(|crossing| crossing.cell)];
        self.charges.retain(|live| seen.contains(&Some(live.place)));
        if self.charges.is_empty() {
            return;
        }
        // Chacune une fois : celle qui change de lieu reprendra à l'image suivante.
        let (mine, theirs) = std::mem::take(&mut self.charges).into_iter().partition(|live| live.place == self.scene.here);
        self.fly(mine, dt);
        self.on_far_side(|app| app.fly(theirs, dt));
    }

    /// Fait avancer ces charges, toutes dans le lieu dont on s'occupe.
    fn fly(&mut self, mut going: Vec<Live>, dt: f32) {
        let here = self.scene.here;
        let residents = self.residents();
        let feet = self.player.feet;
        let exposed = self.player.mode == Mode::FirstPerson;
        let player = self.scene.machine.player_form();
        let mut gone = Vec::new();
        let mut moved = Vec::new();
        going.retain_mut(|live| {
            live.age += dt;
            let Some(body) = live.body.as_ref() else {
                // Une roquette : sa flamme avance, puis elle touche.
                live.puff -= dt;
                if live.puff <= 0.0 && live.age < live.lands && live.charge.speed < 8_000.0 {
                    live.puff = TRAIL;
                    let t = live.age / live.lands.max(1e-3);
                    let at = std::array::from_fn(|k| live.from[k] + (live.at[k] - live.from[k]) * t);
                    let (at, back) = (self.felt(at), self.felt_way(sub(live.from, live.at)));
                    if let Some(renderer) = self.renderer.as_mut() {
                        renderer.emit(Effect::Muzzle, at, back);
                    }
                }
                if live.age >= live.lands {
                    match live.then.take() {
                        Some(rest) => moved.push(*rest),
                        None => gone.push(live.clone()),
                    }
                    return false;
                }
                return true;
            };
            let before = live.at;
            match self.scene.wreckage().0.whereabouts(body) {
                Some(at) => live.at = at,
                // Balayée avec les plus vieux débris.
                None => return false,
            }
            self.hand_over(live, before);
            if live.place != here {
                return true;
            }
            if let Some(left) = live.left.as_mut() {
                *left -= dt;
                if *left <= 0.0 {
                    gone.push(live.clone());
                    return false;
                }
                return true;
            }
            if live.charge.remote {
                return true;
            }
            if live.charge.proximity <= 1.0 {
                if live.age >= live.charge.fuse.max(0.1) {
                    gone.push(live.clone());
                    return false;
                }
                return true;
            }
            let reach = live.charge.proximity;
            let machine = &self.scene.machine;
            let close = |who: V3| length(sub(nearest(who, live.at), live.at)) < reach;
            // La mine de quelqu'un épargne les siens ; celle d'un script, personne.
            let stepped = live.age > ARMING
                && (exposed && live.by != player && close(feet)
                    || residents.iter().any(|&(who, at)| {
                        close(at) && who != live.by && machine.can_target(who)
                            && (live.by != player || machine.hostile_to_player(who))
                    }));
            if stepped {
                live.left = Some(WARNING);
                self.sound_at(live.charge.warning, live.at);
            }
            true
        });
        going.extend(moved);
        self.charges.append(&mut going);
        for live in gone {
            if let (Some(body), Some(renderer)) = (live.body, self.renderer.as_mut()) {
                self.scene.wreckage().0.vanish(renderer, &body);
            }
            self.detonate(live.charge.explosion, live.at, live.by, live.weapon, live.struck);
            self.apply_script_effects();
        }
    }

    /// `PlaceAtMe` d'une explosion ou d'un projectile, s'il a lieu ici : ailleurs, personne n'est là pour
    /// le voir ni en souffrir.
    pub(crate) fn blast_from_script(&mut self, base: u32, at: Standing) {
        if at.place != self.scene.here {
            return;
        }
        match self.scene.contents.explosions.contains_key(&base) {
            true => self.detonate(base, at.position, 0, 0, 0),
            false => self.lay(base, at.position),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_projectile_cannot_finish_its_flight_in_another_game() {
        use crate::formats::esm::{EsmContents, explosion::Explosion};
        let mut data = EsmContents::default();
        data.charges.insert(1, Charge { explosion: 2, speed: 100., ..Default::default() });
        data.explosions.insert(2, Explosion { damage: 20., radius: 100., through: true, ..Default::default() });
        let mut app = App::new(crate::Options::default());
        app.scene.machine = crate::game::script::Machine::load(&data);
        app.scene.contents = std::sync::Arc::new(data);
        app.player.mode = Mode::FirstPerson;
        app.player.feet = [0.; 3];
        app.character.health = 100.;
        app.character.max_health = 100.;
        let fire = |app: &mut App| app.launch(1, 0, 0, [100., 0., 0.], [0.; 3], [0.; 3], 0);

        assert!(fire(&mut app));
        app.tick_charges(0.25);
        assert_eq!(app.charges.len(), 1);
        app.begin_restore();
        app.tick_charges(1.);
        assert_eq!(app.character.health, 100., "le tir d'avant le chargement a porté");
        assert!(fire(&mut app));
        app.tick_charges(1.);
        assert!(app.character.health < 100., "le nouveau tir doit encore toucher");
    }

    #[test]
    fn a_blast_fades_from_its_heart_to_its_edge() {
        assert_eq!(share(0.0, 400.0), 1.0);
        assert_eq!(share(200.0, 400.0), 0.5);
        assert_eq!(share(401.0, 400.0), 0.0);
        assert_eq!(share(0.0, 0.0), 0.0);
        // Une mine sous les pieds prend le corps par les pieds, un tir au torse par le torse.
        assert_eq!(nearest([0.0, 0.0, 100.0], [30.0, 0.0, 100.0]), [0.0, 0.0, 110.0]);
        assert_eq!(nearest([0.0, 0.0, 100.0], [30.0, 0.0, 160.0]), [0.0, 0.0, 160.0]);
    }

    #[test]
    fn a_lobbed_grenade_lands_where_it_was_aimed() {
        let (from, to, g) = ([0.0, 0.0, 60.0], [900.0, 300.0, 0.0], 686.0);
        let v = lob(from, to, 1_200.0, g);
        let time = 900.0f32.hypot(300.0) / 1_200.0;
        for k in 0..3 {
            let end = from[k] + v[k] * time - if k == 2 { 0.5 * g * time * time } else { 0.0 };
            assert!((end - to[k]).abs() < 0.1, "{k} : {end}");
        }
    }
}
