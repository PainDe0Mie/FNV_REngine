//! Se mettre à couvert, le temps de recharger ou de souffler.
//!
//! Le style de combat dit avec quelle chance (`CSSD`+4 : 100 pour les tireurs ordinaires, 50 pour un
//! pillard), jusqu'où chercher (+0, 2 048 et 1 024 unités) et combien de temps attendre (+8). Les endroits
//! viennent du plan de marche, voir [`cover`](crate::formats::esm::cover) ; là où il n'en signale pas, le
//! premier point que l'adversaire ne voit pas fait l'affaire.
//!
//! Les moments choisis — l'arme vide, ou la moitié de la santé perdue — sont une approximation : le
//! plugin ne dit pas quand l'exécutable y pense.

use super::ELBOW_ROOM;
use crate::App;
use crate::formats::esm::combat_style::CombatStyle;
use crate::hostiles::{flat, raise};

/// On ne court pas plus loin pour recharger, quoi qu'en dise le style, en unités de chemin.
const DASH: f32 = 700.0;
/// Et l'on n'y retourne pas avant, en secondes.
const RESPITE: f32 = 10.0;
/// Rayons lancés au plus pour choisir un abri.
const LOOKS: usize = 12;
/// Trop près, l'adversaire fait le tour de n'importe quel mur.
const CLOSE: f32 = 250.0;
/// À cette distance de son abri, il y est.
const REACHED: f32 = 30.0;
/// Le temps qu'il se donne pour y arriver.
const PATIENCE: f32 = 6.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Shelter {
    goal: [f32; 3],
    /// Le temps qu'il y passera une fois arrivé.
    stay: f32,
    /// Le temps qu'il lui reste pour l'atteindre.
    patience: f32,
    there: bool,
}

/// `at` et ses abords, de part et d'autre de la ligne qui le joint à `foe` : on ne s'arrête jamais au
/// point exact, et un abri large d'un point découvrait quatre fois sur cinq celui qui l'atteignait.
fn beside(at: [f32; 3], foe: [f32; 3]) -> [[f32; 3]; 3] {
    let (dx, dy) = (foe[0] - at[0], foe[1] - at[1]);
    let length = dx.hypot(dy).max(1.0);
    [0.0, REACHED, -REACHED].map(|aside| [at[0] - dy / length * aside, at[1] + dx / length * aside, at[2]])
}

impl App {
    /// `actor` va se mettre à couvert de `foe`, si son style l'y pousse et si un abri s'offre.
    pub(crate) fn take_cover(
        &mut self, actor: u32, style: &CombatStyle, feet: [f32; 3], foe: [f32; 3], residents: &[(u32, [f32; 3])],
    ) -> bool {
        let tactics = &mut self.hostiles.tactics;
        if tactics.shelters.contains_key(&actor) || tactics.winded.get(&actor).is_some_and(|&wait| wait > 0.0) {
            return false;
        }
        tactics.winded.insert(actor, RESPITE);
        if style.dodge == 0 || tactics.draw(actor) * 100.0 >= style.cover || flat(feet, foe) < CLOSE {
            return false;
        }
        let stay = tactics.within(actor, style.hide);
        let Some(goal) = self.shelter(actor, feet, foe, style.cover_radius.min(DASH), residents) else { return false };
        println!("[Combat] {actor:08X} se met à couvert, à {:.0} unités.", flat(feet, goal));
        self.drop_footwork(actor);
        self.hostiles.tactics.shelters.insert(actor, Shelter { goal, stay, patience: PATIENCE, there: false });
        true
    }

