//! Les exploits du joueur : les statistiques de l'onglet « Général », et les défis qui les suivent.
//!
//! Ce qui se passe en jeu arrive par une poignée de fonctions — `tally`, `landed`, `slew`, `employed`,
//! `gathered`, `found`. Chacune fait avancer les défis que cela concerne.

use super::*;
use crate::formats::esm::challenges::{Aim, Challenge, Challenges};

/// Les numéros des statistiques, ceux de `sMiscStat000` à `sMiscStat042`.
pub mod stat {
    pub const QUESTS: u16 = 0;
    pub const PLACES: u16 = 1;
    pub const PEOPLE: u16 = 2;
    pub const CREATURES: u16 = 3;
    pub const LOCKS: u16 = 4;
    pub const COMPUTERS: u16 = 5;
    pub const STIMPAKS: u16 = 6;
    pub const RAD_X: u16 = 7;
    pub const RAD_AWAY: u16 = 8;
    pub const CHEMS: u16 = 9;
    pub const ADDICTIONS: u16 = 10;
    pub const BOOKS: u16 = 15;
    pub const STIMPAK_HEALTH: u16 = 16;
    pub const FOOD_HEALTH: u16 = 18;
    pub const WATER: u16 = 19;
    pub const DOCTOR_BAGS: u16 = 26;
    pub const CHALLENGES: u16 = 27;
    pub const CRIPPLED: u16 = 30;
    pub const CRAFTED: u16 = 32;
    pub const REPAIRED: u16 = 34;
    pub const SLAIN: u16 = 35;
    pub const DISMEMBERED: u16 = 36;
    pub const BARTERED: u16 = 39;
    pub const ROULETTE: u16 = 40;
    pub const BLACKJACK: u16 = 41;
    pub const SLOTS: u16 = 42;
    pub const COUNT: u16 = 43;
}

/// Ce que le coup du joueur a fait de remarquable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Blow {
    Hit = 0,
    Critical = 1,
    Crippled = 3,
}

/// Ce que le joueur a accompli. Fait partie de lui, donc de sa sauvegarde.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Feats {
    pub stats: HashMap<u16, f32>,
    pub progress: HashMap<u32, f32>,
    /// Combien de fois chaque défi est réussi.
    pub done: HashMap<u32, u32>,
    unlocked: HashSet<u32>,
    /// Ceux qu'un script empêche de recommencer.
    settled: HashSet<u32>,
    /// Les récompenses gagnées pas encore données.
    due: Vec<u32>,
}

impl Feats {
    /// On peut encore le réussir, ou le réussir encore.
    pub fn is_open(&self, challenge: &Challenge) -> bool {
        let first = !self.done.contains_key(&challenge.form);
        let again = challenge.recurring && !self.settled.contains(&challenge.form);
        (!challenge.locked || self.unlocked.contains(&challenge.form)) && (first || again)
    }

    /// Il a sa place dans le Pip-Boy : commencé, ou réussi.
    pub fn is_known(&self, challenge: &Challenge) -> bool {
        self.done.contains_key(&challenge.form) || self.is_open(challenge)
    }
}

pub(super) struct Contest {
    all: Arc<Challenges>,
    /// « Progression de défi », « Défi réussi ».
    texts: [String; 2],
}

impl Contest {
    pub(super) fn new(esm: &EsmContents) -> Self {
        let text = |setting, usual| esm.text(setting, usual).to_string();
        let texts = [text("sChallengeProgress", "Progression de défi"), text("sChallengeComplete", "Défi réussi")];
        Self { all: Arc::new(esm.challenges.clone()), texts }
    }
}

