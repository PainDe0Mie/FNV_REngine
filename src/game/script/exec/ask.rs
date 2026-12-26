//! Ce que les scripts demandent du monde, et ce qu'ils décident des gens.
//!
//! Ces questions étaient posées dans le vide. Un nom que le moteur ne connaissait pas ne se signalait
//! que seul sur sa ligne ; à l'intérieur d'un `if`, il valait zéro en silence. `GetIsReference`
//! (203 fois), `IsInCombat` (194), `GetInSameCell` (90) ou `GetDeadCount` répondaient ainsi « non » à
//! toute l'histoire : Primm attend de savoir si son shérif adjoint est mort, le Tops si Benny l'est.
//!
//! Les scripts du langage et les conditions des répliques passent par les mêmes réponses.

use std::collections::{HashMap, HashSet};

use super::super::func::Func;
use super::{Effect, Event, Machine, Value};
use crate::formats::esm::package;

/// Ce que l'histoire a décidé des gens et des choses, et qui part dans la sauvegarde.
#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(super) struct Ledger {
    /// Les morts, par objet de base : ce que compte `GetDeadCount`.
    dead: HashMap<u32, u32>,
    /// Qui a tué chacun.
    killers: HashMap<u32, u32>,
    /// Les choses hors d'usage (`SetDestroyed`).
    destroyed: HashSet<u32>,
    /// Ceux qui ne bougent plus, sans dormir : ligotés, en joue, au garde-à-vous.
    restrained: HashSet<u32>,
    /// Ceux qu'aucun coup n'atteint (`SetGhost`).
    ghosts: HashSet<u32>,
    /// Ceux que les scripts tiennent en alerte.
    alert: HashSet<u32>,
    /// Les compagnons du joueur.
    pub(super) teammates: HashSet<u32>,
    /// Ceux qui ne s'offusquent pas d'une balle perdue (`SetIgnoreFriendlyHits`).
    #[serde(default)]
    pub(super) forgiving: HashSet<u32>,
    /// La façon de se battre qu'un script leur a donnée (`SetCombatStyle`).
    #[serde(default)]
    pub(super) manners: HashMap<u32, u32>,
    /// Qui ne peut pas mourir, par objet de base, quand un script en a décidé autrement que le plugin.
    essential: HashMap<u32, bool>,
    /// De même pour une seule référence (`SetActorRefEssential`), qui passe devant.
    #[serde(default)]
    vital: HashMap<u32, bool>,
    /// Le paquet qu'un script impose à quelqu'un, jusqu'à ce qu'il l'ait achevé.
    orders: HashMap<u32, u32>,
    /// Les objets de quête que l'histoire a rendus ordinaires, ou l'inverse (`SetQuestObject`).
    #[serde(default)]
    precious: HashMap<u32, bool>,
    /// Le joueur sait porter une armure assistée.
    #[serde(default)]
    trained: bool,
    /// La quête que le joueur a choisi de suivre, ou 0.
    #[serde(default)]
    tracked: u32,
    /// Les membres que les morts ont perdus.
    pub(super) maimed: HashMap<u32, super::maim::Wounds>,
}

/// Le côté d'une cellule du dehors.
const CELL: f32 = 4096.0;

impl Machine {
    /// Quelqu'un vient de mourir.
    pub(super) fn count_death(&mut self, who: u32, killer: u32) {
        *self.ledger.dead.entry(self.base_of(who)).or_default() += 1;
        self.ledger.killers.insert(who, killer);
    }

    pub(super) fn dead_count(&self, base: u32) -> f32 {
        self.ledger.dead.get(&base).copied().unwrap_or(0) as f32
    }

    pub(super) fn is_ghost(&self, who: u32) -> bool {
        self.ledger.ghosts.contains(&who)
    }

