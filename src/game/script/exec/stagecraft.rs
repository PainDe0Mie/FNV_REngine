//! Les ficelles des scènes : un déclencheur tiré à la main, un nom d'emprunt, une météo imposée, une
//! sauvegarde avant le danger.
//!
//! Ce sont de petites fonctions, mais une quête s'arrête net sans elles : 158 appels de `EnterTrigger`
//! préparent une salle ou déclenchent la suite, et `AddItemHealthPercent` *donne* des objets — sans lui,
//! 154 récompenses ne parvenaient pas au joueur.

use super::*;

/// Ce que ces fonctions laissent derrière elles, et qu'une sauvegarde retient.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(super) struct Stagecraft {
    /// Le nom d'emprunt de chacun, par le FormID du texte qui le porte.
    aliases: HashMap<u32, u32>,
    /// La météo qu'un script impose, ou zéro.
    weather: u32,
    /// Les scripts interdisent le voyage rapide, ou la sauvegarde, ou l'attente.
    grounded: bool,
    /// Ceux qu'un script a rendus invisibles : les taupes et les perceurs du DLC « Lonesome Road » attendent
    /// ainsi sous terre.
    veiled: HashSet<u32>,
    /// Les émetteurs qu'un script a allumés ou coupés.
    broadcasts: HashMap<u32, bool>,
    /// À qui un interphone donne la parole : celui qu'on entend n'est pas là.
    #[serde(default)]
    mouthpieces: HashMap<u32, u32>,
    /// Le terminal ouvert doit revenir à sa page d'avant.
    #[serde(skip)]
    step_back: bool,
}

/// En deçà, on ne voit plus personne.
const UNSEEN: f32 = 0.05;
/// La fatigue de qui est projeté : il lui faut trois secondes pour se relever.
const FLOORED: f32 = -30.0;

/// Le genre d'un record, tel que `RemoveAllTypedItems` le numérote. Les scripts du jeu n'emploient que ces
/// cinq-là.
fn number_of(kind: esm::ItemKind) -> u32 {
    match kind {
        esm::ItemKind::Apparel => 24,
        esm::ItemKind::Weapon => 40,
        esm::ItemKind::Ammo => 41,
        esm::ItemKind::Aid => 47,
        _ => 31,
    }
}

impl Machine {
    /// Le nom sous lequel on connaît cette référence : celui qu'un script lui a donné, le sien, ou celui de
    /// son modèle.
    pub fn known_as(&self, form: u32) -> Option<&str> {
        let alias = self.stagecraft.aliases.get(&form).and_then(|text| self.names.get(text));
        alias.or_else(|| self.names.get(&form)).or_else(|| self.names.get(&self.base_of(form))).map(String::as_str)
    }

    /// La météo qu'un script impose.
    pub fn forced_weather(&self) -> Option<u32> {
        Some(self.stagecraft.weather).filter(|&weather| weather != 0)
    }

    pub fn is_veiled(&self, form: u32) -> bool {
        self.stagecraft.veiled.contains(&form)
    }

    /// Ce qu'un script a décidé d'un émetteur, s'il en a décidé.
    pub fn broadcasts(&self, station: u32) -> Option<bool> {
        self.stagecraft.broadcasts.get(&station).copied()
    }

    /// Le script de l'entrée choisie a-t-il demandé de revenir en arrière ? Ne le dit qu'une fois.
    pub fn terminal_steps_back(&mut self) -> bool {
        std::mem::take(&mut self.stagecraft.step_back)
    }

    /// Qui parle quand le joueur active cet interphone : celui qu'un script a désigné, ou l'appareil
    /// lui-même.
    pub fn voice_behind(&self, device: u32) -> u32 {
        self.stagecraft.mouthpieces.get(&device).copied().unwrap_or(device)
    }

    /// Un script interdit-il de voyager d'un bond ?
    pub fn is_grounded(&self) -> bool {
        self.stagecraft.grounded
    }

