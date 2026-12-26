//! Les PV appartiennent à la référence placée. Deux geckos d'une même base
//! partagent leurs statistiques, jamais leurs blessures.
use super::{Context, Effect, EsmContents, Event, Machine, Step, Value};
use std::collections::{HashMap, VecDeque};

#[derive(Clone, Copy, Default)]
pub(super) struct Damage {
    pub(super) base: f32,
    bonus: f32,
    multiplier: f32,
    /// Voir `Weapon::on_hit`.
    pub(super) on_hit: u8,
}

impl Damage {
    fn of(weapon: &crate::formats::esm::Weapon) -> Self {
        // Pour une automatique, le multiplicateur de l'arme est donné par seconde.
        let rate = if weapon.automatic && weapon.shots_per_second > 0. { weapon.shots_per_second } else { 1. };
        // Le plugin donne les dégâts de la décharge entière (45 pour sept plombs du fusil de caravane) :
        // chaque plomb n'en porte que sa part, et c'est à elle que s'oppose le seuil de la cible. Le bonus
        // critique, lui, est déjà celui d'un plomb (6 pour ce même fusil).
        let shares = weapon.projectiles.max(1) as f32;
        Self {
            base: weapon.damage / shares,
            bonus: f32::from(weapon.critical_damage),
            multiplier: weapon.critical_multiplier / rate,
            on_hit: weapon.on_hit,
        }
    }
}

pub(super) struct Combat {
    pub(super) health: HashMap<u32, f32>,
    pub(super) limbs: HashMap<u32, [f32; 7]>,
    /// L'arme du dernier coup porté par le joueur.
    wielded: u32,
    /// Les points de vie que le joueur a pris à chacun.
    pub(super) dealt: HashMap<u32, f32>,
    pub(super) level: u32,
    player_max: f32,
    pub(super) damage: HashMap<u32, Damage>,
    /// Ce que valait le dernier coup une fois l'armure passée, sans le borner aux PV qui restaient :
    /// c'est lui qui décide d'un membre.
    pub(super) blow: f32,
    /// L'atout « Carnage sanglant ».
    pub(super) bloody: u32,
    pub(super) dismemberment: crate::game::display::Dismemberment,
    /// Ce que chaque faction pense des autres, d'après le plugin ; voir `Machine::regard`.
    pub(super) reactions: HashMap<(u32, u32), u32>,
    endurance_mult: f32,
    level_mult: f32,
    /// La part d'un coup que l'armure laisse toujours passer (`fMinDamMultiplier`, 0,2).
    min_damage: f32,
    deaths: VecDeque<(u32, u32, bool)>,
    executing: bool,
    /// Qui se bat contre qui : l'acteur, et sa cible. Le joueur n'y figure jamais comme
    /// acteur — il se bat quand il tire.
    fighting: HashMap<u32, u32>,
    /// La dernière attaque furtive : sa victime, et quand.
    ambush: Option<(u32, f32)>,
    /// Ce que le jeu en dit, avant et après le multiplicateur.
    ambush_text: [String; 2],
    /// Les membres touchés depuis la dernière image : qui, et `GetHitLocation`.
    pub(super) struck: Vec<(u32, u8)>,
    /// Ce qui a fait crier quelqu'un depuis la dernière image : voir `cries`.
    pub(super) cries: Vec<super::cries::Cry>,
    /// Qui a porté à chacun le dernier coup, et sur quel membre.
    pub(super) hurt_by: HashMap<u32, u32>,
    pub(super) touched: HashMap<u32, u8>,
}

/// Combien de temps après une attaque furtive sa victime n'est plus surprise.
const STARTLED: f32 = 2.0;

impl Combat {
    pub(super) fn new(esm: &EsmContents) -> Self {
        Self {
            health: HashMap::new(),
            limbs: HashMap::new(),
            wielded: 0,
            dealt: HashMap::new(),
            level: 1,
            player_max: 0.,
            damage: esm.weapons.iter().map(|(&id, w)| (id, Damage::of(w))).collect(),
            blow: 0.,
            dismemberment: Default::default(),
            bloody: esm.forms_by_name.get("bloodymess").copied().unwrap_or(0),
            reactions: esm.faction_reactions.clone(),
            endurance_mult: esm.setting("fAVDNPCHealthEnduranceMult", 5.),
            level_mult: esm.setting("fAVDNPCHealthLevelMult", 5.),
            min_damage: esm.setting("fMinDamMultiplier", 0.2),
            deaths: VecDeque::new(),
            executing: false,
            fighting: HashMap::new(),
            ambush: None,
            ambush_text: [
                esm.text("sSuccessfulSneakAttackMain", "Attaque furtive - ").to_string(),
                esm.text("sSuccessfulSneakAttackEnd", "X : dégâts !").to_string(),
            ],
            struck: Vec::new(),
            cries: Vec::new(),
            hurt_by: HashMap::new(),
            touched: HashMap::new(),
        }
    }
}

/// Ce qu'un projectile laisse après l'armure : le seuil s'en retranche, sans jamais descendre
/// sous la part minimale. Dans `FalloutNV.esm`, `fMinDamMultiplier` vaut 0,2 : une balle de
/// fusil à vermines (18) contre une armure de combat (seuil 15) passe pour 3,6 et non pour 3.
fn through_armor(damage: f32, threshold: f32, floor: f32) -> f32 {
    (damage - threshold).max(damage * floor)
}

#[cfg(test)]
impl Combat {
    pub(super) fn forget_fights(&mut self) {
        self.fighting.clear();
    }
}

impl Machine {
    pub fn sync_health(&mut self, level: u32, current: f32, maximum: f32) {
        self.combat.level = level.max(1);
        self.combat.player_max = maximum;
        self.set_actor_value(16, current);
    }

