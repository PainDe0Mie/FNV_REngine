//! Le karma, la réputation et le crime.
//!
//! **Le karma** est un nombre de −1000 à 1000 que chaque acte déplace ; ses bornes (−750, −250,
//! 250, 750) sont quatre globales du plugin. **La réputation** se compte par communauté (`REPU`,
//! treize dans `FalloutNV.esm`), et en deux colonnes qui ne se compensent jamais : la renommée et
//! l'infamie. Un `FACT` dit par `WMI1` de quelle communauté sont ses membres.
//!
//! **Un crime n'existe que s'il est vu.** Le moteur seul sait qui regarde : la machine lui demande
//! des témoins ([`Effect::Crime`]), il rend la liste de ceux qui voient le joueur, et
//! [`Machine::judge`] décide ce que chacun en fait. L'aide du jeu (`HelpCrime`) distingue :
//!
//! - les crimes **mineurs**, vol et effraction, qui n'irritent que la victime ;
//! - les crimes **majeurs**, agression et meurtre, qui dressent aussi ses amis.
//!
//! **Le voleur pris sur le fait a un sursis.** Le propriétaire cherche d'abord à récupérer son
//! bien : le projet NVForever a mesuré vingt secondes dans le jeu d'origine avant qu'il n'attaque.
//! Rendre l'objet met fin à l'affaire ; prendre la fuite ou voler encore la précipite.
//!
//! Les barèmes que le plugin ne porte pas — il ne donne que `fKarmaModStealing` et
//! `fKarmaModKillingEvilActor` — sont ceux que documente le wiki du GECK.

use std::collections::{HashMap, HashSet};

use super::super::func::Func;
use super::{Effect, Machine, Value};
use crate::formats::esm::{EsmContents, Faction, Reputation};

/// Bornes du karma, quand `iKarmaMin` et `iKarmaMax` manquent.
const KARMA_LIMIT: f32 = 1000.0;
/// À partir d'ici, un changement de karma est « majeur » : son message a une autre image.
const KARMA_MAJOR: i32 = 100;
/// Ce que valent les cinq tailles d'`AddReputation`, de « très mineur » à « très majeur ».
const BUMPS: [f32; 5] = [1.0, 2.0, 4.0, 7.0, 12.0];
/// Les paliers de réputation, en part du maximum de la communauté.
const TIERS: [f32; 3] = [0.15, 0.5, 1.0];
/// L'infamie d'un vol vu (`fReputationMinorCrimeNeg`) et d'un meurtre vu (`fReputationMajorCrimeNeg`).
const INFAMY_MINOR: f32 = 2.0;
const INFAMY_MAJOR: f32 = 30.0;
/// Le sursis du voleur, en secondes de jeu.
const TAKE_BACK: f32 = 20.0;
/// Les jours qu'une victime garde rancune (`iCoolDownTimerSetting`).
const GRUDGE_DAYS: f32 = 3.0;
/// Le temps que toute une faction tient le joueur pour ennemi après un meurtre : 0,18 heure de jeu
/// s'il a eu un témoin, 0,05 sinon.
const HUNTED_DAYS: f32 = 0.18 / 24.0;
const SUSPECTED_DAYS: f32 = 0.05 / 24.0;

/// Les réactions d'une faction envers une autre (`XNAM`).
const NEUTRAL: u32 = 0;
const ENEMY: u32 = 1;
const ALLY: u32 = 2;
const FRIEND: u32 = 3;

/// Un acte dont il faut chercher les témoins.
#[derive(Debug, Clone, PartialEq)]
pub enum Crime {
    /// Le joueur a pris le bien de `owner`. Chaque objet avec ce qu'il en avait avant : tant qu'il
    /// en a davantage, il n'a rien rendu.
    Theft { owner: u32, goods: Vec<(u32, i32)> },
    /// Il a forcé une serrure qui n'est pas à lui.
    BreakIn { owner: u32 },
    /// On l'a pris la main dans une poche.
    Pickpocket { victim: u32 },
    /// Il a frappé quelqu'un qui ne lui voulait rien.
    Assault { victim: u32 },
    /// Il a tué quelqu'un : `murder` si ce n'était pas pour se défendre, `aware` si la victime l'a
    /// vu venir. Elle compte alors parmi les témoins : ses proches sauront qui l'a tuée.
    Killing { victim: u32, murder: bool, aware: bool },
    /// `SendAssaultAlarm Player Faction` : les membres présents se jettent sur lui.
    Alarm { faction: u32 },
}

/// Le propriétaire qui réclame son bien.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct TakeBack {
    left: f32,
    goods: Vec<(u32, i32)>,
}

/// Ce qui a changé depuis le plugin, et qui part dans la sauvegarde.
#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct Record {
    /// Les rangs qu'un script a changés, par référence puis par faction. `None` : il n'en est plus.
    ranks: HashMap<u32, HashMap<u32, Option<i8>>>,
    /// Ceux qui ont tout quitté (`RemoveFromAllFactions`) : seuls comptent les rangs ci-dessus.
    exiles: HashSet<u32>,
    /// `SetAlly` et `SetEnemy`, par faction puis par faction visée.
    relations: HashMap<u32, HashMap<u32, u32>>,
    /// `SetOwnership` et `SetCellOwnership`.
    owners: HashMap<u32, u32>,
    /// Les factions ennemies du joueur, et le jour où elles oublient. `None` : un script l'a
    /// décidé, et lui seul reviendra dessus.
    pub(super) enemies: HashMap<u32, Option<f32>>,
    /// Ceux qui en veulent au joueur, et le jour où ils oublient.
    grudges: HashMap<u32, f32>,
    /// Ceux qui réclament leur bien.
    claims: HashMap<u32, TakeBack>,
    /// `IgnoreCrime 1`.
    lenient: HashSet<u32>,
    /// Ceux qui ont surpris sa main dans leur poche : ils n'y reviendront pas.
    #[serde(default)]
    pub(super) wary: HashSet<u32>,
}

/// Les factions, les communautés, et ce que le joueur a fait à chacune.
pub(super) struct Law {
    factions: HashMap<u32, Faction>,
    reputations: HashMap<u32, Reputation>,
    /// Les sujets de dialogue d'un témoin, par nom d'éditeur.
    pub(super) topics: HashMap<&'static str, u32>,
    pub(super) record: Record,
    /// Ceux qui voyaient le joueur au dernier relevé : ce que lit `GetDetected`.
    watchers: HashSet<u32>,
    sneaking: bool,
}

impl Law {
    pub(super) fn new(esm: &EsmContents) -> Self {
        let topic = |name: &'static str| Some((name, *esm.forms_by_name.get(&name.to_lowercase())?));
        Self {
            factions: esm.factions.clone(),
            reputations: esm.reputations.clone(),
            topics: ["Steal", "StealNoCrime", "Pickpocket", "Assault", "AssaultNoCrime", "Murder", "MurderNoCrime", "Flee",
                "Attack", "Hit", "Death", "DeathResponse", "NormalToCombat", "CombatToNormal"]
                .into_iter()
                .filter_map(topic)
                .collect(),
            record: Record::default(),
            watchers: HashSet::new(),
            sneaking: false,
        }
    }
}

/// De quel côté penche quelqu'un, d'après son karma : 2 très bon, 1 bon, 0 neutre, −1, −2.
pub fn alignment(karma: f32) -> i32 {
    match karma {
        k if k <= -750.0 => -2,
        k if k <= -250.0 => -1,
        k if k < 250.0 => 0,
        k if k < 750.0 => 1,
        _ => 2,
    }
}