    /// Reprend à quelqu'un tous ses objets d'un genre, sauf ceux de la liste `spared`.
    fn take_kind(&mut self, on: u32, to: u32, kind: u32, spared: u32) {
        let bag: Vec<(u32, i32)> = match on == self.player_form {
            true => self.player.inventory.iter().map(|(&item, &count)| (item, count)).collect(),
            false => self.content(on, &[]).iter().map(|(&item, &count)| (item, count)).collect(),
        };
        for (item, count) in bag {
            let known = self.item_kinds.get(&item).copied();
            if known != Some(kind) || (spared != 0 && self.talk.form_lists.contains(spared, item)) {
                continue;
            }
            match on == self.player_form {
                true => self.give(item, -count),
                false => {
                    self.stow(on, item, -count);
                }
            }
            match to {
                0 => {}
                to if to == self.player_form => self.give(item, count),
                to => {
                    self.stow(to, item, count);
                }
            }
        }
    }

    pub(super) fn call_stagecraft(&mut self, func: Func, on: u32, values: &[Value], raw: &[Code]) -> Value {
        let form = |i: usize| values.get(i).copied().unwrap_or(Value::ZERO).form();
        let num = |i: usize| values.get(i).copied().unwrap_or(Value::ZERO).number();
        match func {
            Func::EnterTrigger => {
                self.fire_filtered(on, Event::OnTriggerEnter, form(0));
            }
            Func::SetActorFullName => {
                if on != 0 && form(0) != 0 {
                    self.stagecraft.aliases.insert(on, form(0));
                }
            }
            Func::ForceWeather => {
                self.stagecraft.weather = form(0);
                self.effects.push(Effect::Weather);
            }
            Func::ReleaseWeather => {
                self.stagecraft.weather = 0;
                self.effects.push(Effect::Weather);
            }
            Func::SetActorAlpha if on != 0 && on != self.player_form => {
                let changed = match num(0) < UNSEEN {
                    true => self.stagecraft.veiled.insert(on),
                    false => self.stagecraft.veiled.remove(&on),
                };
                if changed {
                    self.effects.push(Effect::Veiled(on));
                }
            }
            Func::SetActorAlpha => {}
            Func::PushActorAway => {
                let who = form(0);
                if let Some(from) = self.where_is(on).filter(|_| who != 0 && who != on) {
                    if who != self.player_form && !self.is_dead(who) && self.facts_of(who).is_some() {
                        self.change_own(who, slumber::FATIGUE, slumber::Change::Force(FLOORED));
                    }
                    self.effects.push(Effect::Thrust { who, from, force: num(1) });
                }
            }
            Func::SetBroadcastState => {
                self.stagecraft.broadcasts.insert(on, num(0) != 0.0);
            }
            Func::PipBoyRadio => self.effects.push(Effect::Tune(Some(form(1)).filter(|&station| station != 0))),
            Func::PipBoyRadioOff => self.effects.push(Effect::Tune(None)),
            Func::ForceTerminalBack => self.stagecraft.step_back = true,
            Func::ForceFlee => self.effects.push(Effect::Flee(on)),
            Func::SetTalkingActivatorActor => _ = match form(0) {
                0 => self.stagecraft.mouthpieces.remove(&on),
                actor => self.stagecraft.mouthpieces.insert(on, actor),
            },
            // Une balise ou un haut-parleur se met à parler. Sans sujet, `RadioHello` : c'est celui que les
            // seize appels du jeu emploient, au clair ou par défaut.
            Func::StartRadioConversation => {
                let topic = if form(0) != 0 { form(0) } else { self.talk.radio_hello };
                let speaker = self.voice_behind(on);
                if topic != 0 && self.place_of(on) == Some(self.now.here) {
                    self.effects.push(Effect::Say { speaker, topic, target: self.player_form });
                }
            }
            Func::DetonatePlacedExplosives => self.effects.push(Effect::SetOff(on)),
            Func::FireWeapon if on != 0 => self.effects.push(Effect::Shot { by: on, weapon: form(0), target: 0, times: 1 }),
            // `UseWeapon arme tireur cible coups …` : le tireur peut être nommé en argument.
            Func::UseWeapon => {
                let by = if form(1) != 0 { form(1) } else { on };
                if by != 0 && form(2) != 0 {
                    let times = num(3).clamp(1.0, 10.0) as u32;
                    self.effects.push(Effect::Shot { by, weapon: form(0), target: form(2), times });
                }
            }
            Func::AddItemToLeveledList => {
                self.things.extend_list(form(0), (num(2).max(1.0) as u16, form(1), num(3).max(1.0) as i32));
            }
            // Ses étapes et ses objectifs s'effacent. Le jeu la laisse tourner, et ses variables avec : les
            // scripts qui la relancent les remettent eux-mêmes à zéro.
            Func::ResetQuest => {
                if let Some(quest) = self.quests.get_mut(&form(0)) {
                    (quest.completed, quest.failed, quest.stage) = (false, false, 0);
                    quest.stages_done.clear();
                    quest.objectives_displayed.clear();
                    quest.objectives_completed.clear();
                }
            }
            Func::DamageObject => _ = self.damage_object(on, num(0)),
            Func::AutoSave => self.effects.push(Effect::Save),
            Func::EnableFastTravel => self.stagecraft.grounded = num(0) == 0.0,
            // `X` et `Y` ne servent qu'à des pièces du décor, que le moteur ne sait pas encore incliner.
            Func::SetAngle | Func::Rotate => {
                let upright = matches!(raw.first(), Some(Code::Word(axis) | Code::Text(axis)) if axis.eq_ignore_ascii_case("z"));
                if upright && let Some(mut at) = self.whereabouts(on) {
                    let turn = num(1).to_radians();
                    at.yaw = if func == Func::Rotate { at.yaw + turn } else { turn };
                    self.displace(on, at);
                }
            }
            Func::SetPos => {
                let axis = match raw.first() {
                    Some(Code::Word(axis) | Code::Text(axis)) => "xyz".find(&axis.to_ascii_lowercase()),
                    _ => None,
                };
                if let (Some(axis), Some(mut at)) = (axis.filter(|&a| a < 3), self.whereabouts(on)) {
                    at.position[axis] = num(1);
                    self.displace(on, at);
                }
            }
            Func::AddItemHealthPercent => {
                let (item, count) = (form(0), num(1).max(0.0) as i32);
                let state = num(2).clamp(0.01, 1.0);
                if on == self.player_form {
                    self.script_gift(item, count, Some(state));
                } else {
                    self.call_things(Func::AddItem, on, values, raw);
                    self.leave_in(on, item, vec![state; count.min(100) as usize]);
                }
            }
            Func::RemoveAllTypedItems => self.take_kind(on, form(0), num(3) as u32, form(4)),
            Func::ResetInventory => self.forget_content(on),
            Func::SetPlayerTagSkill => {
                let code = match raw.first() {
                    Some(Code::Word(name)) => talk::actor_value_code(name),
                    _ => Some(num(0) as u32),
                };
                // La valeur est un nombre de points ajoutés : zéro retire la marque.
                if let Some(code) = code {
                    self.player.tags.retain(|&tag| tag != code);
                    if num(1) != 0.0 {
                        self.player.tags.push(code);
                    }
                    self.refresh_body();
                }
            }
            Func::DispelAllSpells => self.dispel(None),
            Func::Dispel => self.dispel(Some(form(0))),
            _ => return self.unmet(func),
        }
        Value::ZERO
    }

