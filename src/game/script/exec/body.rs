//! Le corps du joueur : ce qu'il prend, ce qui agit encore sur lui, et ce que ses aptitudes changent.
//!
//! La fiche ([`crate::game::character::Character`]) garde ce qui est acquis. Ici vit ce qui passe :
//! la Force du Buffout, les points de vie d'un steak qui remontent un à un, le bonus de nuit de
//! « Noctambule ». Tout se résume en une table de [`Modifiers`], que le moteur ajoute à la fiche.
//!
//! Deux règles du jeu, relevées dans `FalloutNV.esm` :
//!
//! - un effet « qui se reprend » prête sa valeur le temps qu'il dure ; les autres la donnent, d'un
//!   coup ou tant par seconde. Deux doses d'un même objet prolongent un prêt au lieu de l'additionner,
//!   mais deux steaks soignent deux fois ;
//! - la Médecine multiplie les remèdes et la Survie ce que rend la nourriture, par
//!   1 + 2 × compétence / 100 (`fMagicMedicineSkillMult` et `fMagicSurvivalSkillMult`, 2) : un
//!   stimpak de 30 PV en rend 39 à 15 de Médecine, 90 à 100. La Survie n'agit ici que sur les points
//!   de vie, pas sur le point de Force d'un steak.
//!
//! Ce qui s'accumule sans être un effet est ailleurs : [`super::survival`], [`super::addiction`] et
//! [`super::hardcore`].

use std::collections::HashMap;
use std::sync::Arc;

use super::{feats::stat, limbs::LIMBS, slumber::Change as Own};

use super::super::func::Func;
use super::super::parse::Event;
use super::{Code, Context, Effect, EsmContents, Machine, Value};
use crate::formats::esm::magic::{Change, Dose, EffectKind, Magic, Maths};
use crate::formats::esm::dialogue::Condition;

const ENDURANCE: u32 = 7;
const LUCK: u32 = 11;
const AP: u32 = 12;
pub(super) const CRIT_CHANCE: u32 = 14;
pub(super) const HEALTH: u32 = 16;
const DAMAGE_RESISTANCE: u32 = 18;
pub(super) const RADIATION_RESISTANCE: u32 = 20;
const MEDICINE: u32 = 37;
const SURVIVAL: u32 = 44;
pub use super::survival::felt::RADS;
use super::survival::felt::{HUNGER, SLEEP, THIRST};
/// Prêtée par le Med-X : la douleur ne compte plus, ni celle des membres, ni celle du manque.
const PAINLESS: u32 = 72;
const DAMAGE_THRESHOLD: u32 = 76;

/// Au-delà, une résistance ne protège plus davantage. La limite est celle de l'exécutable.
const MAX_RESISTANCE: f32 = 85.0;

/// Les calculs que les aptitudes savent changer ici, par numéro de point d'entrée.
pub mod point {
    pub const WEAPON_DAMAGE: u8 = 0;
    pub const CRITICAL_CHANCE: u8 = 1;
    pub const CRITICAL_DAMAGE: u8 = 2;
    pub const LIMB_DAMAGE: u8 = 6;
    // Valeurs PERK distinctes : Tir rapide augmente la dispersion en abaissant
    // la chance de toucher dans le V.A.T.S. Discipline fait l'inverse.
    pub const TO_HIT: u8 = 8;
    pub const SPREAD: u8 = 34;
    pub const EXPERIENCE: u8 = 9;
    pub const SKILL_POINTS: u8 = 10;
    pub const SKILL_BOOK: u8 = 11;
    pub const ADDICTION: u8 = 23;
    pub const CHEM_DURATION: u8 = 25;
    pub const RELOAD_SPEED: u8 = 37;
    pub const AP_REGEN: u8 = 39;
    pub const VATS_COST: u8 = 40;
    pub const RUN_SPEED: u8 = 42;
    pub const ATTACK_SPEED: u8 = 43;
    pub const RADIATION: u8 = 44;
    pub const THRESHOLD: u8 = 56;
    pub const THROW_SPEED: u8 = 59;
}

/// Ce qui s'ajoute à la fiche, par numéro de caractéristique.
#[derive(Debug, Clone, PartialEq)]
pub struct Modifiers([f32; 80]);

impl Default for Modifiers {
    fn default() -> Self {
        Self([0.0; 80])
    }
}

impl Modifiers {
    pub fn get(&self, code: u32) -> f32 {
        self.0.get(code as usize).copied().unwrap_or(0.0)
    }

    pub fn add(&mut self, code: u32, by: f32) {
        if let Some(value) = self.0.get_mut(code as usize) {
            *value += by;
        }
    }
}

/// L'expérience totale qu'il faut pour atteindre un niveau.
///
/// Le premier coûte 200 points et chacun 150 de plus que le précédent : 200, 550, 1050, 1700… Le pas
/// est `iXPBumpBase` ; la base, `iXPBase`, manque dans `FalloutNV.esm` et vient de l'exécutable.
pub fn xp_for(settings: &HashMap<String, f32>, level: u32) -> i32 {
    let setting = |name: &str, default: f32| settings.get(name).copied().unwrap_or(default) as i32;
    let n = level.saturating_sub(1) as i32;
    n * setting("ixpbase", 200.0) + setting("ixpbumpbase", 150.0) * n * (n - 1) / 2
}

/// Comment un effet en cours agit.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
enum Act {
    /// Donne ou reprend tant par seconde.
    PerSecond,
    /// L'Hydra soigne les membres sur la durée, même après une reprise.
    RestoreLimbs,
    /// Prête sa valeur, et la reprend à la fin.
    Lend,
    /// Un script : son bloc `ScriptEffectUpdate` tourne, et `ScriptEffectFinish` attend.
    Script(u32),
    /// Une prise de drogue dont le corps se souvient ; voir [`super::addiction`].
    Usage,
}

/// Un effet en cours sur le joueur.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ActiveEffect {
    /// L'objet ou la capacité d'où il vient.
    source: u32,
    /// L'effet de base (`MGEF`).
    kind: u32,
    /// La caractéristique touchée.
    value: u32,
    amount: f32,
    /// Ce qu'il lui reste, en secondes.
    left: f32,
    act: Act,
    /// Les variables du script, de son début à sa fin.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    slots: Vec<Value>,
}

impl ActiveEffect {
    /// Est-ce l'effet `kind`, ou vient-il de `source` ?
    pub(super) fn is_from(&self, kind: Option<u32>, source: Option<u32>) -> bool {
        kind == Some(self.kind) || source == Some(self.source)
    }
}

/// Ce que donne un objet pris au Pip-Boy.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Taken {
    /// Pris : le bruit à jouer, ou 0.
    Done { sound: u32 },
    /// Rien à soigner : l'objet reste dans le sac.
    FullHealth,
    IntactLimbs,
    /// Un livre lu : la compétence, et de combien elle monte.
    Read { skill: u32, by: u32 },
}

