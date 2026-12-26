//! Ce que savent faire les autres au corps à corps : frapper fort, et parer.
//!
//! Leur style de combat (`CSTY`) en donne les chances. Un homme pare 30 fois sur cent et porte un coup
//! puissant sur quatre ; un écorcheur ne pare jamais, et un coup sur deux est puissant. Les règles sont
//! celles du joueur, voir [`crate::brawl`].
//!
//! La garde se lève quand un coup part vers eux, une seule fois par coup : c'est ce que dit le nom du
//! champ, « Block % chance ». Le plugin ne donne pas le temps qu'elle tient ; nous prenons celui de
//! `Hold Timer`, le seul de la fiche qui n'aille pas à un déplacement.

use std::collections::HashMap;

use crate::App;
use crate::brawl::{MELEE, RAISING, UNARMED, held_back, in_front};
use crate::formats::esm::combat_style::CombatStyle;
use crate::hostiles::roll;
use crate::render::world::arsenal::Swing;

/// D'aussi loin, on voit venir un coup.
const WARY: f32 = 220.0;

#[derive(Debug, Clone, Copy, Default)]
struct Guard {
    /// De baissée (0) à levée (1).
    level: f32,
    /// Combien de temps elle tient encore.
    left: f32,
    /// Il a déjà choisi, pour le coup qui arrive.
    settled: bool,
}

/// Les gardes de ceux qui se battent de près.
#[derive(Debug, Default)]
pub(crate) struct Guards(HashMap<u32, Guard>);

impl Guards {
    /// Le temps qu'il lui faut avant de pouvoir frapper.
    pub(crate) fn busy(&self, actor: u32) -> f32 {
        self.0.get(&actor).map_or(0.0, |guard| guard.left.max(guard.level * RAISING))
    }

    /// Une image de la garde de `actor`. `chance` n'est regardée qu'au moment où un coup part vers lui.
    fn tick(&mut self, actor: u32, coming: bool, chance: f32, drawn: f32, hold: (f32, f32), dt: f32) -> f32 {
        let guard = self.0.entry(actor).or_default();
        if !coming {
            guard.settled = false;
        } else if !std::mem::replace(&mut guard.settled, true) && drawn < chance {
            guard.left = RAISING + hold.0 + (hold.1 - hold.0) * (drawn / chance);
        }
        guard.left = (guard.left - dt).max(0.0);
        let goal = if guard.left > 0.0 { 1.0 } else { 0.0 };
        guard.level += (goal - guard.level).clamp(-dt / RAISING, dt / RAISING);
        guard.level
    }

    fn up(&self, actor: u32) -> bool {
        self.0.get(&actor).is_some_and(|guard| guard.level >= 1.0)
    }
}

impl App {
    /// Un tirage dans [0, 1[ propre à cet habitant et à cet instant.
    fn whim(&self, actor: u32, of: u32) -> f32 {
        roll(self.scene.machine.clock().to_bits() ^ actor.rotate_left(13), of)
    }

    /// Un coup de près part vers lui, du joueur ou d'un autre.
    fn threatened(&self, actor: u32, feet: [f32; 3]) -> bool {
        let gap = |at: [f32; 3]| (0..3).map(|k| (at[k] - feet[k]).powi(2)).sum::<f32>().sqrt();
        self.hostiles.struck_at(actor) || self.brawling() && self.striking() && gap(self.player.feet) < WARY
    }

    /// Une image de sa garde, s'il se bat de près.
    pub(crate) fn keep_guard(&mut self, actor: u32, style: &CombatStyle, feet: [f32; 3], dt: f32) {
        // Pris dans son propre coup, il ne peut pas parer.
        let free = self.scene.cast_here().is_some_and(|cast| cast.can_guard(actor) && cast.gesture_left(actor) <= 0.0);
        let coming = self.threatened(actor, feet);
        let chance = if free { f32::from(style.block) / 100.0 } else { 0.0 };
        let drawn = self.whim(actor, 90);
        let level = self.hostiles.guards.tick(actor, coming, chance, drawn, style.hold, dt);
        if let Some(cast) = self.scene.cast_here() {
            cast.guard(actor, level);
        }
    }