    /// Change quelqu'un de place ou de cap, sur-le-champ.
    fn displace(&mut self, on: u32, at: esm::Standing) {
        match on == self.player_form {
            true => (self.now.here, self.now.player) = (at.place, at.position),
            false => self.post(on, at),
        }
        self.effects.push(Effect::Moved { form: on, at });
    }

    /// Le genre de chaque objet du plugin, au numéro que lui donne le langage de script.
    pub(super) fn kinds_of(esm: &EsmContents) -> HashMap<u32, u32> {
        esm.items.iter().map(|(&form, item)| (form, number_of(item.kind))).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn machine() -> Machine {
        let mut m = Machine::load(&EsmContents::default());
        m.item_kinds = HashMap::from([(1, 40), (2, 41), (3, 40)]);
        m
    }

    #[test]
    fn a_worn_reward_still_arrives() {
        let mut m = machine();
        let me = m.player_form();
        m.call_stagecraft(Func::AddItemHealthPercent, me, &[Value::Ref(1), Value::Number(2.0), Value::Number(0.5)], &[]);
        assert_eq!(m.player().inventory.get(&1), Some(&2));
    }

    #[test]
    fn only_the_asked_kind_is_taken_back() {
        let mut m = machine();
        let me = m.player_form();
        for item in [1, 2, 3] {
            m.give(item, 1);
        }
        let zero = Value::Number(0.0);
        m.call_stagecraft(Func::RemoveAllTypedItems, me, &[Value::Ref(0), zero, zero, Value::Number(40.0), Value::Ref(0)], &[]);
        assert_eq!(m.player().inventory.keys().copied().collect::<Vec<_>>(), [2]);
    }

    #[test]
    fn the_buried_stay_out_of_sight_and_stations_fall_silent() {
        let mut m = machine();
        m.call_stagecraft(Func::SetActorAlpha, 7, &[Value::Number(0.0)], &[]);
        m.call_stagecraft(Func::SetActorAlpha, 7, &[Value::Number(0.0)], &[]);
        m.call_stagecraft(Func::SetBroadcastState, 8, &[Value::Number(0.0)], &[]);
        assert!(m.is_veiled(7));
        assert_eq!((m.broadcasts(8), m.broadcasts(9)), (Some(false), None));
        assert_eq!(m.drain_effects().iter().filter(|e| matches!(e, Effect::Veiled(7))).count(), 1);
        let saved = serde_json::to_string(&m.snapshot()).unwrap();
        m.call_stagecraft(Func::SetActorAlpha, 7, &[Value::Number(1.0)], &[]);
        assert!(!m.is_veiled(7));
        m.restore(serde_json::from_str(&saved).unwrap());
        assert!(m.is_veiled(7) && m.broadcasts(8) == Some(false));
    }

    /// Une ligne de console ou de script tourne quelqu'un, sans le bouger.
    #[test]
    fn a_script_turns_someone_on_the_spot() {
        let mut esm = EsmContents::default();
        // Les extensions ont chacune leur objet « z ».
        esm.forms_by_name.extend([("guard".into(), 0x50), ("z".into(), 0x60)]);
        let mut m = Machine::load(&esm);
        let at = esm::Standing { place: 0, position: [1.0, 2.0, 3.0], yaw: 0.5 };
        m.post(0x50, at);
        m.run_line(&esm, "guard.setangle z 90").unwrap();
        let [Effect::Moved { form: 0x50, at: turned }] = m.drain_effects()[..] else { panic!("rien n'a bougé") };
        assert_eq!(turned.position, at.position);
        assert!((turned.yaw - 90f32.to_radians()).abs() < 1e-5);
    }

    #[test]
    fn a_terminal_steps_back_once() {
        let mut m = machine();
        m.call_stagecraft(Func::ForceTerminalBack, 0, &[], &[]);
        assert!(m.terminal_steps_back());
        assert!(!m.terminal_steps_back());
    }

    #[test]
    fn a_forced_weather_lasts_until_released() {
        let mut m = machine();
        m.call_stagecraft(Func::ForceWeather, 0, &[Value::Ref(9)], &[]);
        assert_eq!(m.forced_weather(), Some(9));
        m.call_stagecraft(Func::ReleaseWeather, 0, &[], &[]);
        assert_eq!(m.forced_weather(), None);
    }
}