/// Le corps, côté machine. Rien ici ne se sauvegarde : tout se recalcule depuis `PlayerState` et la
/// fiche.
#[derive(Default)]
pub(super) struct Body {
    pub(super) magic: Arc<Magic>,
    pub(super) modifiers: Modifiers,
    /// Ce que la fiche donne sans aucun effet : ce que lisent les exigences des aptitudes.
    permanent: HashMap<u32, f32>,
    /// Plafond actuel, effets compris. Recalculé au chargement de la fiche.
    max_ap: f32,
    /// Ce que les aptitudes et les drogues ajoutent au seuil de dégâts des vêtements.
    pub(super) threshold: f32,
}

impl Body {
    pub(super) fn new(esm: &EsmContents) -> Self {
        Self { magic: esm.magic.clone(), ..Default::default() }
    }
}

impl super::PlayerState {
    /// Une ancienne partie commence au plafond. Seuls les PA manquants sont
    /// mémorisés, pour que le Jet donne aussi ses 15 PA à un joueur fatigué.
    pub fn available_ap(&self, max_ap: f32) -> f32 {
        (max_ap - self.ap_spent).clamp(0., max_ap.max(0.))
    }
}

impl Machine {
    pub fn sync_action_points(&mut self, base: f32, maximum: f32) {
        self.set_permanent(AP, base);
        self.body.max_ap = maximum.max(0.);
        self.player.ap_spent = self.player.ap_spent.clamp(0., self.body.max_ap);
    }

    pub fn action_points(&self) -> f32 {
        self.player.available_ap(self.body.max_ap)
    }

    /// Dépense des points d'action. Rend `false`, sans rien prendre, s'il en manque.
    pub fn spend_ap(&mut self, cost: f32) -> bool {
        // Une réserve lue à 16,99999 paie un tir à 17.
        if !cost.is_finite() || cost < 0. || self.action_points() + 0.01 < cost {
            return false;
        }
        self.set_ap(self.action_points() - cost);
        true
    }

    fn set_ap(&mut self, n: f32) {
        if !n.is_finite() {
            return;
        }
        self.player.ap_spent = self.body.max_ap - n.clamp(0., self.body.max_ap);
    }

    fn recover_ap(&mut self, dt: f32) {
        let max = self.body.max_ap;
        if !dt.is_finite() || dt <= 0. || max <= 0. || self.player.ap_spent <= 0. || self.is_dead(self.player_form) {
            return;
        }
        // Le réglage donne une fraction du plafond par seconde. À 80 PA,
        // 0,06 donne 4,8 PA par seconde et Nerfs d'acier multiplie par 1,2.
        let rate = self.settings.get("factionpointsrestorerate").copied().unwrap_or(0.06);
        let rate = self.through_perks(point::AP_REGEN, rate, self.player.weapon, 0);
        self.change(AP, rate.max(0.) * max * dt);
    }

    // --- Ce qu'on prend --------------------------------------------------------------------------

    /// Le joueur mange, boit, s'injecte ou lit un objet de son sac. Rend `None` si l'objet ne se
    /// consomme pas.
    pub fn consume(&mut self, item: u32) -> Option<Taken> {
        if self.player.inventory.get(&item).copied().unwrap_or(0) <= 0 {
            return None;
        }
        let magic = self.body.magic.clone();
        if let Some(&skill) = magic.books.get(&item) {
            let bonus = self.settings.get("fbookperkbonus").copied().unwrap_or(3.0);
            let by = self.through_perks(point::SKILL_BOOK, bonus, 0, 0);
            self.give(item, -1);
            self.raise(skill, by);
            self.tally(stat::BOOKS, 1.0);
            return Some(Taken::Read { skill, by: by as u32 });
        }
        let consumable = magic.consumables.get(&item)?;
        let doses: Vec<&Dose> = consumable.doses.iter().filter(|d| self.qualifies(&d.conditions)).collect();
        let is_stimpak = |d: &&Dose| magic.kinds.get(&d.kind).is_some_and(|k| k.archetype == EffectKind::STIMPAK);
        if doses.iter().any(is_stimpak) && self.health_fraction(self.player_form) >= 1.0 {
            return Some(Taken::FullHealth);
        }
        // La trousse a aussi une variante scriptée suivant le mode de jeu.
        // Ne rien dépenser à pleine santé. L'Hydra, elle, a une durée.
        let repairs = consumable.doses.iter().any(|d| {
            d.duration == 0. && magic.kinds.get(&d.kind).is_some_and(|k| k.archetype == EffectKind::RESTORE_LIMBS)
        });
        if repairs && (25..=30).all(|code| self.player.limb(code) == 100.) {
            return Some(Taken::IntactLimbs);
        }
        self.give(item, -1);
        self.budget = self.ceiling;
        self.count_dose(item, consumable, doses.iter().any(is_stimpak), repairs);
        let skilled = |m: &Machine, skill: u32, setting: &str| {
            let mult = m.settings.get(setting).copied().unwrap_or(2.0);
            1.0 + mult * m.player.values.get(&skill).copied().unwrap_or(0.0).clamp(0.0, 100.0) / 100.0
        };
        let medicine = skilled(self, MEDICINE, "fmagicmedicineskillmult");
        let survival = skilled(self, SURVIVAL, "fmagicsurvivalskillmult");
        for dose in doses {
            let Some(&kind) = magic.kinds.get(&dose.kind) else { continue };
            let mut dose = dose.clone();
            if consumable.food {
                if kind.value == HEALTH as i32 && !kind.harms && !kind.recovers {
                    dose.magnitude *= survival;
                }
            } else {
                if consumable.medicine && !kind.harms {
                    dose.magnitude *= medicine;
                }
                if kind.recovers {
                    dose.duration = self.through_perks(point::CHEM_DURATION, dose.duration, 0, 0);
                }
            }
            if kind.value == HEALTH as i32 && !kind.harms && !kind.recovers {
                let healed = dose.magnitude * dose.duration.max(1.0);
                self.tally(if consumable.food { stat::FOOD_HEALTH } else { stat::STIMPAK_HEALTH }, healed);
            }
            self.dose(item, kind, &dose);
        }
        self.risk_addiction(item, consumable);
        self.refresh_body();
        Some(Taken::Done { sound: consumable.sound })
    }

    /// Les prises de drogues du même manque dont le corps se souvient, additionnées.
    pub(super) fn recent_use(&self, withdrawal: u32) -> f32 {
        let of_it = self.player.effects.iter().filter(|e| e.act == Act::Usage && self.withdrawal_of(e.source) == withdrawal);
        of_it.map(|e| e.amount).sum()
    }

    /// Une drogue de ce manque agit-elle encore ?
    pub(super) fn is_high(&self, withdrawal: u32) -> bool {
        self.player.effects.iter().any(|e| e.act != Act::Usage && self.withdrawal_of(e.source) == withdrawal)
    }

    fn withdrawal_of(&self, item: u32) -> u32 {
        self.body.magic.consumables.get(&item).map_or(0, |drug| drug.withdrawal)
    }

    /// Tient les statistiques de ce que le joueur avale.
    fn count_dose(&mut self, item: u32, taken: &crate::formats::esm::magic::Consumable, stimpak: bool, bag: bool) {
        const RAD_X: u32 = 0x0001_5168;
        const RAD_AWAY: u32 = 0x0001_5167;
        let kind = match item {
            _ if bag => stat::DOCTOR_BAGS,
            _ if stimpak => stat::STIMPAKS,
            RAD_X => stat::RAD_X,
            RAD_AWAY => stat::RAD_AWAY,
            _ if taken.medicine => stat::CHEMS,
            _ => u16::MAX,
        };
        if kind != u16::MAX {
            self.tally(kind, 1.0);
        }
        self.employed(item);
    }

