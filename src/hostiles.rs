//! Les habitants qui se battent : repérer le joueur, le poursuivre, le frapper.
//!
//! La machine de script sait qui se bat contre qui ([`Machine::fighters`]) : un habitant touché
//! riposte, un script lance `StartCombat`, une créature agressive voit le joueur. Ce module fait
//! le reste, image après image, avec ce que seul le moteur connaît : où sont les gens, ce qu'ils
//! voient et à quelle distance ils frappent.
//!
//! **Un coup se tire comme un tir du joueur, en plus simple.** Un habitant à portée, qui voit sa
//! cible et lui fait face, frappe à la cadence de son arme. Le coup porte ou non selon la
//! distance ; ses dégâts sont ceux de l'arme, ou ceux de la créature (`DATA`+8 d'un `CREA` :
//! 5 pour le gecko du tutoriel de Sunny Smiles). Le joueur les encaisse dans sa fiche ; un
//! habitant, par la machine, qui fait partir ses blocs `OnHit` comme pour une balle du joueur.
//!
//! **On voit venir le coup.** L'habitant sort d'abord son arme, puis joue le geste du jeu pour
//! elle. Une balle part avec le geste ; un coup de près ne porte qu'à l'instant que la séquence
//! marque `Hit` — un tiers de seconde après le début d'une morsure de gecko —, et seulement si la
//! cible est encore à portée : reculer à temps l'esquive.
//!
//! [`Machine::fighters`]: crate::game::script::exec::Machine::fighters

use crate::App;
use crate::formats::esm::{EsmContents, Standing, impact::FLESH, combat_style::{self, Allowed, CombatStyle}, vats::{HUMANOID, Part}};
use crate::flight::Nerve;
use crate::game::animator::Stance;
use crate::game::player::Mode;
use crate::game::script::Change;
use crate::tactics::Reach;
use std::collections::{HashMap, HashSet};

/// Jusqu'où une créature agressive repère le joueur, si rien ne s'interpose.
const SIGHT: f32 = 2_000.0;
/// Le repérage ne se refait que deux fois par seconde : il lance un rayon par habitant.
const LOOK_EVERY: f32 = 0.5;
/// Un habitant voit devant lui et sur les côtés : 95° de part et d'autre de son regard, l'ouverture
/// que documente le wiki du GECK pour `GetLineOfSight`.
const FIELD: f32 = 95.0;
/// Dans son dos, il n'entend venir que de près.
const HEARING: f32 = 250.0;
/// La portée d'un appel à l'aide lancé par un script (`SendAssaultAlarm`).
const ALARM: f32 = 1_900.0;
/// Sous cette part de sa santé, un tireur pense à se couvrir même l'arme pleine.
const SHAKEN: f32 = 0.5;
/// Sans se voir, on s'entend crier d'une pièce à l'autre.
const NEXT_ROOM: f32 = 600.0;
/// Le temps de comprendre ce qui arrive avant d'appeler, en secondes.
const STARTLED: f32 = 0.5;
/// Le propriétaire qui réclame son bien s'arrête à cette distance du voleur…
const CLAIM: f32 = 130.0;
/// …et cesse de réclamer s'il s'éloigne autant : c'est une fuite.
const FLIGHT: f32 = 1_200.0;
/// Au-delà, l'habitant renonce : sa cible lui a échappé.
const GIVE_UP: f32 = 6_000.0;
/// L'allonge d'une morsure ou d'un coup de poing, depuis les pieds de l'attaquant.
const REACH: f32 = 140.0;
/// Celle d'une arme blanche.
const MELEE_REACH: f32 = 170.0;
/// Portée d'une arme à feu dont le record ne dit rien.
const DEFAULT_RANGE: f32 = 3_000.0;
/// Les habitants tirent moins vite que leur arme ne le permet : ils visent.
const AIMING: f32 = 0.8;
/// Entre deux morsures ou deux coups de poing.
const MELEE_INTERVAL: f32 = 1.5;
/// Et avant le premier coup, pour qui arrive en courant.
const SETTLED: f32 = 0.35;
/// De combien l'allonge d'un coup déjà lancé dépasse celle qui l'a décidé : la cible doit vraiment
/// reculer pour l'esquiver.
const LUNGE: f32 = 1.25;
/// Dégâts d'un poing nu.
const FIST: f32 = 2.0;
/// L'écart de hauteur au-delà duquel une cible est hors d'atteinte, même juste au-dessus.
const CLIMB: f32 = 250.0;
/// D'où un habitant regarde, au-dessus de ses pieds : entre l'œil d'un homme et celui d'un gecko.
const EYE: f32 = 64.0;

/// Ce qu'un habitant a pour se battre, lu une fois dans ses records.
#[derive(Debug, Clone, PartialEq)]
struct Attack {
    /// L'arme, ou 0 pour les crocs et les poings.
    weapon: u32,
    damage: f32,
    projectiles: u32,
    reach: f32,
    /// En deçà, l'arme veut du champ.
    near: f32,
    style: CombatStyle,
    interval: f32,
    sound: u32,
    ranged: bool,
    /// Le coup fait un éclair au canon. Le crachat d'un gecko ou d'un centaure, que le jeu compte
    /// aussi parmi les armes à distance incorporées, n'en fait pas.
    flash: bool,
    name: String,
}

/// Ce que le moteur retient des combats en cours.
#[derive(Debug, Default)]
pub(crate) struct Hostiles {
    attacks: HashMap<u32, Attack>,
    /// Temps avant le prochain coup de chacun.
    cooldowns: HashMap<u32, f32>,
    /// Ceux qui poursuivent leur cible.
    chasing: HashSet<u32>,
    /// Ceux qui ont l'arme sortie.
    drawn: HashSet<u32>,
    /// Les coups lancés qui n'ont pas encore porté.
    blows: Vec<Blow>,
    /// Le tour de ceux dont on regarde l'arme : voir [`App::sling_weapons`].
    turn: usize,
    /// Temps avant le prochain repérage.
    look: f32,
    /// Ceux qui viennent réclamer leur bien, tant qu'ils marchent.
    claiming: HashSet<u32>,
    /// Ceux qu'un coup vient d'arrêter.
    pub(crate) flinches: crate::flinch::Flinches,
    /// Ce qu'ils font entre deux coups.
    pub(crate) tactics: crate::tactics::Tactics,
    pub(crate) magazines: crate::magazines::Magazines,
    pub(crate) flights: crate::flight::Flights,
    pub(crate) guards: crate::sparring::Guards,
    /// Depuis combien de temps chacun se bat sans avoir appelé à l'aide ; l'infini une fois que c'est fait.
    calls: HashMap<u32, f32>,
    /// La cible de celui dont c'est le tour est de l'autre côté de la porte ouverte.
    pub(crate) across: bool,
    /// On se bat de l'autre côté de la porte ouverte.
    pub(crate) fought_beyond: bool,
    /// Ceux qui sont à la porte ouverte, et où ils en ressortent.
    pub(crate) leaving: Vec<(u32, Standing)>,
}