    /// Ne peut-il pas mourir ? Le plugin le dit, sauf si l'histoire l'a changé : le Légat Lanius ne
    /// devient mortel qu'à la dernière bataille.
    pub(super) fn is_essential(&self, who: u32) -> bool {
        let ledger = &self.ledger;
        let told = ledger.vital.get(&who).or_else(|| ledger.essential.get(&self.base_of(who)));
        told.copied()
            .unwrap_or_else(|| self.facts_of(who).is_some_and(|f| f.essential))
    }

    /// Un script le retient sur place.
    pub fn is_restrained(&self, who: u32) -> bool {
        self.ledger.restrained.contains(&who)
    }

    #[cfg(test)]
    pub(super) fn call_teammate(&mut self, who: u32, on: bool) {
        self.call_ask(Func::SetPlayerTeammate, who, &[Value::of(on)], 0);
    }

    pub fn is_teammate(&self, who: u32) -> bool {
        self.ledger.teammates.contains(&who)
    }

    /// Cette chose est-elle hors d'usage ? Un ascenseur ou un terminal détruit ne répond plus.
    pub(super) fn break_down(&mut self, form: u32) {
        self.ledger.destroyed.insert(form);
    }

    pub(super) fn repair_thing(&mut self, form: u32) {
        self.ledger.destroyed.remove(&form);
    }

    /// Une quête a-t-elle besoin de cet objet ? `by_plugin` est ce qu'en dit le plugin.
    pub fn is_quest_item(&self, item: u32, by_plugin: bool) -> bool {
        self.ledger.precious.get(&item).copied().unwrap_or(by_plugin)
    }

    /// Faut-il d'abord apprendre à la porter ?
    pub fn needs_training(&self, item: u32) -> bool {
        self.powered.contains(&item) && !self.ledger.trained
    }

    pub fn is_destroyed(&self, form: u32) -> bool {
        self.ledger.destroyed.contains(&form)
    }

    /// Le paquet qu'un script lui a imposé (`AddScriptPackage`).
    pub fn order_of(&self, who: u32) -> Option<u32> {
        self.ledger.orders.get(&who).copied()
    }

    /// Il est arrivé, ou il a dit ce qu'il avait à dire : l'ordre est rempli, et son emploi du temps
    /// reprend. Rend `true` si c'en était un.
    pub fn fulfil(&mut self, who: u32, package: u32) -> bool {
        let held = self.ledger.orders.get(&who) == Some(&package);
        if held {
            self.ledger.orders.remove(&who);
        }
        self.fire_matching(who, Event::OnPackageDone, package, who);
        held
    }

    /// Le combat où est quelqu'un : le sien, ou, pour le joueur, celui qu'on lui fait.
    pub(super) fn in_combat(&self, who: u32) -> bool {
        match who == self.player_form {
            true => self.fighters().iter().any(|&(_, target)| target == who),
            false => self.combat_target(who).is_some(),
        }
    }

    /// Sont-ils dans la même cellule ? Dehors, ce sont des carrés de 4 096 unités.
    pub(super) fn same_cell(&self, a: u32, b: u32) -> bool {
        let (Some(here), Some(there)) = (self.place_of(a), self.place_of(b)) else { return false };
        if here != there {
            return false;
        }
        if here != 0 && !self.open_worlds.contains(&here) {
            return true;
        }
        let cell = |p: [f32; 3]| [0, 1].map(|axis| (p[axis] / CELL).floor() as i32);
        matches!((self.where_is(a), self.where_is(b)), (Some(p), Some(q)) if cell(p) == cell(q))
    }

    pub(super) fn player_in_region(&self, region: u32) -> bool {
        self.territories.get(&region).is_some_and(|land| land.holds(self.now.here, self.now.player))
    }

    /// Le genre du paquet qu'il suit, dans la numérotation de `GetCurrentAIPackage`, ou -1.
    pub(super) fn package_kind(&self, who: u32) -> f32 {
        self.package_kinds.get(&self.package_of(who)).map_or(-1.0, |&kind| f32::from(kind))
    }

