//! L'état des choses qu'on ouvre : serrures, portes, coffres.
//!
//! Le plugin dit d'où tout part — quelle serrure, quel butin, quelle porte entrebâillée —, et ce
//! module ne garde que ce qui a **changé** depuis : c'est ce qui part dans la sauvegarde, et ce que
//! `GetLocked`, `GetOpenState` ou `GetItemCount` consultent.
//!
//! Le moteur et les scripts passent par les mêmes fonctions. Une porte que le joueur pousse et une
//! porte que `SetOpenState` commande depuis un terminal finissent toutes deux en
//! [`Effect::Swing`], si bien qu'il n'y a qu'une façon de l'animer et de la faire grincer.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use super::super::func::Func;
use super::super::link::Code;
use super::{Effect, Event, Machine, Value, feats};
use crate::formats::esm::{Lock, Stores};

/// Ce que le joueur et les scripts ont fait d'une serrure.
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
struct LockState {
    lock: Lock,
    locked: bool,
    /// Un piratage raté l'a bloquée : `GetLocked` rend alors 2.
    broken: bool,
}

/// Ce qui a changé depuis le plugin.
#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct Things {
    locks: HashMap<u32, LockState>,
    open: HashMap<u32, bool>,
    /// Le contenu des coffres déjà tirés.
    contents: HashMap<u32, BTreeMap<u32, i32>>,
    /// Ce qu'un script a donné ou repris à quelqu'un, en attendant qu'on le fouille.
    gifts: HashMap<u32, BTreeMap<u32, i32>>,
    /// Quand chaque marchand a reçu sa marchandise, en jours de jeu.
    #[serde(default)]
    stocked: HashMap<u32, f32>,
    /// La dernière séquence qu'un script a jouée sur chaque référence.
    groups: HashMap<u32, String>,
    /// L'image qu'un script a posée sur chaque forme d'une chose.
    #[serde(default)]
    pictures: BTreeMap<u32, BTreeMap<String, String>>,
    /// Le visage que les scripts ont mis à l'écran des Securitrons, et s'il est en colère.
    #[serde(default)]
    screens: BTreeMap<u32, (String, bool)>,
    /// Ce qui luit sur quelqu'un : l'effet, l'heure des scripts où il a commencé, et sa durée si elle est dite.
    #[serde(default)]
    auras: BTreeMap<u32, Vec<(u32, f32, Option<f32>)>>,
    /// Ce que les scripts des extensions ajoutent aux listes des marchands : liste, puis niveau requis,
    /// objet et quantité.
    #[serde(default)]
    additions: Vec<(u32, (u16, u32, i32))>,
    /// Les références dont une séquence se joue en ce moment, d'après ce qu'on voit.
    #[serde(skip)]
    playing: std::collections::HashSet<u32>,
    #[serde(skip)]
    pub(super) stores: Arc<Stores>,
    /// Les mêmes, tels que le plugin les donne : c'est d'eux que repart une sauvegarde qu'on charge.
    #[serde(skip)]
    origin: Arc<Stores>,
}

impl Things {
    pub(super) fn new(stores: &Arc<Stores>) -> Self {
        Self { stores: stores.clone(), origin: stores.clone(), ..Default::default() }
    }

    /// Reprend une sauvegarde sans perdre le lien vers le plugin.
    pub(super) fn restore(&mut self, saved: Things) {
        let added = saved.additions.clone();
        *self = Things { stores: self.origin.clone(), origin: self.origin.clone(), additions: Vec::new(), ..saved };
        for (list, entry) in added {
            self.extend_list(list, entry);
        }
    }

    /// Ajoute une entrée à une liste. Ce qu'un marchand a déjà en rayon n'en change pas : il l'aura à sa
    /// prochaine livraison, comme dans le jeu.
    pub(super) fn extend_list(&mut self, list: u32, entry: (u16, u32, i32)) {
        if entry.1 == 0 || !self.stores.lists.contains_key(&list) {
            return;
        }
        if let Some(found) = Arc::make_mut(&mut self.stores).lists.get_mut(&list) {
            found.entries.push(entry);
            self.additions.push((list, entry));
        }
    }
}

impl Machine {
    fn lock_state(&self, form: u32) -> Option<LockState> {
        self.things.locks.get(&form).copied().or_else(|| {
            let lock = *self.things.stores.locks.get(&form)?;
            Some(LockState { lock, locked: true, broken: false })
        })
    }

    /// La serrure qui ferme encore cette référence, si elle est verrouillée.
    pub fn lock_of(&self, form: u32) -> Option<Lock> {
        self.lock_state(form).filter(|s| s.locked).map(|s| s.lock)
    }

    /// Un piratage raté a-t-il bloqué ce terminal ?
    pub fn lock_is_broken(&self, form: u32) -> bool {
        self.lock_state(form).is_some_and(|s| s.locked && s.broken)
    }

    pub fn break_lock(&mut self, form: u32) {
        if let Some(state) = self.lock_state(form) {
            self.things.locks.insert(form, LockState { broken: true, ..state });
        }
    }

    pub fn unlock(&mut self, form: u32) {
        let state = self.lock_state(form).unwrap_or(LockState {
            lock: Lock { level: 0, key: 0 },
            locked: false,
            broken: false,
        });
        self.things.locks.insert(form, LockState { locked: false, broken: false, ..state });
    }