/// Le palier d'une valeur de réputation, de 0 à 3.
fn tier(value: f32, scale: f32) -> u8 {
    if scale <= 0.0 {
        return 0;
    }
    TIERS.iter().filter(|&&step| value >= scale * step).count() as u8
}

/// Les paliers (renommée, infamie) que donne cette réputation dans une communauté.
pub fn standing_in(community: &Reputation, (fame, infamy): (f32, f32)) -> (u8, u8) {
    (tier(fame, community.scale), tier(infamy, community.scale))
}

/// Le titre et la phrase que le jeu donne à cette paire de paliers : « Rejeté », « Sombre héros ».
/// Les seize sont dans les `GMST` du plugin français.
pub fn standing_title(esm: &EsmContents, (fame, infamy): (u8, u8)) -> (String, String) {
    const WORDS: [&str; 4] = ["None", "One", "Two", "Three"];
    let key = format!("sRepTitlePos{}Neg{}", WORDS[fame.min(3) as usize], WORDS[infamy.min(3) as usize]);
    (esm.text(&key, "").to_string(), esm.text(&format!("{key}Desc"), "").to_string())
}

/// Ce que rend `GetReputationThreshold` : 0 mitigé, 1 bon, 2 mauvais, selon l'axe demandé.
///
/// Un seul des trois axes répond à la fois, sauf pour un inconnu, qui vaut 1 partout. Grille
/// relevée dans le jeu d'origine par NVForever sur cinq communautés. Que l'axe 2 soit le mauvais se
/// lit dans les répliques : à 5 et plus, « Que quelqu'un appelle les Rangers ! ».
fn threshold(fame: u8, infamy: u8, axis: u32) -> f32 {
    const GRID: [[[u8; 3]; 4]; 4] = [
        [[1, 1, 1], [0, 0, 4], [0, 0, 5], [0, 0, 6]],
        [[0, 4, 0], [3, 0, 0], [0, 0, 2], [0, 0, 3]],
        [[0, 5, 0], [0, 2, 0], [4, 0, 0], [2, 0, 0]],
        [[0, 6, 0], [0, 3, 0], [2, 0, 0], [5, 0, 0]],
    ];
    GRID[fame.min(3) as usize][infamy.min(3) as usize].get(axis as usize).copied().map_or(0.0, f32::from)
}

impl Machine {
    // --- Le karma --------------------------------------------------------------------------------

    pub fn change_karma(&mut self, by: i32) {
        let limit = |name: &str, default: f32| self.settings.get(name).copied().unwrap_or(default) as i32;
        let (low, high) = (limit("ikarmamin", -KARMA_LIMIT), limit("ikarmamax", KARMA_LIMIT));
        let next = self.player.karma.saturating_add(by).clamp(low, high);
        if next == self.player.karma {
            return;
        }
        println!("[Karma] {} -> {next}.", self.player.karma);
        self.player.karma = next;
        self.effects.push(Effect::Karma { gained: by > 0, major: by.abs() >= KARMA_MAJOR });
    }

    /// Le karma que lit `GetActorValue`, d'un habitant comme du joueur.
    pub(super) fn karma_of(&self, form: u32) -> f32 {
        match form == self.player_form {
            true => self.player.karma as f32,
            false => self.facts_of(form).map_or(0.0, |f| f.karma),
        }
    }

    // --- La réputation ---------------------------------------------------------------------------

    /// Les paliers (renommée, infamie) du joueur auprès d'une communauté.
    pub fn standing(&self, reputation: u32) -> (u8, u8) {
        let held = self.player.reputation.get(&reputation).copied().unwrap_or_default();
        self.law.reputations.get(&reputation).map_or((0, 0), |community| standing_in(community, held))
    }

    pub(super) fn write_reputation(&mut self, reputation: u32, fame: bool, value: f32) {
        let before = self.standing(reputation);
        let entry = self.player.reputation.entry(reputation).or_default();
        let slot = if fame { &mut entry.0 } else { &mut entry.1 };
        let gained = value > *slot;
        if value == *slot {
            return;
        }
        *slot = value;
        let after = self.standing(reputation);
        println!(
            "[Réputation] {} : renommée {}, infamie {}.",
            self.law.reputations.get(&reputation).map_or("?", |r| r.name.as_str()),
            self.player.reputation[&reputation].0,
            self.player.reputation[&reputation].1,
        );
        self.effects.push(Effect::Reputation { form: reputation, fame, gained, retitled: before != after });
    }

    /// Ajoute à une colonne, sans dépasser le maximum de la communauté ; retire sans descendre sous
    /// zéro, et sans ramener au maximum une valeur qu'un script aurait posée au-delà.
    pub fn add_reputation(&mut self, reputation: u32, fame: bool, by: f32) {
        let Some(scale) = self.law.reputations.get(&reputation).map(|r| r.scale) else { return };
        let (good, bad) = self.player.reputation.get(&reputation).copied().unwrap_or_default();
        let next = if fame { good } else { bad } + by;
        self.write_reputation(reputation, fame, if by > 0.0 { next.min(scale) } else { next.max(0.0) });
    }

    /// Les communautés auxquelles ces factions rattachent quelqu'un, chacune une fois.
    fn communities(&self, factions: &[(u32, i8)]) -> Vec<u32> {
        let mut found: Vec<u32> = factions
            .iter()
            .filter(|&&(_, rank)| rank >= 0)
            .filter_map(|(faction, _)| self.law.factions.get(faction).map(|f| f.reputation))
            .filter(|&reputation| reputation != 0)
            .collect();
        found.sort_unstable();
        found.dedup();
        found
    }

    // --- Les factions ----------------------------------------------------------------------------

    /// Les factions de quelqu'un et son rang dans chacune, scripts compris. Un rang négatif compte
    /// pour une absence, mais se relit tel quel.
    pub fn ranks_of(&self, form: u32) -> Vec<(u32, i8)> {
        let mut ranks = match self.law.record.exiles.contains(&form) {
            true => Vec::new(),
            false => self.facts_of(form).map(|f| f.factions.clone()).unwrap_or_default(),
        };
        if let Some(changes) = self.law.record.ranks.get(&form) {
            ranks.retain(|(faction, _)| !changes.contains_key(faction));
            ranks.extend(changes.iter().filter_map(|(&faction, &rank)| Some((faction, rank?))));
        }
        ranks
    }

    pub(super) fn rank_in(&self, form: u32, faction: u32) -> Option<i8> {
        if let Some(&rank) = self.law.record.ranks.get(&form).and_then(|changes| changes.get(&faction)) {
            return rank;
        }
        if self.law.record.exiles.contains(&form) {
            return None;
        }
        self.facts_of(form)?.factions.iter().find(|&&(f, _)| f == faction).map(|&(_, rank)| rank)
    }

    pub(super) fn in_faction(&self, form: u32, faction: u32) -> bool {
        self.rank_in(form, faction).is_some_and(|rank| rank >= 0)
    }

    fn set_rank(&mut self, form: u32, faction: u32, rank: Option<i8>) {
        if form != 0 && faction != 0 {
            self.law.record.ranks.entry(form).or_default().insert(faction, rank);
        }
    }