impl Machine {
    /// Fait avancer de `by` les défis que `concerns` désigne.
    fn advance(&mut self, by: f32, concerns: impl Fn(&Self, &Challenge) -> bool) {
        if by <= 0.0 || !by.is_finite() {
            return;
        }
        let contest = self.contest.all.clone();
        for challenge in &contest.all {
            if !self.player.feats.is_open(challenge) || !concerns(self, challenge) {
                continue;
            }
            let before = self.player.feats.progress.get(&challenge.form).copied().unwrap_or(0.0);
            let now = before + by;
            let [progress, complete] = &self.contest.texts;
            if now < challenge.goal {
                self.player.feats.progress.insert(challenge.form, now);
                let step = |at: f32| (at / challenge.interval).floor();
                if challenge.interval > 0.0 && step(now) > step(before) {
                    let text = format!("{progress} : {} ({:.0}/{:.0})", challenge.name, now.floor(), challenge.goal);
                    self.effects.push(Effect::Message(text));
                }
                continue;
            }
            self.effects.push(Effect::Message(format!("{complete} : {}", challenge.name)));
            *self.player.feats.done.entry(challenge.form).or_default() += 1;
            // Un seul coup n'en fait pas réussir deux d'affilée : le surplus est perdu.
            let left = if challenge.recurring { 0.0 } else { challenge.goal };
            self.player.feats.progress.insert(challenge.form, left);
            if challenge.script != 0 {
                self.player.feats.due.push(challenge.script);
            }
            self.tally(stat::CHALLENGES, 1.0);
        }
    }

    /// Donne les récompenses gagnées depuis la dernière image. Pas sur le moment : un défi se réussit souvent
    /// au milieu d'un autre script, dont il ne faut pas emprunter les variables.
    pub(super) fn hand_out(&mut self) {
        for script in std::mem::take(&mut self.player.feats.due) {
            self.budget = self.ceiling;
            self.run_effect(script, &Event::ScriptEffectStart, Vec::new(), 0.0);
        }
    }

    /// Une statistique du joueur monte.
    pub fn tally(&mut self, stat: u16, by: f32) {
        if by > 0.0 && by.is_finite() {
            *self.player.feats.stats.entry(stat).or_default() += by;
            self.advance(by, |_, challenge| challenge.aim == Aim::Tally(stat));
        }
    }

    /// `wanted` est vide, ou désigne `form` : lui-même, ou une liste où il est.
    fn named(&self, wanted: u32, form: u32) -> bool {
        wanted == 0 || wanted == form || self.talk.form_lists.contains(wanted, form)
    }

    /// L'arme qu'il fallait. Les poings n'ont pas de fiche : zéro, et la compétence « À mains nues ».
    fn armed_for(&self, challenge: &Challenge, weapon: u32) -> bool {
        const UNARMED: u32 = 45;
        let skill = self.body.magic.weapon_skills.get(&weapon).copied().unwrap_or(if weapon == 0 { UNARMED } else { 0 });
        (challenge.skill == 0 || u32::from(challenge.skill) == skill)
            && (challenge.weapon == 0 || f32::from(challenge.weapon) == self.weapon_kind_of(weapon))
            && self.named(challenge.weapons, weapon)
    }

    fn aimed_at(&self, challenge: &Challenge, who: u32) -> bool {
        self.named(challenge.target, who) || self.named(challenge.target, self.base_of(who))
    }

    /// Le joueur a touché `who`. `limb` compte de un, la tête, à six ; zéro pour le corps entier, dont l'appel
    /// vient en plus de celui du membre.
    pub(super) fn landed(&mut self, who: u32, weapon: u32, limb: u16, blow: Blow, damage: f32) {
        self.advance(1.0, |m, challenge| {
            let Aim::Strike { limb: wanted, feat } = challenge.aim else { return false };
            let place = wanted == limb || (wanted == 0 && blow == Blow::Crippled);
            feat == blow as u16 && place && m.armed_for(challenge, weapon) && m.aimed_at(challenge, who)
        });
        self.advance(damage, |m, challenge| {
            challenge.aim == Aim::Damage { limb } && blow == Blow::Hit && m.armed_for(challenge, weapon) && m.aimed_at(challenge, who)
        });
    }

    /// Le joueur a tué quelqu'un.
    pub(super) fn slew(&mut self, who: u32, weapon: u32) {
        let creature = self.facts_of(who).is_some_and(|actor| actor.creature);
        self.tally(if creature { stat::CREATURES } else { stat::PEOPLE }, 1.0);
        self.tally(stat::SLAIN, 1.0);
        let breed = self.contest.all.breeds.get(&self.base_of(who)).copied();
        self.advance(1.0, |m, challenge| {
            let prey = match challenge.aim {
                Aim::Kill => true,
                Aim::Breed(wanted) => breed == Some(wanted),
                _ => false,
            };
            prey && m.armed_for(challenge, weapon) && m.aimed_at(challenge, who)
        });
    }