    /// Le joueur soigne quelqu'un avec un objet de son sac. La Médecine compte comme pour lui-même.
    pub fn nurse(&mut self, who: u32, item: u32) -> Option<Taken> {
        let most = self.max_health(who).filter(|_| !self.is_dead(who))?;
        if self.player.inventory.get(&item).copied().unwrap_or(0) <= 0 {
            return None;
        }
        let now = self.health_value(who, false);
        if now >= most {
            return Some(Taken::FullHealth);
        }
        let magic = self.body.magic.clone();
        let consumable = magic.consumables.get(&item)?;
        let heals = |d: &&Dose| magic.kinds.get(&d.kind).is_some_and(|k| k.value == HEALTH as i32 && !k.harms);
        let given: f32 = consumable.doses.iter().filter(|d| self.qualifies(&d.conditions)).filter(heals)
            .map(|d| d.magnitude * d.duration.max(1.0)).sum();
        let mult = self.settings.get("fmagicmedicineskillmult").copied().unwrap_or(2.0);
        let medicine = 1.0 + mult * self.player.values.get(&MEDICINE).copied().unwrap_or(0.0).clamp(0.0, 100.0) / 100.0;
        self.give(item, -1);
        self.mend(who, given * medicine);
        Some(Taken::Done { sound: consumable.sound })
    }

    /// Applique au joueur les effets d'une capacité (`CastImmediateOnSelf`).
    pub(super) fn cast_on_player(&mut self, spell: u32) {
        let magic = self.body.magic.clone();
        for dose in magic.spells.get(&spell).into_iter().flatten() {
            if self.qualifies(&dose.conditions) && let Some(&kind) = magic.kinds.get(&dose.kind) {
                self.dose(spell, kind, dose);
                self.spread(spell, kind, dose);
            }
        }
        self.refresh_body();
    }

    /// Met fin aux effets en cours : ceux de `spell`, ou tous. Ils s'achèvent au tour suivant, comme s'ils
    /// étaient arrivés à leur terme.
    pub(super) fn dispel(&mut self, spell: Option<u32>) {
        let ends = |e: &&mut ActiveEffect| e.act != Act::Usage && spell.is_none_or(|spell| e.source == spell);
        for effect in self.player.effects.iter_mut().filter(ends) {
            effect.left = 0.0;
        }
    }

    fn dose(&mut self, source: u32, kind: EffectKind, dose: &Dose) {
        let signed = if kind.harms { -dose.magnitude } else { dose.magnitude };
        let act = match kind.archetype {
            _ if dose.kind == super::addiction::MONITOR => Act::Usage,
            EffectKind::SCRIPT => {
                let slots = self.run_effect(kind.script, &Event::ScriptEffectStart, Vec::new(), 0.0);
                if dose.duration <= 0.0 {
                    self.run_effect(kind.script, &Event::ScriptEffectFinish, slots, 0.0);
                    return;
                }
                self.player.effects.push(ActiveEffect {
                    source, kind: dose.kind, value: 0, amount: 0.0, left: dose.duration, act: Act::Script(kind.script), slots,
                });
                return;
            }
            EffectKind::RESTORE_LIMBS if dose.duration > 0. => Act::RestoreLimbs,
            EffectKind::RESTORE_LIMBS => return self.restore_limbs(signed),

            0 | EffectKind::STIMPAK if kind.value >= 0 => match (kind.recovers, dose.duration > 0.0) {
                (true, true) => Act::Lend,
                (false, true) => Act::PerSecond,
                (true, false) => return,
                (false, false) => return self.change(kind.value as u32, signed),
            },
            _ => return,
        };
        let value = kind.value.max(0) as u32;
        if act == Act::Lend {
            self.player.effects.retain(|e| (e.source, e.kind, e.act) != (source, dose.kind, Act::Lend));
        }
        self.player.effects.push(ActiveEffect {
            source, kind: dose.kind, value, amount: signed, left: dose.duration, act, slots: Vec::new(),
        });
    }

    pub(super) fn restore_limbs(&mut self, by: f32) {
        // Les six jauges du joueur, comme dans RestoreAllBodyPartsSCRIPT.
        for code in 25..=30 {
            self.change_limb(self.player_form, code, Own::Heal(by));
        }
    }

    /// Change pour de bon une réserve : les points de vie, les radiations ou un besoin du mode Hardcore.
    pub(super) fn change(&mut self, value: u32, by: f32) {
        match value {
            _ if LIMBS.contains(&value) => self.change_limb(self.player_form, value, Own::Heal(by)),
            HEALTH => {
                let health = self.health_value(self.player_form, false);
                // Un mort ne se soigne pas.
                if health > 0.0 {
                    let max = self.health_value(self.player_form, true).max(health);
                    self.player.values.insert(HEALTH, (health + by).clamp(0.0, max));
                }
            }
            AP => self.set_ap(self.action_points() + by),
            // « Abîmer » le niveau de radiations, c'est l'augmenter : le steak de Bighorner le fait de
            // 2, et un Rad-Away le « restaure » de 50.
            RADS => {
                let taken = match by < 0.0 {
                    true => {
                        let resisted = self.player_resistance(RADIATION_RESISTANCE);
                        self.through_perks(point::RADIATION, -by * resisted, 0, 0)
                    }
                    false => -by,
                };
                let rads = self.player.values.entry(RADS).or_insert(0.0);
                *rads = (*rads + taken).clamp(0.0, 1000.0);
            }
            // Le même sens : l'eau « restaure » la soif, un whisky l'« abîme ».
            THIRST | HUNGER | SLEEP if self.player.hardcore => {
                let need = self.player.values.entry(value).or_insert(0.0);
                *need = (*need - by).clamp(0.0, 1000.0);
            }
            _ => {}
        }
    }

    /// La part de ce qu'il subit que le joueur garde, face à une résistance en pour cent.
    pub(super) fn player_resistance(&self, code: u32) -> f32 {
        1.0 - (self.innate_resistance(code) + self.body.modifiers.get(code)).min(MAX_RESISTANCE) / 100.0
    }

    /// Chaque point d'Endurance après le premier protège des radiations à 2 %. Le calcul est à
    /// l'exécutable : `FalloutNV.esm` n'a pas de réglage pour lui, et le chiffre vient du guide du jeu.
    fn innate_resistance(&self, code: u32) -> f32 {
        if code != RADIATION_RESISTANCE {
            return 0.0;
        }
        let value = |code| self.player.values.get(&code).copied();
        2.0 * (value(ENDURANCE).unwrap_or(1.0) - 1.0).max(0.0) + value(code).unwrap_or(0.0)
    }

    pub(super) fn damage_resisted(&self) -> f32 {
        self.player_resistance(DAMAGE_RESISTANCE)
    }

    /// Un bloc d'un script d'effet, au nom du joueur, `elapsed` secondes après le précédent. Rend ses
    /// variables.
    pub(super) fn run_effect(&mut self, script: u32, event: &Event, slots: Vec<Value>, elapsed: f32) -> Vec<Value> {
        self.run_effect_on(self.player_form, script, event, slots, elapsed)
    }