    fn relation(&self, from: u32, to: u32) -> u32 {
        let changed = self.law.record.relations.get(&from).and_then(|r| r.get(&to));
        changed.or_else(|| self.combat.reactions.get(&(from, to))).copied().unwrap_or(NEUTRAL)
    }

    /// Ce que `one` pense de `other`. Une seule faction alliée ou amie l'emporte sur toutes les
    /// ennemies : c'est ainsi que Vulpes Inculta, membre d'une faction ennemie de la Légion, vit
    /// parmi elle sans être abattu.
    fn regard(&self, one: &[(u32, i8)], other: &[(u32, i8)]) -> u32 {
        let mut verdict = NEUTRAL;
        for &(a, _) in one.iter().filter(|(_, rank)| *rank >= 0) {
            for &(b, _) in other.iter().filter(|(_, rank)| *rank >= 0) {
                match self.relation(a, b) {
                    ALLY => return ALLY,
                    FRIEND => verdict = FRIEND,
                    ENEMY if verdict != FRIEND => verdict = ENEMY,
                    _ => {}
                }
            }
        }
        verdict
    }

    /// Ce qu'une faction pense du joueur : neutre, ennemie, alliée ou amie, dans l'ordre du plugin.
    pub fn regard_of(&self, faction: u32) -> u32 {
        match self.law.record.enemies.contains_key(&faction) {
            true => ENEMY,
            false => self.regard(&[(faction, 0)], &self.ranks_of(self.player_form)),
        }
    }

    /// Ce que les factions de l'un pensent de celles de l'autre.
    pub(super) fn opinion(&self, one: u32, other: u32) -> u32 {
        self.regard(&self.ranks_of(one), &self.ranks_of(other))
    }

    /// `actor` est l'adversaire déclaré de `target`, par ses factions ou par son tempérament.
    pub(super) fn hostile_to(&self, actor: u32, target: u32) -> bool {
        let Some(aggression) = self.facts_of(actor).map(|f| f.aggression) else { return false };
        if aggression == 3 {
            return true;
        }
        let (own, others) = (self.ranks_of(actor), self.ranks_of(target));
        match self.regard(&own, &others) {
            ENEMY => true,
            ALLY | FRIEND => false,
            // Deux membres d'une même faction qui ne dit rien d'elle-même se tolèrent.
            _ => {
                aggression == 2 && !own.iter().any(|&(a, r)| r >= 0 && others.iter().any(|&(b, s)| a == b && s >= 0))
            }
        }
    }

    /// Cet habitant attaque le joueur à vue : une créature agressive, un membre d'une faction
    /// ennemie, la victime d'un crime qui n'a pas oublié.
    pub fn hostile_to_player(&self, actor: u32) -> bool {
        self.wronged(actor)
            || (self.hostile_to(actor, self.player_form)
                && self.facts_of(actor).is_some_and(|facts| facts.aggression > 0))
    }

    /// Il en veut au joueur pour un crime, le sien ou celui commis contre sa faction. Personne
    /// n'est trop paisible pour cela.
    fn wronged(&self, actor: u32) -> bool {
        let record = &self.law.record;
        if record.grudges.contains_key(&actor) {
            return true;
        }
        if record.enemies.is_empty() || record.lenient.contains(&actor) {
            return false;
        }
        let ranks = self.ranks_of(actor);
        ranks.iter().any(|(faction, rank)| *rank >= 0 && record.enemies.contains_key(faction))
            && !matches!(self.regard(&ranks, &self.ranks_of(self.player_form)), ALLY | FRIEND)
    }

    // --- La propriété ----------------------------------------------------------------------------

    /// `IsOwner` : la chose, ou la chambre où elle est, porte-t-elle ce nom ?
    pub(super) fn belongs_to(&self, form: u32, owner: u32) -> bool {
        let (stores, given) = (&self.things.stores, &self.law.record.owners);
        let named = given.get(&form).or_else(|| given.get(stores.owned_cells.get(&form)?)).or_else(|| stores.owners.get(&form));
        named.is_some_and(|&named| named == owner || owner == 7 && named == self.player_form)
    }

    /// Le propriétaire de cette référence, si prendre ce qui s'y trouve est un vol.
    ///
    /// Une chambre d'hôtel louée ou la planque du joueur lui appartiennent : leur propriétaire est
    /// alors lui-même, sous l'un de ses deux FormID, ou une faction dont il est membre.
    pub fn owner_of(&self, form: u32) -> Option<u32> {
        const PLAYER_BASE: u32 = 7;
        const PLAYER_FACTION: u32 = 0x0001_B2A4;
        let (stores, given) = (&self.things.stores, &self.law.record.owners);
        let owner = *given
            .get(&form)
            .or_else(|| given.get(stores.owned_cells.get(&form)?))
            .or_else(|| stores.owners.get(&form))?;
        let own = [0, PLAYER_BASE, PLAYER_FACTION, self.player_form].contains(&owner)
            || self.in_faction(self.player_form, owner);
        (!own).then_some(owner)
    }

    // --- Les crimes ------------------------------------------------------------------------------

    /// Le joueur vient de prendre le bien de `owner` : `taken` dit combien de chaque objet.
    pub fn report_theft(&mut self, owner: u32, taken: &[(u32, i32)]) {
        let goods = taken
            .iter()
            .filter(|&&(_, count)| count > 0)
            .map(|&(item, count)| (item, self.player.inventory.get(&item).copied().unwrap_or(0) - count))
            .collect();
        self.effects.push(Effect::Crime(Crime::Theft { owner, goods }));
    }

    /// Il a eu raison d'une serrure ; si elle n'était pas à lui, c'est une effraction.
    pub fn report_break_in(&mut self, form: u32) {
        if let Some(owner) = self.owner_of(form) {
            self.effects.push(Effect::Crime(Crime::BreakIn { owner }));
        }
    }

    /// Voler et forcer coûtent du karma, vu ou non (`fKarmaModStealing`, −5 par sorte d'objet), sauf aux dépens
    /// d'une faction maléfique, d'une faction qui ne poursuit pas le crime ou d'un scélérat.
    pub(super) fn pay_for_theft(&mut self, owner: u32, takings: i32) {
        let spared = match self.law.factions.get(&owner) {
            Some(faction) => faction.evil || !faction.tracks_crime,
            None => self.talk.karma_of_base(owner) <= -250.0,
        };
        if !spared {
            let price = self.settings.get("fkarmamodstealing").copied().unwrap_or(-5.0) as i32;
            self.change_karma(price * takings.max(1));
        }
    }

    /// Un habitant parle au nom de ce propriétaire : c'est lui, ou c'est l'un des siens.
    fn speaks_for(&self, actor: u32, owner: u32) -> bool {
        self.base_of(actor) == owner || self.in_faction(actor, owner)
    }

    /// Ce qui lie `actor` à `victim` : `ALLY` si c'est elle, un allié ou quelqu'un de sa faction,
    /// `FRIEND` pour un ami, `NEUTRAL` pour les autres.
    fn bond(&self, actor: u32, victim: u32) -> u32 {
        if actor == victim {
            return ALLY;
        }
        let (own, others) = (self.ranks_of(actor), self.ranks_of(victim));
        let kin = own.iter().any(|&(a, r)| {
            r >= 0
                && self.law.factions.get(&a).is_some_and(|f| f.tracks_crime || f.reputation != 0)
                && others.iter().any(|&(b, s)| a == b && s >= 0)
        });
        match self.regard(&own, &others) {
            _ if kin => ALLY,
            verdict @ (ALLY | FRIEND) => verdict,
            _ => NEUTRAL,
        }
    }