    pub(super) fn employed(&mut self, item: u32) {
        self.advance(1.0, |m, challenge| challenge.aim == Aim::Use && challenge.target != 0 && m.named(challenge.target, item));
    }

    pub(super) fn gathered(&mut self, item: u32, count: i32) {
        self.advance(count as f32, |m, challenge| {
            challenge.aim == Aim::Gather && challenge.target != 0 && m.named(challenge.target, item)
        });
    }

    /// Le joueur découvre ce lieu.
    pub fn found(&mut self, marker: u32) {
        self.tally(stat::PLACES, 1.0);
        self.advance(1.0, |m, challenge| {
            let sought = if challenge.target != 0 { challenge.target } else { challenge.weapons };
            challenge.aim == Aim::Find && sought != 0 && m.named(sought, marker)
        });
    }

    pub(super) fn call_feats(&mut self, func: Func, values: &[Value], raw: &[Code]) -> Value {
        let form = values.first().copied().unwrap_or(Value::ZERO).form();
        // `GetPCMiscStat "Times Addicted"` : le nom anglais, que les scripts gardent dans toutes les langues.
        let named = |raw: &[Code]| match raw.first() {
            Some(Code::Word(name) | Code::Text(name)) => ENGLISH.iter().position(|known| known.eq_ignore_ascii_case(name)),
            _ => None,
        };
        match func {
            Func::IncrementScriptedChallenge => {
                self.advance(1.0, |_, challenge| challenge.aim == Aim::Scripted && challenge.form == form);
            }
            Func::UnlockChallenge => _ = self.player.feats.unlocked.insert(form),
            Func::RemoveRecurringFromChallenge => _ = self.player.feats.settled.insert(form),
            Func::GetChallengeCompleted => return Value::of(self.player.feats.done.contains_key(&form)),
            Func::GetPcMiscStat => {
                let stat = named(raw).unwrap_or(form as usize) as u16;
                return Value::Number(self.player.feats.stats.get(&stat).copied().unwrap_or(0.0).floor());
            }
            Func::ModPcMiscStat => {
                if let Some(stat) = named(raw) {
                    self.tally(stat as u16, values.get(1).copied().unwrap_or(Value::ZERO).number());
                }
            }
            _ => return self.unmet(func),
        }
        Value::ZERO
    }
}

/// Le nom anglais de chaque statistique.
const ENGLISH: [&str; stat::COUNT as usize] = [
    "Quests Completed", "Locations Discovered", "People Killed", "Creatures Killed", "Locks Picked",
    "Computers Hacked", "Stimpaks Taken", "Rad-X Taken", "RadAway Taken", "Chems Taken", "Times Addicted",
    "Mines Disarmed", "Speech Successes", "Pockets Picked", "Pants Exploded", "Books Read",
    "Health From Stimpaks", "Weapons Created", "Health From Food", "Water Consumed", "Sandman Kills",
    "Paralyzing Punches", "Robots Disabled", "Times Slept", "Corpses Eaten", "Mysterious Stranger Visits",
    "Doctor Bags Used", "Challenges Completed", "Miss Fortunate Occurrences", "Disintegrations",
    "Have Limbs Crippled", "Speech Failures", "Items Crafted", "Weapon Modifications", "Items Repaired",
    "Total Things Killed", "Dismembered Limbs", "Caravan Games Won", "Caravan Games Lost",
    "Barter Amount Traded", "Roulette Games Played", "Blackjack Games Played", "Slots Games Played",
];

#[cfg(test)]
mod tests {
    use super::*;

    fn challenge(form: u32, aim: Aim, goal: f32) -> Challenge {
        Challenge {
            form, name: format!("Défi {form}"), text: String::new(), icon: String::new(), aim, goal, interval: 2.0,
            locked: false, recurring: false, skill: 0, weapon: 0, weapons: 0, target: 0, script: 0,
        }
    }

    fn machine(all: Vec<Challenge>) -> Machine {
        let mut esm = EsmContents::default();
        esm.challenges.all = all;
        Machine::load(&esm)
    }

    fn messages(m: &mut Machine) -> Vec<String> {
        let told = m.drain_effects().into_iter();
        told.filter_map(|e| if let Effect::Message(text) = e { Some(text) } else { None }).collect()
    }

