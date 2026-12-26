//! Les dépendances.
//!
//! Chaque drogue cite dans `ENIT` le manque qu'elle laisse (une capacité `SPEL`) et la chance de
//! l'attraper : 5 % pour des Mentats, 20 % pour du Jet. La plupart portent aussi un effet qui compte
//! les prises, 30 points pour trente heures. Au-delà de `fAddictionUsageMonitorThreshold` (70, donc à
//! la troisième prise rapprochée), l'excédent s'ajoute à la chance. Le plugin donne les nombres mais pas
//! ce calcul : il est de l'exécutable, et nous vient des guides du jeu.
//!
//! Le manque se déclare quand la drogue cesse d'agir. En reprendre le fait taire le temps de la dose. Un
//! médecin ou du Fixer retirent la capacité (`RemoveSpell`) : c'est la fin de la dépendance.

use super::{Effect, EsmContents, Machine, body::point, feats::stat};
use crate::formats::esm::magic::Consumable;

/// L'« Effet du moniteur d'utilisation » (`UMON`), un des numéros que l'exécutable se réserve : il ne
/// fait rien au corps, sa durée et sa force comptent les prises.
pub(super) const MONITOR: u32 = 0x14f;

/// Une dépendance, rangée sous la capacité qui affaiblit pendant le manque.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Addiction {
    /// La drogue qui l'a donnée.
    pub drug: u32,
    /// Le manque se fait sentir : plus rien de cette drogue n'agit.
    pub craving: bool,
}

/// Ce qu'on voit et entend quand elles frappent.
#[derive(Default)]
pub(super) struct Habits {
    caught: String,
    craving: String,
    sound: u32,
    blur: u32,
}

impl Habits {
    pub(super) fn new(esm: &EsmContents) -> Self {
        Self {
            caught: esm.text("sChemsAddicted", "Vous avez acquis une dépendance à : %s.").to_string(),
            craving: esm.text("sChemsWithdrawal", "Vous êtes en manque de : %s.").to_string(),
            sound: esm.sounds_by_name.get("uihealthchemsaddicted").copied().unwrap_or(0),
            blur: esm.forms_by_name.get("addiction01isfx").copied().unwrap_or(0),
        }
    }
}

impl Machine {
    /// Le joueur vient de prendre cette drogue : en devient-il dépendant ?
    pub(super) fn risk_addiction(&mut self, item: u32, taken: &Consumable) {
        let need = taken.withdrawal;
        if need == 0 || taken.addiction <= 0.0 || self.player.addictions.contains_key(&need) {
            return;
        }
        let chance = self.addiction_chance(item, taken);
        if self.rng.percent() >= 100.0 * chance {
            return;
        }
        self.player.addictions.insert(need, Addiction { drug: item, craving: false });
        self.tally(stat::ADDICTIONS, 1.0);
        self.feel_need(self.habits.caught.clone(), item);
    }

    /// De 0 à 1, prises rapprochées et aptitudes comprises.
    fn addiction_chance(&mut self, item: u32, taken: &Consumable) -> f32 {
        let most = self.settings.get("faddictionusagemonitorthreshold").copied().unwrap_or(70.0);
        let excess = (self.recent_use(taken.withdrawal) - most).max(0.0) / 100.0;
        self.through_perks(point::ADDICTION, taken.addiction + excess, item, 0)
    }

    /// Le message, le bruit et le trouble de la vue.
    fn feel_need(&mut self, text: String, drug: u32) {
        let name = self.names.get(&drug).cloned().unwrap_or_default();
        self.effects.push(Effect::Message(text.replace("%s", &name)));
        if self.habits.sound != 0 {
            self.effects.push(Effect::Sound { sound: self.habits.sound, at: 0 });
        }
        self.show_effect(self.habits.blur, 1.0);
    }