    /// `actor` tient à `victim` : c'est elle, un ami ou un allié, quelqu'un de sa faction.
    pub(super) fn cares_for(&self, actor: u32, victim: u32) -> bool {
        self.bond(actor, victim) != NEUTRAL
    }

    /// `actor` prête main-forte à `friend` (`AIDT`+14) : jamais, à ses alliés, ou à ses amis aussi.
    pub fn helps(&self, actor: u32, friend: u32) -> bool {
        match self.facts_of(actor).map_or(0, |f| f.assistance) {
            0 => false,
            1 => self.bond(actor, friend) == ALLY,
            _ => self.cares_for(actor, friend),
        }
    }

    /// `actor`, aux prises avec `foe`, appelle à l'aide ceux qui l'entendent. Rend ceux qui arrivent.
    ///
    /// Qui tient aussi à l'adversaire ne s'en mêle pas. Ils n'en garderont pas rancune : c'est le combat
    /// d'un autre, et non un crime — ceux-là passent par [`Machine::judge`].
    pub fn call_for_help(&mut self, actor: u32, foe: u32, within_earshot: &[u32]) -> Vec<u32> {
        let coming: Vec<u32> = within_earshot
            .iter()
            .copied()
            .filter(|&who| who != actor && who != foe && self.can_act(who) && self.combat_target(who).is_none())
            .filter(|&who| self.helps(who, actor) && !self.cares_for(who, foe))
            .collect();
        for &who in &coming {
            self.start_combat(who, foe);
        }
        coming
    }

    /// Rend compte d'un crime devant ceux qui voyaient le joueur, le plus proche d'abord.
    pub fn judge(&mut self, crime: Crime, seen_by: &[u32]) {
        let player = self.player_form;
        let creature = |m: &Machine, who: u32| m.facts_of(who).is_none_or(|f| f.creature);
        let present: Vec<u32> = seen_by
            .iter()
            .copied()
            .filter(|&who| who != player && self.can_act(who))
            .collect();
        let (lenient, witnesses): (Vec<u32>, Vec<u32>) =
            present.iter().copied().partition(|who| self.law.record.lenient.contains(who));
        match crime {
            Crime::Theft { owner, goods } => {
                self.pay_for_theft(owner, goods.len() as i32);
                let victims: Vec<u32> = witnesses.into_iter().filter(|&who| self.speaks_for(who, owner)).collect();
                if victims.is_empty() {
                    let tolerant = lenient.into_iter().find(|&who| self.speaks_for(who, owner));
                    self.exclaim(tolerant, "StealNoCrime");
                    return;
                }
                let factions = match self.law.factions.contains_key(&owner) {
                    true => vec![(owner, 0)],
                    false => self.talk.factions_of_base(owner),
                };
                self.blame(&factions, INFAMY_MINOR);
                self.exclaim(victims.first().copied(), "Steal");
                for who in victims {
                    // Un second vol, ou un vol sous le nez de quelqu'un qui se bat déjà : plus de sursis.
                    if self.law.record.claims.contains_key(&who) || self.combat_target(who) == Some(player) {
                        self.turn_on_player(who);
                    } else if !self.wronged(who) {
                        let goods = goods.clone();
                        self.law.record.claims.insert(who, TakeBack { left: TAKE_BACK, goods });
                        println!("[Crime] {who:08X} réclame son bien.");
                    }
                }
            }
            Crime::BreakIn { owner } => {
                self.pay_for_theft(owner, 1);
                for who in witnesses.into_iter().filter(|&who| self.speaks_for(who, owner)).collect::<Vec<_>>() {
                    self.turn_on_player(who);
                }
            }
            Crime::Pickpocket { victim } => {
                self.pay_for_theft(self.base_of(victim), 1);
                self.exclaim(Some(victim), "Pickpocket");
                if self.law.record.lenient.contains(&victim) {
                    return;
                }
                self.blame(&self.ranks_of(victim), INFAMY_MINOR);
                self.turn_on_player(victim);
                self.rally(witnesses, victim, None);
            }
            Crime::Assault { victim } => {
                self.rally(witnesses, victim, None);
            }
            Crime::Killing { victim, murder, aware } => {
                let ranks = self.ranks_of(victim);
                let seen = aware || present.iter().any(|&who| !creature(self, who));
                if seen && !creature(self, victim) {
                    self.blame(&ranks, INFAMY_MAJOR);
                }
                if !murder {
                    return;
                }
                let outraged = self.rally(witnesses, victim, Some("Murder"));
                let days = self.now.days + if outraged { HUNTED_DAYS } else { SUSPECTED_DAYS };
                for (faction, rank) in ranks {
                    if rank < 0 || !self.law.factions.get(&faction).is_some_and(|f| f.tracks_crime) {
                        continue;
                    }
                    let until = self.law.record.enemies.entry(faction).or_insert(Some(days));
                    if let Some(end) = until {
                        *end = end.max(days);
                    }
                }
            }
            Crime::Alarm { faction } => {
                let members: Vec<u32> = witnesses.into_iter().filter(|&who| self.in_faction(who, faction)).collect();
                self.exclaim(members.first().copied(), "Assault");
                for who in members {
                    self.turn_on_player(who);
                }
            }
        }
    }

    /// Dresse contre le joueur ceux des témoins qui tiennent à la victime et ne refusent pas de
    /// prêter main-forte. Dit s'il y en a eu.
    fn rally(&mut self, witnesses: Vec<u32>, victim: u32, line: Option<&'static str>) -> bool {
        let friends: Vec<u32> = witnesses
            .into_iter()
            .filter(|&who| who != victim && self.cares_for(who, victim))
            .filter(|&who| line.is_some() || self.helps(who, victim))
            .collect();
        let fresh = friends.iter().copied().find(|&who| self.combat_target(who).is_none());
        if let Some(line) = line {
            self.exclaim(fresh, line);
        }
        for &who in &friends {
            self.turn_on_player(who);
        }
        !friends.is_empty()
    }

    /// Un témoin s'exclame, avec la réplique que le jeu a prévue pour lui.
    fn exclaim(&mut self, who: Option<u32>, topic: &'static str) {
        if let (Some(speaker), Some(&topic)) = (who, self.law.topics.get(topic)) {
            self.effects.push(Effect::Say { speaker, topic, target: self.player_form });
        }
    }

    /// Un combattant crie ce que le jeu lui fait dire à ce moment.
    pub fn cry(&mut self, who: u32, topic: &'static str) {
        self.exclaim(Some(who), topic);
    }

    fn blame(&mut self, factions: &[(u32, i8)], infamy: f32) {
        for reputation in self.communities(factions) {
            self.add_reputation(reputation, false, infamy);
        }
    }

    fn grudge_days(&self) -> f32 {
        self.settings.get("icooldowntimersetting").copied().unwrap_or(GRUDGE_DAYS)
    }

    /// Cet habitant en veut désormais au joueur, et l'attaque s'il le peut.
    pub(super) fn turn_on_player(&mut self, actor: u32) {
        self.law.record.claims.remove(&actor);
        self.law.record.grudges.insert(actor, self.now.days + self.grudge_days());
        self.start_combat(actor, self.player_form);
    }

    /// Il passe l'éponge : `StopCombat`, `StopCombatAlarmOnActor`.
    fn forgive(&mut self, actor: u32) {
        self.law.record.claims.remove(&actor);
        self.law.record.grudges.remove(&actor);
        if self.combat_target(actor) == Some(self.player_form) {
            self.stop_combat(actor);
        }
    }

