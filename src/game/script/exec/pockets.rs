//! Le vol à la tire : ce que le jeu en laisse deviner au joueur, et ce qu'il risque.
//!
//! Les réglages `fPickPocket…` du plugin donnent la chance : la discrétion du voleur pour, celle de la
//! victime et la valeur de l'objet contre. Le plugin n'en écrit que cinq sur huit ; les trois autres
//! restent à zéro, sauf le minimum, que nous plaçons à [`LEAST`].

use super::*;

const SNEAK: u32 = 42;
/// La chance qui reste au plus maladroit, sur cent.
const LEAST: f32 = 5.0;
/// La discrétion de qui n'a pas de fiche.
const USUAL: f32 = 15.0;

/// Ce qu'on peut tenter sur quelqu'un.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pocket {
    /// Rien : on lui parle.
    Closed,
    Open,
    /// Il nous a déjà pris la main dans sa poche.
    Wary,
}

impl Machine {
    /// Le joueur, accroupi et sans être vu de lui, peut faire les poches de cet habitant.
    pub fn pocket_of(&self, who: u32) -> Pocket {
        let person = self.facts_of(who).is_some_and(|facts| !facts.creature);
        let within = self.is_sneaking(self.player_form) && !self.detects(who, self.player_form);
        if !person || !within || !self.can_act(who) || self.is_teammate(who) || self.combat_target(who).is_some() {
            return Pocket::Closed;
        }
        match self.law.record.wary.contains(&who) {
            true => Pocket::Wary,
            false => Pocket::Open,
        }
    }

    /// La chance de déplacer pour `value` capsules sans qu'il le sente, sur cent.
    fn pocket_chance(&self, who: u32, value: f32) -> f32 {
        let setting = |name: &str, usual: f32| self.settings.get(name).copied().unwrap_or(usual);
        let theirs = self.facts_of(who).and_then(|facts| facts.stats).map_or(USUAL, |stats| stats.skill(SNEAK));
        let chance = setting("fpickpocketactorskillbase", 40.0)
            + setting("fpickpocketactorskillmult", 0.6) * self.player_value(SNEAK)
            + setting("fpickpockettargetskillbase", 0.0)
            + setting("fpickpockettargetskillmult", -0.6) * theirs
            + setting("fpickpocketamountbase", 0.0)
            + setting("fpickpocketamountmult", -0.5) * value;
        let least = setting("fpickpocketminchance", LEAST);
        chance.clamp(least, setting("fpickpocketmaxchance", 85.0).max(least))
    }

    /// Le joueur tente sa chance. `false` : il est pris, et sa victime s'en souviendra.
    pub fn try_pocket(&mut self, who: u32, value: f32) -> bool {
        let (chance, drawn) = (self.pocket_chance(who, value), self.rng.percent());
        println!("[Poches] {who:08X} : {chance:.0} % de chances, tirage {drawn:.0}.");
        if drawn < chance {
            return true;
        }
        self.law.record.wary.insert(who);
        self.effects.push(Effect::Crime(Crime::Pickpocket { victim: who }));
        false
    }

    /// Un objet a changé de poche sans bruit : seule la conscience du joueur le sait.
    pub fn pocketed(&mut self, who: u32) {
        self.pay_for_theft(self.base_of(who), 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::formats::esm::Actor;

    const MARK: u32 = 0x51;

    fn street(creature: bool) -> Machine {
        let mut esm = EsmContents::default();
        esm.bases.insert(MARK, 0x10);
        let mut stats = crate::formats::esm::ActorStats { base_health: 50, level: 1, ..Default::default() };
        stats.skills[10] = 20;
        esm.actors.insert(0x10, Actor { stats: Some(stats), creature, ..Default::default() });
        Machine::load(&esm)
    }

    #[test]
    fn only_a_hidden_thief_reaches_a_pocket() {
        let mut m = street(false);
        assert_eq!(m.pocket_of(MARK), Pocket::Closed, "debout, on lui parle");
        m.set_sneaking(true);
        assert_eq!(m.pocket_of(MARK), Pocket::Open);
        m.set_watchers([MARK].into());
        assert_eq!(m.pocket_of(MARK), Pocket::Closed, "il nous voit");
        let mut dog = street(true);
        dog.set_sneaking(true);
        assert_eq!(dog.pocket_of(MARK), Pocket::Closed);
    }

    #[test]
    fn skill_helps_and_value_betrays() {
        let mut m = street(false);
        m.set_actor_value(SNEAK, 50.0);
        assert_eq!(m.pocket_chance(MARK, 0.0), 58.0);
        assert_eq!(m.pocket_chance(MARK, 20.0), 48.0);
        assert_eq!(m.pocket_chance(MARK, 5000.0), LEAST);
        m.set_actor_value(SNEAK, 100.0);
        assert_eq!(m.pocket_chance(MARK, 0.0), 85.0, "jamais à coup sûr");
    }

    #[test]
    fn a_clumsy_thief_is_caught_and_remembered() {
        let mut m = street(false);
        m.set_sneaking(true);
        let caught = (0..400).any(|_| !m.try_pocket(MARK, 1000.0));
        assert!(caught && m.pocket_of(MARK) == Pocket::Wary);
        assert!(m.drain_effects().contains(&Effect::Crime(Crime::Pickpocket { victim: MARK })));
        m.judge(Crime::Pickpocket { victim: MARK }, &[]);
        assert_eq!(m.combat_target(MARK), Some(m.player_form()));
    }
}