/// Un coup de près en route vers sa cible.
#[derive(Debug, Clone, Copy)]
struct Blow {
    actor: u32,
    target: u32,
    /// Temps avant qu'il porte.
    left: f32,
    /// Ce qu'un coup puissant ajoute.
    force: f32,
}

impl Hostiles {
    /// Ce que cet habitant a pour se battre ; `holds` dit si son corps sait tenir telle arme.
    fn attack(
        &mut self, contents: &EsmContents, reference: u32, change: Option<&Change>, manner: Option<u32>, holds: impl Fn(Stance) -> bool,
    ) -> &Attack {
        let dry = &self.magazines.dry;
        let has_ammo = |weapon| !dry.contains(&(reference, weapon));
        self.attacks.entry(reference).or_insert_with(|| attack_of(contents, reference, change, manner, holds, has_ammo))
    }

    /// Quelqu'un lui porte un coup de près.
    pub(crate) fn struck_at(&self, actor: u32) -> bool {
        self.blows.iter().any(|blow| blow.target == actor)
    }

    /// Il n'a plus les mêmes armes : il choisira de nouveau.
    pub(crate) fn rearm(&mut self, reference: u32) {
        self.attacks.remove(&reference);
        self.drawn.remove(&reference);
    }
}

impl App {
    /// La portée d'activation est trop courte pour les armes à distance.
    /// Ne lancer le rayon d'occlusion que pour un adversaire sous le viseur.
    pub(crate) fn aim_hostile(&mut self, eye: [f32; 3], forward: [f32; 3], residents: &[(u32, [f32; 3])]) {
        let machine = &self.scene.machine;
        let mut nearest = GIVE_UP;
        let mut target = None;
        let mut markers = crate::game::hud::Landmarks::default();
        let origin = if self.player.mode == Mode::God { eye } else { self.player.feet };
        let bearing = |p: [f32; 3]| (p[0] - origin[0]).atan2(p[1] - origin[1]).to_degrees();
        let beyond = self.across();
        for (&(actor, feet), across) in residents.iter().map(|who| (who, false)).chain(beyond.iter().map(|who| (who, true))) {
            // La position d'abord : elle écarte presque tout le Mojave, alors que l'hostilité se lit
            // dans les factions des deux camps. À l'envers, ce parcours coûtait dix millisecondes.
            let near = distance(eye, feet) < SIGHT;
            let offset = [feet[0] - eye[0], feet[1] - eye[1], feet[2] + EYE - eye[2]];
            let along = (0..3).map(|k| offset[k] * forward[k]).sum::<f32>();
            let at = std::array::from_fn(|k| eye[k] + forward[k] * along);
            let aimed = along > 0. && along < nearest && flat(at, feet) <= 24. && (at[2] - feet[2] - EYE).abs() <= EYE;
            if !near && !aimed || self.hidden.contains(&actor) || !machine.can_target(actor) { continue; }
            let attacking = machine.combat_target(actor) == Some(machine.player_form());
            if attacking && near {
                markers.hostile(bearing(feet));
            }
            if aimed && (attacking || machine.hostile_to_player(actor)) && self.sees_past(eye, at, across) {
                target = Some(actor);
                nearest = along;
            }
        }
        // Un objectif peut être un habitant mobile, une porte ou un objet.
        self.update_guide(residents);
        for mark in self.guide.goals.iter().filter_map(|goal| goal.mark) {
            markers.objective(bearing(mark));
        }
        self.hud_events.markers = markers;
        self.hud_events.aimed = target;
        if let Some(form) = target {
            self.hud_events.target = Some((form, 1.5));
        } else if self.hud_events.target.is_some_and(|(form, _)| !residents.iter().chain(&beyond).any(|r| r.0 == form)) {
            self.hud_events.target = None;
        }
    }

    pub(crate) fn hud_combat(&self, landmarks: &mut crate::game::hud::Landmarks) -> Option<crate::game::hud::Enemy> {
        landmarks.copy_targets(&self.hud_events.markers);
        let (form, left) = self.hud_events.target?;
        let machine = &self.scene.machine;
        if self.hidden.contains(&form) || !machine.can_target(form) { return None; }
        let name = machine.known_as(form)?;
        Some(crate::game::hud::Enemy {
            name: name.to_string(),
            health: machine.health_fraction(form),
            aimed: self.hud_events.aimed == Some(form),
            alpha: (left * 2.).min(1.),
        })
    }

    /// Le HUD et les scripts partagent le même relevé, sans déclencher de combat.
    pub(crate) fn refresh_watchers(&mut self) {
        self.measure_light();
        let watchers = self.onlookers().into_iter().collect();
        self.judge_alert(&watchers);
        self.scene.machine.set_watchers(watchers);
    }