    // --- Les réclamations ------------------------------------------------------------------------

    /// Ceux qui réclament leur bien au joueur, dans un ordre stable.
    pub fn claimants(&self) -> Vec<u32> {
        let mut claimants: Vec<u32> = self.law.record.claims.keys().copied().collect();
        claimants.sort_unstable();
        claimants
    }

    /// Le voleur a pris la fuite : la victime n'attend plus.
    pub fn lose_patience(&mut self, actor: u32) {
        if self.law.record.claims.contains_key(&actor) {
            self.exclaim(Some(actor), "Steal");
            self.turn_on_player(actor);
        }
    }

    /// Fait courir les sursis et oublier les vieux crimes.
    pub(super) fn tick_law(&mut self, dt: f32) {
        let days = self.now.days;
        self.law.record.enemies.retain(|_, until| until.is_none_or(|end| days < end));
        self.law.record.grudges.retain(|_, end| days < *end);
        for actor in self.claimants() {
            let kept = self.law.record.claims[&actor]
                .goods
                .iter()
                .any(|(item, before)| self.player.inventory.get(item).copied().unwrap_or(0) > *before);
            if !kept || !self.can_act(actor) {
                self.law.record.claims.remove(&actor);
                println!("[Crime] {actor:08X} ne réclame plus rien.");
                continue;
            }
            let Some(claim) = self.law.record.claims.get_mut(&actor) else { continue };
            claim.left -= dt;
            if claim.left <= 0.0 {
                self.lose_patience(actor);
            }
        }
    }

    /// Ceux qui voient le joueur en ce moment, relevés par le moteur.
    pub fn set_watchers(&mut self, watchers: HashSet<u32>) {
        self.law.watchers = watchers;
    }

    /// `watcher` voit `target` en ce moment.
    pub fn spots(&self, watcher: u32, target: u32) -> bool {
        self.detects(watcher, target)
    }

    /// Le joueur est accroupi : ce que lit `IsSneaking`.
    pub fn set_sneaking(&mut self, sneaking: bool) {
        self.law.sneaking = sneaking;
    }

    pub(super) fn is_sneaking(&self, who: u32) -> bool {
        self.law.sneaking && who == self.player_form
    }

    pub(super) fn detects(&self, watcher: u32, target: u32) -> bool {
        target == self.player_form && self.law.watchers.contains(&watcher)
    }

    // --- Les sauvegardes -------------------------------------------------------------------------

    /// Reprend les crimes d'une partie. Celles d'avant ce module rangeaient la renommée dans la
    /// colonne de l'infamie, et l'inverse : on les remet à l'endroit.
    pub(super) fn restore_law(&mut self, saved: Option<Record>) {
        if saved.is_none() {
            for entry in self.player.reputation.values_mut() {
                *entry = (entry.1, entry.0);
            }
        }
        self.law.record = saved.unwrap_or_default();
        self.law.watchers.clear();
    }

    // --- Les scripts -----------------------------------------------------------------------------

    /// La valeur d'une réputation : colonne 0 l'infamie, colonne 1 la renommée. Les scripts du jeu
    /// donnent 13 `AddReputation RepNVGoodsprings 1 …` à qui l'aide, et 0 à qui l'attaque.
    pub(super) fn reputation_value(&self, reputation: u32, axis: u32) -> f32 {
        let (fame, infamy) = self.player.reputation.get(&reputation).copied().unwrap_or_default();
        match axis {
            0 => infamy,
            1 => fame,
            _ => 0.0,
        }
    }

    pub(super) fn reputation_threshold(&self, reputation: u32, axis: u32) -> f32 {
        let (fame, infamy) = self.standing(reputation);
        threshold(fame, infamy, axis)
    }

    pub(super) fn call_law(&mut self, func: Func, on: u32, values: &[Value]) -> Value {
        let form = |i: usize| values.get(i).copied().unwrap_or(Value::ZERO).form();
        let num = |i: usize| values.get(i).copied().unwrap_or(Value::ZERO).number();
        let player = self.player_form;
        match func {
            Func::RewardKarma => self.change_karma(num(0) as i32),
            // `AddReputation <communauté> <colonne> <taille de 1 à 5>`.
            Func::AddReputation | Func::RemoveReputation => {
                let bump = (num(2) as usize).checked_sub(1).and_then(|i| BUMPS.get(i)).copied();
                if let (Some(by), axis @ (0 | 1)) = (bump, num(1) as u32) {
                    self.add_reputation(form(0), axis == 1, if func == Func::AddReputation { by } else { -by });
                }
            }
            Func::AddReputationExact => {
                if let axis @ (0 | 1) = num(1) as u32 {
                    self.add_reputation(form(0), axis == 1, num(2));
                }
            }
            Func::SetReputation => {
                if let axis @ (0 | 1) = num(1) as u32 {
                    self.write_reputation(form(0), axis == 1, num(2));
                }
            }
            Func::GetReputation => return Value::Number(self.reputation_value(form(0), num(1) as u32)),
            Func::GetReputationThreshold => {
                return Value::Number(self.reputation_threshold(form(0), num(1) as u32));
            }

            // Les deux drapeaux adoucissent la relation, dans un sens puis dans l'autre : neutre au
            // lieu d'ennemi, ami au lieu d'allié. `SetEnemy A B 1 1` fait donc la paix.
            Func::SetEnemy | Func::SetAlly => {
                let (a, b) = (form(0), form(1));
                let (plain, softened) = if func == Func::SetEnemy { (ENEMY, NEUTRAL) } else { (ALLY, FRIEND) };
                for (from, to, soft) in [(a, b, num(2)), (b, a, num(3))] {
                    let reaction = if soft != 0.0 { softened } else { plain };
                    self.law.record.relations.entry(from).or_default().insert(to, reaction);
                }
            }
            Func::AddToFaction => self.set_rank(on, form(0), Some(num(1) as i8)),
            Func::RemoveFromFaction => self.set_rank(on, form(0), None),
            Func::SetFactionRank => self.set_rank(on, form(0), Some(num(1) as i8)),
            Func::RemoveFromAllFactions => {
                self.law.record.exiles.insert(on);
                self.law.record.ranks.remove(&on);
            }
            Func::GetInFaction => return Value::of(self.in_faction(on, form(0))),
            Func::SetPCEnemyOfFaction => {
                match num(1) != 0.0 {
                    true => self.law.record.enemies.insert(form(0), None),
                    false => self.law.record.enemies.remove(&form(0)),
                };
            }
            Func::ClearFactionPlayerEnemyFlag => {
                self.law.record.enemies.remove(&form(0));
            }
            Func::GetPCEnemyOfFaction => return Value::of(self.law.record.enemies.contains_key(&form(0))),

            // Sans propriétaire nommé, c'est le joueur qui reçoit le bien.
            Func::SetOwnership => {
                let owner = values.first().map_or(player, |v| v.form());
                self.law.record.owners.insert(on, owner);
            }
            Func::SetCellOwnership => {
                let owner = values.get(1).map_or(player, |v| v.form());
                self.law.record.owners.insert(form(0), owner);
            }
            Func::ClearOwnership => {
                self.law.record.owners.insert(on, 0);
            }

            Func::IgnoreCrime => {
                match num(0) != 0.0 {
                    true => self.law.record.lenient.insert(on),
                    false => self.law.record.lenient.remove(&on),
                };
            }
            Func::SendAssaultAlarm if on != player && values.len() < 2 => {
                self.exclaim(Some(on), "Assault");
                self.turn_on_player(on);
            }
            Func::SendAssaultAlarm => self.effects.push(Effect::Crime(Crime::Alarm { faction: form(1) })),
            Func::SendTrespassAlarm if on != player => self.turn_on_player(on),
            Func::SendTrespassAlarm => {}
            // Sur le joueur, tout le monde renonce ; sur un habitant, lui et ceux qui le visent.
            Func::StopCombatAlarmOnActor => {
                let angry: Vec<u32> = match on == player {
                    true => {
                        self.law.record.enemies.retain(|_, until| until.is_none());
                        let record = &self.law.record;
                        record.grudges.keys().chain(record.claims.keys()).copied().collect()
                    }
                    false => vec![on],
                };
                for actor in angry {
                    self.forgive(actor);
                }
                for (actor, target) in self.fighters() {
                    if target == on || actor == on {
                        self.stop_combat(actor);
                    }
                }
            }
            Func::StopCombat => {
                self.forgive(on);
                self.stop_combat(on);
            }
            Func::IsSneaking => return Value::of(self.is_sneaking(on)),
            Func::GetDetected => return Value::of(self.detects(on, form(0))),
            _ => return self.unmet(func),
        }
        Value::ZERO
    }