    pub(super) fn max_health(&self, form: u32) -> Option<f32> {
        if form == self.player_form {
            return (self.combat.player_max > 0.).then_some(self.combat.player_max);
        }
        let actor = self.facts_of(form)?;
        let s = actor.stats?;
        let base = s.base_health.max(0) as f32;
        // VCG02CrGecko : 20 PV, même si son patron en a 65. Un zéro
        // explicite dans DATA désigne un mort dès le chargement.
        if actor.creature || base == 0. {
            return Some(base);
        }
        let level = self.actor_level(&s);
        // FalloutNV.esm : les deux GMST valent 5. Sunny (70, END 4, niv. 2,
        // auto) donne 90 PV. Doc et Easy Pete (50, END 4, manuels) en ont 65.
        // Calcul recoupé avec les mesures de NVForever, combat-rules.md, Health.
        let bonus = if s.auto_calc {
            level.saturating_sub(1) as f32 * self.combat.level_mult
        } else {
            0.
        };
        Some(
            (base + f32::from(s.endurance.saturating_sub(1)) * self.combat.endurance_mult + bonus)
                .max(1.),
        )
    }

    /// Le niveau d'un habitant : le sien, ou une part de celui du joueur, entre ses deux bornes.
    pub(super) fn actor_level(&self, s: &crate::formats::esm::ActorStats) -> u32 {
        if !s.player_mult {
            return u32::from(s.level);
        }
        let scaled = (self.combat.level as f32 * f32::from(s.level) / 1000.) as u32;
        let upper = if s.max_level == 0 { u32::MAX } else { u32::from(s.max_level) };
        scaled.min(upper).max(u32::from(s.min_level))
    }

    pub(super) fn health_value(&self, form: u32, base: bool) -> f32 {
        if !base {
            if form == self.player_form {
                return self
                    .player
                    .values
                    .get(&16)
                    .copied()
                    .unwrap_or(self.combat.player_max);
            }
            if let Some(&hp) = self.combat.health.get(&form) {
                return hp;
            }
        }
        self.max_health(form).unwrap_or(0.)
    }

    /// `ResetHealth` : un vivant retrouve toute sa santé. Un mort reste mort.
    pub(super) fn reset_health(&mut self, form: u32) {
        if !self.is_dead(form) {
            self.mend_limbs(form);
        }
        if form == self.player_form {
            let full = self.combat.player_max;
            self.player.values.insert(16, full);
        } else if !self.is_dead(form) {
            self.combat.health.remove(&form);
        }
    }

    /// Son courage (`AIDT`+1), de 0 à 4. Moyen pour qui n'en dit rien.
    pub(crate) fn confidence(&self, form: u32) -> u8 {
        self.facts_of(form).map_or(2, |facts| facts.confidence)
    }

    /// Les points de vie qui restent à cet habitant.
    pub(crate) fn health_left(&self, form: u32) -> f32 {
        self.health_value(form, false)
    }

    pub(crate) fn health_fraction(&self, form: u32) -> f32 {
        match self.max_health(form) {
            Some(max) if max > 0. => (self.health_value(form, false) / max).clamp(0., 1.),
            Some(_) => 0.,
            None => 1.,
        }
    }

    pub fn is_dead(&self, form: u32) -> bool {
        if form == self.player_form {
            return self.combat.player_max > 0. && self.health_value(form, false) <= 0.;
        }
        self.combat
            .health
            .get(&form)
            .copied()
            .or_else(|| self.max_health(form))
            == Some(0.)
    }

    pub fn is_present(&self, form: u32) -> bool {
        self.is_enabled(form) && !self.is_masked(form) && !self.is_lost(form) && !self.objects.get(&form).is_some_and(|o| o.deleted)
    }

    pub fn can_target(&self, form: u32) -> bool {
        self.is_present(form) && !self.is_dead(form)
    }

    fn combat_log(&mut self, text: String) {
        let line = format!("[Combat] {text}");
        println!("{line}");
        self.effects.push(Effect::Message(line));
    }

    pub(super) fn apply_impact(&mut self, target: u32, attacker: u32, weapon: u32, force: f32, vats: bool) -> f32 {
        let profile = self.combat.damage.get(&weapon).copied().unwrap_or_default();
        if attacker != self.player_form {
            return self.apply_damage(target, attacker, profile.base * force);
        }
        // OnHit peut avoir fait disparaître la cible. Les objets, dont les bouteilles
        // de Sunny, ont bien reçu leurs événements mais n'ont pas de PV à perdre.
        if target == attacker || !self.can_target(target) || self.max_health(target).is_none() {
            return 0.;
        }
        let base = profile.base * self.weapon_skill_factor(weapon) * self.vigour(weapon) + self.brawn(weapon);
        let base = self.through_perks(super::point::WEAPON_DAMAGE, base, weapon, target) * force;
        if !base.is_finite() || base <= 0. {
            return 0.;
        }
        let surprise = self.surprise(target, weapon);
        let mut damage = base * surprise;
        let mut critical = false;
        if profile.multiplier > 0. && profile.bonus > 0.
            && (surprise > 1. || self.critical_roll(profile.multiplier, weapon, target, vats))
        {
            let bonus = self.through_perks(super::point::CRITICAL_DAMAGE, profile.bonus, weapon, target);
            if bonus.is_finite() && bonus > 0. {
                // Chaque plomb ajoute son bonus, une seule annonce pour la décharge.
                const NOTICE: &str = "Coup critique !";
                if !self.effects.iter().any(|e| matches!(e, Effect::Message(s) if s == NOTICE)) {
                    self.effects.push(Effect::Message(NOTICE.to_owned()));
                }
                damage += bonus;
                critical = true;
            }
        }
        // Un seul passage par le seuil, les PV et les événements de mort.
        self.combat.wielded = weapon;
        let dealt = self.apply_damage(target, attacker, damage);
        if dealt > 0.0 {
            self.landed(target, weapon, 0, super::feats::Blow::Hit, dealt);
            if critical {
                self.landed(target, weapon, 0, super::feats::Blow::Critical, 0.0);
            }
        }
        dealt
    }

    fn critical_roll(&mut self, multiplier: f32, weapon: u32, target: u32, vats: bool) -> bool {
        let chance = self.player_value(super::body::CRIT_CHANCE) * multiplier;
        let mut chance = self.through_perks(super::point::CRITICAL_CHANCE, chance, weapon, target);
        if vats {
            chance += self.settings.get("fvatscriticalchancebonus").copied().unwrap_or(5.);
        }
        if !chance.is_finite() || chance <= 0. {
            return false;
        }
        // Préserver les fractions de pour cent, notamment sur une rafale.
        chance >= 100. || f64::from(self.rng.draw()) * (100. / 2_147_483_648.) < f64::from(chance)
    }