    /// Les combats d'une image : qui repère le joueur, qui le poursuit, qui frappe.
    pub(crate) fn tick_hostiles(&mut self, dt: f32) {
        if !self.world_loaded || dt <= 0.0 {
            return;
        }
        let player = self.scene.machine.player_form();
        // En vol libre, le joueur n'est plus une cible : c'est un outil de mise au point.
        let exposed = self.player.mode == Mode::FirstPerson && self.character.health > 0.0;
        let chest = self.chest();
        let residents = self.residents();
        self.sling_weapons();

        self.hostiles.look -= dt;
        if exposed && self.hostiles.look <= 0.0 {
            self.hostiles.look = LOOK_EVERY;
            self.refresh_watchers();
            let sneaking = self.stealth.on;
            let beyond = self.across();
            for (&(reference, feet), across) in residents.iter().map(|who| (who, false)).chain(beyond.iter().map(|who| (who, true))) {
                let machine = &self.scene.machine;
                if self.hidden.contains(&reference)
                    || !machine.can_act(reference)
                    || machine.combat_target(reference).is_some()
                    || !machine.hostile_to_player(reference)
                    || distance(feet, chest) > SIGHT
                    || !self.sees_past(raise(feet), chest, across)
                    || sneaking && !machine.spots(reference, player)
                {
                    continue;
                }
                self.scene.machine.start_combat(reference, player);
            }
        }

        let landing = self.blows_due(dt);
        let mut still: HashSet<u32> = HashSet::new();
        self.tick_fights(&landing, exposed, &mut still, dt);
        let fighting = still.len();
        self.on_far_side(|app| app.tick_fights(&landing, exposed, &mut still, dt));
        self.hostiles.fought_beyond = still.len() > fighting;
        self.let_through();
        self.tick_claimants(&residents, chest, exposed, dt);
        self.forget_searches(&still);
        self.hostiles.magazines.forget(&still);
        self.hostiles.flights.forget(&still);
        self.drop_guards(&still);
        self.hostiles.calls.retain(|actor, _| still.contains(actor));
        let stopped = self.hostiles.tactics.forget(&still, dt);
        self.hostiles.chasing.extend(stopped);
        // Ceux qui ne se battent plus oublient leur poursuite et leur cadence.
        self.hostiles.cooldowns.retain(|actor, _| still.contains(actor));
        let gone: Vec<u32> = self.hostiles.chasing.iter().filter(|a| !still.contains(a)).copied().collect();
        for actor in gone {
            self.calm(actor);
        }
        // Et rangent leur arme, dès qu'ils sont là pour le faire.
        let idle: Vec<u32> = self.hostiles.drawn.iter().filter(|a| !still.contains(a)).copied().collect();
        for actor in idle {
            if self.cast_by(actor).is_some_and(|(cast, _)| cast.sheathe(actor)) {
                self.hostiles.drawn.remove(&actor);
                self.back_to_routine(actor);
            }
        }
        self.apply_script_effects();
    }

    /// Les combats du lieu dont on s'occupe : celui du joueur, puis celui que montre la porte ouverte.
    fn tick_fights(&mut self, landing: &[Blow], exposed: bool, still: &mut HashSet<u32>, dt: f32) {
        let player = self.scene.machine.player_form();
        let chest = self.chest();
        let residents = self.residents();
        let beyond = self.across();
        let (player_across, here) = (self.player_across(), self.scene.here);
        self.land_blows(landing, &residents, &beyond, chest, exposed);
        for (actor, target) in self.scene.machine.fighters() {
            // Pas ici : il se battra quand on le retrouvera.
            let Some(&(_, feet)) = residents.iter().find(|(r, _)| *r == actor).filter(|_| self.scene.machine.is_at(actor, here)) else {
                continue;
            };
            still.insert(actor);
            let sought = if target == player && exposed { self.seek(actor, dt) } else { Ok(None) };
            self.hostiles.across = match target == player {
                true => player_across,
                false => !residents.iter().any(|(r, _)| *r == target),
            };
            let aim = match target == player {
                true => exposed.then_some(chest).and_then(|chest| Some(sought.ok()?.unwrap_or(chest))),
                false => residents
                    .iter()
                    .chain(&beyond)
                    .find(|(r, _)| *r == target)
                    .filter(|_| self.scene.machine.can_act(target))
                    .map(|&(_, at)| [at[0], at[1], at[2] + EYE]),
            };
            let Some(aim) = aim.filter(|&aim| distance(feet, aim) <= GIVE_UP) else {
                self.scene.machine.stop_combat(actor);
                self.calm(actor);
                continue;
            };
            let attack = self.attack_by(actor);
            let foe = if target == player { chest } else { aim };
            if matches!(sought, Ok(None)) {
                self.call_allies(actor, target, feet, &residents, dt);
            }
            if matches!(sought, Ok(None)) || self.hostiles.flights.away(actor) {
                match self.nerve(actor, target, feet, foe, attack.style.personal, dt) {
                    Nerve::Holds => {}
                    Nerve::Runs => {
                        self.hostiles.chasing.insert(actor);
                        continue;
                    }
                    Nerve::Safe => {
                        self.scene.machine.stop_combat(actor);
                        self.calm(actor);
                        continue;
                    }
                }
            }
            let ready = self.draw(actor, attack.weapon);
            if !attack.ranged {
                self.keep_guard(actor, &attack.style, feet, dt);
            }
            let cooldown = self.hostiles.cooldowns.entry(actor).or_insert(attack.interval * 0.5);
            *cooldown = (*cooldown - dt).max(ready).max(self.hostiles.flinches.busy(actor)).max(self.hostiles.guards.busy(actor));
            // L'allonge se compte au sol : le torse visé est plus haut que les crocs d'un gecko,
            // et la distance en trois dimensions le ferait venir se coller aux jambes.
            // Au bout de sa portée, un tireur ne court pas après chaque pas de sa cible : il tire
            // encore un peu au-delà, et quand il se rapproche, il va jusqu'à la portée de son arme.
            let limit = match attack.ranged && !self.hostiles.chasing.contains(&actor) {
                true => attack.reach * self.scene.contents.setting("fCombatCurrentWeaponAbsoluteMaxRangeMult", 1.25),
                false => attack.reach,
            };
            let reach = flat(feet, aim) <= limit && (aim[2] - feet[2]).abs() <= CLIMB;
            let blind = matches!(sought, Ok(Some(_)));
            let busy = self.hostiles.magazines.loading(actor);
            if self.keep_cover(actor, feet, foe, busy, dt) {
                self.hostiles.chasing.insert(actor);
                self.tick_magazine(actor, attack.weapon, dt);
                continue;
            }
            if !blind && reach && self.sees_foe(raise(feet), aim) {
                if self.hostiles.chasing.remove(&actor)
                    && let Some(cast) = self.scene.cast_here()
                {
                    cast.hunt(actor, None);
                    // Le temps de finir sa foulée et d'épauler : on ne tire pas dans l'image où l'on s'arrête.
                    let wait = self.hostiles.cooldowns.entry(actor).or_default();
                    *wait = wait.max(SETTLED);
                }
                let span = attack.ranged.then_some(Reach { near: attack.near, far: attack.reach });
                let loaded = !attack.ranged || self.tick_magazine(actor, attack.weapon, dt);
                let wait = self.hostiles.cooldowns[&actor];
                let moving = self.sidestep(actor, &attack.style, feet, aim, span, wait, &residents, dt);
                // En se déplaçant, il se tourne déjà vers sa cible.
                let turn = if moving { 0.0 } else { dt };
                let facing = self.scene.cast_here().is_some_and(|cast| cast.face(actor, aim, turn));
                if facing && loaded && wait <= 0.0 && (attack.ranged || !moving) {
                    if attack.ranged && !self.take_rounds(actor, attack.weapon) {
                        continue;
                    }
                    let (swing, force) = match attack.ranged {
                        true => (self.scene.cast_here().and_then(|cast| cast.attack(actor)).unwrap_or_default(), 1.0),
                        false => self.blow_of(actor, &attack.style),
                    };
                    // Un coup de près se finit avant le suivant ; un tir, lui, coupe le recul.
                    let pause = if attack.ranged { attack.interval } else { attack.interval.max(swing.duration) };
                    self.hostiles.cooldowns.insert(actor, pause);
                    self.sound_at(attack.sound, feet);
                    match attack.ranged {
                        true => {
                            self.strike(actor, target, &attack, feet, aim);
                            self.after_shot(actor, attack.weapon, swing.duration);
                            let shaken = self.scene.machine.health_fraction(actor) < SHAKEN;
                            if shaken || self.hostiles.magazines.loading(actor) {
                                self.take_cover(actor, &attack.style, feet, foe, &residents);
                            }
                        }
                        false => self.hostiles.blows.push(Blow { actor, target, left: swing.hit, force }),
                    }
                }
            } else {
                self.drop_footwork(actor);
                if attack.ranged {
                    self.tick_magazine(actor, attack.weapon, dt);
                }
                // La cible bouge : le but de la poursuite la suit à chaque image.
                self.hostiles.chasing.insert(actor);
                if self.hostiles.across {
                    self.head_for_door(actor, feet);
                    continue;
                }
                // Le but est aux pieds de la cible, pas à son torse.
                let ground = match target == player {
                    true => aim[2] - (chest[2] - self.player.feet[2]),
                    false => aim[2] - EYE,
                };
                let goal = [aim[0], aim[1], ground];
                if let Some(cast) = self.scene.cast_here() {
                    cast.hunt(actor, Some(goal));
                }
            }
        }
        self.hostiles.across = false;
    }