    /// Le même, au nom de `who`.
    pub(super) fn run_effect_on(&mut self, who: u32, script: u32, event: &Event, mut slots: Vec<Value>, elapsed: f32) -> Vec<Value> {
        let Some(routine) = self.routines.get(&script).cloned() else { return slots };
        slots.resize(routine.variables.len(), Value::ZERO);
        let Some(body) = routine.handler(event).map(|h| h.body.clone()) else { return slots };
        if body.is_empty() {
            return slots;
        }
        // L'exécution range les variables sous le nom du porteur : on les reprend, sans déranger
        // celles qu'il aurait déjà.
        let before = self.memory.remove(&who);
        let context = Context { self_ref: who, action: self.player_form, slots, elapsed, routine };
        self.execute_body(&body, context);
        let after = self.memory.remove(&who).unwrap_or_default();
        if let Some(before) = before {
            self.memory.insert(who, before);
        }
        after
    }

    // --- Le temps qui passe ----------------------------------------------------------------------

    pub(super) fn tick_body(&mut self, dt: f32) {
        self.recover_ap(dt);
        self.tick_survival(dt);
        self.tick_pulses(dt);
        let mut effects = std::mem::take(&mut self.player.effects);
        for effect in &mut effects {
            let by = effect.amount * dt.min(effect.left);
            match effect.act {
                Act::PerSecond => self.change(effect.value, by),
                Act::RestoreLimbs => self.restore_limbs(by),
                _ => {}
            }
            effect.left -= dt;
        }
        let (over, going): (Vec<_>, Vec<_>) = effects.into_iter().partition(|e| e.left <= 0.0);
        self.player.effects = going;
        self.update_scripts(dt);
        let mut told = Vec::new();
        for effect in over {
            match effect.act {
                Act::Script(script) => _ = self.run_effect(script, &Event::ScriptEffectFinish, effect.slots, 0.0),
                Act::Lend if !told.contains(&effect.source) => {
                    told.push(effect.source);
                    self.effects.push(Effect::WornOff(effect.source));
                }
                _ => {}
            }
        }
        // « Énergie solaire » rend un point de vie par seconde, dehors et de jour.
        let mut regained = 0.0;
        self.each_ability(|_, kind, dose| {
            if !kind.recovers && kind.value == HEALTH as i32 {
                regained += if kind.harms { -dose.magnitude } else { dose.magnitude };
            }
        });
        if regained != 0.0 {
            self.change(HEALTH, regained * dt);
        }
        self.tick_addictions();
        self.refresh_body();
    }

    /// Le bloc `ScriptEffectUpdate` de chaque effet en cours : la nausée du Fixer revient par lui.
    fn update_scripts(&mut self, dt: f32) {
        for index in 0..self.player.effects.len() {
            let Some(effect) = self.player.effects.get_mut(index) else { break };
            let Act::Script(script) = effect.act else { continue };
            let (kind, slots) = (effect.kind, std::mem::take(&mut effect.slots));
            let slots = self.run_effect(script, &Event::ScriptEffectUpdate, slots, dt);
            // Le script a pu mettre fin à un effet, et décaler les autres.
            if let Some(effect) = self.player.effects.get_mut(index).filter(|e| e.kind == kind) {
                effect.slots = slots;
            }
        }
    }

    /// Les effets constants des aptitudes, des capacités, des vêtements et des maux du joueur, ceux
    /// dont les conditions tiennent en ce moment.
    fn each_ability(&mut self, mut found: impl FnMut(u32, EffectKind, &Dose)) {
        let magic = self.body.magic.clone();
        let granted = self.player.perks.iter().flat_map(|(perk, &rank)| {
            let changes = magic.perks.get(perk).map_or(&[][..], |p| &p.changes[..]);
            changes.iter().filter_map(move |(at, _, change)| match change {
                Change::Ability(spell) if at + 1 == rank => Some((*perk, *spell)),
                _ => None,
            })
        });
        let worn = self.player.worn.iter().filter_map(|item| Some((*item, *magic.worn.get(item)?)));
        let own = self.player.spells.iter().copied().chain(self.ailments()).chain(self.withdrawals()).map(|spell| (spell, spell));
        let spells: Vec<(u32, u32)> = granted.chain(worn).chain(own).collect();
        for (source, dose) in spells.iter().filter_map(|(from, spell)| Some((*from, magic.spells.get(spell)?)))
            .flat_map(|(from, doses)| doses.iter().map(move |dose| (from, dose)))
        {
            if let Some(&kind) = magic.kinds.get(&dose.kind)
                && kind.archetype == 0
                && self.qualifies(&dose.conditions)
            {
                found(source, kind, dose);
            }
        }
    }

    /// Recalcule ce qui s'ajoute à la fiche.
    pub(super) fn refresh_body(&mut self) {
        let lent = self.player.effects.iter().filter(|e| e.act == Act::Lend);
        let mut felt: Vec<(u32, u32, f32)> = lent.map(|e| (e.source, e.value, e.amount)).collect();
        self.each_ability(|source, kind, dose| {
            if kind.recovers && kind.value >= 0 {
                felt.push((source, kind.value as u32, if kind.harms { -dose.magnitude } else { dose.magnitude }));
            }
        });
        let mut modifiers = Modifiers::default();
        for &(_, value, by) in &felt {
            modifiers.add(value, by);
        }
        self.player.felt = felt;
        self.body.threshold = self.through_perks(point::THRESHOLD, 0.0, 0, 0) + modifiers.get(DAMAGE_THRESHOLD);
        self.body.modifiers = modifiers;
        self.player.radiation_resistance = self.player_value(RADIATION_RESISTANCE);
    }

    pub fn modifiers(&self) -> &Modifiers {
        &self.body.modifiers
    }

    /// Les points de vie du joueur, dès que la fiche a été présentée à la machine.
    pub fn player_vitals(&self) -> Option<f32> {
        let max = self.max_health(self.player_form)?;
        self.player.values.get(&HEALTH).map(|health| health.clamp(0.0, max))
    }

    pub fn player_rads(&self) -> f32 {
        self.player.values.get(&RADS).copied().unwrap_or(0.0)
    }

    /// Ce que la fiche donne sans aucun effet passager.
    pub fn set_permanent(&mut self, code: u32, value: f32) {
        self.body.permanent.insert(code, value);
    }

    /// Dans la sauvegarde, seule la correction des scripts s'ajoute à la Chance.
    /// Un ModAV ne doit pas figer le bonus d'un vêtement ou d'une drogue.
    fn critical_base(&self, luck: f32) -> f32 {
        let setting = |name: &str, fallback| self.settings.get(name).copied().unwrap_or(fallback);
        let extra = self.player.values.get(&CRIT_CHANCE).copied().unwrap_or(0.);
        setting("favdcritluckbase", 0.) + setting("favdcritluckmult", 1.) * luck + extra
    }

