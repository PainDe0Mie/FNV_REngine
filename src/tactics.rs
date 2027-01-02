//! Ce que font les habitants entre deux coups : tenir la distance que veut leur arme, et ne pas rester
//! plantés devant qui les vise.
//!
//! Tout vient des données : la portée minimale et la portée maximale de l'arme (`WEAP`), et le style
//! de combat de chacun (`CSTY`), qui dit avec quelle chance il se déplace, de quel côté et combien de
//! temps. Comment l'exécutable enchaîne ces tirages n'est pas connu : l'ordre suivi ici — un repos,
//! un tirage, un pas — est une approximation tirée du nom des champs.

use crate::App;
use crate::formats::esm::combat_style::{CombatStyle, Span};
use crate::hostiles::{flat, raise, roll};
use std::collections::{HashMap, HashSet};

mod shelter;

/// Un déplacement plus court ne se voit pas : on n'y va pas.
const WORTHWHILE: f32 = 40.0;
/// Deux combattants ne se marchent pas dessus : la largeur d'épaules de deux hommes.
const ELBOW_ROOM: f32 = 56.0;
/// Au corps à corps, le temps qu'il faut avant le prochain coup pour avoir celui de bouger.
const RESPITE: f32 = 0.4;

/// Où l'on va, par rapport à l'adversaire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way {
    Left,
    Right,
    Forward,
    Back,
}

impl Way {
    /// L'écart avec le regard, la gauche en plus.
    fn heading(self) -> f32 {
        use std::f32::consts::{FRAC_PI_2, PI};
        match self {
            Way::Left => FRAC_PI_2,
            Way::Right => -FRAC_PI_2,
            Way::Forward => 0.0,
            Way::Back => PI,
        }
    }

    /// Où mène ce pas, pour qui se tient en `feet` face à `foe`. De côté, on tourne autour de lui.
    fn goal(self, feet: [f32; 3], foe: [f32; 3], length: f32) -> [f32; 3] {
        let (dx, dy) = (foe[0] - feet[0], foe[1] - feet[1]);
        let far = dx.hypot(dy).max(1.0);
        let turned = |angle: f32| {
            let (sin, cos) = angle.sin_cos();
            [foe[0] - dx * cos + dy * sin, foe[1] - dx * sin - dy * cos, feet[2]]
        };
        // Pas plus d'un sixième de tour à la fois : de près, un pas de côté passerait dans son dos.
        let arc = (length / far).min(std::f32::consts::FRAC_PI_3);
        match self {
            // À la gauche de qui regarde le centre d'un cercle, on le parcourt dans le sens des
            // aiguilles d'une montre.
            Way::Left => turned(-arc),
            Way::Right => turned(arc),
            Way::Forward | Way::Back => {
                let length = if self == Way::Back { -length } else { length };
                [feet[0] + dx / far * length, feet[1] + dy / far * length, feet[2]]
            }
        }
    }
}

/// La distance que veut une arme : trop près en deçà de `near`, trop loin au-delà de `far`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Reach {
    pub near: f32,
    pub far: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Step {
    /// Il tient sa place, encore tant de secondes.
    Rest(f32),
    /// Il va vers ce point, encore tant de secondes.
    Going(f32, [f32; 3], f32),
}

#[derive(Debug, Default)]
pub(crate) struct Tactics {
    steps: HashMap<u32, Step>,
    /// Combien de tirages chacun a déjà faits : le suivant en dépend.
    draws: HashMap<u32, u32>,
    /// Ceux qui sont à couvert, ou qui y courent.
    shelters: HashMap<u32, shelter::Shelter>,
    /// Le temps avant que chacun pense de nouveau à se couvrir.
    winded: HashMap<u32, f32>,
}

impl Tactics {
    /// Un tirage de 0 à 1 propre à cet habitant.
    fn draw(&mut self, actor: u32) -> f32 {
        let count = self.draws.entry(actor).or_default();
        *count += 1;
        roll(actor.rotate_left(7) ^ 0x7AC7, *count)
    }

    fn within(&mut self, actor: u32, span: Span) -> f32 {
        span.0 + (span.1 - span.0) * self.draw(actor)
    }