    /// 3 pour qui est assis, ou couché si c'est un lit qu'on demande.
    pub(super) fn seated(&self, who: u32, asleep: bool) -> f32 {
        let resting = self.furniture_of(who) != 0;
        let sleeping = self.package_kind(who) == f32::from(package::SLEEP);
        if resting && sleeping == asleep { 3.0 } else { 0.0 }
    }

    /// Ce que l'un pense de l'autre : 0 rien, 1 ennemi, 2 allié, 3 ami. `one` peut être une faction.
    pub(super) fn faction_relation(&self, one: u32, other: u32) -> f32 {
        if self.facts_of(one).is_some() {
            return self.opinion(one, other) as f32;
        }
        if other == self.player_form { self.regard_of(one) as f32 } else { 0.0 }
    }

    /// Un effet agit-il sur lui ? Seul le joueur porte des effets qui durent.
    pub(super) fn under_effect(&self, who: u32, kind: Option<u32>, source: Option<u32>) -> bool {
        who == self.player_form
            && (source.is_some_and(|s| self.player.spells.contains(&s))
                || self.suffers(kind, source)
                || self.player.effects.iter().any(|e| e.is_from(kind, source)))
            || self.player.pulses.iter().any(|pulse| pulse.is(who, kind, source))
    }

    /// La quête choisie au Pip-Boy ou imposée par un script, ou 0.
    pub fn tracked(&self) -> u32 {
        self.ledger.tracked
    }

    pub fn track(&mut self, quest: u32) {
        self.ledger.tracked = quest;
    }