    /// Ferme une référence. Sans niveau, elle reprend celui qu'elle avait.
    fn lock(&mut self, form: u32, level: Option<u8>) {
        let known = self.lock_state(form).map(|s| s.lock);
        let lock = Lock {
            level: level.or(known.map(|l| l.level)).unwrap_or(0),
            key: known.map_or(0, |l| l.key),
        };
        self.things.locks.insert(form, LockState { lock, locked: true, broken: false });
    }

    /// La porte est-elle ouverte ? Au départ, seulement si le plugin le dit.
    pub fn is_open(&self, form: u32) -> bool {
        self.things.open.get(&form).copied().unwrap_or_else(|| self.things.stores.open.contains(&form))
    }

    /// Ouvre ou ferme une porte, et demande au moteur de le montrer si c'est un changement.
    pub fn set_open(&mut self, form: u32, open: bool) {
        if self.is_open(form) != open {
            self.things.open.insert(form, open);
            self.effects.push(Effect::Swing { form, open });
            self.lidded(form, open);
        }
    }

    /// Le joueur ouvre ou referme un coffre ou une porte : son script y répond (`OnOpen`, `OnClose`).
    pub fn lidded(&mut self, form: u32, open: bool) {
        self.fire(form, if open { &Event::OnOpen } else { &Event::OnClose }, self.player_form);
    }

    /// Oublie les séquences qui ont fini de se jouer. `runs` répond pour une référence et sa dernière séquence.
    pub fn end_groups(&mut self, runs: impl Fn(u32, &str) -> bool) {
        let groups = &self.things.groups;
        self.things.playing.retain(|form| groups.get(form).is_some_and(|group| runs(*form, group)));
    }

    /// Les références qui ne sont plus dans la pose du plugin, avec la séquence qui les y met.
    pub fn settled_groups(&self) -> Vec<(u32, String)> {
        let doors = self.things.stores.open.iter().filter(|f| !self.things.open.contains_key(f)).copied();
        let doors = doors.chain(self.things.open.iter().filter(|&(_, &open)| open).map(|(&f, _)| f));
        doors
            .map(|form| (form, "Open".to_string()))
            .chain(self.things.groups.iter().map(|(&f, g)| (f, g.clone())))
            .collect()
    }

    /// Ce que contient un coffre ou un corps. `stock` est ce que le plugin met sur un corps ; un
    /// coffre connaît le sien.
    ///
    /// Le tirage se fait à la première ouverture, avec le niveau du joueur à cet instant, et ne se
    /// refait jamais : rouvrir un coffre vidé le trouve vide.
    pub fn content(&mut self, form: u32, stock: &[(u32, i32)]) -> &BTreeMap<u32, i32> {
        if !self.things.contents.contains_key(&form) {
            let stores = self.things.stores.clone();
            let own = stores.placed.get(&form).and_then(|base| stores.containers.get(base));
            let level = self.combat.level.clamp(1, u32::from(u16::MAX)) as u16;
            let rng = &mut self.rng;
            let mut found =
                stores.fill(own.map_or(stock, Vec::as_slice), level, &mut || rng.draw());
            for (item, count) in self.things.gifts.remove(&form).unwrap_or_default() {
                *found.entry(item).or_insert(0) += count;
            }
            found.retain(|_, count| *count > 0);
            self.things.contents.insert(form, found);
        }
        &self.things.contents[&form]
    }

    /// `ResetInventory` : ce coffre se retirera au sort, comme au premier jour.
    pub(super) fn forget_content(&mut self, form: u32) {
        self.things.contents.remove(&form);
        self.things.gifts.remove(&form);
    }

    /// Ce qu'il porte, y compris les munitions déjà en place dans son arme.
    /// Une vérification du chargeur ne doit rien retirer du butin.
    ///
    /// `at_least` : ce qu'il en a reçu avec son arme. L'arme en main se tire une fois pour toutes sur le
    /// FormID, et le sac à sa première ouverture : sans ce minimum, un chacal au lance-grenades, que sa
    /// liste ne sert jamais sans munition, pouvait se retrouver sans une seule.
    pub fn carried(&mut self, form: u32, stock: &[(u32, i32)], item: u32, at_least: i32) -> i32 {
        let sealed = !self.things.contents.contains_key(&form);
        let had = self.content(form, stock).get(&item).copied().unwrap_or(0);
        if sealed && had < at_least {
            self.stow(form, item, at_least - had);
            return at_least;
        }
        had
    }

    /// Retire au plus `count` objets de ce qu'il porte. Rend le nombre réellement pris.
    pub fn use_up(&mut self, form: u32, stock: &[(u32, i32)], item: u32, at_least: i32, count: i32) -> i32 {
        self.carried(form, stock, item, at_least);
        -self.stow(form, item, -count.max(0))
    }

