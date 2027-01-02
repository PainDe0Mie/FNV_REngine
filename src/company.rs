//! Ceux qui accompagnent le joueur : ses compagnons, et quiconque un paquet attache à ses pas.
//!
//! Leurs scripts font tout le reste — qui est engagé, qui attend, à quelle distance suivre — par des
//! paquets ordinaires : `FollowersBooneFollowPlayerDEFAULT` suit à 330 unités, `…LONG` à 500, et
//! `…WAIT` monte la garde là où on l'a laissé. Il manquait au moteur de quoi les tenir :
//!
//! - **l'allure**. Un habitant marche à 85 unités par seconde et le joueur court à plus de 300 : on
//!   court donc dès qu'on est distancé, et l'on ne s'arrête qu'une fois rejoint ;
//! - **les portes**. Le joueur change de lieu d'un coup, ceux qui le suivent aussi, et leur corps
//!   avec eux (voir `render::guests`) ;
//! - **les culs-de-sac**. Le plan de marche n'est pas partout. Perdu de vue et coincé, un compagnon
//!   reparaît derrière le joueur, comme dans le jeu ;
//! - **les combats** : ils se jettent sur qui s'en prend au joueur, voir `Machine::party_foes`.

use std::collections::HashMap;

use crate::App;
use crate::formats::esm::{Reference, Standing, package};

/// Un combat du joueur s'entend d'ici : trois quarts de cellule.
const EARSHOT: f32 = 3000.0;
/// On ne pèse pas ses alliances à chaque image.
const LOOK_EVERY: f32 = 0.4;
/// La distance d'un paquet qui n'en dit pas.
const USUAL: f32 = 330.0;
/// Au-delà, on ne rattrape plus personne à la course.
const LOST: f32 = 4000.0;
/// Le temps qu'on laisse à qui n'avance plus, en secondes, et ce qu'on appelle avancer.
const STUCK: f32 = 4.0;
const STEP: f32 = 40.0;
/// De combien recule celui à qui on le demande, et le temps qu'on lui laisse pour ça, en secondes.
const BACK: f32 = 260.0;
const BACK_FOR: f32 = 4.0;
/// Un étage : à l'aplomb du joueur, on n'est pas forcément avec lui.
const STOREY: f32 = 110.0;

/// Où en est quelqu'un qui suit.
struct Heel {
    walking: bool,
    /// Le dernier endroit où il avançait, et depuis quand il n'en a pas bougé.
    mark: [f32; 3],
    still: f32,
}

#[derive(Default)]
pub(crate) struct Company {
    /// Ceux qui viennent de passer une porte avec le joueur, et attendent leur place de l'autre côté.
    arriving: Vec<u32>,
    heels: HashMap<u32, Heel>,
    look: f32,
    /// Ceux à qui le joueur a dit de reculer : jusqu'où, et pour combien de temps encore.
    aside: HashMap<u32, ([f32; 3], f32)>,
}

impl Company {
    /// Ceux qui suivent le joueur attendent leur tour : il vient de passer une porte ouverte, et la leur
    /// laisse derrière lui.
    pub(crate) fn hold(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.arriving)
    }

    pub(crate) fn set_out(&mut self, retinue: Vec<u32>) {
        self.arriving.extend(retinue);
        self.arriving.sort_unstable();
        self.arriving.dedup();
        self.heels.clear();
        self.aside.clear();
    }
}

fn flat(a: [f32; 3], b: [f32; 3]) -> f32 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

/// Ce que fait celui qui suit à `gap`, `away` unités derrière.
#[derive(Debug, PartialEq, Clone, Copy)]
enum Pace {
    Stop,
    Walk,
    Run,
}

/// On repart à la distance du paquet, on s'arrête aux deux tiers : sans cet écart, on ferait un pas à
/// chaque pas du joueur.
fn pace(away: f32, gap: f32, walking: bool) -> Pace {
    match () {
        _ if away <= gap * if walking { 0.6 } else { 1.0 } => Pace::Stop,
        _ if away > gap * 1.4 => Pace::Run,
        _ => Pace::Walk,
    }
}

impl App {
    /// Ce paquet attache-t-il quelqu'un aux pas d'un autre, sans rien avoir à lui dire ?
    pub(crate) fn heels(&self, package: u32) -> bool {
        self.scene.contents.packages.get(&package).is_some_and(|p| matches!(p.kind, package::FOLLOW | package::ACCOMPANY))
    }