    #[test]
    fn unloading_the_same_rounds_does_not_count_as_gathering_them_twice() {
        let mut gather = challenge(1, Aim::Gather, 8.);
        gather.target = 4;
        let mut m = machine(vec![gather]);
        m.weapon_specs.insert(3, (4, 4, 6));
        m.give(3, 1);
        m.give(4, 4);
        for _ in 0..3 {
            m.equip_weapon(3);
            assert_eq!(m.reload(), 4);
            m.equip_weapon(0);
            assert_eq!(m.player.inventory[&4], 4);
            assert_eq!(m.player.feats.progress[&1], 4.);
            assert!(!m.player.feats.done.contains_key(&1));
        }
        m.give(4, 4);
        assert_eq!(m.player.feats.done.get(&1), Some(&1));
    }

    #[test]
    fn a_challenge_announces_its_progress_then_its_end() {
        let mut m = machine(vec![challenge(1, Aim::Tally(stat::LOCKS), 3.0)]);
        m.tally(stat::LOCKS, 1.0);
        assert!(messages(&mut m).is_empty());
        m.tally(stat::LOCKS, 1.0);
        assert_eq!(messages(&mut m), ["Progression de défi : Défi 1 (2/3)"]);
        m.tally(stat::LOCKS, 1.0);
        assert_eq!(messages(&mut m), ["Défi réussi : Défi 1"]);
        // Fini, il ne compte plus ; la statistique, si.
        m.tally(stat::LOCKS, 1.0);
        let feats = &m.player.feats;
        assert_eq!((feats.done[&1], feats.stats[&stat::LOCKS], feats.stats[&stat::CHALLENGES]), (1, 4.0, 1.0));
    }

    #[test]
    fn a_locked_one_waits_and_a_recurring_one_starts_again_until_settled() {
        let mut again = challenge(2, Aim::Scripted, 1.0);
        (again.locked, again.recurring) = (true, true);
        let mut m = machine(vec![again]);
        let call = |m: &mut Machine, func: Func| m.call_feats(func, &[Value::Ref(2)], &[]).number();
        call(&mut m, Func::IncrementScriptedChallenge);
        assert_eq!(call(&mut m, Func::GetChallengeCompleted), 0.0);
        call(&mut m, Func::UnlockChallenge);
        for _ in 0..2 {
            call(&mut m, Func::IncrementScriptedChallenge);
        }
        call(&mut m, Func::RemoveRecurringFromChallenge);
        call(&mut m, Func::IncrementScriptedChallenge);
        assert_eq!(call(&mut m, Func::GetChallengeCompleted), 1.0);
        assert_eq!(m.player.feats.done[&2], 2);
    }

    #[test]
    fn blows_count_for_the_limb_and_the_weapon_asked() {
        let mut head = challenge(1, Aim::Damage { limb: 1 }, 100.0);
        head.weapon = 1;
        let any = challenge(2, Aim::Damage { limb: 0 }, 100.0);
        let crippled = challenge(3, Aim::Strike { limb: 0, feat: 3 }, 10.0);
        let mut m = machine(vec![head, any, crippled]);
        m.landed(9, 0, 0, Blow::Hit, 30.0);
        m.landed(9, 0, 1, Blow::Hit, 30.0);
        m.landed(9, 0, 1, Blow::Crippled, 0.0);
        let progress = |form: u32| m.player.feats.progress.get(&form).copied().unwrap_or(0.0);
        assert_eq!((progress(1), progress(2), progress(3)), (30.0, 30.0, 1.0));
    }

    /// Le vrai défi des robots : cinquante, et la récompense de son script.
    #[test]
    #[ignore]
    fn installed_fifty_robots_earn_a_perk() {
        let esm = crate::formats::esm::load(&crate::vfs::installed_data().join("FalloutNV.esm")).unwrap();
        let mut m = Machine::load(&esm);
        let form = |name: &str| esm.forms_by_name[name];
        let is_robot = |base: &u32| esm.challenges.breeds.get(base) == Some(&7);
        let robot = *esm.bases.iter().find(|(form, base)| is_robot(base) && m.facts_of(**form).is_some()).unwrap().0;
        for _ in 0..50 {
            m.slew(robot, 0);
        }
        assert_eq!(m.player.feats.done.get(&form("nvchallengedemisemachine")), Some(&1));
        let xp = m.player.xp;
        m.hand_out();
        assert!(m.player.perks.contains_key(&form("robotchallengeperk")));
        assert!(m.player.xp > xp);
    }
}