    /// Le marchand a-t-il été livré ? Son coffre se tire alors de nouveau, et ce qu'on lui avait vendu a
    /// disparu, capsules comprises.
    ///
    /// Trois jours : `iHoursToRespawnCell`, que le plugin ne redéfinit pas, vaut 72 dans le moteur.
    pub fn restock(&mut self, chest: u32) {
        let hours = self.settings.get("ihourstorespawncell").copied().unwrap_or(72.0);
        let today = self.now.days;
        let since = *self.things.stocked.entry(chest).or_insert(today);
        if today - since >= hours / 24.0 {
            self.things.contents.remove(&chest);
            self.gear.stowed.remove(&chest);
            self.things.stocked.insert(chest, today);
        }
    }

    /// Conclut un troc : ce que le joueur achète est compté en positif, ce qu'il vend en négatif, et `due`
    /// est ce qu'il paie.
    pub fn trade(&mut self, chest: u32, deal: &BTreeMap<u32, i32>, money: u32, due: i32) {
        for (item, count) in deal.iter().map(|(&item, &count)| (item, count)).chain([(money, -due)]) {
            match count > 0 {
                true => self.take_from(chest, item, count),
                false => self.put_into(chest, item, -count),
            };
        }
    }

    /// Suit une recette : les ingrédients quittent le sac, le produit y entre.
    pub fn craft(&mut self, needs: &[(u32, i32)], yields: &[(u32, i32)], times: i32) {
        for &(item, count) in needs {
            self.give(item, -count * times);
        }
        for &(item, count) in yields {
            self.give(item, count * times);
        }
        self.tally(feats::stat::CRAFTED, times as f32);
    }

    /// Un coffre déjà ouvert, et qui n'a plus rien.
    pub fn is_emptied(&self, form: u32) -> bool {
        self.things.contents.get(&form).is_some_and(|content| content.is_empty())
    }

    /// Range des objets dans un coffre, ou en retire si `count` est négatif. Rend ce qui a
    /// réellement bougé.
    /// Son sac redevient celui que le plugin lui donne.
    pub(super) fn forget_bag(&mut self, form: u32) {
        self.things.contents.remove(&form);
        self.things.gifts.remove(&form);
    }

    pub(super) fn stow(&mut self, form: u32, item: u32, count: i32) -> i32 {
        self.note_item(super::bag::Fate::Added, item, form, count);
        let moved = self.shift(form, item, count);
        if count > 0 || moved < 0 && self.count_of(form, item) <= 0 {
            self.bag_changed(form, item, count > 0);
        }
        moved
    }

    /// Combien il en a. Tant que son sac est fermé, ce que le plugin y met compte pour un.
    fn count_of(&mut self, form: u32, item: u32) -> i32 {
        if self.things.stores.placed.contains_key(&form) || self.things.contents.contains_key(&form) {
            return self.content(form, &[]).get(&item).copied().unwrap_or(0);
        }
        let own = self.facts_of(form).is_some_and(|facts| facts.inventory.contains(&item));
        let gift = self.things.gifts.get(&form).and_then(|bag| bag.get(&item)).copied().unwrap_or(0);
        i32::from(own) + gift
    }

    /// A-t-il ceci ?
    pub(super) fn owns(&mut self, form: u32, item: u32) -> bool {
        let sealed = !self.things.contents.contains_key(&form);
        // Une tenue ou une arme tirée d'une liste.
        let drawn = |f: &super::talk::ActorFacts| f.closet.contains(&item) || f.weapons.contains(&item);
        let taken = self.things.gifts.get(&form).and_then(|bag| bag.get(&item)).is_some_and(|&n| n < 0);
        self.count_of(form, item) > 0 || sealed && !taken && self.facts_of(form).is_some_and(drawn)
    }

    fn shift(&mut self, form: u32, item: u32, count: i32) -> i32 {
        let is_container = self.things.stores.placed.contains_key(&form);
        if !is_container && !self.things.contents.contains_key(&form) {
            // Quelqu'un dont on n'a pas encore ouvert le sac : on s'en souvient pour plus tard.
            *self.things.gifts.entry(form).or_default().entry(item).or_insert(0) += count;
            return count;
        }
        self.content(form, &[]);
        let held = self.things.contents.entry(form).or_default();
        let slot = held.entry(item).or_insert(0);
        let moved = count.max(-*slot);
        *slot += moved;
        if *slot == 0 {
            held.remove(&item);
        }
        moved
    }

    /// Un script donne au joueur un objet ou une liste de niveau. Un seul AddItem par objet,
    /// mais chaque exemplaire d'arme garde l'état du lot effectivement tiré.
    pub(super) fn script_gift(&mut self, item: u32, count: i32, explicit: Option<f32>) {
        if !self.things.stores.lists.contains_key(&item) {
            self.give(item, count);
            if let Some(state) = explicit {
                self.receive(item, count, |_| state);
            }
            return;
        }
        let mut lots = HashMap::<u32, Vec<(i32, f32)>>::new();
        let level = self.combat.level.max(1) as u16;
        let items = self.things.stores.fill_with(&[(item, count)], level, &mut || self.rng.draw(), |item, n, state| {
            if self.weapon_specs.contains_key(&item) {
                lots.entry(item).or_default().push((n, explicit.unwrap_or(state)));
            }
        });
        for (item, n) in items {
            self.give(item, n);
            if let Some(lots) = lots.remove(&item)
                && lots.iter().any(|&(_, state)| state < 1.0)
            {
                let mut states = lots.into_iter().flat_map(|(n, state)| std::iter::repeat_n(state, n as usize));
                self.receive(item, n, |_| states.next().unwrap_or(1.0));
            }
        }
    }