    /// Ceux qui sont ici et suivent le joueur.
    pub(crate) fn retinue(&self) -> Vec<u32> {
        let machine = &self.scene.machine;
        let player = machine.player_form();
        let mut who: Vec<u32> = self
            .directed
            .iter()
            .filter(|(who, d)| d.leader == player && self.heels(d.package) && !machine.is_dead(**who) && machine.is_present(**who))
            .filter(|(who, _)| machine.is_at(**who, self.scene.here))
            .map(|(&who, _)| who)
            .collect();
        who.sort_unstable();
        who
    }

    /// Donne un corps à quelqu'un dans un lieu qui n'en avait pas pour lui.
    pub(crate) fn house(&mut self, who: u32, at: &Standing) {
        // Dehors, une carte réduite ne monte pas ceux d'au-delà : ils n'ont rien à y faire.
        let near = at.place != 0 || flat(at.position, self.player.feet) < crate::game::people::LIVE_RADIUS;
        if !near || self.scene.cast_of(at.place).is_none_or(|cast| cast.knows(who)) {
            return;
        }
        let contents = self.scene.contents.clone();
        let Some(home) = contents.actor_ref(who) else { return };
        let guest = Reference {
            position: at.position,
            rotation: [0.0, 0.0, at.yaw],
            linked: 0,
            initially_disabled: true,
            ..home.clone()
        };
        let (Some(renderer), Some(vfs)) = (self.renderer.as_mut(), self.vfs.as_ref()) else { return };
        let Some(cast) = self.scene.cast_of(at.place) else { return };
        let started = std::time::Instant::now();
        if cast.admit(renderer, vfs, &contents, &guest) {
            println!("[Compagnie] {who:08X} a un corps dans {:08X}, en {:.0?}.", at.place, started.elapsed());
            let worn = self.scene.machine.worn_by(who);
            if let Some(cast) = self.scene.cast_of(at.place) {
                cast.redress(renderer, vfs, &contents, who, &worn);
            }
        }
    }

    pub(crate) fn tick_company(&mut self, dt: f32) {
        if !self.world_loaded || dt <= 0.0 {
            return;
        }
        self.scene.machine.mend_party(dt);
        for (rank, who) in std::mem::take(&mut self.company.arriving).into_iter().enumerate() {
            self.bring(who, rank);
        }
        self.company.look -= dt;
        if self.company.look <= 0.0 {
            self.company.look = LOOK_EVERY;
            self.side_with_player();
        }
        self.keep_up(dt);
    }

    /// Le pose près du joueur, dans le lieu où il est.
    fn bring(&mut self, who: u32, rank: usize) {
        if self.scene.machine.is_dead(who) || !self.scene.machine.is_present(who) {
            return;
        }
        let feet = self.player.feet;
        let yaw = self.renderer.as_ref().map_or(0.0, |r| std::f32::consts::FRAC_PI_2 - r.camera().yaw);
        let Some(position) = self.scene.cast_here().map(|cast| cast.beside(feet, yaw, rank)) else { return };
        self.bring_through(who, Standing { place: self.scene.here, position, yaw });
    }

    pub(crate) fn bring_through(&mut self, who: u32, at: Standing) {
        if self.scene.machine.is_dead(who) || !self.scene.machine.is_present(who) {
            return;
        }
        println!("[Compagnie] {who:08X} rejoint le joueur.");
        self.company.heels.remove(&who);
        self.change_place(who, at);
        self.scene.machine.set_package(who, 0);
    }

    /// Les compagnons se jettent sur qui se bat contre le joueur ou les siens ; et sur qui le ferait,
    /// si on leur a dit d'attaquer à vue.
    fn side_with_player(&mut self) {
        let party = self.scene.machine.teammates();
        if party.is_empty() {
            return;
        }
        let residents = self.residents();
        let beyond = self.across();
        let place = |who: u32| residents.iter().chain(&beyond).find(|(r, _)| *r == who).map(|&(_, at)| at);
        let foes: Vec<(u32, [f32; 3])> =
            self.scene.machine.party_foes().into_iter().filter_map(|foe| Some((foe, place(foe)?))).collect();
        for who in party {
            let machine = &self.scene.machine;
            let Some(at) = place(who) else { continue };
            if !machine.can_act(who) || machine.combat_target(who).is_some() || self.hidden.contains(&who) {
                continue;
            }
            let near = |foe: &&(u32, [f32; 3])| flat(foe.1, at) < EARSHOT && machine.can_act(foe.0);
            let closest = |a: &&(u32, [f32; 3]), b: &&(u32, [f32; 3])| flat(a.1, at).total_cmp(&flat(b.1, at));
            let mut foe = foes.iter().filter(near).min_by(closest).map(|foe| foe.0);
            if foe.is_none() && machine.is_aggressive(who) {
                let threats = residents.iter().filter(|(r, _)| *r != who && !self.hidden.contains(r) && machine.hostile_to_player(*r));
                foe = threats
                    .filter(near)
                    .filter(|(_, to)| self.in_sight([at[0], at[1], at[2] + 100.0], [to[0], to[1], to[2] + 60.0]))
                    .min_by(closest)
                    .map(|foe| foe.0);
            }
            if let Some(foe) = foe {
                self.scene.machine.start_combat(who, foe);
            }
        }
    }