    // --- La violence -----------------------------------------------------------------------------

    /// Frapper ou tuer cet habitant est-il un crime ? Non s'il attaquait le joueur de son propre
    /// chef. Oui s'il ne faisait que répondre à un crime : « riposter lorsque quelqu'un vous
    /// attaque à la suite d'un crime mineur » est une agression, dit l'aide du jeu.
    pub(super) fn is_innocent(&self, form: u32) -> bool {
        if self.facts_of(form).is_none_or(|f| f.creature) || self.hostile_to(form, self.player_form) {
            return false;
        }
        self.law.record.grudges.contains_key(&form)
            || self.wronged(form)
            || self.combat_target(form) != Some(self.player_form)
    }

    /// Le joueur frappe un innocent. La rancune se note tout de suite : sans elle, le deuxième plomb
    /// d'une même cartouche passerait déjà pour une riposte.
    pub(super) fn assault(&mut self, victim: u32) {
        let grudge = self.now.days + self.grudge_days();
        if !self.law.record.lenient.contains(&victim) && self.law.record.grudges.insert(victim, grudge).is_none() {
            self.exclaim(Some(victim), "Assault");
        }
        self.effects.push(Effect::Crime(Crime::Assault { victim }));
    }

    /// La victime a-t-elle vu venir le joueur ? Oui si elle se battait contre lui, ou le regardait.
    pub(super) fn saw_it_coming(&self, victim: u32) -> bool {
        self.combat_target(victim) == Some(self.player_form) || self.law.watchers.contains(&victim)
    }

    /// Le karma d'une mort. Il se juge sur la fiche de l'habitant lui-même et non sur celle de son
    /// patron : un condamné de Primm, neutre de son plein droit, ne rapporte rien. Une créature non
    /// plus, si malfaisante soit-elle.
    pub(super) fn judge_kill(&mut self, victim: u32) {
        let Some((creature, karma)) = self.facts_of(victim).map(|f| (f.creature, f.own_karma)) else { return };
        if creature {
            return;
        }
        let setting = |name: &str, default: f32| self.settings.get(name).copied().unwrap_or(default) as i32;
        let by = match alignment(karma) {
            2 => -100,
            1 => -50,
            -1 => setting("fkarmamodkillingevilactor", 100.0),
            -2 => setting("fkarmamodkillingveryevilactor", 2.0),
            _ => 0,
        };
        self.change_karma(by);
    }
}

#[cfg(test)]
mod tests {
    use super::super::Frame;
    use super::*;
    use crate::formats::esm::{Actor, ActorStats, Stores};
    use std::sync::Arc;

    const CHET: u32 = 0xA0;
    const TRUDY: u32 = 0xA1;
    const RAIDER: u32 = 0xA2;
    const TOWN: u32 = 0xF0;
    const GANG: u32 = 0xF1;
    const REPUTE: u32 = 0xE0;
    const CRATE: u32 = 0xC0;
    const BOTTLE: u32 = 0x50;

    /// Un village de deux habitants, qui poursuit le crime, et un pillard ennemi de personne.
    fn village() -> Machine {
        let mut esm = EsmContents::default();
        let resident = |faction: u32, karma: f32| Actor {
            stats: Some(ActorStats { base_health: 50, endurance: 1, level: 1, ..Default::default() }),
            factions: vec![(faction, 0)],
            aggression: 1,
            assistance: 2,
            karma,
            ..Default::default()
        };
        for (form, base, actor) in [
            (CHET, 0x10, resident(TOWN, 0.0)),
            (TRUDY, 0x11, resident(TOWN, 500.0)),
            (RAIDER, 0x12, resident(GANG, -500.0)),
        ] {
            esm.bases.insert(form, base);
            esm.actors.insert(base, actor);
        }
        esm.actors.insert(7, Actor { factions: vec![(0x0001_B2A4, 0)], ..Default::default() });
        esm.factions.insert(TOWN, Faction { evil: false, tracks_crime: true, reputation: REPUTE });
        esm.factions.insert(GANG, Faction { evil: true, tracks_crime: false, reputation: 0 });
        esm.reputations.insert(REPUTE, Reputation { name: "Village".into(), icon: String::new(), scale: 15.0 });
        esm.faction_reactions.insert((TOWN, TOWN), ALLY);
        esm.stores = Arc::new(Stores { owners: [(CRATE, TOWN)].into(), ..Default::default() });
        Machine::load(&esm)
    }

    /// Vole une bouteille dans la caisse, sous les yeux de ceux qu'on nomme.
    fn steal(m: &mut Machine, seen_by: &[u32]) {
        let owner = m.owner_of(CRATE).expect("la caisse est au village");
        m.give(BOTTLE, 1);
        m.report_theft(owner, &[(BOTTLE, 1)]);
        settle(m, seen_by);
    }

    /// Juge les crimes en attente, et ceux qui en découlent.
    fn settle(m: &mut Machine, seen_by: &[u32]) {
        for effect in m.drain_effects() {
            if let Effect::Crime(crime) = effect {
                m.judge(crime, seen_by);
            }
        }
    }

    fn wait(m: &mut Machine, seconds: f32) {
        m.tick(Frame { delta: seconds, ..Default::default() });
    }

    #[test]
    fn an_unseen_theft_only_costs_karma() {
        let mut m = village();
        steal(&mut m, &[]);
        assert_eq!(m.player().karma, -5);
        assert_eq!(m.standing(REPUTE), (0, 0));
        assert!(m.claimants().is_empty() && m.fighters().is_empty());
    }

    #[test]
    fn a_seen_thief_has_twenty_seconds_then_is_attacked() {
        let mut m = village();
        steal(&mut m, &[CHET, RAIDER]);
        assert_eq!(m.claimants(), vec![CHET], "un vol ne regarde pas les étrangers");
        assert_eq!(m.reputation_value(REPUTE, 0), 2.0);
        wait(&mut m, 19.0);
        assert!(m.fighters().is_empty());
        wait(&mut m, 2.0);
        assert_eq!(m.fighters(), vec![(CHET, m.player_form())]);
        assert!(m.hostile_to_player(CHET) && !m.hostile_to_player(TRUDY));
    }