    /// Le joueur prend dans un coffre ou sur un corps. Une note rejoint ses notes.
    pub fn take_from(&mut self, form: u32, item: u32, count: i32) -> i32 {
        let taken = -self.stow(form, item, -count.max(0));
        if taken > 0 {
            match self.things.stores.notes.contains(&item) {
                true => self.learn_note(item),
                false => {
                    self.give(item, taken);
                    self.receive_from(form, item, taken);
                }
            }
        }
        taken
    }

    /// Le joueur dépose dans un coffre.
    pub fn put_into(&mut self, form: u32, item: u32, count: i32) -> i32 {
        let held = self.player.inventory.get(&item).copied().unwrap_or(0);
        let given = count.clamp(0, held);
        if given > 0 {
            let states = self.move_in_bag(item, -given);
            self.stow(form, item, given);
            self.leave_in(form, item, states);
        }
        given
    }

    pub fn reward_xp(&mut self, setting: &str, fallback: f32) -> i32 {
        let xp = self.settings.get(&setting.to_ascii_lowercase()).copied().unwrap_or(fallback) as i32;
        self.gain_xp(xp)
    }

    /// `Ref.Activate` depuis un script : le bloc `OnActivate` de la référence répond, puis le
    /// moteur fait ce qu'il fait par défaut si rien ne l'en empêche.
    pub(super) fn activate_other(&mut self, on: u32, by: u32) {
        let before = self.activations;
        let handled = self.fire(on, &Event::OnActivate, by);
        let relayed = std::mem::replace(&mut self.activations, before) > before;
        if !handled || relayed {
            self.effects.push(Effect::Activated { form: on, by });
        }
    }

    /// Les images qu'un script a posées sur cette chose, forme par forme.
    pub fn pictures_on(&self, form: u32) -> Vec<(String, String)> {
        let pictures = self.things.pictures.get(&form);
        pictures.into_iter().flatten().map(|(shape, picture)| (shape.clone(), picture.clone())).collect()
    }

    /// Les effets qui luisent sur `form`, et depuis combien de secondes.
    pub fn auras_on(&self, form: u32) -> Vec<(u32, f32)> {
        let now = self.clock();
        let worn = self.things.auras.get(&form).into_iter().flatten();
        worn.filter(|&&(_, since, lasts)| lasts.is_none_or(|lasts| now - since < lasts)).map(|&(shader, since, _)| (shader, now - since)).collect()
    }

    /// Ceux sur qui quelque chose luit, ou a lui.
    pub fn glowing(&self) -> Vec<u32> {
        self.things.auras.keys().copied().collect()
    }

    /// Ceux dont un effet vient d'arriver au bout du temps que son script lui donnait.
    pub fn dim_auras(&mut self) -> Vec<u32> {
        let now = self.clock();
        let mut changed = Vec::new();
        self.things.auras.retain(|&who, worn| {
            let before = worn.len();
            worn.retain(|&(_, since, lasts)| lasts.is_none_or(|lasts| now - since < lasts));
            if worn.len() != before {
                changed.push(who);
            }
            !worn.is_empty()
        });
        changed
    }

    /// Le visage qu'un script a mis à l'écran de ce Securitron, et s'il est en colère.
    pub fn screen_of(&self, form: u32) -> Option<(String, bool)> {
        self.things.screens.get(&form).cloned()
    }

    pub(super) fn screened(&self) -> impl Iterator<Item = u32> {
        self.things.screens.keys().copied()
    }

    /// Les choses qui ont changé d'image.
    pub fn repainted(&self) -> Vec<u32> {
        self.things.pictures.keys().copied().collect()
    }