    /// Une caractéristique du joueur en ce moment. Le karma et l'expérience ont leur propre compteur.
    pub(super) fn player_value(&self, code: u32) -> f32 {
        match code {
            _ if LIMBS.contains(&code) => self.player.limb(code),
            23 => self.player.karma as f32,
            24 => self.player.xp as f32,
            AP => self.action_points(),
            CRIT_CHANCE => self.critical_base(self.player_value(LUCK)) + self.modifiers().get(code),
            RADIATION_RESISTANCE => 100.0 * (1.0 - self.player_resistance(code)),
            PAINLESS => self.player.values.get(&code).copied().unwrap_or(0.0) + self.modifiers().get(code),
            _ => self.player.values.get(&code).copied().unwrap_or(0.0),
        }
    }

    pub(super) fn permanent(&self, code: u32) -> f32 {
        if LIMBS.contains(&code) {
            return 100.;
        }
        if code == CRIT_CHANCE {
            return self.critical_base(self.permanent(LUCK));
        }
        self.body.permanent.get(&code).or_else(|| self.player.values.get(&code)).copied().unwrap_or(0.0)
    }

    /// Un gain définitif sur la fiche, que le moteur y reporte.
    fn raise(&mut self, code: u32, by: f32) {
        *self.player.values.entry(code).or_insert(0.0) += by;
        self.effects.push(Effect::Raised { code, by });
    }

    // --- L'expérience ----------------------------------------------------------------------------

    pub fn max_level(&self) -> u32 {
        self.settings.get("imaxcharacterlevel").copied().unwrap_or(30.0) as u32
    }

    /// Le joueur a de quoi passer au niveau suivant.
    pub fn level_due(&self) -> bool {
        self.combat.level < self.max_level() && self.player.xp >= xp_for(&self.settings, self.combat.level + 1)
    }

    /// Le niveau du joueur et l'expérience cumulée de ses deux bornes ; rien au dernier niveau.
    pub fn level_bounds(&self) -> Option<(u32, [i32; 2])> {
        let level = self.combat.level;
        (level < self.max_level()).then(|| (level, [level, level + 1].map(|l| xp_for(&self.settings, l))))
    }

    /// Le joueur gagne de l'expérience. Rend ce qu'il a reçu, « Bon élève » compris.
    pub fn gain_xp(&mut self, xp: i32) -> i32 {
        let xp = match xp > 0 {
            true => self.through_perks(point::EXPERIENCE, xp as f32, 0, 0).round() as i32,
            false => xp,
        };
        self.player.xp += xp;
        xp
    }

    /// Les points de compétence du niveau qu'on atteint.
    ///
    /// Le jeu en donne 10, plus la moitié de l'Intelligence, et garde le demi-point pour le niveau
    /// d'après : à 9 d'Intelligence, 14 puis 15. `iLevelUpSkillPointsBase` vaut 11 dans le plugin,
    /// un de plus que ce que rend la formule du jeu ; on le suit donc à un près.
    pub fn skill_points(&mut self, level: u32) -> u32 {
        let base = self.settings.get("ilevelupskillpointsbase").copied().unwrap_or(11.0) - 1.0;
        let rate = base + self.permanent(9) * 0.5;
        let steps = level.saturating_sub(1) as f32;
        let points = (steps * rate).floor() - ((steps - 1.0).max(0.0) * rate).floor();
        self.through_perks(point::SKILL_POINTS, points, 0, 0).max(0.0) as u32
    }

    /// L'expérience d'un mort que le joueur a tué ou presque : il faut lui avoir pris
    /// `iXPDeathRewardHealthThreshold` pour cent de ses points de vie (40).
    ///
    /// Le plugin range les adversaires en cinq classes selon leur niveau, avec des seuils pour les
    /// créatures (1, 3, 6, 9, 12) et d'autres pour les gens (0, 1, 7, 10, 13), et paie 1, 5, 10, 25 ou
    /// 50 points.
    pub(super) fn reward_kill(&mut self, target: u32) {
        let dealt = self.combat.dealt.remove(&target).unwrap_or(0.0);
        let Some(max) = self.max_health(target).filter(|&max| max > 0.0) else { return };
        let setting = |name: String, default: f32| self.settings.get(&name).copied().unwrap_or(default);
        if dealt * 100.0 < max * setting("ixpdeathrewardhealththreshold".into(), 40.0) {
            return;
        }
        let Some(facts) = self.facts_of(target) else { return };
        let level = facts.stats.map_or(1, |s| self.actor_level(&s)) as f32;
        let (group, floors) = match facts.creature {
            true => ("creature", [1.0, 3.0, 6.0, 9.0, 12.0]),
            false => ("npc", [0.0, 1.0, 7.0, 10.0, 13.0]),
        };
        const CLASSES: [(&str, f32); 5] = [("veryeasy", 1.0), ("easy", 5.0), ("average", 10.0), ("hard", 25.0), ("veryhard", 50.0)];
        let class = (0..CLASSES.len())
            .rev()
            .find(|&i| level >= setting(format!("ixplevelkill{group}{}", CLASSES[i].0), floors[i]))
            .unwrap_or(0);
        let xp = setting(format!("ixprewardkillopponent{}", CLASSES[class].0), CLASSES[class].1);
        let xp = self.gain_xp(xp as i32);
        println!("[Joueur] {xp} points d'expérience pour {target:08X}, niveau {level}.");
    }

    // --- Les aptitudes ---------------------------------------------------------------------------

    /// Ces conditions tiennent-elles pour le joueur ? Voir [`Machine::holds_strictly`].
    fn qualifies(&mut self, conditions: &[Condition]) -> bool {
        self.holds_strictly(conditions, self.player_form, self.player_form)
    }

    /// Le joueur peut-il prendre cette aptitude à ce niveau, avec ces points en plus sur sa fiche ?
    pub fn can_take(&mut self, perk: u32, level: u32, gains: &[(u32, f32)]) -> bool {
        let magic = self.body.magic.clone();
        let Some(rules) = magic.perks.get(&perk) else { return false };
        if self.player.perks.get(&perk).copied().unwrap_or(0) >= rules.ranks.max(1) {
            return false;
        }
        let permanent = self.body.permanent.clone();
        let level = std::mem::replace(&mut self.combat.level, level);
        for &(code, by) in gains {
            *self.body.permanent.entry(code).or_insert(0.0) += by;
        }
        let open = self.qualifies(&rules.requirements);
        self.body.permanent = permanent;
        self.combat.level = level;
        open
    }

    /// Donne au joueur un degré d'une aptitude, et franchit l'étape de quête qui l'accompagne.
    pub fn add_perk(&mut self, perk: u32) {
        let magic = self.body.magic.clone();
        let Some(rules) = magic.perks.get(&perk) else { return };
        let rank = self.player.perks.entry(perk).or_insert(0);
        if *rank >= rules.ranks.max(1) {
            return;
        }
        *rank += 1;
        let rank = *rank;
        self.budget = self.ceiling;
        for (at, _, change) in &rules.changes {
            if let Change::Stage { quest, stage } = change && at + 1 == rank {
                self.set_stage(*quest, *stage);
            }
        }
        self.refresh_body();
    }

    /// Fait passer une valeur par les aptitudes du joueur.
    pub fn through_perks(&mut self, at: u8, base: f32, weapon: u32, target: u32) -> f32 {
        self.perk_value(at, base, weapon, target, None)
    }