    /// Le multiplicateur d'une attaque furtive, ou 1. `fCombatDamageBonusSneakingMult` vaut 2 dans le
    /// plugin ; son pendant pour le corps à corps n'y est pas, et 5 est la valeur que le jeu documente.
    /// Tous les projectiles d'une même décharge en profitent, le coup suivant non.
    fn surprise(&mut self, target: u32, weapon: u32) -> f32 {
        if !self.is_sneaking(self.player_form) || self.detects(target, self.player_form) || !self.can_act(target) {
            return 1.0;
        }
        let melee = (1.0..=3.0).contains(&self.weapon_kind(weapon));
        let setting = |name: &str, fallback| self.settings.get(name).copied().unwrap_or(fallback);
        let by = match melee {
            true => setting("fcombatdamagebonusmeleesneakingmult", 5.0),
            false => setting("fcombatdamagebonussneakingmult", 2.0),
        };
        match self.combat.ambush {
            Some((who, at)) if who == target && at == self.clock => return by,
            Some((who, at)) if who == target && self.clock - at < STARTLED => return 1.0,
            _ => {}
        }
        self.combat.ambush = Some((target, self.clock));
        let [before, after] = &self.combat.ambush_text;
        self.effects.push(Effect::Message(format!("{before}{by}{after}")));
        by
    }

    /// Un coup porté par un habitant : son arme, ou ses crocs quand `weapon` vaut 0, avec les
    /// dégâts que le moteur a comptés. Les blocs `OnHit` et `OnHitWith` partent comme pour un
    /// tir du joueur.
    pub fn strike(&mut self, target: u32, attacker: u32, weapon: u32, damage: f32) -> f32 {
        if !self.can_target(target) {
            return 0.;
        }
        self.budget = self.budget.max(1);
        self.fire_matching(target, Event::OnHit, attacker, attacker);
        if weapon != 0 {
            self.fire_matching(target, Event::OnHitWith, weapon, attacker);
        }
        self.apply_damage(target, attacker, damage)
    }

    /// Ce qu'il reste d'un projectile de `damage` une fois l'armure du joueur traversée.
    pub fn through_player_armor(&self, damage: f32) -> f32 {
        through_armor(damage * self.damage_resisted(), self.player_threshold(), self.combat.min_damage)
    }

    fn apply_damage(&mut self, target: u32, attacker: u32, damage: f32) -> f32 {
        if damage <= 0. || target == self.player_form || self.is_ghost(target) || self.max_health(target).is_none() {
            return 0.;
        }
        let threshold = self.threshold_of(target);
        let damage = through_armor(damage, threshold, self.combat.min_damage);
        self.combat.blow = damage;
        let hp = self.health_value(target, false);
        if hp <= 0. {
            return 0.;
        }
        self.combat.hurt_by.insert(target, attacker);
        if attacker == self.player_form {
            *self.combat.dealt.entry(target).or_default() += damage.min(hp);
            if self.is_innocent(target) && !self.is_teammate(target) {
                self.assault(target);
            }
        }
        if damage >= hp && self.is_teammate(target) && !self.player.hardcore {
            self.combat_log(format!("{target:08X}, compagnon du joueur, est à terre."));
            self.fell(target);
        } else if damage >= hp {
            self.kill(target, attacker);
            self.dispatch_deaths();
        } else {
            self.combat.health.insert(target, hp - damage);
            self.cry_out(target, "Hit", attacker);
            self.combat_log(format!(
                "{target:08X} perd {damage} PV, reste {} PV.",
                hp - damage
            ));
        }
        // Qui survit à un coup riposte, même s'il n'en voulait à personne : c'est ce qui fait
        // tourner Sunny Smiles contre le joueur qui lui tire dessus.
        if attacker != 0 && self.can_target(target) && !self.forgives(target, attacker) {
            self.start_combat(target, attacker);
        }
        damage.min(hp)
    }

    /// Ceux qui se battent, et contre qui : `(acteur, cible)`, dans un ordre stable.
    pub fn fighters(&self) -> Vec<(u32, u32)> {
        let mut fighters: Vec<(u32, u32)> = self.combat.fighting.iter().map(|(&a, &t)| (a, t)).collect();
        fighters.sort_unstable();
        fighters
    }

    pub fn combat_target(&self, actor: u32) -> Option<u32> {
        self.combat.fighting.get(&actor).copied()
    }

    /// `actor` se met à attaquer `target`. Le bloc `OnStartCombat` de son script part la
    /// première fois, pas quand il change de cible.
    pub fn start_combat(&mut self, actor: u32, target: u32) {
        // Un compagnon ne se retourne pas contre les siens : la balle était perdue.
        if self.in_party(actor) && self.in_party(target) {
            return;
        }
        if actor == target || actor == self.player_form || target == 0 || !self.can_act(actor) || !self.can_target(target)
            || self.is_restrained(actor)
        {
            return;
        }
        match self.combat.fighting.insert(actor, target) {
            Some(previous) if previous == target => return,
            Some(_) => return self.combat_log(format!("{actor:08X} se retourne contre {target:08X}.")),
            None => {}
        }
        self.combat_log(format!("{actor:08X} attaque {target:08X}."));
        self.cry_out(actor, "NormalToCombat", target);
        self.budget = self.budget.max(1);
        self.fire_matching(actor, Event::OnStartCombat, target, target);
    }

    /// `actor` cesse de se battre, et son bloc `OnCombatEnd` part.
    pub fn stop_combat(&mut self, actor: u32) {
        if self.combat.fighting.remove(&actor).is_none() {
            return;
        }
        self.combat_log(format!("{actor:08X} cesse le combat."));
        if self.can_act(actor) {
            self.cry_out(actor, "CombatToNormal", self.player_form);
        }
        self.budget = self.budget.max(1);
        self.fire_matching(actor, Event::OnCombatEnd, 0, 0);
    }