    /// Le manque vient quand la drogue s'en va, et s'en va quand elle revient.
    pub(super) fn tick_addictions(&mut self) {
        let needs: Vec<u32> = self.player.addictions.keys().copied().collect();
        for need in needs {
            let craving = !self.is_high(need);
            let Some(addiction) = self.player.addictions.get_mut(&need) else { continue };
            if std::mem::replace(&mut addiction.craving, craving) != craving && craving {
                let drug = addiction.drug;
                self.feel_need(self.habits.craving.clone(), drug);
            }
        }
    }

    /// Le joueur a-t-il l'un des maux qui viennent de cette capacité, ou qui font cet effet ? Un manque
    /// qu'une dose fait taire compte encore : c'est ainsi que les médecins le reconnaissent.
    pub(super) fn suffers(&self, kind: Option<u32>, source: Option<u32>) -> bool {
        let does = |spell: &u32| kind.is_some_and(|kind| {
            self.body.magic.spells.get(spell).is_some_and(|doses| doses.iter().any(|dose| dose.kind == kind))
        });
        self.ailments().chain(self.player.addictions.keys().copied()).any(|spell| Some(spell) == source || does(&spell))
    }

    /// Les capacités des manques qui se font sentir.
    pub(super) fn withdrawals(&self) -> impl Iterator<Item = u32> + '_ {
        self.player.addictions.iter().filter(|(_, addiction)| addiction.craving).map(|(&need, _)| need)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::Frame;
    use crate::formats::esm::magic::{Change, Dose, EffectKind, Magic, Maths, PerkRules};

    const DRUG: u32 = 0x40;
    const NEED: u32 = 0x50;
    const STRENGTH: u32 = 5;

    /// Une drogue qui prête deux points de Force pendant dix secondes, et dont le manque en reprend un.
    fn addict(chance: f32) -> Machine {
        let mut magic = Magic::default();
        magic.kinds.insert(1, EffectKind { value: STRENGTH as i32, recovers: true, ..Default::default() });
        magic.kinds.insert(2, EffectKind { value: STRENGTH as i32, recovers: true, harms: true, ..Default::default() });
        magic.kinds.insert(MONITOR, EffectKind { archetype: EffectKind::SCRIPT, value: -1, ..Default::default() });
        let doses = vec![
            Dose { kind: 1, magnitude: 2.0, duration: 10.0, ..Default::default() },
            Dose { kind: MONITOR, magnitude: 30.0, duration: 1000.0, ..Default::default() },
        ];
        let drug = Consumable { medicine: true, withdrawal: NEED, addiction: chance, doses, ..Default::default() };
        magic.consumables.insert(DRUG, drug);
        magic.spells.insert(NEED, vec![Dose { kind: 2, magnitude: 1.0, ..Default::default() }]);
        let half = Change::Point { point: point::ADDICTION, how: Maths::Multiply, by: 0.5, conditions: Vec::new() };
        magic.perks.insert(9, PerkRules { ranks: 1, changes: vec![(0, 0, half)], ..Default::default() });
        let mut esm = EsmContents { magic: magic.into(), ..Default::default() };
        esm.names.insert(DRUG, "Remontant".into());
        let mut m = Machine::load(&esm);
        m.sync_health(1, 100.0, 100.0);
        m.give(DRUG, 10);
        m
    }

    fn pass(m: &mut Machine, seconds: f32) -> Vec<String> {
        m.tick(Frame { delta: seconds, ..Default::default() });
        let said = m.drain_effects().into_iter();
        said.filter_map(|e| if let Effect::Message(text) = e { Some(text) } else { None }).collect()
    }