    /// Les aptitudes de visée peuvent porter sur une partie précise de la cible.
    /// Le choix du membre ne vit que le temps du calcul, jamais dans la sauvegarde.
    pub fn vats_chance(&mut self, base: f32, weapon: u32, target: u32, limb: u8) -> f32 {
        self.perk_value(point::TO_HIT, base, weapon, target, Some(limb))
    }

    fn perk_value(&mut self, at: u8, base: f32, weapon: u32, target: u32, limb: Option<u8>) -> f32 {
        if self.player.perks.is_empty() {
            return base;
        }
        let magic = self.body.magic.clone();
        let mut entries = Vec::new();
        for (perk, &rank) in &self.player.perks {
            for (degree, priority, change) in magic.perks.get(perk).map_or(&[][..], |p| &p.changes[..]) {
                if let Change::Point { point, how, by, conditions } = change
                    && *point == at
                    && degree + 1 == rank
                {
                    entries.push((*priority, *perk, *how, *by, conditions));
                }
            }
        }
        entries.sort_by_key(|&(priority, perk, ..)| (priority, perk));
        let mut value = base;
        for (.., how, by, conditions) in entries {
            let held = conditions.iter().all(|(tab, group)| {
                let subject = match tab {
                    0 => self.player_form,
                    1 => weapon,
                    _ => target,
                };
                self.holds_for_limb(group, subject, target, limb)
            });
            if held {
                value = match how {
                    Maths::Set => by,
                    Maths::Add => value + by,
                    Maths::Multiply => value * by,
                };
            }
        }
        value
    }

    /// Ce que la compétence du joueur laisse des dégâts d'une arme : la moitié à zéro, tout à cent
    /// (`fDamageSkillBase` et `fDamageSkillMult`, 0,5 chacun).
    pub(super) fn weapon_skill_factor(&self, weapon: u32) -> f32 {
        let Some(&skill) = self.body.magic.weapon_skills.get(&weapon) else { return 1.0 };
        let setting = |name: &str| self.settings.get(name).copied().unwrap_or(0.5);
        let value = self.player.values.get(&skill).copied().unwrap_or(0.0).clamp(0.0, 100.0);
        setting("fdamageskillbase") + setting("fdamageskillmult") * value / 100.0
    }

    // --- Les scripts -----------------------------------------------------------------------------

    /// Les points promis par une aptitude et pas encore placés : « Entraînement intensif » en donne un
    /// de S.P.E.C.I.A.L., « Marquer ! » une compétence marquée.
    pub fn owed_points(&self) -> (u32, u32) {
        (self.player.owed_special, self.player.owed_tags)
    }

    pub fn settle_points(&mut self, special: bool) {
        match special {
            true => self.player.owed_special = 0,
            false => self.player.owed_tags = self.player.owed_tags.saturating_sub(1),
        }
    }

    fn forget_spell(&mut self, spell: u32) {
        self.player.spells.retain(|&s| s != spell);
        self.player.effects.retain(|e| e.source != spell);
        self.player.addictions.remove(&spell);
        self.refresh_body();
    }

