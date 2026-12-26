//! Les compagnons du joueur : contre qui ils se battent, et ce qui les retient de mourir.
//!
//! `SetPlayerTeammate` dit qui en est (31 appels). Le reste vient des règles du jeu : un compagnon prend
//! part aux combats du joueur, ne rend pas les coups qu'il reçoit de lui, et hors du mode Hardcore
//! ([`super::hardcore`]) il ne meurt pas — il tombe, et se relève une fois le danger passé.

use super::Machine;

/// Part de sa santé qu'un compagnon retrouve chaque seconde hors du combat. Leurs scripts la rendent
/// d'un coup à la fin d'un combat (`OnCombatEnd`), sauf à celui qui était à terre.
const MENDING: f32 = 0.05;

impl Machine {
    /// Les compagnons du moment, dans un ordre stable.
    pub fn teammates(&self) -> Vec<u32> {
        let mut party: Vec<u32> = self.ledger.teammates.iter().copied().collect();
        party.sort_unstable();
        party
    }

    /// Le joueur ou l'un des siens.
    pub(super) fn in_party(&self, who: u32) -> bool {
        who != 0 && (who == self.player_form || self.is_teammate(who))
    }

    /// Ceux qui s'en prennent au joueur ou aux siens, et ceux que les siens combattent déjà.
    pub fn party_foes(&self) -> Vec<u32> {
        let mut foes: Vec<u32> = self
            .fighters()
            .into_iter()
            .filter_map(|(actor, target)| match (self.in_party(actor), self.in_party(target)) {
                (false, true) => Some(actor),
                (true, false) => Some(target),
                _ => None,
            })
            .filter(|&foe| self.can_target(foe))
            .collect();
        foes.sort_unstable();
        foes.dedup();
        foes
    }

    /// Lui a-t-on dit d'attaquer à vue ? Chaque compagnon le note dans son propre script.
    pub fn is_aggressive(&self, who: u32) -> bool {
        self.local(who, "FollowerSwitchAggressive") != 0.0
    }

    /// Une variable du script de ce personnage, par son nom. Zéro s'il ne la tient pas.
    pub fn local(&self, form: u32, name: &str) -> f32 {
        let routine = self.script_of(form).and_then(|script| self.routines.get(&script));
        let slot = routine.and_then(|r| r.variables.iter().position(|v| v.name.eq_ignore_ascii_case(name)));
        slot.map_or(0.0, |slot| self.variable(form, slot as u16).number())
    }

    /// La façon de se battre qu'un script lui a imposée.
    pub fn manner_of(&self, who: u32) -> Option<u32> {
        self.ledger.manners.get(&who).copied()
    }

    /// Un allié passe l'éponge sur la balle perdue d'un des siens, si un script l'a voulu.
    pub(super) fn forgives(&self, who: u32, attacker: u32) -> bool {
        self.ledger.forgiving.contains(&who) && self.in_party(attacker) && self.combat_target(who) != Some(attacker)
            && !self.hostile_to(who, attacker)
    }

    /// Ce qu'un compagnon peut porter, comme le joueur : 150 livres, et dix de plus par point de Force.
    pub fn burden(&self, who: u32) -> f32 {
        let setting = |name: &str, usual: f32| self.settings.get(name).copied().unwrap_or(usual);
        let strength = self.facts_of(who).and_then(|facts| facts.stats).map_or(5, |stats| stats.strength);
        setting("favdcarryweightsbase", 150.0) + setting("favdcarryweightmult", 10.0) * f32::from(strength)
    }

    /// Celui qui ne peut pas mourir est à terre un moment, et l'on cesse de s'acharner sur lui.
    pub(super) fn fell(&mut self, who: u32) {
        self.combat.health.insert(who, 1.0);
        if !self.is_down(who) {
            self.knock_out(who);
        }
    }

    /// Lui rend de la santé, sans dépasser son plein.
    pub(super) fn mend(&mut self, who: u32, by: f32) {
        if let Some(most) = self.max_health(who) {
            let now = self.health_value(who, false);
            self.combat.health.insert(who, (now + by).min(most));
        }
    }

    /// Hors du combat, les compagnons se remettent.
    pub fn mend_party(&mut self, dt: f32) {
        for who in self.teammates() {
            let Some(most) = self.max_health(who).filter(|_| self.combat_target(who).is_none() && !self.is_dead(who)) else {
                continue;
            };
            if self.health_value(who, false) < most {
                self.mend(who, most * MENDING * dt);
            }
        }
    }
}