    /// Rien de solide entre celui dont c'est le tour et sa cible.
    pub(crate) fn sees_foe(&self, from: [f32; 3], to: [f32; 3]) -> bool {
        self.sees_past(from, to, self.hostiles.across)
    }

    /// Les propriétaires qui réclament leur bien : ils viennent au voleur et lui font face, sans
    /// arme, le temps de leur sursis. S'il s'enfuit, ou change de pièce, ils n'attendent plus.
    fn tick_claimants(&mut self, residents: &[(u32, [f32; 3])], chest: [f32; 3], exposed: bool, dt: f32) {
        let claimants = self.scene.machine.claimants();
        for &actor in &claimants {
            let feet = residents.iter().find(|(r, _)| *r == actor).map(|&(_, feet)| feet);
            let Some(feet) = feet.filter(|&feet| !exposed || distance(feet, chest) <= FLIGHT) else {
                self.scene.machine.lose_patience(actor);
                continue;
            };
            let goal = self.player.feet;
            let far = flat(feet, goal) > CLAIM;
            let Some(cast) = self.scene.cast_here() else { continue };
            if far {
                cast.hunt(actor, Some(goal));
                self.hostiles.claiming.insert(actor);
            } else {
                if self.hostiles.claiming.remove(&actor) {
                    cast.hunt(actor, None);
                }
                cast.face(actor, goal, dt);
            }
        }
        // L'affaire est close : ils reprennent leurs occupations, ou leur poursuite.
        let done: Vec<u32> = self.hostiles.claiming.iter().filter(|a| !claimants.contains(a)).copied().collect();
        for actor in done {
            self.hostiles.claiming.remove(&actor);
            if !self.hostiles.chasing.contains(&actor)
                && let Some(cast) = self.scene.cast_here()
            {
                cast.hunt(actor, None);
                self.back_to_routine(actor);
            }
        }
    }

    /// `actor` vient d'être pris dans un combat : il appelle les siens. Ceux qui accourent n'appellent pas
    /// à leur tour, sans quoi une ville entière viendrait de proche en proche.
    fn call_allies(&mut self, actor: u32, foe: u32, feet: [f32; 3], residents: &[(u32, [f32; 3])], dt: f32) {
        let since = self.hostiles.calls.entry(actor).or_insert(0.0);
        if since.is_infinite() {
            return;
        }
        *since += dt;
        if *since < STARTLED {
            return;
        }
        self.hostiles.calls.insert(actor, f32::INFINITY);
        let beyond = self.across();
        let all = residents.iter().map(|&who| (who, false)).chain(beyond.into_iter().map(|who| (who, true)));
        let near: Vec<u32> = all
            .filter(|&((who, at), _)| who != actor && !self.hidden.contains(&who) && distance(at, feet) <= ALARM)
            .filter(|&((who, _), _)| self.scene.machine.helps(who, actor))
            .filter(|&((_, at), across)| distance(at, feet) <= NEXT_ROOM || self.sees_past(raise(at), raise(feet), across))
            .map(|((who, _), _)| who)
            .collect();
        let coming = self.scene.machine.call_for_help(actor, foe, &near);
        if !coming.is_empty() {
            println!("[Combat] {actor:08X} appelle à l'aide : {coming:08X?}.");
        }
        self.hostiles.calls.extend(coming.into_iter().map(|who| (who, f32::INFINITY)));
    }

    /// Ceux qui voient le joueur en ce moment, le plus proche d'abord.
    pub(crate) fn onlookers(&self) -> Vec<u32> {
        if self.player.mode != Mode::FirstPerson {
            return Vec::new();
        }
        let chest = self.chest();
        let here = self.scene.cast_seen().map(|cast| cast.onlookers()).unwrap_or_default();
        // Et ceux qui regardent par la porte ouverte, là où le seuil les met.
        let beyond = self.crossing().and_then(|crossing| {
            let (cast, back) = (self.scene.cast_at(crossing.cell)?, crossing.onward.reversed());
            Some(cast.onlookers().into_iter().map(|(who, at, yaw)| (who, back.carry(at), yaw - back.turn())).collect::<Vec<_>>())
        });
        let all = here.into_iter().map(|who| (who, false)).chain(beyond.into_iter().flatten().map(|who| (who, true)));
        let mut seen: Vec<(f32, u32)> = all
            .filter(|&((who, at, yaw), across)| {
                let far = distance(at, chest);
                if far > SIGHT || self.hidden.contains(&who) || !self.scene.machine.can_act(who) {
                    return false;
                }
                let facing = in_field(at, yaw, chest);
                match self.stealth.on {
                    true => self.gives_away(far, facing, self.sees_past(raise(at), chest, across)),
                    false => (far <= HEARING || facing) && self.sees_past(raise(at), chest, across),
                }
            })
            .map(|((who, at, _), _)| (distance(at, chest), who))
            .collect();
        seen.sort_by(|a, b| a.0.total_cmp(&b.0));
        seen.into_iter().map(|(_, who)| who).collect()
    }