    pub(super) fn call_body(&mut self, func: Func, on: u32, values: &[Value], raw: &[Code]) -> Value {
        let form = |i: usize| values.get(i).copied().unwrap_or(Value::ZERO).form();
        let num = |i: usize| values.get(i).copied().unwrap_or(Value::ZERO).number();
        match func {
            Func::GetXPForNextLevel => {
                return Value::Number((xp_for(&self.settings, self.combat.level + 1) - self.player.xp).max(0) as f32);
            }
            Func::AddTagSkills => self.player.owed_tags += num(0).max(0.0) as u32,
            Func::AddSpecialPoints => self.player.owed_special += num(0).max(0.0) as u32,
            // La sortie de Goodsprings propose de refaire le personnage : niveau 1, expérience à zéro,
            // aptitudes et traits retirés, puis les écrans de la création, et l'expérience rendue.
            Func::SetSpecialPoints => self.effects.push(Effect::Open(super::talk::Menu::Special)),
            Func::ResetXP => self.player.xp = 0,
            Func::ShowAllMapMarkers => self.effects.push(Effect::AllMarkers),
            Func::SetAV | Func::ForceAV | Func::ModAV | Func::RestoreAV | Func::DamageActorValue if on != self.player_form => {
                let code = match raw.first() {
                    Some(Code::Word(name)) => super::talk::actor_value_code(name),
                    _ => Some(num(0) as u32),
                };
                let change = match func {
                    Func::SetAV => Own::Set(num(1)),
                    Func::ForceAV => Own::Force(num(1)),
                    Func::ModAV => Own::Add(num(1)),
                    Func::RestoreAV => Own::Heal(num(1).abs()),
                    _ => Own::Heal(-num(1).abs()),
                };
                if let Some(code) = code {
                    if LIMBS.contains(&code) {
                        self.change_limb(on, code, change);
                    } else {
                        self.change_own(on, code, change);
                    }
                }
            }
            // Le médecin soigne une dépendance par un résultat d'étape, qui ne nomme personne : c'est le
            // joueur. Un habitant, lui, n'a ni aptitudes ni effets en cours.
            Func::RemoveSpell if on != self.player_form && self.facts_of(on).is_none() => self.forget_spell(form(0)),
            _ if on != self.player_form => {}
            Func::SetLevel => {
                self.combat.level = (num(0) as u32).max(1);
                self.effects.push(Effect::Level(self.combat.level));
            }
            Func::AddPerk => self.add_perk(form(0)),
            Func::RemovePerk => {
                if self.player.perks.remove(&form(0)).is_some() {
                    self.effects.push(Effect::PerkLost(form(0)));
                    self.refresh_body();
                }
            }
            Func::AddSpell => {
                let spell = form(0);
                if spell != 0 && !self.player.spells.contains(&spell) {
                    self.player.spells.push(spell);
                    self.refresh_body();
                }
            }
            Func::RemoveSpell => {
                self.forget_spell(form(0));
            }
            Func::CastImmediateOnSelf => self.cast_on_player(form(0)),
            Func::SetAV | Func::ForceAV | Func::ModAV | Func::RestoreAV | Func::DamageActorValue => {
                let code = match raw.first() {
                    Some(Code::Word(name)) => super::talk::actor_value_code(name),
                    _ => Some(num(0) as u32),
                };
                let Some(code) = code else { return Value::ZERO };
                match func {
                    Func::SetAV | Func::ForceAV if code == AP => self.set_ap(num(1)),
                    Func::ModAV if code == AP => self.change(AP, num(1)),
                    Func::SetAV | Func::ForceAV if code == CRIT_CHANCE => {
                        let by = num(1) - self.permanent(code);
                        *self.player.values.entry(code).or_default() += by;
                    }
                    Func::RestoreAV => self.change(code, num(1).abs()),
                    Func::DamageActorValue => self.change(code, -num(1).abs()),
                    _ if LIMBS.contains(&code) => {
                        let change = if func == Func::ModAV { Own::Add(num(1)) } else { Own::Set(num(1)) };
                        self.change_limb(on, code, change);
                    }
                    // Le S.P.E.C.I.A.L. et les compétences appartiennent à la fiche : un implant y reste.
                    _ if matches!(code, 5..=11 | 32..=45) => {
                        let by = if matches!(func, Func::SetAV | Func::ForceAV) { num(1) - self.permanent(code) } else { num(1) };
                        self.raise(code, by);
                    }
                    _ => {
                        let value = self.player.values.entry(code).or_insert(0.0);
                        *value = if matches!(func, Func::SetAV | Func::ForceAV) { num(1) } else { *value + num(1) };
                    }
                }
            }
            _ => {}
        }
        Value::ZERO
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::formats::esm::dialogue::{Compare, Operand, RunOn};
    use crate::formats::esm::magic::{Consumable, PerkRules};
    use super::super::Frame;

    const FOOD: u32 = 0x10;
    const CHEM: u32 = 0x11;
    const STIMPAK: u32 = 0x12;
    const PERK: u32 = 0x20;

    fn condition(function: u16, a: u32, compare: Compare, value: f32) -> Condition {
        Condition { compare, or: false, operand: Operand::Number(value), function, params: [a, 0], run_on: RunOn::Subject }
    }

    #[test]
    fn action_points_keep_the_missing_amount_across_effects_and_saves() {
        let mut m = machine();
        m.sync_action_points(80., 80.);
        assert_eq!(m.player_value(AP), 80.);
        m.change(AP, -34.);
        m.sync_action_points(80., 95.);
        assert_eq!(m.player_value(AP), 61.);
        assert_eq!(m.permanent(AP), 80.);
        let save = serde_json::to_value(m.snapshot()).unwrap();
        let mut m = machine();
        m.restore(serde_json::from_value(save.clone()).unwrap());
        m.sync_action_points(80., 95.);
        assert_eq!(m.action_points(), 61.);
        m.sync_action_points(80., 80.);
        assert_eq!(m.action_points(), 46.);
        m.change(AP, -300.);
        assert_eq!(m.action_points(), 0.);
        m.change(AP, 500.);
        assert_eq!(m.action_points(), 80.);
        let mut old = save;
        old["player"].as_object_mut().unwrap().remove("ap_spent").unwrap();
        m.restore(serde_json::from_value(old).unwrap());
        m.sync_action_points(80., 80.);
        assert_eq!(m.action_points(), 80.);
    }

    #[test]
    fn an_attack_costs_its_points_or_nothing() {
        let mut m = machine();
        m.sync_action_points(80., 80.);
        assert!(m.spend_ap(17.) && m.spend_ap(63.));
        assert_eq!(m.action_points(), 0.);
        assert!(!m.spend_ap(1.) && !m.spend_ap(f32::NAN) && !m.spend_ap(-5.));
        assert_eq!(m.action_points(), 0.);
    }

    #[test]
    fn ap_recovery_follows_game_time_and_its_setting() {
        let mut m = machine();
        m.settings.insert("factionpointsrestorerate".into(), 0.1);
        m.sync_action_points(100., 100.);
        m.change(AP, -50.);
        for dt in [0., -2., f32::NAN] {
            m.recover_ap(dt);
            assert_eq!(m.action_points(), 50.);
        }
        m.tick(Frame { delta: 0.5, ..Default::default() });
        assert_eq!(m.action_points(), 55.);
        m.tick(Frame { delta: 10., ..Default::default() });
        assert_eq!(m.action_points(), 100.);
    }

    #[test]
    #[ignore = "nécessite FalloutNV.esm"]
    fn installed_action_points_regenerate_faster_with_nerves_of_steel() {
        let esm = crate::formats::esm::load(&crate::vfs::installed_data().join("FalloutNV.esm")).unwrap();
        let mut m = Machine::load(&esm);
        m.sync_health(1, 100., 100.);
        m.sync_action_points(80., 80.);
        m.change(AP, -34.);
        m.recover_ap(1.);
        assert!((m.action_points() - 50.8).abs() < 0.001);
        m.add_perk(0xe2c49);
        m.recover_ap(1.);
        assert!((m.action_points() - 56.56).abs() < 0.001);
    }

    fn dose(kind: u32, magnitude: f32, duration: f32) -> Dose {
        Dose { kind, magnitude, duration, ..Default::default() }
    }

    /// Un joueur à 100 PV sur 200, et trois objets : un steak, une drogue de Force, un stimpak dont la
    /// version Hardcore ne doit pas jouer.
    fn machine() -> Machine {
        let mut magic = Magic::default();
        let kind = |value, recovers| EffectKind { value, recovers, ..Default::default() };
        magic.kinds.insert(1, kind(16, false));
        magic.kinds.insert(2, kind(5, true));
        magic.kinds.insert(3, EffectKind { archetype: EffectKind::STIMPAK, ..kind(16, false) });
        let hardcore = Dose { conditions: vec![condition(586, 0, Compare::Equal, 1.0)], ..dose(1, 5.0, 6.0) };
        let object = |food, medicine, doses| Consumable { food, medicine, doses, ..Default::default() };
        magic.consumables.insert(FOOD, object(true, false, vec![dose(1, 2.0, 10.0), dose(2, 1.0, 120.0)]));
        magic.consumables.insert(CHEM, object(false, false, vec![dose(2, 2.0, 240.0)]));
        magic.consumables.insert(STIMPAK, object(false, true, vec![hardcore, dose(3, 30.0, 0.0)]));
        let point = |rank, by| (rank, 0, Change::Point { point: point::EXPERIENCE, how: Maths::Multiply, by, conditions: Vec::new() });
        magic.perks.insert(PERK, PerkRules {
            ranks: 2,
            requirements: vec![condition(495, 41, Compare::GreaterOrEqual, 45.0)],
            changes: vec![point(0, 1.1), point(1, 1.2)],
            ..Default::default()
        });
        let mut m = Machine::load(&EsmContents { magic: Arc::new(magic), ..Default::default() });
        m.sync_health(1, 100.0, 200.0);
        for item in [FOOD, CHEM, STIMPAK] {
            m.give(item, 3);
        }
        m
    }

    fn wait(m: &mut Machine, seconds: u32) {
        for _ in 0..seconds {
            m.tick(Frame { delta: 1.0, ..Default::default() });
        }
    }

    #[test]
    fn timed_limb_healing_stops_at_expiry_even_across_a_save() {
        let mut m = machine();
        let player = m.player_form();
        m.change(29, -100.);
        m.change(30, -10.);
        let kind = EffectKind { archetype: EffectKind::RESTORE_LIMBS, value: -1, ..Default::default() };
        m.dose(1, kind, &dose(2, 8., 2.5));
        m.tick_body(0.5);
        assert_eq!(m.limb(player, 29), 4.);
        let saved = serde_json::to_vec(&m.snapshot()).unwrap();
        m.restore(serde_json::from_slice(&saved).unwrap());
        m.tick_body(8.);
        assert_eq!((m.limb(player, 29), m.limb(player, 30)), (20., 100.));
        assert_eq!(m.player_vitals(), Some(100.));
        assert!(m.player.effects.is_empty());
    }

    #[test]
    fn a_stimpak_heals_at_once_and_is_kept_at_full_health() {
        let mut m = machine();
        m.set_actor_value(MEDICINE, 50.0);
        assert_eq!(m.consume(STIMPAK), Some(Taken::Done { sound: 0 }));
        assert_eq!(m.player_vitals(), Some(160.0), "30 x (1 + 2 x 50 / 100)");
        assert_eq!(m.player().inventory[&STIMPAK], 2);
        m.sync_health(1, 200.0, 200.0);
        assert_eq!(m.consume(STIMPAK), Some(Taken::FullHealth));
        assert_eq!(m.player().inventory[&STIMPAK], 2);
        assert_eq!(m.consume(0x99), None);
    }

    #[test]
    fn meals_add_up_but_a_borrowed_point_does_not() {
        let mut m = machine();
        m.set_actor_value(SURVIVAL, 100.0);
        m.consume(FOOD);
        m.consume(FOOD);
        assert_eq!(m.modifiers().get(5), 1.0, "deux steaks, un seul point de Force");
        m.consume(CHEM);
        assert_eq!(m.modifiers().get(5), 3.0);
        wait(&mut m, 12);
        assert_eq!(m.player_vitals(), Some(200.0), "le maximum arrête les 2 x 60 points");
        m.drain_effects();
        wait(&mut m, 120);
        assert_eq!(m.modifiers().get(5), 2.0);
        assert!(m.drain_effects().contains(&Effect::WornOff(FOOD)));
    }

    #[test]
    fn effects_come_back_from_a_save() {
        let mut m = machine();
        m.consume(CHEM);
        wait(&mut m, 200);
        let saved = serde_json::to_string(&m.snapshot()).unwrap();
        let mut m = machine();
        m.restore(serde_json::from_str(&saved).unwrap());
        assert_eq!(m.modifiers().get(5), 2.0);
        wait(&mut m, 41);
        assert_eq!(m.modifiers().get(5), 0.0);
    }

    #[test]
    fn a_higher_degree_replaces_the_lower_one() {
        let mut m = machine();
        assert!(!m.can_take(PERK, 2, &[]));
        assert!(m.can_take(PERK, 2, &[(41, 45.0)]), "les points qu'on vient de placer comptent");
        m.add_perk(PERK);
        assert_eq!(m.gain_xp(100), 110);
        m.add_perk(PERK);
        m.add_perk(PERK);
        assert_eq!(m.player().perks[&PERK], 2);
        assert_eq!(m.gain_xp(100), 120);
        assert!(!m.can_take(PERK, 30, &[(41, 100.0)]));
    }

    #[test]
    fn an_unknown_condition_silences_the_perk() {
        let mut m = machine();
        // Une fonction que le moteur ne tient pas vaut 0 en dialogue ; ici elle ne tient jamais.
        assert!(!m.qualifies(&[condition(9999, 0, Compare::Equal, 0.0)]));
    }

    #[test]
    fn levels_cost_more_and_half_points_carry_over() {
        let settings = HashMap::new();
        assert_eq!([1, 2, 3, 4].map(|level| xp_for(&settings, level)), [0, 200, 550, 1050]);
        let mut m = machine();
        m.set_permanent(9, 9.0);
        assert_eq!([2, 3, 4].map(|level| m.skill_points(level)), [14, 15, 14]);
        m.gain_xp(199);
        assert!(!m.level_due());
        m.gain_xp(1);
        assert!(m.level_due());
    }

    #[test]
    fn more_spread_is_not_more_accuracy() {
        let mut magic = Magic::default();
        let point = |point, by| (0, 0, Change::Point { point, how: Maths::Multiply, by, conditions: Vec::new() });
        magic.perks.insert(PERK, PerkRules {
            ranks: 1,
            changes: vec![point(8, 0.8), point(34, 1.2)],
            ..Default::default()
        });
        let mut m = Machine::load(&EsmContents { magic: Arc::new(magic), ..Default::default() });
        m.add_perk(PERK);
        assert_eq!(m.through_perks(point::SPREAD, 10., 0, 0), 12.);
        assert_eq!(m.vats_chance(10., 0, 0, 26), 8.);
    }

    /// Sur le vrai plugin : les conditions des aptitudes, l'étape de quête d'« Ici et maintenant », et
    /// un personnage neuf que rien n'affaiblit.
    #[test]
    #[ignore = "nécessite FalloutNV.esm"]
    fn installed_perks_and_items() {
        let esm = crate::formats::esm::load(&crate::vfs::installed_data().join("FalloutNV.esm")).unwrap();
        let id = |name: &str| esm.forms_by_name[name];
        let mut m = Machine::load(&esm);
        let mut hero = crate::game::character::Character::new(&esm);
        m.sync_health(1, 100.0, hero.max_health);
        for code in 5..=11 {
            m.set_permanent(code, 5.0);
        }
        for code in 32..=45 {
            m.set_permanent(code, 15.0);
            m.set_actor_value(code, 15.0);
        }
        wait(&mut m, 30);
        assert_eq!(*m.modifiers(), Modifiers::default(), "personne n'est commotionné au réveil");
        m.give(id("stimpak"), 1);
        m.consume(id("stimpak"));
        assert_eq!(m.player_vitals(), Some(139.0));

        assert!(!m.can_take(id("cowboy"), 8, &[(41, 30.0)]), "45 en Armes à feu et 45 en corps à corps");
        assert!(m.can_take(id("cowboy"), 8, &[(41, 30.0), (38, 30.0)]));
        m.add_perk(id("toughness"));
        assert_eq!(m.player_threshold(), 3.0);
        m.add_perk(id("lifegiver"));
        assert_eq!(m.modifiers().get(16), 30.0);
        let after = hero.under(&esm, m.modifiers());
        assert_eq!((after.special, hero.max_health), ([5; 7], 235.0));

        m.gain_xp(50);
        m.add_perk(id("hereandnow"));
        assert_eq!(m.player().xp, 200, "de quoi monter aussitôt");
        assert!(m.level_due());
        m.add_perk(id("intensetraining"));
        m.add_perk(id("tag"));
        assert_eq!(m.owed_points(), (1, 1));

        // « Cow-boy » ne vaut que pour les armes de sa liste, et `SprayAndPray` pour personne ici.
        let (rifle, magnum) = (id("weapnvvarmintrifle"), id("weapnv357revolver"));
        m.add_perk(id("cowboy"));
        m.add_perk(id("sprayandpray"));
        assert_eq!(m.through_perks(point::WEAPON_DAMAGE, 100.0, rifle, 0), 100.0);
        assert_eq!(m.through_perks(point::WEAPON_DAMAGE, 100.0, magnum, 0), 125.0);

        let mut sniper = Machine::load(&esm);
        sniper.add_perk(id("sniper"));
        assert_eq!(sniper.vats_chance(40., rifle, 0, 25), 50.);
        assert_eq!(sniper.vats_chance(40., rifle, 0, 31), 50.);
        assert_eq!(sniper.vats_chance(40., rifle, 0, 26), 40.);
        assert_eq!(sniper.through_perks(point::SPREAD, 1., rifle, 0), 1.);

        m.add_perk(id("fastshot"));
        assert_eq!(m.vats_chance(10., rifle, 0, 26), 8.);
        assert_eq!(m.through_perks(point::SPREAD, 10., rifle, 0), 12.);
        m.add_perk(id("nvsteadychemperk"));
        assert_eq!(m.through_perks(point::SPREAD, 10., rifle, 0), 0.);
    }
}