    /// `StartCombat`. Sans cible, il vise le joueur : c'est l'usage des scripts du jeu
    /// (`StartCombat player`), et le seul sens d'un appel nu.
    pub(super) fn call_start_combat(&mut self, on: u32, values: &[Value]) -> Value {
        let target = values.first().map(|v| v.form()).filter(|&f| f != 0).unwrap_or(self.player_form);
        self.start_combat(on, target);
        Value::ZERO
    }

    /// La commande `kill` de la console.
    pub fn slay(&mut self, target: u32) {
        let hp = self.health_value(target, false);
        *self.combat.dealt.entry(target).or_default() += hp;
        self.kill(target, self.player_form);
    }

    pub(super) fn kill(&mut self, target: u32, killer: u32) {
        if target == self.player_form || self.health_value(target, false) <= 0. {
            return;
        }
        let Some(actor) = self.facts_of(target) else {
            return;
        };
        if self.is_essential(target) {
            self.combat_log(format!("{target:08X} est essentiel, maintenu à 1 PV."));
            self.fell(target);
            return;
        }
        let murder = match killer == self.player_form {
            true => self.is_innocent(target),
            false => !actor.creature && killer != 0 && killer != target && !self.hostile_to(target, killer),
        };
        if killer == self.player_form {
            let aware = self.saw_it_coming(target);
            self.effects.push(Effect::Crime(super::Crime::Killing { victim: target, murder, aware }));
        }
        self.combat.health.insert(target, 0.);
        self.count_death(target, killer);
        self.cry_out(target, "Death", killer);
        self.mourn(target, killer);
        // Un mort ne se bat plus ; ceux qui le visaient s'en rendront compte à leur tour.
        self.combat.fighting.remove(&target);
        self.combat.deaths.push_back((target, killer, murder));
        self.combat_log(format!("{target:08X} meurt (0 PV)."));
        if killer == self.player_form {
            self.judge_kill(target);
            self.slew(target, self.combat.wielded);
        }
        self.reward_kill(target);
    }

    pub(super) fn resurrect(&mut self, target: u32) {
        if target != self.player_form
            && self.is_dead(target)
            && self.max_health(target).is_some_and(|v| v > 0.)
        {
            self.combat.health.remove(&target);
            self.mend_limbs(target);
            self.ledger.maimed.remove(&target);
            self.combat_log(format!("{target:08X} revient à la vie."));
        }
    }

    // Un Kill peut viser son propre script. Le lancer récursivement écraserait
    // les variables locales du bloc OnDeath au retour du bloc appelant.
    pub(super) fn execute_body(&mut self, body: &[Step], mut context: Context) {
        let nested = std::mem::replace(&mut self.combat.executing, true);
        self.block(body, &mut context);
        self.memory.insert(context.self_ref, context.slots);
        self.combat.executing = nested;
        if !nested {
            self.dispatch_deaths();
        }
    }

