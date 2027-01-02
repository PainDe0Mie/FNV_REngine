//! Ceux qui fuient : le courage de chacun, et où il court.
//!
//! La confiance est dans l'`AIDT` de l'acteur (octet 1), en cinq degrés : 607 lâches, 157 prudents, 1 630
//! dans la moyenne, 1 293 braves et 1 707 téméraires. Le plugin donne à trois d'entre eux un seuil
//! (`fConfidenceCautious` 0,375, `fConfidenceAverage` 0,1875, `fConfidenceBrave` 0,0375) ; le lâche fuit
//! toujours et le téméraire jamais. `fCombatConfidenceModifierMin` et `Max` (−0,25 et 1) déplacent ce
//! seuil selon la menace.
//!
//! La formule de l'exécutable n'est pas connue. On compare ici la part de santé qui reste à ce seuil,
//! grandi quand l'adversaire est plus fort que soi et rétréci quand il l'est moins : c'est une
//! approximation, mais ses quatre nombres sont ceux du jeu.

use crate::App;
use crate::hostiles::{flat, raise};
use std::collections::{HashMap, HashSet};

/// Le degré de confiance de qui ne se bat jamais, et de qui ne fuit jamais.
const COWARDLY: u8 = 0;
const FOOLHARDY: u8 = 4;
/// Un refuge ne vaut le trajet que s'il éloigne d'autant.
const GAIN: f32 = 150.0;
/// Il fait ce détour pour rejoindre quelqu'un des siens.
const COMPANY: f32 = 500.0;
/// Acculé et l'adversaire à cette distance, il se défend.
const AT_BAY: f32 = 400.0;
/// Le temps qu'il fait face avant de chercher de nouveau une issue, en secondes.
const DEFIANCE: f32 = 3.0;
/// Temps entre deux choix de refuge.
const RETHINK: f32 = 1.0;

#[derive(Debug, Clone, Copy, PartialEq)]
struct Flight {
    goal: Option<[f32; 3]>,
    /// Temps avant de choisir un autre refuge.
    rethink: f32,
    /// Depuis combien de temps son adversaire ne le voit plus.
    hidden: f32,
}

#[derive(Debug, Default)]
pub(crate) struct Flights {
    away: HashMap<u32, Flight>,
    /// Ceux qui n'ont pas trouvé d'issue, et le temps avant qu'ils en cherchent une autre.
    bay: HashMap<u32, f32>,
}

impl Flights {
    /// `ForceFlee` : il s'enfuit, courageux ou non.
    pub(crate) fn force(&mut self, actor: u32) {
        self.bay.remove(&actor);
        self.away.entry(actor).or_insert(Flight { goal: None, rethink: 0.0, hidden: 0.0 });
    }

    pub(crate) fn away(&self, actor: u32) -> bool {
        self.away.contains_key(&actor)
    }

    pub(crate) fn forget(&mut self, still: &HashSet<u32>) {
        self.away.retain(|actor, _| still.contains(actor));
        self.bay.retain(|actor, _| still.contains(actor));
    }
}

/// Ce que fait celui qui pourrait fuir.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Nerve {
    /// Il se bat.
    Holds,
    /// Il court, ou se terre.
    Runs,
    /// Il est hors d'atteinte : pour lui, le combat est fini.
    Safe,
}

/// La part de santé sous laquelle il fuit. `threat` : la force de l'adversaire rapportée à la sienne.
fn breaking_point(confidence: u8, threat: f32, setting: impl Fn(&str, f32) -> f32) -> f32 {
    let base = match confidence {
        COWARDLY => return f32::INFINITY,
        1 => setting("fConfidenceCautious", 0.375),
        2 => setting("fConfidenceAverage", 0.1875),
        3 => setting("fConfidenceBrave", 0.0375),
        _ => return 0.0,
    };
    let (least, most) = (setting("fCombatConfidenceModifierMin", -0.25), setting("fCombatConfidenceModifierMax", 1.0));
    base * (1.0 + (threat - 1.0).clamp(least, most))
}