    pub(super) fn call_ask(&mut self, func: Func, on: u32, values: &[Value], context_self: u32) -> Value {
        let form = |i: usize| values.get(i).copied().unwrap_or(Value::ZERO).form();
        let num = |i: usize| values.get(i).copied().unwrap_or(Value::ZERO).number();
        // `SetGhost 1` : le drapeau est le premier argument.
        let mark = |set: &mut HashSet<u32>, held: bool| match held {
            true => set.insert(on),
            false => set.remove(&on),
        };
        match func {
            Func::GetIsReference => Value::of(on != 0 && on == form(0)),
            Func::AddTopic => {
                self.effects.push(Effect::Topic(form(0)));
                Value::ZERO
            }
            Func::SetQuestObject => {
                self.ledger.precious.insert(form(0), num(1) != 0.0);
                Value::ZERO
            }
            Func::SetPCCanUsePowerArmor => {
                self.ledger.trained = num(0) != 0.0;
                Value::ZERO
            }
            Func::ClearDestruction => {
                self.mend_one(on);
                Value::ZERO
            }
            // Edwards jette ses plaques contaminées aux pieds du joueur.
            Func::Drop => {
                let count = if on == self.player_form { self.player.inventory.get(&form(0)).copied().unwrap_or(0) } else { self.carried(on, &[], form(0), 0) };
                for _ in 0..(num(1) as i32).clamp(0, count.clamp(0, 20)) {
                    match on == self.player_form {
                        true => _ = self.give(form(0), -1),
                        false => _ = self.stow(on, form(0), -1),
                    }
                    self.let_fall(form(0), on, Vec::new());
                }
                Value::ZERO
            }
            Func::ForceActiveQuest => {
                self.effects.push(Effect::Follow(form(0)));
                Value::ZERO
            }
            Func::IsInCombat => Value::of(self.in_combat(on)),
            Func::GetCombatTarget => Value::Ref(self.combat_target(on).unwrap_or(0)),
            Func::GetInSameCell => Value::of(self.same_cell(on, form(0))),
            Func::IsPlayerInRegion => Value::of(self.player_in_region(form(0))),
            Func::GetIsCurrentPackage => Value::of(form(0) != 0 && self.package_of(on) == form(0)),
            Func::GetCurrentAIPackage => Value::Number(self.package_kind(on)),
            Func::HasMagicEffect => Value::of(self.under_effect(on, Some(form(0)), None)),
            Func::IsSpellTarget => Value::of(self.under_effect(on, None, Some(form(0)))),
            Func::GetDestroyed => Value::of(self.is_destroyed(on)),
            Func::GetDestructionStage => Value::Number(self.destruction_stage(on)),
            Func::SetDestroyed => {
                mark(&mut self.ledger.destroyed, num(0) != 0.0);
                Value::ZERO
            }
            Func::IsKiller => {
                Value::of(form(0) != 0 && self.ledger.killers.get(&on) == Some(&form(0)))
            }
            Func::GetSitting => Value::Number(self.seated(on, false)),
            Func::GetSleeping => Value::Number(self.seated(on, true)),
            Func::GetDeadCount => Value::Number(self.dead_count(form(0))),
            Func::GetIsAlerted => Value::of(self.ledger.alert.contains(&on) || self.in_combat(on)),
            Func::SetAlert => {
                mark(&mut self.ledger.alert, num(0) != 0.0);
                Value::ZERO
            }
            Func::GetPlayerTeammate => Value::of(self.is_teammate(on)),
            Func::SetPlayerTeammate => {
                // Sans argument, c'est oui.
                mark(&mut self.ledger.teammates, values.is_empty() || num(0) != 0.0);
                self.effects.push(Effect::Reconsider(on));
                Value::ZERO
            }
            Func::SetIgnoreFriendlyHits => {
                mark(&mut self.ledger.forgiving, values.is_empty() || num(0) != 0.0);
                Value::ZERO
            }
            Func::SetCombatStyle => {
                if form(0) != 0 && self.ledger.manners.insert(on, form(0)) != Some(form(0)) {
                    self.effects.push(Effect::Restyled(on));
                }
                Value::ZERO
            }
            Func::OpenTeammateContainer => {
                self.effects.push(Effect::Trade(on));
                Value::ZERO
            }
            Func::GetTalkedToPC => Value::of(self.player.talked.contains(&on)),
            Func::GetFactionRelation => Value::Number(self.faction_relation(on, form(0))),
            Func::GetActorFactionPlayerEnemy => {
                Value::of(self.faction_relation(on, self.player_form) == 1.0)
            }
            Func::IsWeaponInList => {
                let weapon = if on == self.player_form { self.player.weapon } else { 0 };
                Value::of(weapon != 0 && self.talk.form_lists.contains(form(0), weapon))
            }
            Func::HasLoaded3D => Value::of(self.is_present(on) && self.is_at(on, self.now.here)),
            Func::GetLOS => Value::of(match on == self.player_form {
                true => self.detects(form(0), on),
                false => self.detects(on, form(0)),
            }),
            // `SetActorsAI 0` le laisse où il est, sans plus rien décider : c'est le retenir.
            Func::SetRestrained | Func::SetActorsAI => {
                let held = (num(0) != 0.0) != (func == Func::SetActorsAI);
                if on != 0 && on != self.player_form && mark(&mut self.ledger.restrained, held) {
                    if held {
                        self.stop_combat(on);
                    }
                    self.effects.push(Effect::Reconsider(on));
                }
                Value::ZERO
            }
            Func::GetRestrained => Value::of(self.is_restrained(on)),
            Func::SetGhost => {
                mark(&mut self.ledger.ghosts, num(0) != 0.0);
                Value::ZERO
            }
            Func::SetActorRefEssential => {
                self.ledger.vital.insert(on, num(0) != 0.0);
                Value::ZERO
            }
            Func::SetEssential => {
                self.ledger.essential.insert(form(0), num(1) != 0.0);
                Value::ZERO
            }
            // Un paquet imposé passe devant tous les siens. Le joueur en suit aussi, le temps d'une scène.
            Func::AddScriptPackage if on != self.player_form => {
                if on != 0 && form(0) != 0 {
                    self.ledger.orders.insert(on, form(0));
                    self.effects.push(Effect::Reconsider(on));
                }
                Value::ZERO
            }
            Func::RemoveScriptPackage | Func::ResetAI if on != self.player_form => {
                // Un nom, s'il y en a un, désigne celui qu'on retire.
                let named = form(0);
                if func == Func::ResetAI || named == 0 || self.order_of(on) == Some(named) {
                    self.ledger.orders.remove(&on);
                }
                self.effects.push(Effect::Reconsider(on));
                Value::ZERO
            }
            Func::GetContainer => Value::Ref(self.holder_of(context_self)),
            Func::RemoveMe | Func::DropMe => {
                self.discard(context_self, func == Func::DropMe);
                Value::ZERO
            }
            Func::GetContainerInventoryCount => {
                let kinds = match on == self.player_form {
                    true => self.player.inventory.values().sum::<i32>(),
                    false => self.content(on, &[]).values().sum::<i32>(),
                };
                Value::Number(kinds as f32)
            }
            Func::GetIsCreatureType => {
                let kind = self.body.magic.creature_types.get(&self.base_of(on));
                Value::of(kind.is_some_and(|&k| f32::from(k) == num(0)))
            }
            // On joue sur un ordinateur, avec tous les DLC que le plugin a chargés.
            Func::IsWin32 | Func::IsDLCInstalled => Value::of(true),
            Func::IsConsole | Func::PurgeCellBuffers => Value::ZERO,
            _ => self.unmet(func),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::formats::esm::{self, EsmContents};
    use crate::game::script::Frame;

    /// L'armure de la Confrérie se gagne, et Edwards se sépare de sa plaque.
    #[test]
    #[ignore]
    fn installed_power_armor_needs_training_and_edwards_drops_his_tag() {
        let mut esm = installed();
        let main = esm.worldspace_by_editor_id("WastelandNV").unwrap().form_id;
        esm.open_worlds(main);
        let named = |name: &str| *esm.forms_by_name.get(name).unwrap_or_else(|| panic!("{name}"));
        let powered = esm.armors.values().filter(|a| a.powered).count();
        println!("{powered} armures assistées");
        assert!(powered > 5 && powered < 60);
        let mut m = Machine::load(&esm);
        let armor = named("armorpowert45d");
        m.give(armor, 1);
        assert!(m.needs_training(armor) && !m.wear(armor));
        m.call_ask(Func::SetPCCanUsePowerArmor, 0, &[Value::Number(1.0)], 0);
        assert!(!m.needs_training(armor) && m.wear(armor));

        let (edwards, tag) = (named("edwardsref"), named("irradiatedncrdogtag"));
        m.stow(edwards, tag, 1);
        m.call_ask(Func::Drop, edwards, &[Value::Ref(tag), Value::Number(1.0)], 0);
        assert_eq!(m.strays().filter(|(_, stray)| stray.item == tag).count(), 1);

        assert!(m.is_quest_item(tag, true));
        m.call_ask(Func::SetQuestObject, 0, &[Value::Ref(tag), Value::ZERO], 0);
        assert!(!m.is_quest_item(tag, true));
    }

    fn installed() -> EsmContents {
        esm::load(&crate::vfs::installed_data().join("FalloutNV.esm")).unwrap()
    }

    fn turn(m: &mut Machine) {
        m.tick(Frame { delta: 1.0, hour: 12.0, days: 1.0, ..Default::default() });
        m.drain_effects();
    }

    /// Sur le vrai plugin : la puce de platine prise sur Benny. Son script boucle la quête du Tops, et
    /// sans lui aucune des quatre fins ne s'ouvre.
    #[test]
    #[ignore = "nécessite FalloutNV.esm"]
    fn installed_the_platinum_chip_closes_the_tops() {
        let esm = installed();
        let id = |name: &str| esm.forms_by_name[name];
        let mut m = Machine::load(&esm);
        let (tops, chip) = (id("vmqtops"), *esm.object_scripts.iter().find(|&(_, &s)| s == id("vplatinumchipscript")).unwrap().0);
        m.give(chip, 1);
        assert!(!m.quests()[&tops].stages_done.contains(&80));
        turn(&mut m);
        assert!(m.quests()[&tops].stages_done.contains(&80));
        assert_eq!(m.global_value(id("vstorychipowner")), 1.0);
        println!("[Test] Tops : étape {}, finie {}.", m.quests()[&tops].stage, m.quests()[&tops].over());
    }

    /// Une tenue de la RNC met de côté la réputation du joueur, et la lui rend.
    #[test]
    #[ignore = "nécessite FalloutNV.esm"]
    fn installed_a_faction_outfit_hides_the_reputation_and_gives_it_back() {
        let esm = installed();
        let id = |name: &str| esm.forms_by_name[name];
        let mut m = Machine::load(&esm);
        let script = id("ncrfactionoutfitwarningscript");
        let outfit = *esm.object_scripts.iter().filter(|&(_, &s)| s == script).map(|(f, _)| f).min().unwrap();
        let repute = id("repnvncr");
        m.write_reputation(repute, true, 40.0);
        let before = m.reputation_value(repute, 1);
        m.give(outfit, 1);
        assert!(m.wear(outfit));
        turn(&mut m);
        assert_eq!(m.reputation_value(repute, 1), 0.0, "sous ce costume, personne ne le connaît");
        m.take_off(outfit);
        turn(&mut m);
        assert_eq!(m.reputation_value(repute, 1), before);
    }

    /// Un mort se compte, et 288 répliques le lisent.
    #[test]
    #[ignore = "nécessite FalloutNV.esm"]
    fn installed_the_dead_are_counted() {
        let esm = installed();
        let mut m = Machine::load(&esm);
        let base = esm.forms_by_name["gseasypete"];
        let pete = *esm.bases.iter().find(|&(_, &b)| b == base).unwrap().0;
        assert_eq!(m.dead_count(base), 0.0);
        m.slay(pete);
        assert_eq!(m.dead_count(base), 1.0);
        assert_eq!(m.ledger.killers[&pete], m.player_form);
    }

    /// La quête principale et ses quatre fins, d'étape en étape. Chaque étape porte son code : il doit
    /// tourner sans épuiser son budget, et aucune quête ne doit rester sans fin possible.
    #[test]
    #[ignore = "nécessite FalloutNV.esm"]
    fn installed_the_main_quest_walks_to_its_end() {
        let esm = installed();
        let story = [
            "vcg01", "vmq01", "vmqtops", "vmq02", "vmq03a", "vmq03b", "vmq04", "vmq05", "vmqhouse1", "vmqhouse2",
            "vmqhouse3", "vmqhouse4", "vmqhouse5", "vmqhouse6", "vmqhouse7", "vmqhouse8", "vmqyesman01", "vmqyesman02",
            "vmqyesman03",
        ];
        let mut missing = std::collections::BTreeSet::new();
        for name in story {
            // Chacune dans sa partie : les branches s'excluent.
            let mut m = Machine::load(&esm);
            let quest = esm.forms_by_name[name];
            let mut stages: Vec<u16> = esm.quests[&quest].stages.iter().map(|s| s.index).collect();
            stages.sort_unstable();
            let ends = esm.quests[&quest].stages.iter().any(|s| s.entries.iter().any(|e| e.completes || e.fails))
                || esm.quests[&quest].stages.iter().any(|s| s.entries.iter().any(|e| {
                    let code = e.result.to_ascii_lowercase();
                    code.contains("completequest") || code.contains("failquest")
                }));
            for &stage in &stages {
                m.set_stage(quest, stage);
                assert!(!m.starved, "{name} {stage} épuise son budget");
                turn(&mut m);
            }
            let state = &m.quests()[&quest];
            assert!(stages.iter().all(|s| state.stages_done.contains(s)), "{name}");
            println!("[Test] {name} : {} étapes, finie {}, échouée {}.", stages.len(), state.completed, state.failed);
            assert!(!ends || state.over(), "{name} a une fin et ne finit pas");
            missing.extend(m.unmet_functions().iter().cloned());
        }
        for line in missing {
            println!("[Test] manque {line}");
        }
    }
}