    /// Un crime vient d'être commis : on cherche qui l'a vu, et la machine en tire les suites.
    pub(crate) fn witness(&mut self, crime: crate::game::script::Crime) {
        let witnesses = match crime {
            // Un appel lancé par un script porte à travers les murs.
            crate::game::script::Crime::Alarm { .. } => {
                let feet = self.player.feet;
                self.residents().into_iter().filter(|&(_, at)| distance(at, feet) <= ALARM).map(|(who, _)| who).collect()
            }
            _ => self.onlookers(),
        };
        println!("[Crime] {crime:?}, {} témoin(s).", witnesses.len());
        self.scene.machine.judge(crime, &witnesses);
    }

    /// L'arme que cet habitant prend pour se battre, zéro pour ses poings.
    pub(crate) fn weapon_in_hand(&mut self, actor: u32) -> u32 {
        self.attack_by(actor).weapon
    }

    /// Son arme ne lui sert plus à rien : il en choisira une autre.
    pub(crate) fn rearm(&mut self, actor: u32) {
        self.hostiles.attacks.remove(&actor);
    }

    fn attack_by(&mut self, actor: u32) -> Attack {
        let contents = self.scene.contents.clone();
        let change = self.scene.machine.change_of(actor).cloned();
        let manner = self.scene.machine.manner_of(actor);
        let cast = self.scene.cast_here();
        let holds = |stance| cast.as_ref().is_some_and(|cast| cast.can_hold(actor, stance));
        self.hostiles.attack(&contents, actor, change.as_ref(), manner, holds).clone()
    }

    /// Fait sortir son arme à `actor`, s'il ne la tient pas déjà. Rend le temps qu'il lui faut
    /// avant de pouvoir s'en servir.
    fn draw(&mut self, actor: u32, weapon: u32) -> f32 {
        let (Some(renderer), Some(vfs)) = (self.renderer.as_mut(), self.vfs.as_ref()) else { return 0.0 };
        let contents = self.scene.contents.clone();
        let Some(cast) = self.scene.cast_here() else { return 0.0 };
        let Some(time) = cast.draw_weapon(renderer, vfs, &contents, actor, weapon) else { return 0.0 };
        self.hostiles.drawn.insert(actor);
        time
    }

    /// Montre aux gens en scène l'arme qu'ils portent, un par image : rangée, elle est à leur dos ou à leur
    /// hanche. Le choix n'est pas retenu : il se refera, sur l'état du moment, s'il faut se battre.
    fn sling_weapons(&mut self) {
        let Some(cast) = self.scene.cast_here() else { return };
        self.hostiles.turn = self.hostiles.turn.wrapping_add(1);
        let actor = cast.stage_member(self.hostiles.turn);
        if actor == 0 || self.hostiles.drawn.contains(&actor) || self.scene.machine.is_dead(actor) {
            return;
        }
        let known = self.hostiles.attacks.contains_key(&actor);
        let weapon = self.weapon_in_hand(actor);
        if !known {
            self.hostiles.attacks.remove(&actor);
        }
        let (Some(renderer), Some(vfs)) = (self.renderer.as_mut(), self.vfs.as_ref()) else { return };
        let contents = self.scene.contents.clone();
        if let Some(cast) = self.scene.cast_here() {
            cast.sling(renderer, vfs, &contents, actor, weapon);
        }
    }

    /// Les coups de près dont l'instant est venu.
    fn blows_due(&mut self, dt: f32) -> Vec<Blow> {
        for blow in &mut self.hostiles.blows {
            blow.left -= dt;
        }
        // Celui qu'on vient d'arrêter n'achève pas son geste.
        let Hostiles { blows, flinches, .. } = &mut self.hostiles;
        blows.retain(|blow| flinches.busy(blow.actor) <= 0.0);
        let (landing, coming) = self.hostiles.blows.drain(..).partition(|blow| blow.left <= 0.0);
        self.hostiles.blows = coming;
        landing
    }

    /// Ceux qu'on porte dans ce lieu : ils touchent si l'attaquant est encore debout et sa cible encore à
    /// portée.
    fn land_blows(
        &mut self, landing: &[Blow], residents: &[(u32, [f32; 3])], beyond: &[(u32, [f32; 3])], chest: [f32; 3], exposed: bool,
    ) {
        let player = self.scene.machine.player_form();
        let place = |form: u32| residents.iter().find(|(r, _)| *r == form).map(|&(_, at)| at);
        let facing = |form: u32| place(form).or_else(|| beyond.iter().find(|(r, _)| *r == form).map(|&(_, at)| at));
        for &Blow { actor, target, force, .. } in landing {
            let Some(feet) = place(actor).filter(|_| self.scene.machine.can_act(actor)) else { continue };
            let aim = match target == player {
                true => exposed.then_some(chest),
                false => facing(target).filter(|_| self.scene.machine.can_target(target)).map(raise),
            };
            let Some(aim) = aim else { continue };
            let mut attack = self.attack_by(actor);
            attack.damage *= force;
            if flat(feet, aim) <= attack.reach * LUNGE && (aim[2] - feet[2]).abs() <= CLIMB {
                self.strike(actor, target, &attack, feet, aim);
            }
        }
    }

    /// Un habitant qui cesse le combat s'arrête là où il est.
    pub(crate) fn calm(&mut self, actor: u32) {
        if self.hostiles.chasing.remove(&actor)
            && let Some((cast, _)) = self.cast_by(actor)
        {
            cast.hunt(actor, None);
            self.back_to_routine(actor);
        }
    }

    /// Le combat est fini pour lui : il reprend sa journée, ou la consigne de sa quête, au lieu de
    /// rester planté là où il s'est battu.
    fn back_to_routine(&mut self, actor: u32) {
        if let Some((cast, _)) = self.cast_by(actor) {
            cast.resume(actor);
        }
        self.directed.remove(&actor);
        self.reconsider(actor);
    }

    /// Rien de solide entre ces deux points.
    pub(crate) fn in_sight(&self, from: [f32; 3], to: [f32; 3]) -> bool {
        let far = distance(from, to);
        if far < 1.0 {
            return true;
        }
        let direction = [(to[0] - from[0]) / far, (to[1] - from[1]) / far, (to[2] - from[2]) / far];
        self.scene.solid().ray(from, direction, far).is_none_or(|hit| hit >= far - 16.0)
    }