impl App {
    /// Le courage de `actor` devant `foe`, qui se tient en `at`. Le fait courir s'il en manque.
    pub(crate) fn nerve(&mut self, actor: u32, foe: u32, feet: [f32; 3], at: [f32; 3], personal: bool, dt: f32) -> Nerve {
        if !self.hostiles.flights.away(actor) {
            if let Some(wait) = self.hostiles.flights.bay.get_mut(&actor) {
                *wait -= dt;
                if *wait > 0.0 {
                    return Nerve::Holds;
                }
                self.hostiles.flights.bay.remove(&actor);
            }
            if !self.breaks(actor, foe, feet, personal) {
                return Nerve::Holds;
            }
            if self.refuge(actor, feet, at).is_none() && flat(feet, at) < AT_BAY {
                self.hostiles.flights.bay.insert(actor, DEFIANCE);
                return Nerve::Holds;
            }
            println!("[Combat] {actor:08X} prend la fuite.");
            self.scene.machine.cry(actor, "Flee");
            self.drop_footwork(actor);
            self.hostiles.flights.away.insert(actor, Flight { goal: None, rethink: 0.0, hidden: 0.0 });
        }
        let seen = self.sees_foe(raise(feet), at);
        let data = &self.scene.contents;
        let (inside, outside) = (data.setting("fFleeDistanceInterior", 3_000.0), data.setting("fFleeDistanceExterior", 5_000.0));
        let enough = if self.scene.here == 0 { outside } else { inside };
        let (near, wait) = (data.setting("fCombatFleeNormalDistance", 1_400.0), data.setting("fCombatFleeWaitTime", 30.0));
        let Some(flight) = self.hostiles.flights.away.get_mut(&actor) else { return Nerve::Holds };
        flight.hidden = if seen { 0.0 } else { flight.hidden + dt };
        flight.rethink -= dt;
        let far = flat(feet, at);
        if far >= enough || flight.hidden >= wait {
            self.hostiles.flights.away.remove(&actor);
            println!("[Combat] {actor:08X} est à l'abri.");
            return Nerve::Safe;
        }
        let there = flight.goal.is_none_or(|goal| flat(goal, feet) < 48.0);
        // Hors de vue et assez loin, il ne bouge plus.
        let settled = !seen && far >= near && there;
        let mut goal = if there { None } else { flight.goal };
        if goal.is_none() && !settled && flight.rethink <= 0.0 {
            flight.rethink = RETHINK;
            goal = self.refuge(actor, feet, at);
            if goal.is_none() && far < AT_BAY {
                // Plus d'issue : il fait face.
                self.hostiles.flights.away.remove(&actor);
                self.hostiles.flights.bay.insert(actor, DEFIANCE);
                return Nerve::Holds;
            }
        }
        if let Some(flight) = self.hostiles.flights.away.get_mut(&actor) {
            flight.goal = goal;
        }
        if let Some(cast) = self.scene.cast_here() {
            cast.hunt(actor, goal);
        }
        Nerve::Runs
    }

    /// Un point du plan de marche plus loin de `foe`, qu'on rejoint sans passer près de lui, et auprès des
    /// siens s'il y en a.
    fn refuge(&mut self, actor: u32, feet: [f32; 3], foe: [f32; 3]) -> Option<[f32; 3]> {
        let span = self.scene.contents.setting("fCombatFleeNormalDistance", 1_400.0) * 2.0;
        let far = flat(feet, foe);
        let machine = &self.scene.machine;
        let friends: Vec<[f32; 3]> = self
            .residents()
            .into_iter()
            .filter(|&(who, _)| who != actor && machine.can_act(who) && machine.helps(who, actor))
            .map(|(_, at)| at)
            .collect();
        let cast = self.scene.cast_here()?;
        let places = cast.within(feet, span, |at| flat(at, foe) > far * 0.7);
        // Le plus loin de lui ; à distance égale, le moins de chemin.
        let friendly = |at: [f32; 3]| friends.iter().any(|&friend| flat(friend, at) < COMPANY);
        let worth = |&(at, way): &([f32; 3], f32)| flat(at, foe) - way * 0.25 + if friendly(at) { COMPANY } else { 0.0 };
        let best = places.into_iter().max_by(|a, b| worth(a).total_cmp(&worth(b)))?;
        (flat(best.0, foe) > far + GAIN).then_some(best.0)
    }

    /// Le combat tourne-t-il trop mal pour lui ? `personal` : son style ne lui fait compter que sa peau,
    /// pas ses compagnons.
    fn breaks(&self, actor: u32, foe: u32, feet: [f32; 3], personal: bool) -> bool {
        let machine = &self.scene.machine;
        let confidence = machine.confidence(actor);
        if confidence == COWARDLY || confidence >= FOOLHARDY {
            return confidence == COWARDLY;
        }
        let setting = |name: &str, fallback| self.scene.contents.setting(name, fallback);
        let health = machine.health_fraction(actor);
        // Au plus effrayant, la menace n'y peut rien : inutile de compter les forces.
        if health >= breaking_point(confidence, f32::INFINITY, setting) {
            return false;
        }
        let strength = |who: u32| match who == machine.player_form() {
            true => self.character.health,
            false => machine.health_left(who),
        };
        let near = setting("fCombatFleeMaxAllyDistance", 3_000.0);
        let residents = self.residents();
        let side: f32 = machine
            .fighters()
            .into_iter()
            .filter(|&(who, against)| who == actor || (!personal && against == foe))
            .filter(|(who, _)| residents.iter().any(|(r, at)| r == who && flat(*at, feet) <= near))
            .map(|(who, _)| strength(who))
            .sum();
        health < breaking_point(confidence, strength(foe) / side.max(1.0), setting)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn courage_moves_the_breaking_point() {
        let at = |confidence, threat| breaking_point(confidence, threat, |_, fallback| fallback);
        assert_eq!(at(0, 0.1), f32::INFINITY, "un lâche fuit toujours");
        assert_eq!(at(4, 100.0), 0.0, "un téméraire jamais");
        assert_eq!(at(2, 1.0), 0.1875);
        // Devant bien plus fort que soi, le double ; devant plus faible, un quart de moins.
        assert_eq!(at(2, 6.0), 0.375);
        assert_eq!(at(1, 0.2), 0.375 * 0.75);
        assert!(at(3, 1.0) < at(2, 1.0));
    }

    #[test]
    #[ignore = "nécessite les données Steam de Fallout New Vegas"]
    fn installed_actors_have_their_own_courage() {
        let esm = crate::formats::esm::load(&crate::vfs::installed_data().join("FalloutNV.esm")).unwrap();
        let mut counts = [0; 5];
        for actor in esm.actors.values() {
            counts[usize::from(actor.confidence.min(4))] += 1;
        }
        assert_eq!(counts, [607, 157, 1630, 1293, 1707]);
        assert_eq!(esm.setting("fConfidenceCautious", 0.0), 0.375);
    }
}