    #[test]
    fn giving_the_goods_back_ends_the_matter() {
        let mut m = village();
        m.give(BOTTLE, 3);
        steal(&mut m, &[CHET]);
        m.give(BOTTLE, -1);
        wait(&mut m, 30.0);
        assert!(m.claimants().is_empty() && m.fighters().is_empty(), "il lui reste les siennes");
    }

    #[test]
    fn stealing_again_or_running_away_ends_the_delay() {
        let mut m = village();
        steal(&mut m, &[CHET]);
        steal(&mut m, &[CHET]);
        assert_eq!(m.fighters().len(), 1);
        let mut m = village();
        steal(&mut m, &[CHET]);
        m.lose_patience(CHET);
        assert_eq!(m.fighters().len(), 1);
    }

    #[test]
    fn a_grudge_lasts_three_days_and_survives_a_save() {
        let mut m = village();
        steal(&mut m, &[CHET]);
        m.lose_patience(CHET);
        let saved = serde_json::to_string(&m.snapshot()).unwrap();
        let mut m = village();
        m.restore(serde_json::from_str(&saved).unwrap());
        assert!(m.hostile_to_player(CHET));
        m.tick(Frame { days: 2.9, ..Default::default() });
        assert!(m.hostile_to_player(CHET));
        m.tick(Frame { days: 3.1, ..Default::default() });
        assert!(!m.hostile_to_player(CHET));
    }

    #[test]
    fn an_assault_raises_the_victims_friends() {
        let mut m = village();
        let player = m.player_form();
        m.strike(CHET, player, 0, 5.0);
        settle(&mut m, &[CHET, TRUDY, RAIDER]);
        assert_eq!(m.fighters(), vec![(CHET, player), (TRUDY, player)]);
        assert_eq!(m.player().karma, 0, "frapper ne coûte rien");
    }

    #[test]
    fn a_fighter_only_calls_those_who_would_help_him() {
        let mut m = village();
        // Trudy n'a rien vu, mais elle entend Chet ; le pillard n'est pas des leurs.
        assert_eq!(m.call_for_help(CHET, m.player_form, &[CHET, TRUDY, RAIDER]), [TRUDY]);
        assert_eq!(m.combat_target(TRUDY), Some(m.player_form));
        // Déjà au combat, elle n'est pas rappelée, et personne ne se dresse contre l'un des siens.
        assert!(m.call_for_help(CHET, m.player_form, &[TRUDY]).is_empty());
        m.stop_combat(TRUDY);
        assert!(m.call_for_help(RAIDER, CHET, &[TRUDY]).is_empty());
        // Le combat fini, elle n'en veut plus au joueur.
        assert!(!m.hostile_to_player(TRUDY));
    }

    #[test]
    fn a_seen_murder_turns_the_whole_town_for_a_while() {
        let mut m = village();
        m.slay(TRUDY);
        settle(&mut m, &[CHET]);
        assert_eq!(m.player().karma, -50, "Trudy était quelqu'un de bien");
        assert_eq!(m.standing(REPUTE), (0, 3), "trente d'infamie sur une échelle de quinze");
        assert_eq!(m.reputation_threshold(REPUTE, 2), 6.0);
        assert_eq!(m.combat_target(CHET), Some(m.player_form()));
        assert!(m.law.record.enemies.contains_key(&TOWN));
        m.tick(Frame { days: 0.01, ..Default::default() });
        assert!(m.law.record.enemies.is_empty(), "onze minutes de jeu");
    }

    #[test]
    fn an_unseen_murder_leaves_no_infamy() {
        let mut m = village();
        m.slay(TRUDY);
        settle(&mut m, &[]);
        assert_eq!((m.player().karma, m.standing(REPUTE)), (-50, (0, 0)));
    }

    #[test]
    fn killing_an_evil_man_is_a_good_deed() {
        let mut m = village();
        m.slay(RAIDER);
        assert_eq!(m.player().karma, 100);
        assert_eq!([-900., -500., 0., 500., 900.].map(alignment), [-2, -1, 0, 1, 2]);
        m.change_karma(5000);
        assert_eq!(m.player().karma, 1000);
    }

    /// Celui qui attaque de lui-même n'est pas une victime ; celui qui répond à un vol, si.
    #[test]
    fn self_defence_is_no_murder_unless_the_fight_is_over_a_crime() {
        let mut m = village();
        let player = m.player_form();
        m.start_combat(CHET, player);
        assert!(!m.is_innocent(CHET));
        m.turn_on_player(TRUDY);
        assert!(m.is_innocent(TRUDY));
    }

    #[test]
    fn scripts_change_factions_and_relations() {
        let mut m = village();
        let player = m.player_form();
        let (f, n) = (Value::Ref, Value::Number);
        assert!(!m.hostile_to_player(CHET));
        m.call_law(Func::SetEnemy, 0, &[f(TOWN), f(0x0001_B2A4)]);
        assert!(m.hostile_to_player(CHET));
        // Les deux drapeaux font la paix.
        m.call_law(Func::SetEnemy, 0, &[f(TOWN), f(0x0001_B2A4), n(1.0), n(1.0)]);
        assert!(!m.hostile_to_player(CHET));
        m.call_law(Func::SetPCEnemyOfFaction, 0, &[f(TOWN), n(1.0)]);
        assert!(m.hostile_to_player(CHET) && !m.hostile_to_player(RAIDER));
        // Une faction alliée du joueur l'emporte : c'est un déguisement.
        m.call_law(Func::SetAlly, 0, &[f(GANG), f(0x0001_B2A4)]);
        m.call_law(Func::AddToFaction, CHET, &[f(GANG), n(0.0)]);
        assert!(!m.hostile_to_player(CHET));
        m.call_law(Func::RemoveFromAllFactions, CHET, &[]);
        assert!(m.ranks_of(CHET).is_empty());
        m.call_law(Func::SetFactionRank, player, &[f(TOWN), n(1.0)]);
        assert_eq!(m.owner_of(CRATE), None, "le bien du village est aussi le sien");
        m.call_law(Func::SetFactionRank, player, &[f(TOWN), n(-1.0)]);
        assert_eq!((m.rank_in(player, TOWN), m.in_faction(player, TOWN)), (Some(-1), false));
        m.call_law(Func::SetOwnership, CRATE, &[]);
        assert_eq!(m.owner_of(CRATE), None);
    }

    #[test]
    fn a_lenient_witness_lets_it_go() {
        let mut m = village();
        m.call_law(Func::IgnoreCrime, CHET, &[Value::Number(1.0)]);
        steal(&mut m, &[CHET]);
        assert!(m.claimants().is_empty());
        assert_eq!(m.standing(REPUTE), (0, 0));
    }

    #[test]
    fn stopping_the_alarm_calms_everyone() {
        let mut m = village();
        steal(&mut m, &[CHET]);
        m.lose_patience(CHET);
        m.call_law(Func::StopCombatAlarmOnActor, m.player_form(), &[]);
        assert!(m.fighters().is_empty() && !m.hostile_to_player(CHET));
    }