    /// L'abri le plus proche d'où `foe` ne le verrait pas.
    fn shelter(
        &mut self, actor: u32, feet: [f32; 3], foe: [f32; 3], span: f32, residents: &[(u32, [f32; 3])],
    ) -> Option<[f32; 3]> {
        let contents = self.scene.contents.clone();
        let space = match self.scene.here {
            0 => contents.worldspace_by_editor_id(&self.opts.world.worldspace).map_or(0, |world| world.form_id),
            cell => cell,
        };
        // Ce qu'il peut atteindre à pied sans passer sous le nez de l'autre.
        let places = self.scene.cast_here()?.within(feet, span, |at| flat(at, foe) > CLOSE);
        let reachable = |at: [f32; 3]| places.iter().filter(|(place, _)| flat(*place, at) < 160.0).map(|p| p.1).min_by(f32::total_cmp);
        let facing = |at: [f32; 3], toward: [f32; 2]| {
            let (dx, dy) = (foe[0] - at[0], foe[1] - at[1]);
            (dx * toward[0] + dy * toward[1]) / dx.hypot(dy).max(1.0) > 0.5
        };
        let mut built: Vec<([f32; 3], f32)> = contents
            .covers
            .near(space, feet, span)
            .filter(|cover| facing(cover.at, cover.toward) && (cover.at[2] - feet[2]).abs() < 200.0)
            .filter_map(|cover| Some((cover.at, reachable(cover.at)?)))
            .collect();
        built.sort_by(|a, b| a.1.total_cmp(&b.1));
        let mut plain = places.clone();
        plain.sort_by(|a, b| a.1.total_cmp(&b.1));
        // Les triangles voisins disent presque la même chose : on n'en regarde qu'un sur quelques-uns.
        let stride = (plain.len() / LOOKS).max(1);
        let plain = plain.into_iter().step_by(stride).take(LOOKS);
        built.into_iter().take(LOOKS).chain(plain).map(|(at, _)| at).find(|&at| {
            flat(at, foe) > CLOSE
                && !residents.iter().any(|&(who, place)| who != actor && flat(place, at) < ELBOW_ROOM)
                && beside(at, foe).iter().all(|&spot| !self.sees_foe(raise(spot), foe))
        })
    }

    /// Fait vivre l'abri de `actor`. Rend `true` tant qu'il y va ou s'y tient. `busy` : il recharge encore.
    pub(crate) fn keep_cover(&mut self, actor: u32, feet: [f32; 3], foe: [f32; 3], busy: bool, dt: f32) -> bool {
        let Some(mut shelter) = self.hostiles.tactics.shelters.get(&actor).copied() else { return false };
        let arrived = flat(feet, shelter.goal) < REACHED;
        if arrived && !shelter.there {
            shelter.there = true;
            if let Some(cast) = self.scene.cast_here() {
                cast.hunt(actor, None);
            }
        }
        match shelter.there {
            true => shelter.stay -= dt,
            false => shelter.patience -= dt,
        }
        // Pris à revers, ou l'attente finie : il ressort. La poursuite le ramène là d'où il peut tirer.
        let exposed = shelter.there && self.sees_foe(raise(feet), foe);
        let over = match () {
            _ if exposed => Some("on le voit"),
            _ if flat(feet, foe) < CLOSE => Some("l'adversaire est sur lui"),
            _ if shelter.patience <= 0.0 => Some("il ne l'a pas atteint"),
            _ if shelter.there && shelter.stay <= 0.0 && !busy => Some("il a assez attendu"),
            _ => None,
        };
        if let Some(reason) = over {
            println!("[Combat] {actor:08X} quitte son abri : {reason}.");
            self.hostiles.tactics.shelters.remove(&actor);
            return false;
        }
        self.hostiles.tactics.shelters.insert(actor, shelter);
        if let Some(cast) = self.scene.cast_here() {
            match shelter.there {
                true => _ = cast.face(actor, foe, dt),
                false => _ = cast.hunt(actor, Some(shelter.goal)),
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shelter_must_also_hide_both_of_its_sides() {
        // L'adversaire est à l'est : on regarde au nord et au sud de l'abri, à la même hauteur.
        let spots = beside([100.0, 50.0, 8.0], [900.0, 50.0, 70.0]);
        assert_eq!(spots, [[100.0, 50.0, 8.0], [100.0, 80.0, 8.0], [100.0, 20.0, 8.0]]);
    }
}