    /// Une arme qu'un script fait tirer : un piège au bout d'un fil, une fusée éclairante, Duke qui vise un
    /// extincteur. Sans cible, elle tire droit devant, et le joueur prend ce qui passe par lui.
    pub(crate) fn shoot_from_script(&mut self, by: u32, weapon: u32, target: u32, times: u32) {
        /// La portée d'un tir sans cible, et le rayon où une balle touche.
        const REACH: f32 = 3_000.0;
        const GIRTH: f32 = 28.0;
        let here = self.scene.here;
        let Some(at) = self.scene.machine.whereabouts(by).filter(|at| at.place == here) else { return };
        let Some(arm) = self.scene.contents.weapons.get(&weapon).cloned() else { return };
        let muzzle = self.scene.cast_here().and_then(|cast| cast.muzzle(by));
        let machine = &self.scene.machine;
        let from = muzzle.unwrap_or(match machine.facts_of(by) {
            Some(_) => raise(at.position),
            None => at.position,
        });
        let player = machine.player_form();
        let chest = raise(self.player.feet);
        let forward = [at.yaw.sin(), at.yaw.cos(), 0.0];
        let goal = match target {
            0 => std::array::from_fn(|k| from[k] + forward[k] * REACH),
            t if t == player => chest,
            t => match machine.whereabouts(t).map(|at| at.position) {
                Some(spot) if machine.facts_of(t).is_some() => raise(spot),
                Some(spot) => spot,
                None => return,
            },
        };
        self.audio.play_at(if arm.sound_3d != 0 { arm.sound_3d } else { arm.sound_2d }, from);
        if self.launch_at(by, weapon, from, goal, target) {
            return;
        }
        let struck = match target {
            0 => {
                let along: f32 = (0..3).map(|k| (chest[k] - from[k]) * forward[k]).sum();
                let near: [f32; 3] = std::array::from_fn(|k| from[k] + forward[k] * along);
                let crossed = flat(near, chest) <= GIRTH && (near[2] - chest[2]).abs() <= EYE;
                if along <= 0.0 || along > REACH || !crossed || !self.in_sight(from, chest) {
                    return;
                }
                player
            }
            t => t,
        };
        let damage = arm.damage as f32 * times as f32;
        if struck != player {
            self.scene.machine.hit(struck, by, weapon);
            return;
        }
        let through = self.scene.machine.through_player_armor(damage);
        self.hud_events.hit(from, self.player.feet);
        self.character.health = (self.character.health - through).max(0.0);
        self.scene.machine.sync_health(self.character.level, self.character.health, self.character.max_health);
    }

    /// Un coup de `actor` sur `target`.
    fn strike(&mut self, actor: u32, target: u32, attack: &Attack, feet: [f32; 3], aim: [f32; 3]) {
        if attack.flash {
            let muzzle = self.scene.cast_here().and_then(|cast| cast.muzzle(actor));
            self.resident_muzzle(muzzle.map(|at| self.felt(at)), self.felt(raise(feet)), self.felt(aim));
        }
        let far = flat(feet, aim);
        let chance = match attack.ranged {
            true => (0.9 - far / (2.0 * attack.reach)).clamp(0.2, 0.9),
            false => 0.75,
        };
        let seed = self.scene.machine.clock().to_bits() ^ actor.rotate_left(13);
        let landed = (0..attack.projectiles).filter(|&shot| roll(seed, shot) < chance).count() as f32;
        // Une roquette ratée éclate à côté, ce qui n'est pas rien.
        if attack.ranged {
            let off = |k: u32| (roll(seed, 70 + k) - 0.5) * 360.0;
            let goal = if landed > 0.0 { aim } else { [aim[0] + off(0), aim[1] + off(1), aim[2] - EYE] };
            let from = self.scene.cast_here().and_then(|cast| cast.muzzle(actor)).unwrap_or(raise(feet));
            if self.launch_at(actor, attack.weapon, from, goal, if landed > 0.0 { target } else { 0 }) {
                return;
            }
        }
        let player = self.scene.machine.player_form();
        let arm = if attack.weapon != 0 { attack.weapon } else { self.scene.machine.base_of(actor) };
        if landed <= 0.0 {
            println!("[Combat] {} manque {}.", attack.name, if target == player { "le joueur" } else { "sa cible" });
            return;
        }
        // La garde passe avant : elle affaiblit le coup, et l'armure prend sa part du reste.
        let kept = match target == player {
            _ if attack.ranged => 1.0,
            true => self.parry(feet),
            false => self.ward(target, feet),
        };
        let data = &self.scene.contents;
        let machine = &mut self.scene.machine;
        let body = if target == player {
            Some(HUMANOID)
        } else {
            data.resolved_actor(machine.base_of(target)).map(|actor| actor.body_data)
        };
        let parts = body.and_then(|id| data.body_parts.get(&id)).map(Vec::as_slice).unwrap_or_default();
        let part = |shot| struck_part(parts, roll(seed ^ 0xB017, shot));
        if target != player {
            // Projectile par projectile : l'armure de la cible retient sa part de chacun, et une
            // décharge de chevrotine ne se résume pas à une seule grosse balle.
            let mut worst = 0.0f32;
            for shot in 0..landed as u32 {
                let dealt = machine.strike(target, actor, attack.weapon, attack.damage * kept);
                worst = worst.max(dealt);
                if let Some(p) = part(shot).filter(|_| dealt > 0.0) {
                    machine.wound(target, p, dealt, attack.weapon, actor);
                    machine.maim(target, parts, p, attack.weapon);
                }
            }
            self.resident_wound(target, aim, raise(feet));
            let body = self.scene.contents.impacts.body(self.scene.machine.base_of(target));
            self.thud(arm, body, aim);
            self.shove(target, aim, std::array::from_fn(|k| aim[k] - raise(feet)[k]), attack.weapon, worst);
            return;
        }
        // L'armure retient sa part de chaque projectile, pour le joueur comme pour les autres.
        let mut per_shot = machine.through_player_armor(attack.damage * kept);
        // Pendant ses propres tirs au ralenti, le joueur ne peut ni bouger ni riposter autrement.
        if self.playback.is_some() {
            per_shot *= data.setting("fVATSPlayerDamageMult", 0.75);
        }
        machine.wear_armor((attack.damage * kept - per_shot).max(0.0) * landed);
        let damage = per_shot * landed;
        for shot in 0..landed as u32 {
            if let Some(p) = part(shot) {
                machine.wound(player, p, per_shot, attack.weapon, actor);
            }
        }
        self.thud(arm, FLESH, aim);
        let (from, hurt, standing) = (self.felt(feet), self.felt(aim), self.felt(self.player.feet));
        let character = &mut self.character;
        if damage > 0. {
            let (feet, aim) = (from, hurt);
            self.hud_events.hit(feet, standing);
            self.avatar.shove(aim, crate::corpses::push(&self.scene.contents, attack.weapon, per_shot, raise(feet), aim));
            self.avatar.poise.jolt(aim, std::array::from_fn(|k| aim[k] - raise(feet)[k]), damage / crate::corpses::JOLTING);
        }
        character.health = (character.health - damage).max(0.0);
        println!(
            "[Combat] {} vous touche : {damage:.1} PV, il vous en reste {}/{}.",
            attack.name, character.health, character.max_health
        );
        self.scene.machine.sync_health(self.character.level, self.character.health, self.character.max_health);
        // À zéro, c'est `death` qui prend la suite, à l'image suivante.
    }
}