    /// Ceux qui ne se battent plus baissent la garde.
    pub(crate) fn drop_guards(&mut self, still: &std::collections::HashSet<u32>) {
        let gone: Vec<u32> = self.hostiles.guards.0.keys().filter(|actor| !still.contains(actor)).copied().collect();
        for actor in gone {
            self.hostiles.guards.0.remove(&actor);
            if let Some(cast) = self.scene.cast_here() {
                cast.guard(actor, 0.0);
            }
        }
    }

    /// Le geste de son attaque de près, et ce qui multiplie ses dégâts.
    pub(crate) fn blow_of(&mut self, actor: u32, style: &CombatStyle) -> (Swing, f32) {
        let (strong, which) = (self.whim(actor, 91) * 100.0 < f32::from(style.power), self.whim(actor, 92));
        let data = self.scene.contents.clone();
        let Some(cast) = self.scene.cast_here() else { return (Swing::default(), 1.0) };
        if strong && let Some((lunge, swing)) = cast.power(actor, style.lunges, which) {
            let bonus = lunge.bonus(&data);
            println!("[Combat] {actor:08X} porte un coup puissant ({lunge:?}), dégâts x{bonus}.");
            return (swing, bonus);
        }
        (cast.attack(actor).unwrap_or_default(), 1.0)
    }

    /// Ce qui reste d'un coup de près porté à `target` depuis `from`, entre 0 et 1, une fois paré.
    pub(crate) fn ward(&mut self, target: u32, from: [f32; 3]) -> f32 {
        if !self.hostiles.guards.up(target) {
            return 1.0;
        }
        let Some((head, facing)) = self.scene.cast_here().and_then(|cast| cast.portrait(target)) else { return 1.0 };
        if !in_front(head, [facing[0], facing[1], 0.0], from) {
            return 1.0;
        }
        let held = self.weapon_in_hand(target);
        let weapon = self.scene.contents.weapons.get(&held);
        let sound = weapon.map_or(0, |w| w.sound_block);
        let code = if weapon.is_none_or(|w| w.anim_type == 0) { UNARMED } else { MELEE };
        let base = self.scene.machine.base_of(target);
        let skill = self.scene.contents.resolved_actor(base).and_then(|a| a.stats).map_or(0.0, |stats| stats.skill(code));
        let kept = held_back(&self.scene.contents, skill);
        self.audio.play_at(sound, head);
        if let Some(cast) = self.scene.cast_here() {
            cast.recoil(target);
        }
        println!("[Combat] {target:08X} pare : {:.0} % du coup retenus.", kept * 100.0);
        1.0 - kept
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_guard_answers_each_blow_once() {
        let mut guards = Guards::default();
        let mut tick = |coming, drawn, dt| guards.tick(1, coming, 0.3, drawn, (0.5, 1.5), dt);
        assert_eq!(tick(true, 0.9, 0.1), 0.0, "il n'a pas paré");
        assert_eq!(tick(true, 0.0, 0.1), 0.0, "et ne se ravise pas");
        tick(false, 0.0, 0.1);
        assert_eq!(tick(true, 0.0, 0.1), 0.5);
        assert_eq!(tick(true, 0.9, 0.1), 1.0);
        assert!(tick(false, 0.9, 0.3) == 1.0 && tick(false, 0.9, 0.3) == 0.0, "elle retombe d'elle-même");
        assert_eq!(guards.busy(1), 0.0);
    }

    #[test]
    fn who_never_blocks_never_blocks() {
        let mut guards = Guards::default();
        assert_eq!(guards.tick(1, true, 0.0, 0.0, (0.5, 1.5), 1.0), 0.0);
    }
}