    fn dispatch_deaths(&mut self) {
        if self.combat.executing || self.combat.deaths.is_empty() {
            return;
        }
        self.combat.executing = true;
        // Une chaîne OnDeath -> Resurrect -> Kill ne doit jamais boucler
        // indéfiniment, même si chaque événement réarme le budget de la VM.
        for _ in 0..256 {
            let Some((actor, killer, murder)) = self.combat.deaths.pop_front() else {
                break;
            };
            self.fire_matching(actor, Event::OnDeath, killer, killer);
            if murder {
                self.fire_matching(actor, Event::OnMurder, killer, killer);
            }
        }
        if !self.combat.deaths.is_empty() {
            self.combat.deaths.clear();
            self.starved = true;
            self.combat_log("Chaîne d'événements de mort interrompue.".into());
        }
        self.combat.executing = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::formats::esm::dialogue::{Compare, Condition, Operand, RunOn};
    use crate::formats::esm::{Actor, ActorStats, Script, ScriptKind, Weapon};

    const TARGET: u32 = 0xaaa;
    const SECOND: u32 = 0xaab;
    const BASE: u32 = 0xbbb;
    const GUN: u32 = 0xccc;

    fn fixture(actor: Actor, source: &str) -> Machine {
        let mut esm = EsmContents::default();
        esm.bases.extend([(TARGET, BASE), (SECOND, BASE)]);
        esm.forms_by_name.insert("cible".into(), TARGET);
        esm.actors.insert(BASE, actor);
        esm.weapons.insert(
            GUN,
            Weapon {
                damage: 4.,
                ..Default::default()
            },
        );
        if !source.is_empty() {
            esm.object_scripts.insert(BASE, 0x900);
            esm.scripts.insert(
                0x900,
                Script {
                    editor_id: "CombatTest".into(),
                    kind: ScriptKind::Object,
                    source: source.into(),
                    variables: vec![],
                    indices: vec![],
                },
            );
        }
        Machine::load(&esm)
    }

    fn npc() -> Actor {
        Actor {
            stats: Some(ActorStats {
                base_health: 8,
                endurance: 1,
                level: 1,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn scripts_can_spend_and_restore_action_points_without_changing_the_maximum() {
        let mut m = fixture(npc(), "scn CombatTest\nbegin OnHit\n\
            player.damageav actionpoints 34\n\
            if player.getav actionpoints == 46 && player.getbaseav actionpoints == 80\n\
            player.restoreav actionpoints 5\nendif\nend");
        let p = m.player_form();
        m.sync_action_points(80., 80.);
        m.hit(TARGET, p, GUN);
        assert_eq!(m.action_points(), 51.);
        assert_eq!(m.permanent(12), 80.);
    }

    #[test]
    fn template_groups_are_independent_and_scaled_level_is_bounded() {
        let mut esm = EsmContents::default();
        esm.bases.insert(TARGET, BASE);
        esm.actors.insert(
            BASE,
            Actor {
                template: 101,
                template_flags: 2,
                ..npc()
            },
        );
        esm.leveled_actors.insert(
            101,
            vec![crate::formats::esm::LeveledEntry {
                level: 1,
                item: 102,
            }],
        );
        esm.actors.insert(
            102,
            Actor {
                essential: true,
                stats: Some(ActorStats {
                    auto_calc: true,
                    base_health: 50,
                    endurance: 4,
                    level: 1500,
                    player_mult: true,
                    min_level: 3,
                    max_level: 6,
                    ..Default::default()
                }),
                ..npc()
            },
        );
        let mut m = Machine::load(&esm);
        assert_eq!(m.max_health(TARGET), Some(75.));
        m.sync_health(10, 4., 8.);
        assert_eq!(m.health_fraction(m.player_form()), 0.5);
        assert_eq!(m.max_health(TARGET), Some(90.));
        m.kill(TARGET, m.player_form());
        assert!(
            m.is_dead(TARGET),
            "l'attribut essentiel n'est pas hérité avec les stats"
        );
    }

    #[test]
    fn armor_holds_back_its_threshold_but_never_everything() {
        assert_eq!(through_armor(18., 0., 0.2), 18.);
        assert_eq!(through_armor(18., 6., 0.2), 12.);
        // Armure de combat contre fusil à vermines : la part minimale l'emporte.
        assert!((through_armor(18., 15., 0.2) - 3.6).abs() < 1e-5);
    }

    #[test]
    fn a_resident_in_armor_loses_less() {
        const VEST: u32 = 0xddd;
        let mut esm = EsmContents::default();
        esm.bases.insert(TARGET, BASE);
        esm.armors.insert(
            VEST,
            crate::formats::esm::Armor {
                slots: crate::formats::esm::biped::UPPER_BODY,
                male_model: "armor\\vest.nif".into(),
                threshold: 3.,
                ..Default::default()
            },
        );
        esm.actors.insert(BASE, Actor { inventory: vec![VEST], ..npc() });
        let mut m = Machine::load(&esm);
        let damage = m.strike(TARGET, m.player_form(), 0, 5.);
        assert_eq!(damage, 2.);
        let arm = crate::formats::esm::vats::Part {
            name: String::new(), bone: String::new(), root: String::new(),
            kind: 3, value: 27, health: 50, chance: 45, absolute: false, ..Default::default() };
        m.wound(TARGET, &arm, damage, 0, m.player_form());
        assert_eq!(m.health_value(TARGET, false), 6., "8 PV, 5 de dégâts moins 3 de seuil");
        assert_eq!(m.limb(TARGET, 27), 50., "les 2 dégâts retirent la moitié des 4 PV du bras");
        assert_eq!(m.limb(TARGET, 28), 100.);
        assert_eq!(m.limb(SECOND, 27), 100.);
    }

    #[test]
    fn faction_relation_distinguishes_an_enemy_from_a_civilian() {
        let mut esm = EsmContents::default();
        esm.bases.insert(TARGET, BASE);
        esm.actors.insert(
            BASE,
            Actor {
                aggression: 1,
                factions: vec![(55, 0)],
                ..npc()
            },
        );
        esm.actors.insert(
            7,
            Actor {
                factions: vec![(44, 0)],
                ..npc()
            },
        );
        esm.faction_reactions.insert((55, 44), 1);
        let m = Machine::load(&esm);
        assert!(m.hostile_to(TARGET, m.player_form()));
    }

    #[test]
    fn an_impact_counts_the_projectile_only_once_and_skips_invalid_parts() {
        let mut m = fixture(npc(), "scn CombatTest\nbegin OnHit\ndamageav leftmobilitycondition 10\nend");
        let p = m.player_form();
        let dealt = m.hit(TARGET, p, GUN);
        assert_eq!(dealt, 4.);
        assert_eq!(m.health_value(TARGET, false), 4.);
        assert_eq!(m.limb(TARGET, 29), 90., "le script OnHit a déjà blessé la jambe");
        let mut leg = crate::formats::esm::vats::Part {
            name: String::new(), bone: String::new(), root: String::new(),
            kind: 5, value: 29, health: 0, chance: 40, absolute: false, ..Default::default() };
        m.wound(TARGET, &leg, dealt, GUN, p);
        leg.health = 100;
        m.wound(TARGET, &leg, f32::NAN, GUN, p);
        m.wound(TARGET, &leg, -1., GUN, p);
        assert_eq!(m.limb(TARGET, 29), 90.);
        m.wound(TARGET, &leg, dealt, GUN, p);
        assert_eq!(m.limb(TARGET, 29), 40.);
        assert_eq!(m.health_value(TARGET, false), 4.);
        leg.health = 20;
        m.wound(TARGET, &leg, dealt, GUN, p);
        assert_eq!(m.limb(TARGET, 29), 0.);
        m.kill(SECOND, p);
        m.wound(SECOND, &leg, dealt, GUN, p);
        assert_eq!(m.limb(SECOND, 29), 100.);
    }

    #[test]
    #[ignore = "nécessite FalloutNV.esm"]
    fn installed_adamantium_skeleton_halves_limb_damage_only_for_the_player() {
        let path = crate::vfs::installed_data();
        let esm = crate::formats::esm::load(&path.join("FalloutNV.esm")).unwrap();
        let mut m = Machine::load(&esm);
        let p = m.player_form();
        m.sync_health(1, 200., 200.);
        let parts = &esm.body_parts[&crate::formats::esm::vats::HUMANOID];
        let head = parts.iter().find(|part| part.value == 25).unwrap();
        assert_eq!(head.health, 20);
        m.wound(p, head, 20., 0, SECOND);
        assert_eq!(m.limb(p, 25), 75.);
        m.add_perk(0x94ec4);
        m.wound(p, head, 20., 0, SECOND);
        assert_eq!(m.limb(p, 25), 62.5);
        assert_eq!(m.health_value(p, false), 200.);
    }

    #[test]
    fn scripts_and_conditions_agree_on_wounded_limbs() {
        let mut m = fixture(npc(), "scn CombatTest\nbegin OnHit\n\
            damageav leftattackcondition 70\n\
            player.damageav perceptioncondition 150\n\
            if getav leftattackcondition == 30 && getbaseav leftattackcondition == 100\n\
            player.restoreav perceptioncondition 12\nendif\nend");
        let p = m.player_form();
        m.hit(TARGET, p, GUN);
        assert_eq!(m.limb(TARGET, 27), 30.);
        assert_eq!(m.limb(SECOND, 27), 100.);
        assert_eq!(m.limb(TARGET, 28), 100.);
        assert_eq!(m.player().limb(25), 12.);
        let condition = |function, code, n| Condition {
            compare: Compare::Equal, or: false, operand: Operand::Number(n), function,
            params: [code, 0], run_on: RunOn::Subject,
        };
        assert!(m.holds(&[condition(14, 27, 30.), condition(277, 27, 100.)], TARGET, p));
        assert!(m.holds(&[condition(14, 25, 12.), condition(277, 25, 100.)], p, TARGET));
        m.reset_health(TARGET);
        assert_eq!(m.limb(TARGET, 27), 100.);
        assert_eq!(m.limb(p, 25), 12.);
    }

    #[test]
    fn limbs_survive_saves_without_crippling_old_characters() {
        use super::super::slumber::Change;
        let mut m = fixture(npc(), "");
        let p = m.player_form();
        let old = serde_json::to_value(m.snapshot()).unwrap();
        assert!(old.get("limbs").is_none());
        m.change_limb(TARGET, 29, Change::Set(10.));
        m.change_limb(TARGET, 29, Change::Add(-30.));
        m.change_limb(TARGET, 29, Change::Heal(f32::NAN));
        m.change_limb(SECOND, 31, Change::Force(52.5));
        m.change_limb(p, 25, Change::Heal(-100.));
        let saved = serde_json::to_vec(&m.snapshot()).unwrap();
        m.restore(serde_json::from_value(old).unwrap());
        for who in [p, TARGET, SECOND] {
            for code in 25..=31 {
                assert_eq!(m.limb(who, code), 100.);
            }
        }
        m.restore(serde_json::from_slice(&saved).unwrap());
        assert_eq!((m.limb(p, 25), m.limb(TARGET, 29), m.limb(SECOND, 31)), (0., 0., 52.5));
        m.change_limb(SECOND, 31, Change::Heal(200.));
        assert!(!m.combat.limbs.contains_key(&SECOND));
        m.slay(TARGET);
        m.resurrect(TARGET);
        assert_eq!(m.limb(TARGET, 29), 100.);
        m.reset_health(p);
        assert_eq!(m.limb(p, 25), 100.);
    }

    #[test]
    fn legacy_snapshot_defaults_to_full_health_and_keeps_visibility() {
        let mut m = fixture(npc(), "");
        let p = m.player_form();
        m.object_or_actor(TARGET).unwrap().enabled = false;
        m.hit(TARGET, p, GUN);
        assert_eq!(m.health_value(TARGET, false), 8.);
        let mut legacy = serde_json::to_value(m.snapshot()).unwrap();
        legacy.as_object_mut().unwrap().remove("health");
        m.object_or_actor(TARGET).unwrap().enabled = true;
        m.hit(TARGET, p, GUN);
        assert_eq!(m.health_value(TARGET, false), 4.);
        m.restore(serde_json::from_value(legacy).unwrap());
        assert!(!m.is_present(TARGET));
        assert_eq!(m.health_value(TARGET, false), 8.);
    }

    #[test]
    fn wounds_are_per_reference_and_conditions_see_them() {
        let mut m = fixture(npc(), "");
        let player = m.player_form();
        m.hit(TARGET, player, GUN);
        assert_eq!(m.health_value(TARGET, false), 4.);
        assert_eq!(m.health_value(SECOND, false), 8.);
        let condition = |function, n| Condition {
            compare: Compare::Equal,
            or: false,
            operand: Operand::Number(n),
            function,
            params: [16, 0],
            run_on: RunOn::Subject,
        };
        assert!(m.holds(
            &[condition(431, 0.5), condition(14, 4.), condition(277, 8.)],
            TARGET,
            player
        ));
        m.hit(TARGET, player, GUN);
        assert!(m.holds(&[condition(46, 1.), condition(431, 0.)], TARGET, player));
        assert!(!m.is_dead(SECOND));
        assert!(!m.is_dead(0x1234));
    }

    #[test]
    fn a_teammate_neither_dies_nor_turns_on_the_player() {
        let mut m = fixture(Actor { aggression: 1, ..npc() }, "");
        let player = m.player_form();
        m.call_teammate(TARGET, true);
        m.strike(TARGET, player, 0, 2.0);
        assert_eq!(m.combat_target(TARGET), None, "un coup perdu ne le retourne pas");
        assert_eq!(m.health_value(TARGET, false), m.max_health(TARGET).unwrap() - 2.0);
        m.start_combat(SECOND, player);
        assert_eq!(m.party_foes(), [SECOND]);
        m.strike(TARGET, SECOND, 0, 100_000.0);
        assert!(!m.is_dead(TARGET) && m.is_down(TARGET) && !m.can_act(TARGET));
        assert_eq!(m.health_value(TARGET, false), 1.0);
        m.mend_party(1.0);
        assert!(m.health_value(TARGET, false) > 1.0);
        // Congédié, il redevient mortel.
        m.call_teammate(TARGET, false);
        m.strike(TARGET, SECOND, 0, 100_000.0);
        assert!(m.is_dead(TARGET));
    }

    #[test]
    fn essentials_survive_and_murder_requires_a_non_hostile_npc() {
        // Chaque mort rapporte en plus ce que vaut son niveau : ici 5 points pour une personne, 1 pour
        // une bête.
        for (creature, aggression, essential, xp) in [
            (false, 1, true, 0),
            (false, 1, false, 16),
            (false, 2, false, 6),
            (true, 0, false, 2),
        ] {
            let mut m = fixture(
                Actor {
                    creature,
                    aggression,
                    essential,
                    ..npc()
                },
                "scn CombatTest\nbegin OnDeath player\nRewardXP 1\nend\nbegin OnMurder player\nRewardXP 10\nend",
            );
            for _ in 0..4 {
                m.hit(TARGET, m.player_form(), GUN);
            }
            assert_eq!(m.is_dead(TARGET), !essential);
            assert_eq!(
                m.health_value(TARGET, false),
                if essential { 1. } else { 0. }
            );
            assert_eq!(m.player().xp, xp);
        }
    }

    #[test]
    fn a_shell_shares_its_damage_between_its_pellets() {
        let shell = crate::formats::esm::Weapon { damage: 45.0, critical_damage: 6, projectiles: 7, ..Default::default() };
        let pellet = Damage::of(&shell);
        assert!((pellet.base * 7.0 - 45.0).abs() < 1e-3);
        assert_eq!(pellet.bonus, 6.0);
    }

    #[test]
    fn critical_projectiles_apply_one_hit_each_and_one_notice() {
        let mut m = fixture(npc(), "scn CombatTest\nbegin OnHit\ndamageav leftmobilitycondition 10\nend");
        m.combat.damage.insert(GUN, Damage { base: 1., bonus: 2., multiplier: 20., on_hit: 0 });
        m.set_actor_value(11, 5.);
        let player = m.player_form();
        assert_eq!(m.hit(TARGET, player, GUN), 3.);
        assert_eq!(m.hit(TARGET, player, GUN), 3.);
        assert_eq!(m.health_value(TARGET, false), 2.);
        assert_eq!(m.combat.dealt[&TARGET], 6.);
        assert_eq!(m.limb(TARGET, 29), 80.);
        let notices = m.effects.iter().filter(|e| matches!(e, Effect::Message(s) if s == "Coup critique !")).count();
        assert_eq!(notices, 1);
    }

    #[test]
    fn a_critical_crosses_armor_once_and_does_not_multiply_its_bonus() {
        let mut esm = EsmContents::default();
        esm.bases.insert(TARGET, BASE);
        esm.actors.insert(BASE, Actor { inventory: vec![0xddd], ..npc() });
        esm.armors.insert(0xddd, crate::formats::esm::Armor {
            slots: crate::formats::esm::biped::UPPER_BODY,
            male_model: "armor\\vest.nif".into(),
            threshold: 3.,
            ..Default::default()
        });
        esm.weapons.insert(GUN, Weapon {
            damage: 2., critical_damage: 3, critical_multiplier: 1., anim_type: 1, ..Default::default()
        });
        let mut m = Machine::load(&esm);
        m.set_actor_value(14, 100.);
        let player = m.player_form();
        assert_eq!(m.hit_with(TARGET, player, GUN, 2.), 4., "2 × 2 + 3 − 3");
        assert_eq!(m.health_value(TARGET, false), 4.);
    }

    #[test]
    fn stealth_cannot_override_a_weapon_that_forbids_criticals() {
        let shoot = |multiplier| {
            let mut m = fixture(npc(), "");
            m.weapon_specs.entry(GUN).or_default().0 = 3;
            m.combat.damage.insert(GUN, Damage { base: 2., bonus: 3., multiplier, on_hit: 0 });
            m.set_sneaking(true);
            m.set_watchers(Default::default());
            let before = m.rng.0;
            let dealt = m.vats_hit(TARGET, GUN);
            assert_eq!(m.rng.0, before, "aucun tirage si le résultat est certain");
            dealt
        };
        assert_eq!(shoot(1.), 7.);
        assert_eq!(shoot(0.), 4.);
    }

    #[test]
    fn vats_critical_bonus_and_the_two_perk_points_are_distinct() {
        use crate::formats::esm::magic::{Change, Maths, PerkRules};
        let mut esm = EsmContents::default();
        esm.bases.extend([(TARGET, BASE), (SECOND, BASE)]);
        esm.actors.insert(BASE, npc());
        esm.weapons.insert(GUN, Weapon {
            damage: 1., critical_damage: 2, critical_multiplier: 2., automatic: true,
            shots_per_second: 4., anim_type: 3, ..Default::default()
        });
        esm.settings.insert("fvatscriticalchancebonus".into(), 7.);
        let point = |point, how, by| (0, 0, Change::Point { point, how, by, conditions: Vec::new() });
        std::sync::Arc::make_mut(&mut esm.magic).perks.insert(1, PerkRules {
            ranks: 1,
            changes: vec![point(1, Maths::Add, 90.), point(2, Maths::Multiply, 1.5)],
            ..Default::default()
        });
        let mut m = Machine::load(&esm);
        m.set_actor_value(11, 6.);
        assert_eq!(m.combat.damage[&GUN].multiplier, 0.5);
        m.add_perk(1);
        let before = m.rng.0;
        assert_eq!(m.vats_hit(TARGET, GUN), 4., "6 × 0,5 + 90 + 7 = 100 %");
        assert_eq!(m.rng.0, before);
        m.hit(SECOND, m.player_form(), GUN);
        assert_ne!(m.rng.0, before, "hors V.A.T.S., le résultat est incertain");
    }

    #[test]
    fn critical_chance_follows_luck_and_scripts_without_a_new_save_field() {
        let mut m = fixture(npc(), "scn CombatTest\nbegin OnHit\nplayer.modav critchance 3\nend");
        m.settings.insert("favdcritluckbase".into(), 3.);
        m.settings.insert("favdcritluckmult".into(), 2.);
        m.set_permanent(11, 4.);
        m.set_actor_value(11, 5.);
        assert_eq!(m.permanent(14), 11.);
        assert_eq!(m.player_value(14), 13.);
        m.hit(TARGET, m.player_form(), GUN);
        assert_eq!(m.permanent(14), 14.);
        assert_eq!(m.player_value(14), 16.);
        let mut restored = fixture(npc(), "");
        restored.settings.clone_from(&m.settings);
        restored.restore(m.snapshot());
        restored.set_permanent(11, 4.);
        assert_eq!(restored.player_value(14), 16.);
        restored.set_actor_value(11, 4.);
        assert_eq!(restored.player_value(14), 14.);
    }

    #[test]
    fn a_sneak_attack_hurts_more_and_only_by_surprise() {
        let blow = |sneaking: bool, seen: bool, melee: bool| {
            let mut m = fixture(npc(), "scn CombatTest\nshort n\nbegin OnHit\nset n to 1\nend");
            let p = m.player_form();
            m.weapon_specs.entry(GUN).or_default().0 = if melee { 1 } else { 3 };
            m.set_sneaking(sneaking);
            m.set_watchers(seen.then_some(TARGET).into_iter().collect());
            (m.surprise(TARGET, GUN), m.surprise(TARGET, GUN), { m.clock += 0.5; m.surprise(TARGET, GUN) }, p)
        };
        let (first, pellet, next, _) = blow(true, false, false);
        assert_eq!((first, pellet), (2., 2.), "toute la décharge");
        assert_eq!(next, 1., "il n'est plus surpris");
        assert_eq!(blow(false, false, false).0, 1., "debout");
        assert_eq!(blow(true, true, false).0, 1., "il l'a vu venir");
        assert_eq!(blow(true, false, true).0, 5., "de près, à l'arme blanche");
    }

    #[test]
    fn death_observes_committed_locals_and_resurrection_rearms_it() {
        let mut m = fixture(
            npc(),
            "scn CombatTest\nshort n\nbegin OnHit\nset n to 7\nKillActor player\nend\nbegin OnDeath\nif GetDead && n == 7\nRewardXP 1\nendif\nend\nbegin OnActivate\nResurrect\nend",
        );
        let p = m.player_form();
        m.hit(TARGET, p, GUN);
        assert!(m.is_dead(TARGET));
        assert_eq!(m.player().xp, 1);
        m.fire_matching(TARGET, Event::OnActivate, p, p);
        assert_eq!(m.health_value(TARGET, false), 8.);
        m.hit(TARGET, p, GUN);
        assert_eq!(m.player().xp, 2);
    }

    #[test]
    fn script_reads_health_and_kills_a_placed_actor() {
        let mut m = fixture(
            npc(),
            "scn CombatTest\nbegin OnHitWith\nif GetHealthPercentage == 0.5 && GetAV Health == 4 && GetBaseAV Health == 8\nKill player\nRewardXP 2\nendif\nend",
        );
        for _ in 0..2 {
            m.hit(TARGET, m.player_form(), GUN);
        }
        assert!(m.is_dead(TARGET));
        assert_eq!(m.player().xp, 7, "2 du script, 5 du mort");
    }

    #[test]
    #[ignore = "nécessite FalloutNV.esm"]
    fn installed_sunny_two_geckos() {
        let path = crate::vfs::installed_data();
        let esm = crate::formats::esm::load(&path.join("FalloutNV.esm")).unwrap();
        let id = |key: &str| esm.forms_by_name[key];
        let mut m = Machine::load(&esm);
        let player = m.player_form();
        let rifle = id("weapnvvarmintrifle");
        // Une compétence de cent : l'arme fait tous ses dégâts.
        m.set_actor_value(41, 100.0);
        assert_eq!(esm.weapons[&rifle].damage, 18.);
        assert_eq!(esm.weapons[&id("weapnv9mmpistol")].damage, 16.);
        for (name, hp) in [
            ("gssunnysmiles", 90.),
            ("docmitchell", 65.),
            ("gseasypete", 65.),
        ] {
            let r = esm
                .bases
                .iter()
                .find(|&(_, &base)| base == id(name))
                .unwrap()
                .0;
            assert_eq!(m.max_health(*r), Some(hp), "{name}");
        }
        let quest = id("vcg02");
        let first = id("vcg02gecko1ref");
        let second = id("vcg02gecko2ref");
        for target in [first, second] {
            assert_eq!(m.max_health(target), Some(20.));
            assert!(!m.can_target(target));
        }
        let count = |m: &Machine| {
            m.quest_variables(quest)
                .into_iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("nGeckosKilled"))
                .unwrap()
                .1
        };
        m.hit(first, player, rifle);
        assert_eq!(m.health_value(first, false), 20.);
        m.set_stage(quest, 25);
        assert!(m.is_present(first) && m.is_present(second));
        m.hit(first, player, rifle);
        assert_eq!(m.health_value(first, false), 2.);
        assert_eq!(count(&m), 0.);
        m.hit(first, player, rifle);
        assert!(m.is_dead(first));
        assert!(!m.can_target(first));
        assert_eq!(count(&m), 1.);
        assert_eq!(m.quests()[&quest].stage, 45);
        let save = serde_json::to_vec(&m.snapshot()).unwrap();
        let mut m = Machine::load(&esm);
        m.restore(serde_json::from_slice(&save).unwrap());
        m.hit(first, player, rifle);
        assert!(m.is_dead(first));
        assert_eq!(count(&m), 1.);
        assert!(!m.is_dead(second));
        for _ in 0..2 {
            m.hit(second, player, rifle);
        }
        assert_eq!(count(&m), 2.);
        assert_eq!(m.quests()[&quest].stage, 50);
        assert!(m.quests()[&quest].objectives_completed.contains(&30));
    }

    /// Un habitant blessé riposte contre qui l'a touché, une seule fois ; un mort ne se bat plus.
    #[test]
    fn a_wounded_actor_fights_back_until_it_dies() {
        let mut m = fixture(npc(), "scn T\nshort started\nbegin OnStartCombat\nset started to started + 1\nend\n");
        let player = m.player_form();
        m.hit(TARGET, player, GUN);
        assert_eq!(m.combat_target(TARGET), Some(player));
        m.start_combat(TARGET, player);
        assert_eq!(m.fighters(), vec![(TARGET, player)], "un second départ ne double rien");
        m.hit(TARGET, player, GUN);
        assert_eq!(m.health_value(TARGET, false), 0.0);
        assert_eq!(m.combat_target(TARGET), None, "mort, il ne se bat plus");
    }

    /// `StartCombat` sans cible vise le joueur ; `StopCombat` y met fin.
    #[test]
    fn scripts_start_and_stop_combat() {
        let mut m = fixture(npc(), "");
        let player = m.player_form();
        m.call_start_combat(TARGET, &[]);
        assert_eq!(m.combat_target(TARGET), Some(player));
        m.call_start_combat(TARGET, &[Value::Ref(SECOND)]);
        assert_eq!(m.combat_target(TARGET), Some(SECOND), "il change de cible");
        m.call_law(crate::game::script::func::Func::StopCombat, TARGET, &[]);
        assert!(m.fighters().is_empty());
        // Le joueur ne figure jamais comme acteur, ni un mort comme cible.
        m.start_combat(player, TARGET);
        assert!(m.fighters().is_empty());
    }

    /// Un coup de créature porte ses propres dégâts, sans arme.
    #[test]
    fn a_creature_strike_uses_its_own_damage() {
        let mut m = fixture(npc(), "");
        m.strike(TARGET, SECOND, 0, 3.);
        assert_eq!(m.health_value(TARGET, false), 5.);
        assert_eq!(m.combat_target(TARGET), Some(SECOND));
    }
}