    /// Laisse passer le temps, et rend ceux qui se déplaçaient et ne se battent plus.
    pub(crate) fn forget(&mut self, still: &HashSet<u32>, dt: f32) -> Vec<u32> {
        self.winded.values_mut().for_each(|wait| *wait -= dt);
        self.winded.retain(|who, wait| still.contains(who) && *wait > 0.0);
        self.shelters.retain(|who, _| still.contains(who));
        let moving = self.steps.iter().filter(|(who, step)| !still.contains(who) && matches!(step, Step::Going(..)));
        let stopped = moving.map(|(&who, _)| who).collect();
        self.steps.retain(|who, _| still.contains(who));
        self.draws.retain(|who, _| still.contains(who));
        stopped
    }
}

/// Le pas que ce style tire au sort, et sa durée. `draw` tire de 0 à 1.
fn choose(style: &CombatStyle, distance: f32, reach: Option<Reach>, mut draw: impl FnMut() -> f32) -> Option<(Way, f32)> {
    let mut lasting = |span: Span| span.0 + (span.1 - span.0) * draw();
    // Trop près pour son arme : il ne se pose pas la question.
    if reach.is_some_and(|reach| distance < reach.near) && style.dodge > 0 {
        return Some((Way::Back, lasting(style.back)));
    }
    if draw() * 100.0 >= f32::from(style.dodge) {
        return None;
    }
    if draw() * 100.0 < f32::from(style.sideways) {
        let way = if draw() < 0.5 { Way::Left } else { Way::Right };
        let mut lasting = |span: Span| span.0 + (span.1 - span.0) * draw();
        return Some((way, lasting(style.lateral)));
    }
    let mut lasting = |span: Span| span.0 + (span.1 - span.0) * draw();
    match reach {
        // Il revient vers le milieu de sa portée.
        Some(reach) if distance > (reach.near + reach.far) * 0.5 => Some((Way::Forward, lasting(style.forward))),
        _ => Some((Way::Back, lasting(style.back))),
    }
}

impl App {
    /// Le jeu de jambes de `actor`, à portée de `aim` et qui le voit. Rend `true` tant qu'il se
    /// déplace. `wait` : le temps avant son prochain coup. `reach` : `None` au corps à corps.
    pub(crate) fn sidestep(
        &mut self, actor: u32, style: &CombatStyle, feet: [f32; 3], aim: [f32; 3], reach: Option<Reach>, wait: f32,
        residents: &[(u32, [f32; 3])], dt: f32,
    ) -> bool {
        let tactics = &mut self.hostiles.tactics;
        let step = match tactics.steps.get(&actor) {
            Some(&step) => step,
            None => Step::Rest(tactics.within(actor, style.idle)),
        };
        let free = self.hostiles.flinches.busy(actor) <= 0.0;
        match step {
            Step::Going(left, goal, pace) if left > dt && free && flat(feet, goal) > 4.0 => {
                self.hostiles.tactics.steps.insert(actor, Step::Going(left - dt, goal, pace));
                if let Some(cast) = self.scene.cast_here() {
                    cast.sidle(actor, goal, aim, pace);
                }
                return true;
            }
            Step::Going(..) => {
                if let Some(cast) = self.scene.cast_here() {
                    cast.hunt(actor, None);
                }
                let rest = self.hostiles.tactics.within(actor, style.idle);
                self.hostiles.tactics.steps.insert(actor, Step::Rest(rest));
                return false;
            }
            Step::Rest(left) if left > dt || !free || reach.is_none() && wait < RESPITE => {
                self.hostiles.tactics.steps.insert(actor, Step::Rest((left - dt).max(0.0)));
                return false;
            }
            Step::Rest(_) => {}
        }
        let tactics = &mut self.hostiles.tactics;
        let rest = tactics.within(actor, style.idle);
        tactics.steps.insert(actor, Step::Rest(rest));
        let Some((way, time)) = choose(style, flat(feet, aim), reach, || tactics.draw(actor)) else { return false };
        // Au corps à corps, le pas finit avant le coup.
        let time = if reach.is_none() { time.min(wait) } else { time };
        // La place manque de ce côté : il essaie l'autre, et celui qui ne peut pas reculer s'écarte.
        let ways = match way {
            Way::Left => [Way::Left, Way::Right, Way::Left],
            Way::Right => [Way::Right, Way::Left, Way::Right],
            Way::Forward => [Way::Forward; 3],
            Way::Back => [Way::Back, Way::Left, Way::Right],
        };
        for way in ways {
            let Some(cast) = self.scene.cast_here() else { return false };
            let Some(pace) = cast.sidling_pace(actor, way.heading()) else { continue };
            let goal = cast.room(feet, way.goal(feet, aim, pace * time));
            let crowded = residents.iter().any(|&(who, at)| who != actor && flat(at, goal) < ELBOW_ROOM);
            if flat(feet, goal) < WORTHWHILE.min(pace * time * 0.8) || crowded || !self.sees_foe(raise(goal), aim) {
                continue;
            }
            self.hostiles.tactics.steps.insert(actor, Step::Going(time, goal, pace));
            if let Some(cast) = self.scene.cast_here() {
                cast.sidle(actor, goal, aim, pace);
            }
            return true;
        }
        false
    }