/// `point` est dans le champ de vision de quelqu'un qui se tient en `at` et regarde vers `yaw`.
fn in_field(at: [f32; 3], yaw: f32, point: [f32; 3]) -> bool {
    let bearing = (point[0] - at[0]).atan2(point[1] - at[1]);
    let turn = (bearing - yaw + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI;
    turn.abs() <= FIELD.to_radians()
}

/// Ce que cet habitant a pour se battre : l'arme de son inventaire, ou ses crocs. Une créature ne
/// prend que l'arme incorporée à son corps, ou celle qu'elle sait tenir (`holds`). Personne ne garde en
/// main une arme sans munitions (`has_ammo`).
fn attack_of(
    contents: &EsmContents, reference: u32, change: Option<&Change>, manner: Option<u32>, holds: impl Fn(Stance) -> bool,
    has_ammo: impl Fn(u32) -> bool,
) -> Attack {
    let actor = contents.bases.get(&reference).and_then(|&base| contents.resolved_actor(base));
    let name = actor.as_ref().map(|a| a.name.clone()).filter(|n| !n.is_empty()).unwrap_or_else(|| format!("{reference:08X}"));
    let style = manner.unwrap_or_else(|| actor.as_ref().map_or(0, |a| a.combat_style));
    let style = contents.combat_styles.get(&style).or_else(|| contents.combat_styles.get(&combat_style::DEFAULT));
    let style = style.copied().unwrap_or_default();
    let bare = |damage: f32, name: String| Attack {
        weapon: 0, damage, projectiles: 1, reach: REACH, near: 0.0, style, interval: MELEE_INTERVAL, sound: 0, ranged: false, flash: false, name,
    };
    let Some(actor) = actor else { return bare(FIST, name) };
    // Sans arme, un homme a ses poings et une créature ses crocs.
    let natural = match actor.creature {
        true => f32::from(actor.stats.map_or(0, |s| s.attack_damage).max(1)),
        false => FIST,
    };
    // Les armes de l'inventaire, déroulées comme les vêtements : une arme à feu d'abord, sinon
    // une arme blanche. Grenades et mines restent dans la poche.
    // Ce qu'un script lui a donné s'y ajoute, et ce qu'il a perdu ne compte plus.
    let plain = Change::default();
    let change = change.unwrap_or(&plain);
    let own = actor.inventory.iter().filter(|_| !change.bare).flat_map(|&item| contents.unroll_item(item, reference));
    let own = own.filter(|item| !change.off.contains(item));
    let weapons: Vec<u32> = change.on.iter().chain(&change.given).copied().chain(own)
        .filter(|&item| has_ammo(item))
        .filter(|item| contents.weapons.get(item).is_some_and(|w| {
            !actor.creature || w.embedded || holds(Stance::of_weapon(w.anim_type))
        }))
        .collect();
    let kind = |form: &u32| Stance::of_weapon(contents.weapons[form].anim_type);
    let gun = |form: &&u32| kind(form).shoots();
    let blade = |form: &&u32| matches!(kind(form), Stance::OneHandMelee | Stance::TwoHandMelee);
    // Son style peut lui interdire les unes ou les autres : `DefaultCombatMeleestyle` garde le
    // couteau de qui porte aussi un pistolet.
    let chosen = match style.allowed {
        Allowed::Melee => weapons.iter().find(blade).or_else(|| weapons.iter().find(gun)),
        _ => weapons.iter().find(gun).or_else(|| weapons.iter().find(blade)),
    };
    // Celle qu'on lui a mise en main l'emporte sur les autres.
    let imposed = weapons.iter().find(|weapon| change.on.contains(weapon));
    let Some(&form) = imposed.or(chosen) else { return bare(natural, name) };
    let weapon = &contents.weapons[&form];
    let ranged = gun(&&form);
    let reach = match ranged {
        true if weapon.max_range > 0.0 => (weapon.max_range * style.range.1).min(4_000.0),
        true => DEFAULT_RANGE,
        false => MELEE_REACH,
    };
    // Comme pour le joueur, le plugin donne les dégâts de toute la décharge.
    // Les plombs manqués ne reportent pas leur part sur ceux qui touchent.
    let projectiles = weapon.projectiles.max(1);
    Attack {
        weapon: form,
        damage: weapon.damage.max(1.0) / projectiles as f32,
        projectiles,
        reach,
        near: if ranged { (weapon.min_range * style.range.0).min(reach * 0.5) } else { 0.0 },
        style,
        interval: match weapon.shots_per_second > 0.0 {
            true => (1.0 / weapon.shots_per_second).max(AIMING),
            false => MELEE_INTERVAL,
        },
        sound: if weapon.sound_3d != 0 { weapon.sound_3d } else { weapon.sound_2d },
        ranged,
        flash: ranged && !(weapon.embedded && kind(&form) == Stance::Launcher),
        name,
    }
}

/// Les yeux d'un habitant debout sur `feet`.
pub(crate) fn raise(feet: [f32; 3]) -> [f32; 3] {
    [feet[0], feet[1], feet[2] + EYE]
}

pub(crate) fn flat(a: [f32; 3], b: [f32; 3]) -> f32 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

pub(crate) fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

/// Les habitants n'ont pas de rayon individuel. En attendant, on approche
/// la surface de chaque membre par sa réserve relative dans le BPTD.
/// Ce second tirage ne change jamais la réussite ni les dégâts du coup.
fn struck_part(parts: &[Part], draw: f32) -> Option<&Part> {
    let mut valid = parts.iter().filter(|p| (25..=31).contains(&p.value) && p.health != 0);
    let total: f32 = valid.clone().map(|p| f32::from(p.health)).sum();
    let mut ticket = draw * total;
    valid.find(|p| {
        ticket -= f32::from(p.health);
        ticket < 0.
    })
}

/// Un tirage dans [0, 1[, reproductible : la graine du coup, le rang du projectile.
pub(crate) fn roll(seed: u32, shot: u32) -> f32 {
    let mut x = u64::from(seed) ^ (u64::from(shot) + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    ((x ^ (x >> 31)) >> 40) as f32 / (1u64 << 24) as f32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::formats::esm::{Actor, ActorStats, Weapon};

    #[test]
    fn a_blow_without_a_ray_draws_only_from_the_victims_present_limbs() {
        let head = Part { name: String::new(), bone: String::new(), root: String::new(),
            kind: 1, value: 25, health: 20, chance: 30, absolute: false, ..Default::default() };
        let parts = [Part { value: 255, ..head.clone() }, Part { health: 0, ..head.clone() },
            head.clone(), Part { value: 26, health: 60, ..head }];
        assert_eq!(struck_part(&parts[..2], 0.), None);
        assert_eq!(struck_part(&parts, 0.249), Some(&parts[2]));
        assert_eq!(struck_part(&parts, 0.25), Some(&parts[3]));
        assert_eq!(struck_part(&parts, 0.999), Some(&parts[3]));
    }

    #[test]
    fn a_creature_bites_with_its_own_damage() {
        let mut contents = EsmContents::default();
        contents.bases.insert(0x10, 0x20);
        let stats = ActorStats { base_health: 20, attack_damage: 5, ..Default::default() };
        contents.actors.insert(0x20, Actor { creature: true, stats: Some(stats), name: "Gecko".into(), ..Default::default() });
        let attack = attack_of(&contents, 0x10, None, None, |_| false, |_| true);
        assert_eq!((attack.weapon, attack.damage, attack.reach, attack.ranged), (0, 5.0, REACH, false));
    }

    #[test]
    fn restoring_the_last_round_lets_the_same_actor_shoot_again() {
        let mut data = EsmContents::default();
        data.bases.insert(0x10, 0x20);
        data.actors.insert(0x20, Actor {
            inventory: vec![0x31], stock: vec![(0x32, 1)], ..Default::default()
        });
        data.weapons.insert(0x31, Weapon {
            anim_type: 5, ammo: 0x32, clip: 1, ammo_use: 1, spends_ammo: true, ..Default::default()
        });
        let mut app = App::new(crate::Options::default());
        app.scene.machine = crate::game::script::Machine::load(&data);
        app.scene.contents = std::sync::Arc::new(data);
        assert_eq!(app.attack_by(0x10).weapon, 0x31);
        assert!(app.tick_magazine(0x10, 0x31, 0.));
        let saved = app.scene.machine.snapshot();
        assert!(app.take_rounds(0x10, 0x31));
        app.after_shot(0x10, 0x31, 0.);
        assert_eq!(app.attack_by(0x10).weapon, 0, "l'arme est vide");

        app.begin_restore();
        app.scene.machine = crate::game::script::Machine::load(&app.scene.contents);
        app.scene.machine.restore(saved);
        assert_eq!(app.attack_by(0x10).weapon, 0x31);
        assert!(app.tick_magazine(0x10, 0x31, 0.));
        assert!(app.take_rounds(0x10, 0x31));
    }

    #[test]
    fn a_person_shoots_with_the_gun_he_carries() {
        let mut contents = EsmContents::default();
        contents.bases.insert(0x10, 0x20);
        contents.actors.insert(0x20, Actor { inventory: vec![0x30, 0x31], name: "Sunny".into(), ..Default::default() });
        contents.weapons.insert(0x30, Weapon { anim_type: 1, damage: 10.0, ..Default::default() });
        contents.weapons.insert(0x31, Weapon { anim_type: 5, damage: 18.0, shots_per_second: 2.0, max_range: 9_000.0, ..Default::default() });
        let attack = attack_of(&contents, 0x10, None, None, |_| false, |_| true);
        assert_eq!(attack.weapon, 0x31, "le fusil passe avant le couteau");
        assert_eq!((attack.damage, attack.reach, attack.interval), (18.0, 4_000.0, AIMING));
        assert!(attack.ranged);
        // À court de balles, il lui reste son couteau.
        assert_eq!(attack_of(&contents, 0x10, None, None, |_| false, |weapon| weapon != 0x31).weapon, 0x30);
        // Un script lui met le couteau en main, ou lui prend son fusil.
        let armed = |change| attack_of(&contents, 0x10, Some(&change), None, |_| false, |_| true).weapon;
        assert_eq!(armed(Change { on: vec![0x30], ..Default::default() }), 0x30);
        assert_eq!(armed(Change { off: vec![0x31], ..Default::default() }), 0x30);
        assert_eq!(armed(Change { bare: true, ..Default::default() }), 0);
        assert_eq!(armed(Change { bare: true, given: vec![0x31], ..Default::default() }), 0x31);
    }

    #[test]
    fn a_shooter_shares_the_shell_between_pellets_before_armour() {
        let mut data = EsmContents::default();
        data.bases.insert(0x10, 0x20);
        data.actors.insert(0x20, Actor { inventory: vec![0x31], ..Default::default() });
        for (damage, projectiles) in [(70.0, 7), (45.0, 7), (18.0, 1), (10.0, 0)] {
            data.weapons.insert(0x31, Weapon { anim_type: 5, damage, projectiles, ..Default::default() });
            let attack = attack_of(&data, 0x10, None, None, |_| false, |_| true);
            assert_eq!(attack.projectiles, projectiles.max(1));
            assert!((attack.damage * attack.projectiles as f32 - damage).abs() < 1e-4);
            if damage == 70.0 {
                assert_eq!(attack.damage * 3., 30., "trois plombs touchent sur sept");
            }
        }
    }

    #[test]
    fn rolls_are_spread_and_reproducible() {
        let draws: Vec<f32> = (0..1000).map(|shot| roll(42, shot)).collect();
        assert!(draws.iter().all(|d| (0.0..1.0).contains(d)));
        let below = draws.iter().filter(|&&d| d < 0.5).count();
        assert!((400..600).contains(&below), "{below}");
        assert_eq!(roll(42, 7), roll(42, 7));
    }
}