    /// Les tailles 1 à 5 valent 1, 2, 4, 7 et 12 ; la colonne 1 est la renommée ; une seule colonne
    /// répond à la fois.
    #[test]
    fn reputation_counts_in_two_columns() {
        let mut m = village();
        let add = |m: &mut Machine, axis: f32, size: f32| {
            m.call_law(Func::AddReputation, 0, &[Value::Ref(REPUTE), Value::Number(axis), Value::Number(size)]);
        };
        assert_eq!([0, 1, 2].map(|axis| m.reputation_threshold(REPUTE, axis)), [1.0; 3], "un inconnu");
        add(&mut m, 1.0, 4.0);
        assert_eq!((m.reputation_value(REPUTE, 1), m.standing(REPUTE)), (7.0, (1, 0)));
        assert_eq!([0, 1, 2].map(|axis| m.reputation_threshold(REPUTE, axis)), [0.0, 4.0, 0.0]);
        add(&mut m, 1.0, 5.0);
        add(&mut m, 0.0, 3.0);
        add(&mut m, 2.0, 5.0);
        assert_eq!(m.standing(REPUTE), (3, 1), "plafonnée à quinze");
        m.call_law(Func::RemoveReputation, 0, &[Value::Ref(REPUTE), Value::Number(0.0), Value::Number(5.0)]);
        assert_eq!(m.reputation_value(REPUTE, 0), 0.0);
    }

    #[test]
    fn an_old_save_gets_its_columns_straightened() {
        let mut m = village();
        m.player.reputation.insert(REPUTE, (0.0, 12.0));
        let mut old = serde_json::to_value(m.snapshot()).unwrap();
        old.as_object_mut().unwrap().remove("law");
        let mut m = village();
        m.restore(serde_json::from_value(old).unwrap());
        assert_eq!(m.reputation_value(REPUTE, 1), 12.0);
    }

    /// Une tenue de la Légion : les siens nous croient des leurs, la RNC aussi, et les réputations
    /// attendent qu'on l'ôte.
    #[test]
    #[ignore = "nécessite FalloutNV.esm"]
    fn installed_a_uniform_fools_everyone_but_the_dogs() {
        let esm = crate::formats::esm::load(&crate::vfs::installed_data().join("FalloutNV.esm")).unwrap();
        let id = |name: &str| esm.forms_by_name[name];
        let mut m = Machine::load(&esm);
        let count = |m: &Machine, faction: &str| {
            let of: Vec<u32> = esm.actor_refs.iter().map(|r| r.form_id).filter(|&who| m.in_faction(who, id(faction))).collect();
            (of.iter().filter(|&&who| m.hostile_to_player(who)).count(), of.len())
        };
        let (ncr, legion) = ("armorncrfactionnv", "armorvcaesarslegionfaction");
        let (trooper_count, _) = count(&m, ncr);
        let (dress, repute) = (id("armornvclprime"), id("repnvcaesarslegion"));
        m.call_law(Func::AddReputation, 0, &[Value::Ref(repute), Value::Number(0.0), Value::Number(5.0)]);
        let before = [0, 1].map(|side| m.reputation_value(repute, side));
        let tick = |m: &mut Machine| {
            for _ in 0..90 {
                m.tick(Frame { delta: 1.0 / 30.0, ..Default::default() });
            }
            m.drain_effects();
        };
        m.give(dress, 1);
        assert!(m.wear(dress));
        tick(&mut m);
        assert_eq!(count(&m, legion).0, 0);
        assert!(count(&m, ncr).0 > 300);
        assert_eq!([0, 1].map(|side| m.reputation_value(repute, side)), [0.0; 2]);

        // Un renifleur de la Légion à deux mètres, un autre au loin.
        let sniffer = id("vcaesarslegionsnifferfaction");
        let dogs: Vec<u32> = esm.actor_refs.iter().map(|r| r.form_id).filter(|&who| m.in_faction(who, sniffer)).take(2).collect();
        let friendly = |m: &Machine| [0, 1].map(|dog| m.in_faction(dogs[dog], id(legion)));
        assert_eq!(friendly(&m), [true; 2]);
        m.follow(vec![(dogs[0], [140.0, 0.0, 0.0]), (dogs[1], [900.0, 0.0, 0.0])]);
        tick(&mut m);
        assert_eq!(friendly(&m), [false, true]);
        println!("[Test] renifleurs hostiles : {:?}", [0, 1].map(|dog| m.hostile_to_player(dogs[dog])));
        // Le joueur s'éloigne : au bout de cinq secondes, le chien oublie.
        m.follow(vec![(dogs[0], [900.0, 0.0, 0.0])]);
        tick(&mut m);
        tick(&mut m);
        tick(&mut m);
        assert_eq!(friendly(&m), [true; 2]);

        m.take_off(dress);
        tick(&mut m);
        assert_eq!(count(&m, ncr).0, trooper_count);
        assert_eq!([0, 1].map(|side| m.reputation_value(repute, side)), before);
    }

    /// Sur le vrai plugin : le saloon de Goodsprings, sa patronne et ses amis.
    #[test]
    #[ignore = "nécessite FalloutNV.esm"]
    fn installed_goodsprings_defends_its_own() {
        let esm = crate::formats::esm::load(&crate::vfs::installed_data().join("FalloutNV.esm")).unwrap();
        let id = |name: &str| esm.forms_by_name[name];
        let mut m = Machine::load(&esm);
        let placed = |base: u32| *esm.bases.iter().find(|&(_, &b)| b == base).unwrap().0;
        let (sunny, trudy, pete) =
            (placed(id("gssunnysmiles")), placed(id("gstrudy")), placed(id("gseasypete")));
        let repute = id("repnvgoodsprings");
        assert_eq!((esm.reputations.len(), esm.reputations[&repute].scale), (13, 15.0));
        assert_eq!(esm.factions[&id("goodspringsfaction")], Faction { evil: false, tracks_crime: true, reputation: repute });
        assert_eq!((m.karma_of(sunny), m.karma_of(trudy), m.karma_of(pete)), (900.0, 500.0, 0.0));
        assert!([sunny, trudy, pete].iter().all(|&who| !m.hostile_to_player(who)));
        for titles in [(0, 1), (2, 3), (3, 0)] {
            let (title, text) = standing_title(&esm, titles);
            assert!(!title.is_empty() && !text.is_empty());
        }
        assert_eq!(m.law.topics.len(), 14);
        // Le début du jeu fait entrer Trudy en scène ; elle naît désactivée.
        m.objects.get_mut(&trudy).expect("Trudy est posée").enabled = true;
        // Un bien de Trudy, volé sous ses yeux.
        let (&loot, _) = m.things.stores.owners.iter().find(|&(_, &owner)| owner == id("gstrudy")).unwrap();
        assert_eq!(m.owner_of(loot), Some(id("gstrudy")));
        m.give(0xF, 1);
        m.report_theft(id("gstrudy"), &[(0xF, 1)]);
        settle(&mut m, &[trudy, pete]);
        assert_eq!((m.claimants(), m.player().karma), (vec![trudy], -5));
        m.slay(pete);
        settle(&mut m, &[sunny]);
        assert_eq!(m.combat_target(sunny), Some(m.player_form()));
        assert_eq!(m.standing(repute), (0, 3));
        // Combien d'habitants attaquent le joueur à vue, sans qu'il ait rien fait.
        let fresh = Machine::load(&esm);
        let hostile = esm.actor_refs.iter().filter(|r| fresh.hostile_to_player(r.form_id)).count();
        println!("[Test] {hostile} hostiles sur {} posés.", esm.actor_refs.len());
        assert!((800..4000).contains(&hostile), "{hostile}");
    }
}
