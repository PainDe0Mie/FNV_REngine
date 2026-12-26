//! L'état des membres est un pourcentage, indépendant des PV et de la fatigue.
//! GenericScript assimile une tête à zéro à une commotion. Une partie ancienne,
//! ou un acteur sans blessure, doit donc commencer à 100 sur chaque membre.

use super::{Machine, PlayerState, slumber::Change};
use std::ops::RangeInclusive;

/// Tête, tronc, bras gauche et droit, jambes gauche et droite, cerveau.
pub(super) const LIMBS: RangeInclusive<u32> = 25..=31;

impl PlayerState {
    pub fn limb(&self, code: u32) -> f32 {
        self.values.get(&code).copied().unwrap_or(100.).clamp(0., 100.)
    }
}

impl Machine {
    /// La base est l'intégrité d'un membre sain. Une blessure ne la diminue pas.
    pub fn limb(&self, who: u32, code: u32) -> f32 {
        if !LIMBS.contains(&code) {
            return 100.;
        }
        if who == self.player_form {
            self.player.limb(code)
        } else {
            self.combat.limbs.get(&who).map_or(100., |parts| parts[(code - 25) as usize].clamp(0., 100.))
        }
    }

    /// Dégâts du seul projectile après l'armure. Les PV et les événements
    /// OnHit sont déjà comptés, même si un script a soigné ou blessé la cible.
    pub fn wound(&mut self, who: u32, part: &crate::formats::esm::vats::Part, mut damage: f32, weapon: u32, attacker: u32) {
        let code = u32::from(part.value);
        // Un mort compte encore : c'est ce coup-là qui l'a tué.
        let limb = if LIMBS.contains(&code) { (code - LIMBS.start() + 1) as u16 } else { 0 };
        let mine = attacker == self.player_form && who != attacker;
        if mine && limb > 0 && damage.is_finite() && damage > 0. {
            self.landed(who, weapon, limb, super::feats::Blow::Hit, damage);
        }
        if !LIMBS.contains(&code) || part.health == 0 || !damage.is_finite() || damage <= 0. || self.is_dead(who) {
            return;
        }
        let Some(hp) = self.max_health(who).filter(|&n| n > 0.) else { return };
        if who == self.player_form {
            let factor = self.settings.get("fcombatplayerlimbdamagemult").copied().unwrap_or(0.5);
            damage = self.through_perks(super::point::LIMB_DAMAGE, damage * factor, weapon, attacker);
        }
        let capacity = hp * f32::from(part.health) / 100.;
        if damage > 0. {
            let old = self.limb(who, code);
            self.change_limb(who, code, Change::Heal(-100. * damage / capacity));
            if old > 0. && self.limb(who, code) == 0. {
                if mine {
                    self.landed(who, weapon, limb, super::feats::Blow::Crippled, 0.);
                } else if who == self.player_form {
                    self.tally(super::feats::stat::CRIPPLED, 1.);
                }
                println!("[Combat] {who:08X} perd l'usage du membre {}.", part.name);
            }
            self.combat.struck.push((who, part.kind));
            self.combat.touched.insert(who, part.kind);
        }
    }

    pub(super) fn change_limb(&mut self, who: u32, code: u32, change: Change) {
        if !LIMBS.contains(&code) || self.is_dead(who) || (who != self.player_form && self.facts_of(who).is_none()) {
            return;
        }
        let current = self.limb(who, code);
        let next = match change {
            Change::Set(v) | Change::Force(v) => v,
            Change::Add(by) | Change::Heal(by) => current + by,
        };
        if !next.is_finite() {
            return;
        }
        let next = next.clamp(0., 100.);
        if next == current {
            return;
        }
        if who == self.player_form {
            if next == 100. {
                self.player.values.remove(&code);
            } else {
                self.player.values.insert(code, next);
            }
        } else {
            let parts = self.combat.limbs.entry(who).or_insert([100.; 7]);
            parts[(code - 25) as usize] = next;
            if *parts == [100.; 7] {
                self.combat.limbs.remove(&who);
            }
        }
    }

    /// Le jeu donne un seul facteur par état, jamais le produit des deux.
    /// Une jambe blessée mais encore valide ne ralentit pas la marche.
    pub fn stride_factor(&self, who: u32) -> f32 {
        let (key, fallback) = match (self.limb(who, 29) == 0., self.limb(who, 30) == 0.) {
            (false, false) => return 1.,
            (true, true) => ("fmovetwocrippledlegsspeedmult", 0.75),
            _ => ("fmoveonecrippledlegspeedmult", 0.85),
        };
        self.settings.get(key).copied().filter(|n| n.is_finite() && *n >= 0.).unwrap_or(fallback)
    }

    pub(super) fn mend_limbs(&mut self, who: u32) {
        if who == self.player_form {
            for code in LIMBS {
                self.player.values.remove(&code);
            }
        } else {
            self.combat.limbs.remove(&who);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::formats::esm::EsmContents;

    #[test]
    fn legs_only_slow_at_zero_and_use_the_games_settings() {
        let mut esm = EsmContents::default();
        esm.settings.insert("fmoveonecrippledlegspeedmult".into(), 0.7);
        esm.settings.insert("fmovetwocrippledlegsspeedmult".into(), 0.4);
        let mut m = Machine::load(&esm);
        let p = m.player_form();
        for (left, right, gain) in [
            (100., 1., 1.), (0., 5., 0.7), (10., 0., 0.7), (0., 0., 0.4), (100., 100., 1.),
        ] {
            m.change_limb(p, 29, Change::Set(left));
            m.change_limb(p, 30, Change::Set(right));
            assert_eq!(m.stride_factor(p), gain);
            assert_eq!(m.stride_factor(0xdef), 1.);
        }
    }
}