    pub(super) fn call_things(&mut self, func: Func, on: u32, values: &[Value], raw: &[Code]) -> Value {
        let form = |i: usize| values.get(i).copied().unwrap_or(Value::ZERO).form();
        let num = |i: usize| values.get(i).copied().unwrap_or(Value::ZERO).number();
        match func {
            Func::Lock => self.lock(on, values.first().map(|v| v.number().clamp(0.0, 255.0) as u8)),
            Func::Unlock => self.unlock(on),
            Func::GetLocked => {
                return Value::Number(match self.lock_state(on) {
                    Some(LockState { locked: true, broken, .. }) => 1.0 + f32::from(u8::from(broken)),
                    _ => 0.0,
                });
            }
            Func::GetLockLevel => {
                return Value::Number(self.lock_of(on).map_or(0.0, |lock| f32::from(lock.level)));
            }
            // 1 ouverte, 3 fermée. Les états 2 et 4, « en train de », ne durent qu'une seconde.
            Func::GetOpenState => return Value::Number(if self.is_open(on) { 1.0 } else { 3.0 }),
            Func::SetOpenState => self.set_open(on, num(0) != 0.0),
            Func::ShowBarterMenu if on != 0 && on != self.player_form => {
                self.effects.push(Effect::Barter { merchant: on, favour: num(0) as i32 });
            }
            Func::ShowRepairMenu if on != 0 => self.effects.push(Effect::Repairs(on)),
            Func::ShowRecipeMenu if form(0) != 0 => self.effects.push(Effect::Bench(form(0))),
            // Sans argument : une séquence quelconque.
            Func::IsAnimPlaying => {
                let asked = raw.first().and_then(|code| match code {
                    Code::Word(group) | Code::Text(group) => Some(group),
                    _ => None,
                });
                let last = self.things.groups.get(&on);
                let same = asked.is_none_or(|asked| last.is_some_and(|last| last.eq_ignore_ascii_case(asked)));
                return Value::of(same && self.things.playing.contains(&on));
            }
            Func::PlayGroup => {
                if let Some(Code::Word(group) | Code::Text(group)) = raw.first() {
                    self.things.groups.insert(on, group.clone());
                    self.things.playing.insert(on);
                    self.effects.push(Effect::Group { form: on, group: group.clone() });
                }
            }
            Func::SwapTexture => {
                let word = |i: usize| match raw.get(i) {
                    Some(Code::Word(w) | Code::Text(w)) => w.clone(),
                    _ => String::new(),
                };
                let (form, shape, picture) = (form(0), word(1), word(2));
                if form != 0 && !picture.is_empty() {
                    self.things.pictures.entry(form).or_default().insert(shape, picture);
                    self.effects.push(Effect::Repainted(form));
                }
            }
            // `SetRumble 1 1 0.1` : la force de chaque moteur de la manette, puis la durée.
            Func::SetRumble => {
                let [low, high] = [num(0), num(1)].map(|force| (force.clamp(0.0, 1.0) * f32::from(u16::MAX)) as u16);
                self.effects.push(Effect::Rumble { low, high, ms: (num(2).clamp(0.0, 10.0) * 1000.0) as u32 });
            }
            // `rSelf.pms NightkinCloakFXShader 1` : l'effet, et sa durée quand elle est dite.
            Func::PlayMagicShader | Func::StopMagicShader if on != 0 && form(0) != 0 => {
                let (shader, now) = (form(0), self.clock());
                let lasts = values.get(1).map(|v| v.number()).filter(|&lasts| lasts > 0.0);
                let play = func == Func::PlayMagicShader;
                let worn = self.things.auras.entry(on).or_default();
                // Les hologrammes relancent le leur à chaque image : il ne recommence pas pour autant.
                if play && lasts.is_none() && worn.iter().any(|&(other, _, lasts)| other == shader && lasts.is_none()) {
                    return Value::ZERO;
                }
                let before = worn.len();
                worn.retain(|&(other, ..)| other != shader);
                let changed = play || worn.len() != before;
                if play {
                    worn.push((shader, now, lasts));
                }
                if worn.is_empty() {
                    self.things.auras.remove(&on);
                }
                if changed {
                    self.effects.push(Effect::Glow(on));
                }
            }
            // `SetSecuritronExpression QSAveriseSEC Infantry Alert`.
            Func::SetSecuritronExpression => {
                let word = |i: usize| match raw.get(i) {
                    Some(Code::Word(w) | Code::Text(w)) => w.to_ascii_lowercase(),
                    _ => String::new(),
                };
                let (who, face) = (form(0), word(1));
                if who != 0 && !face.is_empty() {
                    self.things.screens.insert(who, (face, word(2) == "alert"));
                    self.effects.push(Effect::Restyled(who));
                }
            }
            Func::ExitGame => self.effects.push(Effect::Over),
            Func::PlaySound => self.effects.push(Effect::Sound { sound: form(0), at: 0 }),
            Func::PlayMusic => self.effects.push(Effect::Music(form(0))),
            Func::PlaySound3D => self.effects.push(Effect::Sound { sound: form(0), at: on }),
            Func::AddItem | Func::RemoveItem => {
                let count = num(1).max(0.0) as i32;
                let (item, removing) = (form(0), func == Func::RemoveItem);
                if on == self.player_form {
                    if removing {
                        self.give(item, -count);
                    } else {
                        self.script_gift(item, count, None);
                    }
                } else if on != 0 && item != 0 {
                    self.stow(on, item, if removing { -count } else { count });
                }
            }
            Func::GetItemCount => {
                let item = form(0);
                let count = if on == self.player_form {
                    self.player.inventory.get(&item).copied()
                } else {
                    Some(self.count_of(on, item))
                };
                return Value::Number(count.unwrap_or(0).max(0) as f32);
            }
            // `CoffreRef.RemoveAllItems player` vide l'un dans l'autre ; sans destinataire, tout
            // disparaît.
            Func::RemoveAllItems => {
                let to = form(0);
                let bag: Vec<(u32, i32)> = match on == self.player_form {
                    true => {
                        // Ranger l'arme avant de compter le sac, sinon les balles du chargeur y restent.
                        if self.player.clip > 0 {
                            self.equip_weapon(0);
                        }
                        self.player.inventory.iter().map(|(&item, &count)| (item, count)).collect()
                    }
                    false => {
                        self.strip(on);
                        self.content(on, &[]).iter().map(|(&item, &count)| (item, count)).collect()
                    }
                };
                for (item, count) in bag {
                    match on == self.player_form {
                        true => self.give(item, -count),
                        false => {
                            self.stow(on, item, -count);
                        }
                    }
                    if to == self.player_form {
                        self.give(item, count);
                    } else if to != 0 {
                        self.stow(to, item, count);
                    }
                }
            }
            _ => return self.unmet(func),
        }
        Value::ZERO
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::formats::esm::EsmContents;

    const PLAYER: u32 = 0x14;

    fn machine() -> Machine {
        let stores = Stores {
            locks: HashMap::from([(1, Lock { level: 50, key: 9 })]),
            containers: HashMap::from([(100, vec![(7, 3)])]),
            placed: HashMap::from([(2, 100)]),
            owners: HashMap::from([(2, 55), (3, PLAYER)]),
            open: [4].into(),
            notes: [8].into(),
            ..Default::default()
        };
        Machine::load(&EsmContents { stores: Arc::new(stores), ..Default::default() })
    }

    #[test]
    fn a_lock_opens_closes_and_breaks() {
        let mut m = machine();
        let locked = |m: &mut Machine, form| m.call_things(Func::GetLocked, form, &[], &[]).number();
        assert_eq!((m.lock_of(1).unwrap().key, m.lock_of(2)), (9, None));
        m.break_lock(1);
        assert_eq!(locked(&mut m, 1), 2.0);
        m.unlock(1);
        assert_eq!(locked(&mut m, 1), 0.0);
        m.call_things(Func::Lock, 1, &[], &[]);
        assert_eq!(m.lock_of(1), Some(Lock { level: 50, key: 9 }), "elle reprend son niveau et sa clé");
        m.call_things(Func::Lock, 5, &[Value::Number(255.0)], &[]);
        assert!(m.lock_of(5).unwrap().needs_key());
    }

    /// « Victor » nomme aussi quelqu'un : ici, c'est un visage.
    #[test]
    fn a_securitron_changes_its_screen() {
        let mut esm = EsmContents::default();
        esm.forms_by_name.extend([("messenger".into(), 0x50), ("victor".into(), 0x60)]);
        let mut m = Machine::load(&esm);
        m.run_line(&esm, "SetSecExp messenger Victor Neutral").unwrap();
        assert_eq!(m.screen_of(0x50), Some(("victor".into(), false)));
        assert_eq!(m.drain_effects(), [Effect::Restyled(0x50)]);
        m.run_line(&esm, "SetSecuritronExpression messenger Infantry Alert").unwrap();
        assert_eq!(m.screen_of(0x50), Some(("infantry".into(), true)));
        assert_eq!(m.restyled().collect::<Vec<_>>(), [0x50]);
    }

    /// `IsAnimPlaying` répond de la séquence lancée, tant que le décor la joue encore.
    #[test]
    fn a_sequence_plays_until_the_stage_says_it_is_over() {
        let mut m = machine();
        let word = |name: &str| [Code::Word(name.into())];
        let playing = |m: &mut Machine, raw: &[Code]| m.call_things(Func::IsAnimPlaying, 5, &[], raw).number();
        assert_eq!(playing(&mut m, &[]), 0.0);
        m.call_things(Func::PlayGroup, 5, &[], &word("Left"));
        assert_eq!([playing(&mut m, &[]), playing(&mut m, &word("left")), playing(&mut m, &word("Right"))], [1.0, 1.0, 0.0]);
        m.end_groups(|form, group| form == 5 && group.eq_ignore_ascii_case("left"));
        assert_eq!(playing(&mut m, &[]), 1.0);
        m.end_groups(|_, _| false);
        assert_eq!(playing(&mut m, &[]), 0.0);
    }

    #[test]
    fn a_glow_lasts_what_its_script_says() {
        let mut esm = EsmContents::default();
        esm.forms_by_name.extend([("guest".into(), 0x50), ("holo".into(), 0x70), ("spark".into(), 0x71)]);
        let mut m = Machine::load(&esm);
        let say = |m: &mut Machine, line: &str| m.run_line(&esm, line).unwrap();
        say(&mut m, "guest.pms holo");
        say(&mut m, "guest.pms holo");
        assert_eq!(m.drain_effects(), [Effect::Glow(0x50)], "relancé, il ne recommence pas");
        say(&mut m, "guest.PlayMagicShaderVisuals spark 1");
        let on = |m: &Machine| m.auras_on(0x50).iter().map(|a| a.0).collect::<Vec<_>>();
        assert_eq!(on(&m), [0x70, 0x71]);
        m.tick(crate::game::script::Frame { delta: 2.0, ..Default::default() });
        assert_eq!((on(&m), m.dim_auras()), (vec![0x70], vec![0x50]));
        assert!(m.dim_auras().is_empty());
        say(&mut m, "guest.sms holo");
        assert!(on(&m).is_empty() && m.glowing().is_empty());
    }

    #[test]
    fn a_door_only_swings_when_it_changes() {
        let mut m = machine();
        assert!(m.is_open(4) && !m.is_open(5));
        m.set_open(4, true);
        assert!(m.drain_effects().is_empty());
        m.call_things(Func::SetOpenState, 5, &[Value::Number(1.0)], &[]);
        assert_eq!(m.drain_effects(), [Effect::Swing { form: 5, open: true }]);
        assert_eq!(m.settled_groups().len(), 2);
        m.set_open(4, false);
        assert_eq!(m.settled_groups(), [(5, "Open".to_string())]);
    }

    #[test]
    fn a_bargain_changes_hands_and_the_merchant_restocks_after_three_days() {
        const CAPS: u32 = 0xF;
        let mut m = machine();
        m.give(CAPS, 100);
        m.give(30, 1);
        m.restock(2);
        // Deux achetés, un objet vendu, vingt capsules à payer.
        m.trade(2, &BTreeMap::from([(7, 2), (30, -1)]), CAPS, 20);
        assert_eq!((m.player().inventory[&CAPS], m.player().inventory[&7], m.player().inventory.get(&30)), (80, 2, None));
        assert_eq!(*m.content(2, &[]), BTreeMap::from([(7, 1), (30, 1), (CAPS, 20)]));
        m.now.days += 2.9;
        m.restock(2);
        assert_eq!(m.content(2, &[]).get(&30), Some(&1));
        m.now.days += 0.2;
        m.restock(2);
        assert_eq!(*m.content(2, &[]), BTreeMap::from([(7, 3)]));
        m.call_things(Func::ShowBarterMenu, 5, &[Value::Number(-50.0)], &[]);
        assert_eq!(m.drain_effects(), [Effect::Barter { merchant: 5, favour: -50 }]);
    }

    #[test]
    fn a_new_delivery_does_not_inherit_the_condition_of_goods_sold() {
        let (chest, item) = (2, 7);
        let mut esm = EsmContents::default();
        esm.durability.health.insert(item, 100.0);
        let mut m = Machine::load(&esm);
        let stock = &[(item, 2)];
        m.restock(chest);
        m.content(chest, stock);
        m.give(item, 2);
        m.receive(item, 2, |i| [0.25, 0.5][i as usize]);
        m.trade(chest, &BTreeMap::from([(item, -2)]), 15, 0);
        m.now.days += 2.0;
        m.restock(chest);
        assert_eq!(m.state_held(chest, item), Some(0.5));
        m.now.days += 1.0;
        m.restock(chest);
        assert_eq!(m.content(chest, stock)[&item], 2);
        assert_eq!(m.state_held(chest, item), Some(1.0));
        m.trade(chest, &BTreeMap::from([(item, 2)]), 15, 0);
        assert_eq!(m.conditions(item), [1.0, 1.0]);
    }

    #[test]
    fn a_container_is_filled_once_and_survives_a_save() {
        let mut m = machine();
        assert_eq!(m.take_from(2, 7, 2), 2);
        assert_eq!(m.take_from(2, 7, 5), 1, "il n'en restait qu'un");
        assert!(m.content(2, &[]).is_empty());
        assert_eq!(m.put_into(2, 7, 99), 3);
        let text = serde_json::to_string(&m.snapshot()).unwrap();
        // Une partie d'avant les marchands ne connaît pas leurs livraisons.
        let text = text.replace("\"stocked\":{},", "");
        assert!(!text.contains("stocked"));
        let mut again = machine();
        again.restore(serde_json::from_str(&text).unwrap());
        assert_eq!(again.content(2, &[]).get(&7), Some(&3));
        assert_eq!(again.lock_of(1).unwrap().level, 50, "le plugin reste relié après une reprise");
        assert_eq!(again.owner_of(2), Some(55));
        assert_eq!(again.owner_of(3), None, "ce qui est au joueur ne se vole pas");
    }

    /// Ce qu'un script donne à quelqu'un l'attend sur son corps.
    #[test]
    fn a_gift_is_found_on_the_body() {
        let mut m = machine();
        m.call_things(Func::AddItem, 30, &[Value::Ref(8), Value::Number(1.0)], &[]);
        assert_eq!(m.call_things(Func::GetItemCount, 30, &[Value::Ref(8)], &[]).number(), 1.0);
        assert_eq!(m.content(30, &[(7, 1)]).len(), 2);
        // Un sac neuf contient au moins les munitions de l'arme ; une fois vidé, il le reste.
        assert_eq!(m.use_up(31, &[(7, 1)], 8, 3, 2), 2);
        assert_eq!(m.use_up(31, &[(7, 1)], 8, 3, 2), 1);
        assert_eq!(m.use_up(31, &[(7, 1)], 8, 3, 2), 0);
        assert_eq!(m.content(31, &[]).get(&7), Some(&1));
        assert_eq!(m.take_from(30, 8, 1), 1);
        assert_eq!(m.player().notes, [8]);
    }

    #[test]
    fn emptying_a_chest_into_the_bag_moves_everything() {
        let mut m = machine();
        m.call_things(Func::RemoveAllItems, 2, &[Value::Ref(PLAYER)], &[]);
        assert_eq!(m.player().inventory.get(&7), Some(&3));
        m.call_things(Func::RemoveAllItems, PLAYER, &[Value::Ref(2)], &[]);
        assert!(m.player().inventory.is_empty());
        assert_eq!(m.content(2, &[]).get(&7), Some(&3));
    }

    #[test]
    fn emptying_the_bag_also_takes_the_rounds_in_the_gun() {
        let mut m = machine();
        m.weapon_specs.insert(30, (3, 7, 3));
        m.give(30, 1);
        m.give(7, 5);
        m.equip_weapon(30);
        assert_eq!(m.reload(), 3);
        assert!(m.spend(1));
        // Le coffre en avait trois. Deux arrivent du sac et deux de l'arme.
        m.call_things(Func::RemoveAllItems, PLAYER, &[Value::Ref(2)], &[]);
        assert_eq!(*m.content(2, &[]), BTreeMap::from([(7, 7), (30, 1)]));
        assert!(m.player().inventory.is_empty());
        assert_eq!((m.player().weapon, m.player().clip), (0, 0));
    }

    #[test]
    fn script_gifts_keep_existing_weapons_and_respect_an_explicit_condition() {
        let mut esm = EsmContents::default();
        esm.weapons.insert(7, Default::default());
        for (item, list) in [(7, 70), (8, 80)] {
            esm.durability.health.insert(item, 100.0);
            let loot = Arc::make_mut(&mut esm.stores).lists.entry(list).or_default();
            loot.entries.push((1, item, 2));
            loot.states.push(0.35);
        }
        let mut m = Machine::load(&esm);
        m.give(7, 1);
        m.set_condition(7, 0.5);
        let args = [Value::Ref(70), Value::Number(1.0), Value::Number(0.85)];
        m.call_things(Func::AddItem, PLAYER, &args[..2], &[]);
        m.call_stagecraft(Func::AddItemHealthPercent, PLAYER, &args, &[]);
        m.call_things(Func::AddItem, PLAYER, &[Value::Ref(7), Value::Number(1.0)], &[]);
        assert_eq!(m.conditions(7), [0.5, 0.35, 0.35, 0.85, 0.85, 1.0]);
        m.call_things(Func::AddItem, PLAYER, &[Value::Ref(80), Value::Number(1.0)], &[]);
        assert_eq!(m.conditions(8), [1.0, 1.0], "un autre objet ne change pas");
        let mut again = Machine::load(&esm);
        again.restore(m.snapshot());
        assert_eq!(again.conditions(7), m.conditions(7));
    }

    #[test]
    #[ignore = "nécessite FalloutNV.esm"]
    fn installed_sunny_gives_the_rifle_in_the_condition_she_rolled() {
        let esm = crate::formats::esm::load(&crate::vfs::installed_data().join("FalloutNV.esm")).unwrap();
        let rifle = esm.forms_by_name["weapnvvarmintrifle"];
        let mut m = Machine::load(&esm);
        let mut rolls = super::super::Rng(m.rng.0);
        rolls.draw(); // Chance que la liste ne donne rien.
        let state = [0.30, 0.35, 0.40][rolls.draw() as usize % 3];
        m.call_things(Func::AddItem, PLAYER, &[Value::Ref(0x0009_6C06), Value::Number(1.0)], &[]);
        assert_eq!(m.rng.0, rolls.0, "aucun tirage de plus");
        assert_eq!(m.conditions(rifle), [state]);
        m.equip_weapon(rifle);
        assert_eq!(m.player().weapon, rifle);
        assert!(m.vigour(rifle) < 1.0);
    }


    #[test]
    #[ignore = "nécessite FalloutNV.esm"]
    fn installed_sunny_dialogue_delivers_one_rifle_and_thirty_rounds() {
        let esm = crate::formats::esm::load(&crate::vfs::installed_data().join("FalloutNV.esm")).unwrap();
        let rifle = esm.forms_by_name["weapnvvarmintrifle"];
        let sunny = esm.forms_by_name["sunnyref"];
        let mut m = Machine::load(&esm);
        let speak = |m: &mut Machine| {
            m.set_talking(sunny);
            m.run_info(0x0010_A1E6, false, sunny);
            m.run_info(0x0010_A1E6, true, sunny);
        };
        speak(&mut m);
        let state = m.condition(rifle).unwrap();
        assert!([0.30, 0.35, 0.40].contains(&state), "{state}");
        assert_eq!(m.conditions(rifle), [state]);
        assert_eq!(m.player().weapon, rifle);
        let rounds = |m: &Machine| m.player().inventory.get(&0x4240).copied().unwrap_or(0) + m.player().clip as i32;
        assert_eq!(rounds(&m), 30);
        // Si le joueur en avait déjà un, Sunny le lui laisse en l'état.
        m.set_condition(rifle, 0.7);
        speak(&mut m);
        assert_eq!(m.conditions(rifle), [0.7]);
        assert_eq!(rounds(&m), 60);
    }

    #[test]
    fn a_vendor_list_grows_and_a_save_keeps_it() {
        let mut stores = Stores::default();
        stores.lists.insert(0x70, Default::default());
        let mut m = Machine::load(&EsmContents { stores: Arc::new(stores), ..Default::default() });
        m.things.extend_list(0x70, (1, 0x71, 2));
        m.things.extend_list(0x99, (1, 0x71, 2));
        let saved = m.things.clone();
        assert_eq!(m.things.stores.lists[&0x70].entries, [(1, 0x71, 2)]);
        // Rechargée deux fois, la liste n'a toujours qu'une entrée de plus.
        m.things.restore(saved.clone());
        m.things.restore(saved);
        assert_eq!(m.things.stores.lists[&0x70].entries, [(1, 0x71, 2)]);
        assert_eq!(m.things.additions.len(), 1);
    }
}