    /// « Reculer » : il s'écarte du joueur de quelques pas, le temps de dégager un passage.
    pub(crate) fn back_up(&mut self, who: u32) {
        let feet = self.player.feet;
        let Some(&(_, at)) = self.residents().iter().find(|(r, _)| *r == who) else { return };
        let Some(cast) = self.scene.cast_here() else { return };
        let goal = cast.retreat(at, feet, BACK);
        cast.wake(who);
        self.company.aside.insert(who, (goal, BACK_FOR));
    }

    /// Chacun reste à la distance que dit son paquet, au pas ou à la course.
    fn keep_up(&mut self, dt: f32) {
        let mut retinue = self.retinue();
        let residents = self.residents();
        self.company.aside.retain(|who, (goal, left)| {
            *left -= dt;
            let at = residents.iter().find(|(r, _)| r == who).map(|&(_, at)| at);
            let done = *left <= 0.0 || at.is_none_or(|at| flat(at, *goal) < STEP);
            if let Some(cast) = self.scene.cast_here() {
                match done {
                    true => _ = cast.hunt(*who, None),
                    false => cast.tail(*who, *goal, false),
                }
            }
            // Il reste là encore un peu, sans quoi il reviendrait aussitôt.
            !done
        });
        retinue.retain(|who| !self.company.aside.contains_key(who));
        self.company.heels.retain(|who, _| retinue.contains(who));
        if retinue.is_empty() || self.talk_menu_open() {
            return;
        }
        let feet = self.player.feet;
        for (rank, who) in retinue.into_iter().enumerate() {
            let machine = &self.scene.machine;
            if !machine.can_act(who) || machine.combat_target(who).is_some() || self.is_leaving(who) {
                self.company.heels.remove(&who);
                continue;
            }
            let Some(&(_, at)) = residents.iter().find(|(r, _)| *r == who) else { continue };
            let package = self.directed.get(&who).map_or(0, |d| d.package);
            let gap = self.scene.contents.packages.get(&package).map_or(0.0, |p| p.distance);
            let gap = if gap > 0.0 { gap.clamp(120.0, 1024.0) } else { USUAL };
            // Au-dessus ou au-dessous, il n'y est pas encore.
            let away = flat(at, feet) + if (at[2] - feet[2]).abs() > STOREY { gap } else { 0.0 };
            let heel = self.company.heels.entry(who).or_insert(Heel { walking: false, mark: at, still: 0.0 });
            let pace = pace(away, gap, heel.walking);
            if pace == Pace::Stop {
                if std::mem::take(&mut heel.walking)
                    && let Some(cast) = self.scene.cast_here()
                {
                    cast.hunt(who, None);
                }
                (heel.mark, heel.still) = (at, 0.0);
                continue;
            }
            heel.walking = true;
            match flat(at, heel.mark) > STEP {
                true => (heel.mark, heel.still) = (at, 0.0),
                false => heel.still += dt,
            }
            let astray = away > LOST || heel.still > STUCK && away > gap * 1.5;
            if astray && !self.noticed(at) && self.player.on_ground {
                self.bring(who, rank);
                continue;
            }
            if let Some(cast) = self.scene.cast_here() {
                cast.tail(who, feet, pace == Pace::Run);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_follower_starts_at_his_distance_and_stops_closer() {
        assert_eq!(pace(300.0, 330.0, false), Pace::Stop);
        assert_eq!(pace(340.0, 330.0, false), Pace::Walk);
        assert_eq!(pace(300.0, 330.0, true), Pace::Walk);
        assert_eq!(pace(190.0, 330.0, true), Pace::Stop);
        assert_eq!(pace(600.0, 330.0, true), Pace::Run, "distancé, il court");
    }

    #[test]
    fn the_next_door_brings_only_the_restored_party() {
        let mut app = App::new(crate::Options::default());
        app.company.set_out(vec![3, 5]);
        app.begin_restore();
        app.company.set_out(vec![7]);
        app.company.set_out(vec![7, 11]);
        assert_eq!(app.company.arriving, [7, 11]);
    }

    #[test]
    fn those_who_cross_a_door_together_are_counted_once() {
        let mut company = Company::default();
        company.set_out(vec![5, 3]);
        company.set_out(vec![3]);
        assert_eq!(company.arriving, [3, 5]);
    }
}