    #[test]
    fn withdrawal_waits_for_the_drug_and_yields_to_it() {
        let mut m = addict(1.0);
        m.consume(DRUG);
        assert_eq!(pass(&mut m, 1.0), ["Vous avez acquis une dépendance à : Remontant."]);
        assert_eq!(m.modifiers().get(STRENGTH), 2.0, "la drogue agit encore");
        assert_eq!(pass(&mut m, 10.0), ["Vous êtes en manque de : Remontant."]);
        assert_eq!(m.modifiers().get(STRENGTH), -1.0);
        assert!(pass(&mut m, 0.1).is_empty(), "dit une seule fois");
        m.consume(DRUG);
        pass(&mut m, 0.1);
        assert_eq!(m.modifiers().get(STRENGTH), 2.0, "une dose fait taire le manque");
        assert_eq!(m.player().feats.stats[&stat::ADDICTIONS], 1.0);
    }

    #[test]
    fn repeated_doses_and_perks_change_the_odds() {
        let mut m = addict(0.0001);
        let taken = m.body.magic.consumables[&DRUG].clone();
        for _ in 0..3 {
            m.consume(DRUG);
        }
        // Trois prises : 90 points, vingt de trop.
        assert!((m.addiction_chance(DRUG, &taken) - 0.2001).abs() < 1e-5);
        m.add_perk(9);
        assert!((m.addiction_chance(DRUG, &taken) - 0.10005).abs() < 1e-5);
        pass(&mut m, 2000.0);
        assert!((m.addiction_chance(DRUG, &taken) - 0.00005).abs() < 1e-6, "le corps oublie");
    }

    #[test]
    fn addiction_survives_a_save() {
        let mut m = addict(1.0);
        m.consume(DRUG);
        pass(&mut m, 11.0);
        let save = serde_json::to_string(&m.snapshot()).unwrap();
        let mut other = addict(1.0);
        other.restore(serde_json::from_str(&save).unwrap());
        assert!(pass(&mut other, 0.1).is_empty(), "déjà annoncé");
        assert_eq!(other.modifiers().get(STRENGTH), -1.0);
    }

    /// Les vraies drogues, le vrai médecin, le vrai Fixer.
    #[test]
    #[ignore = "nécessite Fallout New Vegas"]
    fn installed_addictions() {
        let esm = crate::formats::esm::load(&crate::vfs::installed_data().join(crate::DEFAULT_ESM)).unwrap();
        let form = |name: &str| esm.forms_by_name[name];
        let jet = &esm.magic.consumables[&form("jet")];
        assert_eq!((jet.withdrawal, jet.addiction), (form("withdrawaljet"), 0.2));
        assert!(jet.doses.iter().any(|dose| dose.kind == MONITOR));
        let mut m = Machine::load(&esm);
        m.sync_health(1, 100.0, 100.0);
        let (buffout, need) = (form("buffout"), form("withdrawalbuffout"));
        m.give(buffout, 200);
        let mut taken = 0;
        while m.player().addictions.is_empty() {
            m.consume(buffout);
            taken += 1;
            assert!(taken < 100, "aucune dépendance en cent prises");
        }
        assert_eq!(m.player().addictions[&need].drug, buffout);
        assert!(!m.player().addictions[&need].craving);
        let said = pass(&mut m, 5000.0);
        assert!(said.iter().any(|line| line.contains("Buffout")), "{said:?}");
        // « Manque de Buffout » : un point de Force et un d'Endurance.
        assert_eq!((m.modifiers().get(5), m.modifiers().get(7)), (-1.0, -1.0));
        assert!(m.under_effect(m.player_form(), Some(form("addictredenbuffout")), None));

        // Le médecin : l'étape 20 de sa quête, dont le résultat retire tout sans nommer personne.
        m.set_stage(form("doctors"), 20);
        assert!(m.player().addictions.is_empty());
        pass(&mut m, 0.1);
        assert_eq!(m.modifiers().get(5), 0.0);

        while m.player().addictions.is_empty() {
            m.consume(buffout);
        }
        m.give(form("nvfixer"), 1);
        m.consume(form("nvfixer"));
        assert!(m.player().addictions.is_empty(), "le script de Fixer retire les manques pour de bon");
    }
}