    /// Il part après sa cible : son jeu de jambes reprendra à son arrivée.
    pub(crate) fn drop_footwork(&mut self, actor: u32) {
        self.hostiles.tactics.steps.remove(&actor);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REACH: Option<Reach> = Some(Reach { near: 256.0, far: 768.0 });

    fn drawing(values: &[f32]) -> impl FnMut() -> f32 {
        let mut values = values.to_vec().into_iter().cycle();
        move || values.next().unwrap()
    }

    #[test]
    fn a_gunman_backs_away_from_whoever_comes_too_close() {
        let style = CombatStyle::default();
        assert_eq!(choose(&style, 100.0, REACH, drawing(&[0.5])), Some((Way::Back, 0.5)));
        // Une tourelle ne bouge pas, quoi qu'il arrive.
        let turret = CombatStyle { dodge: 0, ..style };
        assert_eq!(choose(&turret, 100.0, REACH, drawing(&[0.0])), None);
    }

    #[test]
    fn the_style_decides_whether_and_where_to_move() {
        let style = CombatStyle::default();
        assert_eq!(choose(&style, 500.0, REACH, drawing(&[0.8])), None, "75 % seulement");
        assert_eq!(choose(&style, 500.0, REACH, drawing(&[0.1, 0.4, 0.2, 1.0])), Some((Way::Left, 1.5)));
        assert_eq!(choose(&style, 700.0, REACH, drawing(&[0.1, 0.9, 0.0])), Some((Way::Forward, 0.5)));
        assert_eq!(choose(&style, 300.0, REACH, drawing(&[0.1, 0.9, 0.0])), Some((Way::Back, 0.25)));
    }

    #[test]
    fn a_sidestep_turns_around_the_foe() {
        // L'adversaire est au nord : la gauche est à l'ouest.
        let (feet, foe) = ([0.0; 3], [0.0, 500.0, 0.0]);
        let left = Way::Left.goal(feet, foe, 100.0);
        let right = Way::Right.goal(feet, foe, 100.0);
        assert!(left[0] < -90.0 && right[0] > 90.0, "{left:?} {right:?}");
        assert!((flat(left, foe) - 500.0).abs() < 0.1);
        assert_eq!(Way::Back.goal(feet, foe, 100.0), [0.0, -100.0, 0.0]);
        // Tout près, on ne passe pas dans son dos.
        assert!(Way::Left.goal(feet, [0.0, 80.0, 0.0], 400.0)[1] < 80.0);
    }

    #[test]
    fn whoever_stops_fighting_stops_moving() {
        let mut tactics = Tactics::default();
        tactics.steps.insert(1, Step::Going(1.0, [0.0; 3], 100.0));
        tactics.steps.insert(2, Step::Rest(1.0));
        assert_eq!(tactics.forget(&HashSet::from([2]), 0.1), [1]);
        assert_eq!(tactics.steps.len(), 1);
    }
}
