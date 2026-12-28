//! La machine : ce qui fait tourner le code lié.
//!
//! Elle ne touche à rien. Elle lit un instantané du monde — l'heure, la position du joueur, le
//! temps écoulé — et rend une liste d'[`Effect`] que l'appelant applique. C'est ce qui permet de
//! l'éprouver sans fenêtre, sans GPU et sans plugin : un test monte trois scripts à la main et
//! vérifie ce qui en sort.
//!
//! **Ce qui tourne, et ce qui ne tourne pas.** La Mojave compte 1 160 références à bloc
//! `GameMode`, soit 87 089 lignes de source cumulées ; les faire toutes tourner à chaque image
//! serait à la fois inutile et faux. Le moteur d'origine ne fait vivre que les cellules chargées
//! autour du joueur, et c'est la règle reprise ici : au-delà de [`ACTIVE_RANGE`], une référence
//! dort. Les scripts de quête, eux, ne tournent pas à l'image mais à leur propre cadence — cinq
//! secondes par défaut, que `SetQuestDelay` règle.
//!
//! **Le garde-fou.** Un script qui boucle ne doit pas figer le jeu. Chaque image dispose d'un
//! plafond d'instructions ; passé ce plafond l'exécution s'arrête net et le dit une fois. Mieux
//! vaut un script en retard qu'une fenêtre morte.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::formats::esm::{self, EsmContents};

use super::func::Func;
use super::link::{Code, Linker, Owner, Report, Routine, Slot, Step};
use super::parse::{self, BinOp, Event, UnaryOp, VarKind};

mod addiction;
mod arms;
mod ask;
mod bag;
mod body;
mod combat;
mod cries;
mod crime;
mod flinch;
pub mod gambling;
mod image;
mod limbs;
mod lists;
mod maim;
mod party;
mod pockets;
mod pulse;
mod slumber;
mod calendar;
pub mod feats;
mod hardcore;
mod stagecraft;
mod renewal;
pub mod strays;
mod summon;
mod survival;
mod talk;
mod things;
mod wardrobe;
pub mod wear;
mod wreck;

pub use body::{ActiveEffect, Modifiers, Taken, point, xp_for};
pub use cries::Cry;
pub use pockets::Pocket;
pub use crime::{Crime, alignment, standing_in, standing_title};
pub use maim::Wounds;
pub use slumber::Limp;
pub use addiction::Addiction;
pub use survival::{Geiger, ailment, felt};
pub use wear::{mended, protection, vigour, worth};
pub use wardrobe::Change;
pub use talk::{Menu, Situation, Swing, actor_value_code};

/// Distance au joueur au-delà de laquelle une référence scriptée s'endort, en unités du jeu.
///
/// Deux cellules et demie, soit la grille que le moteur d'origine garde chargée autour du joueur.
/// Ce n'est donc pas une économie inventée pour la circonstance : c'est la portée qu'a toujours eue
/// un bloc `GameMode`, et un script écrit pour le jeu ne peut pas la remarquer.
pub const ACTIVE_RANGE: f32 = esm::CELL_SIZE * 2.5;

/// Cadence par défaut d'un script de quête, en secondes de jeu.
///
/// Le moteur d'origine appelle ça le « quest delay » et le fixe à cinq secondes ; `SetQuestDelay`
/// le change quête par quête, et 120 appels du plugin le font.
pub const QUEST_DELAY: f32 = 5.0;

/// Nombre maximal d'instructions exécutées par image, tous scripts confondus.
///
/// Choisi large — les 1 160 références actives du pire cas n'en consomment qu'une fraction — mais
/// fini : c'est la seule chose qui garantisse qu'un script fautif ralentisse le jeu au lieu de
/// l'arrêter.
pub const BUDGET: u32 = 200_000;

/// Une valeur du langage.
///
/// Deux types seulement, et c'est le langage qui le veut : tout est nombre, sauf les références,
/// qui sont des FormID. Les confondre dans un `f32` serait tentant — les FormID du jeu tiennent
/// sur 24 bits, exactement la mantisse d'un flottant — mais un seul plugin de plus déborderait,
/// et l'erreur serait silencieuse.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Value {
    Number(f32),
    Ref(u32),
}

impl Value {
    pub const ZERO: Value = Value::Number(0.0);

    pub fn number(self) -> f32 {
        match self {
            Value::Number(n) => n,
            // Une référence vaut « vrai » dès qu'elle existe : c'est ce que testent les
            // innombrables `if rTarget` du plugin.
            Value::Ref(0) => 0.0,
            Value::Ref(_) => 1.0,
        }
    }

    pub fn form(self) -> u32 {
        match self {
            Value::Ref(f) => f,
            Value::Number(_) => 0,
        }
    }

    fn truth(self) -> bool {
        self.number() != 0.0
    }

    fn of(condition: bool) -> Value {
        Value::Number(if condition { 1.0 } else { 0.0 })
    }
}

/// Ce que la machine demande au reste du moteur.
///
/// Elle ne le fait pas elle-même : elle n'a ni renderer, ni carte son, ni fenêtre. L'appelant
/// vide cette liste à chaque image et applique ce qu'il sait appliquer — le reste est ignoré,
/// visiblement, plutôt que silencieusement perdu.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// Un texte à afficher au joueur.
    Message(String),
    /// Le dernier effet passager d'un objet, par FormID, vient de cesser.
    WornOff(u32),
    /// Un gain définitif de S.P.E.C.I.A.L. ou de compétence, à reporter sur la fiche.
    Raised { code: u32, by: f32 },
    /// Le niveau que `SetLevel` impose au joueur.
    Level(u32),
    /// Une aptitude ou un trait que le joueur vient de perdre.
    PerkLost(u32),
    /// Tous les lieux du monde à révéler sur la carte.
    AllMarkers,
    /// Le karma du joueur vient de monter ou de baisser, de beaucoup ou de peu.
    Karma { gained: bool, major: bool },
    /// Sa renommée (`fame`) ou son infamie auprès d'une communauté a changé, et peut-être son titre.
    Reputation { form: u32, fame: bool, gained: bool, retitled: bool },
    /// Un crime dont le moteur doit chercher les témoins, pour [`Machine::judge`].
    Crime(Crime),
    /// Une référence à faire apparaître ou disparaître.
    Shown { form: u32, visible: bool },
    /// `AddTopic` : un sujet que le joueur pourra désormais aborder.
    Topic(u32),
    /// `ForceActiveQuest` : la quête que le joueur suit désormais.
    Follow(u32),
    /// Une référence à retirer définitivement de la scène.
    Removed(u32),
    /// La tenue ou l'arme de quelqu'un n'est plus la même.
    Restyled(u32),
    /// Ce qui luit sur quelqu'un change : voir [`Machine::auras_on`].
    Glow(u32),
    /// La manette vibre : la force de ses deux moteurs, et le temps en millisecondes.
    Rumble { low: u16, high: u16, ms: u32 },
    /// `SwapTexture` : une chose posée change d'image. Voir [`Machine::pictures_on`].
    Repainted(u32),
    /// `ForceWeather`, `ReleaseWeatherOverride` : voir [`Machine::forced_weather`].
    Weather,
    /// `AutoSave`, avant un passage dont on ne revient pas.
    Save,
    /// `ExitGame` : la partie est finie, retour au menu principal.
    Over,
    /// Une référence à déplacer devant une autre.
    Moved { form: u32, at: esm::Standing },
    /// `PlaceAtMe` d'une explosion, d'une mine ou d'une grenade.
    Blast { base: u32, at: esm::Standing },
    /// Tout ce que quelqu'un a posé et qui attend un détonateur saute.
    SetOff(u32),
    /// Une arme tire toute seule, depuis `by`. `target` à 0 : droit devant.
    Shot { by: u32, weapon: u32, target: u32, times: u32 },
    /// Un lieu à révéler sur la carte, où l'on peut aussitôt voyager si `open`.
    MapMarker { form: u32, open: bool },
    /// Un script a changé l'heure ou le jour : voici les jours écoulés.
    Clock(f32),
    /// `ShowSleepWaitMenu` : combien d'heures attendre, ou dormir dans ce lit.
    Rest { bed: u32, asleep: bool },
    /// `ShowRecipeMenu` : les recettes de cet endroit (`RCCT`).
    Bench(u32),
    /// `SetActorAlpha` : cette personne vient de disparaître, ou de reparaître.
    Veiled(u32),
    /// `PushActorAway` : `who` est projeté par ce qui se tient en `from`.
    Thrust { who: u32, from: [f32; 3], force: f32 },
    /// La radio du Pip-Boy se règle sur cette station, ou se tait.
    Tune(Option<u32>),
    /// Elle prend la fuite.
    Flee(u32),
    /// `ShowRepairMenu` : ce marchand remet en état ce que porte le joueur.
    Repairs(u32),
    /// `SetPCSleepHours` : tant d'heures ont passé pendant le fondu au noir.
    Slept(u32),
    /// Les commandes du joueur à rendre ou à retirer.
    PlayerControls(bool),
    /// Une quête vient de franchir une étape : de quoi mettre le journal à jour.
    StageReached { quest: u32, stage: u16 },
    /// `SayTo` : un personnage dit le sujet à quelqu'un, sans ouvrir de conversation.
    Say { speaker: u32, topic: u32, target: u32 },
    /// `StartConversation` : un personnage engage la conversation, menu de dialogue compris.
    Converse { speaker: u32, target: u32, topic: u32 },
    /// Un personnage doit réévaluer ses paquets d'IA (`EVP`, `ResetAI`).
    Reconsider(u32),
    /// Une boîte à boutons, dont la réponse reviendra par [`Machine::answer`].
    Ask { message: u32, owner: u32 },
    /// Un script reprend l'activation qu'il avait retenue : à ce que fait le moteur par défaut.
    Resume(u32),
    /// `OpenTeammateContainer` : le joueur échange avec ce personnage bien vivant.
    Trade(u32),
    /// Un écran de création du personnage.
    Open(Menu),
    /// `ShowBarterMenu` : ce marchand ouvre boutique, avec une remise ou une pénalité.
    Barter { merchant: u32, favour: i32 },
    /// `ShowBlackjackMenuParams` et ses pareilles : le joueur s'assied à cette table.
    Gamble(gambling::Table),
    /// Une porte s'ouvre ou se ferme, poussée par le joueur ou par un script.
    Swing { form: u32, open: bool },
    /// `PlayGroup` : jouer une séquence du modèle.
    Group { form: u32, group: String },
    /// `PlaySound`, et `PlaySound3D` quand `at` désigne la référence qui sonne.
    Sound { sound: u32, at: u32 },
    /// `PlayMusic` : un record `MUSC`.
    Music(u32),
    /// `PlayIdle` : quelqu'un joue un geste nommé.
    Gesture { who: u32, idle: u32 },
    /// `Look` : quelqu'un garde les yeux sur une référence, ou les rend à lui-même si `at` vaut 0.
    Gaze { who: u32, at: u32 },
    /// Le paquet que suit le corps du joueur, le temps d'une scène, ou 0 : il est rendu à lui-même.
    PlayerPackage(u32),
    /// Un script active une référence, et rien ne retient le moteur de faire sa part.
    Activated { form: u32, by: u32 },
}

/// Ce que la machine peut lire du monde à l'instant du tour.
#[derive(Debug, Clone, Copy)]
pub struct Frame {
    /// Secondes réelles écoulées depuis l'image précédente.
    pub delta: f32,
    /// Heure du jeu, de 0 à 24.
    pub hour: f32,
    /// Jours de jeu écoulés depuis le début de la partie.
    pub days: f32,
    /// Où se tient le joueur.
    pub player: [f32; 3],
    /// Dans quel lieu : 0 dehors, le FormID de la cellule quand il est entré quelque part.
    pub here: u32,
    /// Vers où le joueur regarde : un lacet du plugin, en radians.
    pub facing: f32,
}

impl Default for Frame {
    fn default() -> Self {
        Self { delta: 0.0, hour: 12.0, days: 0.0, player: [0.0; 3], here: 0, facing: 0.0 }
    }
}

/// L'état d'une quête, tel que les scripts le manipulent.
#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize)]
pub struct QuestState {
    pub running: bool,
    pub completed: bool,
    #[serde(default)]
    pub failed: bool,
    /// La plus haute étape franchie : une quête ne recule pas.
    pub stage: u16,
    /// Toutes les étapes franchies, car `GetStageDone` interroge n'importe laquelle.
    pub stages_done: HashSet<u16>,
    pub objectives_displayed: HashSet<i32>,
    pub objectives_completed: HashSet<i32>,
    /// Cadence du script de quête, en secondes de jeu.
    pub delay: f32,
    /// Temps restant avant le prochain tour.
    countdown: f32,
}

impl QuestState {
    /// Finie, bien ou mal. Elle peut tourner encore : 44 répliques de `VMS25` attendent qu'elle soit
    /// achevée, et une réplique ne se dit que si sa quête tourne.
    pub fn over(&self) -> bool {
        self.completed || self.failed
    }
}

/// Une entrée d'étape, prête à jouer.
#[derive(Debug)]
struct StageEntry {
    conditions: Vec<esm::dialogue::Condition>,
    completes: bool,
    fails: bool,
    steps: Vec<Step>,
}

/// Ce que le joueur accumule et que les scripts modifient.
#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize)]
pub struct PlayerState {
    pub xp: i32,
    pub karma: i32,
    /// Réputation par communauté (`REPU`) : (renommée, infamie), que le jeu compte séparément.
    pub reputation: HashMap<u32, (f32, f32)>,
    /// Ce que le joueur porte, par FormID d'objet.
    pub inventory: HashMap<u32, i32>,
    /// L'état des exemplaires abîmés, de 0 à 1, celui dont on se sert d'abord ; voir `exec::wear`.
    #[serde(default)]
    pub wear: HashMap<u32, Vec<f32>>,
    #[serde(default)]
    pub feats: feats::Feats,
    /// Les notes ramassées, dans l'ordre.
    pub notes: Vec<u32>,
    pub controls_disabled: bool,
    /// `SetInCharGen` : une scène se joue, sans jauges ni montée de niveau.
    #[serde(default)]
    pub staged: bool,
    /// Le personnage est une femme : `SexChange`, au réveil, le décide, puis le Reflectron.
    #[serde(default)]
    pub female: bool,
    /// Son ethnie (`RACE`), choisie au Reflectron, ou 0 : celle du record du joueur.
    #[serde(default)]
    pub race: u32,
    /// Les compétences marquées, par FormID d'`AVIF`.
    #[serde(default)]
    pub tags: Vec<u32>,
    /// Les répliques « une seule fois » déjà dites.
    #[serde(default)]
    pub said: HashSet<u32>,
    /// Les personnages qui ont déjà parlé au joueur (`GetTalkedToPC`).
    #[serde(default)]
    pub talked: HashSet<u32>,
    /// Les caractéristiques du joueur, par FormID d'`AVIF` : ce que lit `GetActorValue`.
    #[serde(default)]
    pub values: HashMap<u32, f32>,
    /// Le manque survit aux sauvegardes et aux changements de plafond.
    #[serde(default)]
    pub(crate) ap_spent: f32,
    /// Les aptitudes du joueur et leur rang, par FormID de `PERK` : ce que lit `HasPerk`. Les
    /// traits choisis chez Doc en font partie.
    #[serde(default)]
    pub perks: HashMap<u32, u8>,
    /// L'arme équipée, par FormID de `WEAP`, ou 0 : les mains nues.
    #[serde(default)]
    pub weapon: u32,
    /// L'arme est sortie, prête à tirer : ce que lit `IsWeaponOut`.
    #[serde(default)]
    pub weapon_out: bool,
    /// Les balles dans le chargeur de l'arme équipée. Elles ont quitté le sac en y entrant.
    #[serde(default)]
    pub clip: u32,
    /// La cartouche choisie pour l'arme équipée, ou 0 : celle que l'arme désigne d'elle-même. Les
    /// balles du chargeur sont de cette sorte. Une arme change, le choix tombe.
    #[serde(default)]
    pub ammo: u32,
    /// Les vêtements et armures portés, par FormID d'`ARMO`, le dernier enfilé d'abord.
    #[serde(default)]
    pub worn: Vec<u32>,
    /// Ce qui agit encore sur lui : drogues, nourriture, scripts d'effet.
    #[serde(default)]
    pub effects: Vec<ActiveEffect>,
    /// Les capacités permanentes (`SPEL`) qu'un script lui a données.
    #[serde(default)]
    pub spells: Vec<u32>,
    /// Le mode Hardcore ; voir `exec::hardcore`.
    #[serde(default)]
    pub hardcore: bool,
    /// Ce que ses capacités font à son entourage ; voir [`pulse`].
    #[serde(default)]
    pub pulses: Vec<pulse::Pulse>,
    /// Ses dépendances, par capacité de manque (`SPEL`).
    #[serde(default)]
    pub addictions: std::collections::BTreeMap<u32, Addiction>,
    /// Ce qui relève ou abaisse ses caractéristiques en ce moment : la source, le numéro de la
    /// caractéristique et de combien. Recalculé avec les effets, pour le Pip-Boy.
    #[serde(skip)]
    pub felt: Vec<(u32, u32, f32)>,
    /// En pour cent, tout compris.
    #[serde(skip)]
    pub radiation_resistance: f32,
    /// Points de S.P.E.C.I.A.L. et compétences à marquer promis par une aptitude, pas encore placés.
    #[serde(default)]
    pub owed_special: u32,
    #[serde(default)]
    pub owed_tags: u32,
}

/// L'état d'une référence posée, pour ce que les scripts en font.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct ObjectState {
    enabled: bool,
    deleted: bool,
}

/// Une référence scriptée posée dans le monde.
#[derive(Debug, Clone)]
struct Instance {
    form: u32,
    script: u32,
    position: [f32; 3],
    /// L'objet de base dont elle est une occurrence : ce que teste `GetIsID`.
    base: u32,
    /// La référence liée (`XLKR`) : ce que rend `GetLinkedRef`.
    linked: u32,
    /// Le lieu où elle se trouve : 0 pour le monde extérieur, le FormID de la cellule pour une
    /// pièce close.
    ///
    /// Ce n'est pas un raffinement : les 388 cellules closes du jeu partagent un repère et s'y
    /// chevauchent. Sans ce champ, se tenir au bon endroit de la Mojave réveillerait les scripts
    /// d'un saloon qu'on n'a jamais ouvert, et la distance seule ne saurait pas les en empêcher.
    here: u32,
    /// La référence est entrée en scène : son `OnLoad` a été tiré.
    awake: bool,
    /// Son volume de déclenchement et son lacet, si c'en est un.
    primitive: Option<(esm::Primitive, f32)>,
}

/// Ce qu'une activation a donné.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Activation {
    /// Aucun script n'a répondu : au moteur de faire ce qu'il ferait normalement.
    Default,
    /// Un script a répondu et n'a pas rappelé `Activate` : il prend la main, le moteur s'abstient.
    Handled,
    /// Un script a répondu puis a rappelé `Activate` : les deux se font.
    HandledThenDefault,
}

/// État mutable uniquement. Le code est relié au chargement du plugin.
#[derive(Default, Clone, serde::Serialize, serde::Deserialize)]
pub struct MachineSave {
    /// Les anciennes parties ne contiennent aucun acteur blessé.
    #[serde(default)]
    health: HashMap<u32, f32>,
    /// Membres blessés des habitants, par référence. Ceux du joueur sont dans ses valeurs.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    limbs: HashMap<u32, [f32; 7]>,
    /// Ce que le joueur a infligé à chacun, qui décide de l'expérience.
    #[serde(default)]
    dealt: HashMap<u32, f32>,
    /// Absent des parties d'avant les serrures et les coffres.
    #[serde(default)]
    things: things::Things,
    #[serde(default)]
    wardrobe: wardrobe::Wardrobe,
    /// Les crimes, les factions et les propriétés que la partie a changés.
    #[serde(default)]
    law: Option<crime::Record>,
    /// Ceux que les scripts ont changés de place.
    #[serde(default)]
    posts: HashMap<u32, esm::Standing>,
    /// Ce que les scripts ont versé dans les listes d'objets.
    #[serde(default)]
    lists: lists::Added,
    /// Les inconscients, ceux que la fatigue a mis à terre, et ce que les scripts gardent sur chacun.
    #[serde(default)]
    slumber: slumber::Slumber,
    /// Ce que l'histoire a décidé des gens et des choses, et ce qui attend dans les sacs.
    #[serde(default)]
    ledger: ask::Ledger,
    #[serde(default)]
    stagecraft: stagecraft::Stagecraft,
    /// Ce que le joueur a gagné dans chaque casino.
    #[serde(default)]
    winnings: gambling::Winnings,
    #[serde(default)]
    calendar: calendar::Calendar,
    /// L'état de ce que le joueur a déposé dans un coffre.
    #[serde(default)]
    stowed: HashMap<u32, HashMap<u32, Vec<f32>>>,
    #[serde(default)]
    wrecks: wreck::Wrecks,
    #[serde(default)]
    bag: bag::Bag,
    #[serde(default)]
    strays: strays::Strays,
    #[serde(default)]
    absences: renewal::Absences,
    pub player: PlayerState,
    pub quests: HashMap<u32, QuestState>,
    pub globals: HashMap<String, f32>,
    memory: HashMap<u32, Vec<Value>>,
    objects: HashMap<u32, ObjectState>,
    last_run: HashMap<u32, f32>,
    clock: f32,
    rng: u64,
    /// La partie date d'après la régie : les enfants y suivent déjà leur parent.
    #[serde(default)]
    staged: bool,
    /// Les effets d'image en cours : une partie enregistrée pendant un fondu le finit.
    #[serde(default)]
    visuals: Vec<image::Visual>,
}

/// La machine.
pub struct Machine {
    /// Ce qu'on a laissé tomber.
    strays: strays::Strays,
    /// Ce qui se refait en l'absence du joueur, et depuis quand il est absent.
    renewal: Arc<esm::renewal::Renewal>,
    absences: renewal::Absences,
    /// Les petits mondes à ciel ouvert, et le lieu de chaque habitant qui ne vit pas dans la Mojave.
    open_worlds: HashSet<u32>,
    dwellings: HashMap<u32, u32>,
    /// Qui se montre au départ, et qui suit qui.
    stage: Arc<esm::stage::Stage>,
    /// Ceux qu'un `PlaceAtMe` peut faire venir.
    summons: summon::Summons,
    /// Où le plugin pose les références que les scripts nomment, où les scripts les ont mises
    /// depuis, et où se tiennent à cet instant les habitants du lieu où est le joueur.
    places: Arc<HashMap<u32, esm::Standing>>,
    posts: HashMap<u32, esm::Standing>,
    residents: HashMap<u32, [f32; 3]>,
    /// Tous ceux qui sont dans le même lieu que le joueur.
    bystanders: Vec<u32>,
    combat: combat::Combat,
    slumber: slumber::Slumber,
    ledger: ask::Ledger,
    winnings: gambling::Winnings,
    houses: gambling::Houses,
    stagecraft: stagecraft::Stagecraft,
    calendar: calendar::Calendar,
    gear: wear::Gear,
    contest: feats::Contest,
    wrecks: wreck::Wrecks,
    wreck_kinds: Arc<HashMap<u32, esm::wreck::Wreck>>,
    wreck_sites: Arc<HashMap<u32, esm::wreck::Site>>,
    /// Le genre de chaque objet, au numéro du langage de script.
    item_kinds: HashMap<u32, u32>,
    bag: bag::Bag,
    /// Les régions que les scripts interrogent, et le genre de chaque paquet d'IA.
    territories: Arc<HashMap<u32, esm::vistas::Territory>>,
    package_kinds: HashMap<u32, u8>,
    law: crime::Law,
    body: body::Body,
    exposure: survival::Exposure,
    habits: addiction::Habits,
    things: things::Things,
    wardrobe: wardrobe::Wardrobe,
    image_effects: Arc<HashMap<u32, esm::image::ImageEffect>>,
    visuals: Vec<image::Visual>,
    /// Le code de chaque script, par FormID de script. Partagé par toutes ses instances.
    // Le chargement construit ces routines sur un autre fil. Après le
    // transfert, seuls les états de la machine changent, jamais le code lié.
    routines: HashMap<u32, Arc<Routine>>,
    /// Les entrées de chaque étape de quête, par (quête, étape).
    stage_results: HashMap<(u32, u16), Arc<Vec<StageEntry>>>,
    /// Les quêtes dont une étape peut se franchir plusieurs fois.
    repeating: HashSet<u32>,
    /// Les variables de chaque instance, par FormID de son porteur.
    memory: HashMap<u32, Vec<Value>>,
    /// Horloge du dernier tour de chaque script, par FormID de son porteur.
    ///
    /// À part des instances, car une quête n'en est pas une et a pourtant sa propre cadence :
    /// c'est de cette table que `GetSecondsPassed` tire sa réponse.
    last_run: HashMap<u32, f32>,
    /// Les références scriptées posées sur la carte.
    instances: Vec<Instance>,
    /// Où trouver une instance par son FormID.
    by_form: HashMap<u32, usize>,
    quests: HashMap<u32, QuestState>,
    /// Le script de chaque quête, quand elle en a un.
    quest_scripts: HashMap<u32, u32>,
    globals: Vec<f32>,
    global_names: Vec<String>,
    objects: HashMap<u32, ObjectState>,
    player: PlayerState,
    /// Les textes des `MESG`, pour que `ShowMessage` dise vraiment quelque chose.
    messages: HashMap<u32, String>,
    /// Les `GMST` numériques, pour `GetGameSetting`.
    settings: HashMap<String, f32>,
    /// Nom affichable de chaque objet, pour les messages faute de corps.
    names: HashMap<u32, String>,
    /// Le FormID du joueur, tel que le plugin le nomme.
    player_form: u32,
    /// De chaque arme : son type d'animation (pour `GetWeaponAnimType`), sa munition et la
    /// contenance de son chargeur.
    weapon_specs: HashMap<u32, (u8, u32, u32)>,
    /// Les emplacements que couvre chaque armure, et son seuil de dégâts.
    armor_specs: HashMap<u32, (u32, f32)>,
    /// Les armures assistées.
    powered: HashSet<u32>,

    effects: Vec<Effect>,
    /// Ce que le dialogue et l'IA demandent de savoir des personnages.
    talk: talk::Talk,
    /// Fonctions reconnues mais non tenues, déjà signalées : une fois suffit.
    announced: HashSet<Func>,
    /// Ce que le liage a trouvé, gardé pour pouvoir le dire.
    pub report: Report,
    /// Le journal des manques rencontrés à l'exécution, dans l'ordre de découverte.
    pub missing: Vec<String>,

    now: Frame,
    /// Horloge cumulée, en secondes de jeu.
    clock: f32,
    /// Compteur d'appels à `Activate`, qui sert à savoir si un script a relayé l'activation.
    activations: u32,
    /// Ce dont le bloc `OnActivate` tourne, ou 0.
    activating: u32,
    /// Plafond d'instructions par image, remis en jeu à chaque tour.
    ceiling: u32,
    budget: u32,
    /// Le plafond d'instructions a été atteint au moins une fois.
    pub starved: bool,
    rng: Rng,
}

impl Default for Machine {
    /// Une machine sans plugin : rien à faire tourner, et rien qui plante pour autant.
    ///
    /// C'est l'état du moteur avant qu'une zone soit chargée, et celui du mode démo qui n'en
    /// charge jamais.
    fn default() -> Machine {
        Machine::load(&EsmContents::default())
    }
}

/// Le bilan demandé à l'ouverture d'une zone. Il vit le temps d'annoncer
/// les résultats, sans garder les arbres ni relire toutes les sources.
#[derive(Default)]
pub(crate) struct Analysis {
    pub blocks: usize,
    pub statements: usize,
    pub disagreements: usize,
    pub failures: Vec<String>,
    pub fragments: usize,
    pub fragment_failures: Vec<String>,
    pub elapsed: std::time::Duration,
}

impl Analysis {
    fn script(&mut self, script: &esm::Script, program: &Result<parse::Program, parse::ParseError>) {
        match program {
            Ok(program) => {
                self.blocks += program.blocks.len();
                self.statements += program.blocks.iter().map(|b| b.body.len()).sum::<usize>();
                // Le compilateur d'origine a gardé les noms des variables. Une
                // différence peut signaler un source distinct du code livré.
                let read: HashSet<_> = program.variables.iter().map(|v| v.name.to_lowercase()).collect();
                let compiled: HashSet<_> = script.variables.iter().map(|v| v.to_lowercase()).collect();
                self.disagreements += usize::from(read != compiled);
            }
            Err(e) => self.failures.push(format!("{} ({e})", script.editor_id)),
        }
    }
}

impl Machine {
    /// Lie tous les scripts du plugin et place leurs instances.
    pub fn load(esm: &EsmContents) -> Machine {
        Self::build(esm, None)
    }

    pub(crate) fn load_with_analysis(esm: &EsmContents) -> (Machine, Analysis) {
        let mut analysis = Analysis::default();
        let machine = Self::build(esm, Some(&mut analysis));
        (machine, analysis)
    }

    fn build(esm: &EsmContents, mut analysis: Option<&mut Analysis>) -> Machine {
        let mut linker = Linker::new(esm);
        let mut routines = HashMap::new();
        let mut stage_results = HashMap::new();

        for (&form, script) in &esm.scripts {
            let started = std::time::Instant::now();
            let result = parse::parse_script(&script.source);
            if let Some(read) = analysis.as_deref_mut() {
                read.script(script, &result);
                read.elapsed += started.elapsed();
            }
            let Ok(program) = result else { continue };
            linker.asker = form;
            routines.insert(form, Arc::new(linker.link(&program)));
        }

        // Le code des étapes s'exécute dans le contexte de la quête : il voit les variables du
        // script de celle-ci, et c'est ainsi que le plugin s'en sert.
        for (&quest_form, quest) in &esm.quests {
            linker.asker = quest_form;
            let variables = esm
                .object_scripts
                .get(&quest_form)
                .and_then(|s| esm.scripts.get(s))
                .map(|s| {
                    s.variables
                        .iter()
                        .map(|name| parse::Variable { name: name.clone(), kind: VarKind::Integer })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            for stage in &quest.stages {
                let entries = stage.entries.iter().map(|entry| {
                    let started = std::time::Instant::now();
                    let result = parse::parse_fragment(&entry.result);
                    if let Some(read) = analysis.as_deref_mut().filter(|_| !entry.result.trim().is_empty()) {
                        read.fragments += 1;
                        if let Err(e) = &result {
                            read.fragment_failures.push(format!("{} étape {} ({e})", quest.editor_id, stage.index));
                        }
                        read.elapsed += started.elapsed();
                    }
                    StageEntry {
                        conditions: entry.conditions.clone(),
                        completes: entry.completes,
                        fails: entry.fails,
                        steps: result.map(|body| linker.link_fragment(&body, &variables)).unwrap_or_default(),
                    }
                });
                stage_results.insert((quest_form, stage.index), Arc::new(entries.collect()));
            }
        }

        // Les répliques avant les globales : elles en citent, qui doivent recevoir leur rang.
        let info_scripts = talk::link_infos(&mut linker, esm);
        let terminal_scripts = talk::link_terminals(&mut linker, esm);
        let (global_names, globals) = linker.globals().into_iter().unzip();
        let report = linker.report.clone();
        // Les objets que leur script fait vivre dans le sac.
        let lives = |script: &u32| {
            routines.get(script).is_some_and(|r: &Arc<Routine>| r.handler(&Event::GameMode).is_some())
        };
        let living = esm.object_scripts.iter().filter(|(_, script)| lives(script)).map(|(&item, _)| item).collect();

        let mut machine = Machine {
            open_worlds: esm.interiors.iter().filter(|(_, c)| c.open).map(|(&form, _)| form).collect(),
            dwellings: esm
                .interiors
                .iter()
                .flat_map(|(&place, c)| c.actors.iter().map(move |r| (r.form_id, place)))
                .chain(esm.actor_refs.iter().map(|r| (r.form_id, 0)))
                .collect(),
            stage: esm.stage.clone(),
            summons: summon::Summons::new(esm),
            places: esm.places.clone(),
            posts: HashMap::new(),
            residents: HashMap::new(),
            bystanders: Vec::new(),
            combat: combat::Combat::new(esm),
            slumber: Default::default(),
            ledger: Default::default(),
            winnings: Default::default(),
            houses: gambling::Houses::new(esm),
            stagecraft: Default::default(),
            calendar: Default::default(),
            gear: wear::Gear::new(esm),
            contest: feats::Contest::new(esm),
            wrecks: Default::default(),
            wreck_kinds: esm.wrecks.clone(),
            wreck_sites: esm.wreck_sites.clone(),
            item_kinds: Self::kinds_of(esm),
            bag: bag::Bag::new(living),
            strays: Default::default(),
            renewal: esm.renewal.clone(),
            absences: Default::default(),
            territories: esm.territories.clone(),
            package_kinds: esm.packages.iter().map(|(&form, p)| (form, p.kind)).collect(),
            law: crime::Law::new(esm),
            body: body::Body::new(esm),
            exposure: survival::Exposure::new(esm),
            habits: addiction::Habits::new(esm),
            things: things::Things::new(&esm.stores),
            wardrobe: Default::default(),
            image_effects: esm.image_effects.clone(),
            visuals: Vec::new(),
            routines,
            stage_results,
            repeating: esm.quests.iter().filter(|(_, q)| q.repeats).map(|(&form, _)| form).collect(),
            memory: HashMap::new(),
            last_run: HashMap::new(),
            instances: Vec::new(),
            by_form: HashMap::new(),
            quests: HashMap::new(),
            quest_scripts: HashMap::new(),
            globals,
            global_names,
            objects: HashMap::new(),
            player: PlayerState::default(),
            messages: esm.messages.clone(),
            settings: esm.settings.clone(),
            names: esm.names.clone(),
            player_form: esm.forms_by_name.get("playerref").copied().unwrap_or(super::link::PLAYER),
            powered: esm.armors.iter().filter(|(_, a)| a.powered).map(|(&form, _)| form).collect(),
            armor_specs: esm.armors.iter().map(|(&form, a)| (form, (a.slots, a.threshold))).collect(),
            weapon_specs: esm.weapons.iter().map(|(&form, w)| (form, (w.anim_type, w.ammo, w.clip))).collect(),
            effects: Vec::new(),
            talk: talk::Talk::default(),
            announced: HashSet::new(),
            report,
            missing: Vec::new(),
            now: Frame::default(),
            clock: 0.0,
            activations: 0,
            activating: 0,
            ceiling: BUDGET,
            budget: BUDGET,
            starved: false,
            rng: Rng::new(0x5EED_1234_ABCD_0001),
        };

        machine.talk = talk::Talk::load(esm, &machine.routines, &machine.global_names, machine.player_form);
        machine.talk.info_scripts = info_scripts;
        machine.talk.terminal_scripts = terminal_scripts;
        // Enable doit aussi atteindre une créature sans script, avant même que sa
        // cellule ait été montée. Les acteurs actifs sont traités à la demande.
        for &form in &esm.disabled_actors {
            machine.register_object(form, false);
        }
        // Un script de quête peut allumer une station dont le studio n'a jamais été visité.
        for station in &esm.stations {
            machine.register_object(station.form, !station.disabled);
        }

        for (&form, quest) in &esm.quests {
            machine.quests.insert(
                form,
                QuestState {
                    running: quest.start_enabled,
                    delay: if quest.delay > 0.0 { quest.delay } else { QUEST_DELAY },
                    ..Default::default()
                },
            );
            if let Some(&script) = esm.object_scripts.get(&form) {
                machine.quest_scripts.insert(form, script);
            }
        }

        machine
    }

    /// Déclare une référence scriptée posée dans le monde.
    ///
    /// Prend la référence entière plutôt que sa seule position : `GetIsID`, `GetLinkedRef` et
    /// `IsInInterior` répondent tous à partir de champs qu'elle porte déjà, et les redemander
    /// plus tard obligerait la machine à garder un lien vers le plugin.
    pub fn place(&mut self, reference: &esm::Reference, script: u32) {
        if !self.routines.contains_key(&script) {
            return;
        }
        self.by_form.insert(reference.form_id, self.instances.len());
        let post = self.posts.get(&reference.form_id).copied();
        self.instances.push(Instance {
            form: reference.form_id,
            script,
            position: post.map_or(reference.position, |at| at.position),
            base: reference.base_id,
            linked: reference.linked,
            here: match reference.worldspace {
                _ if post.is_some() => post.map_or(0, |at| at.place),
                0 => reference.cell_form,
                world if self.open_worlds.contains(&world) => world,
                _ => 0,
            },
            awake: false,
            primitive: reference.primitive.map(|p| (p, reference.rotation[2])),
        });
        self.register_object(reference.form_id, !reference.initially_disabled);
    }

    /// Une référence sans script peut recevoir Enable et Disable. Le chargement
    /// tardif de sa cellule ne doit pas annuler une décision de la quête.
    pub fn register_object(&mut self, form: u32, enabled: bool) {
        self.objects.entry(form).or_insert(ObjectState { enabled, deleted: false });
    }

    // Un acteur sans script ne passe pas par place. Ne créer son état qu'au
    // premier changement de visibilité, même s'il est loin de la cellule active.
    fn object_or_actor(&mut self, form: u32) -> Option<&mut ObjectState> {
        if form != self.player_form && self.facts_of(form).is_some() {
            let enabled = !self.stage.is_dormant(form);
            return Some(self.objects.entry(form).or_insert(ObjectState { enabled, deleted: false }));
        }
        if self.stage.is_movable(form) {
            self.register_object(form, !self.stage.is_dormant(form));
        }
        self.objects.get_mut(&form)
    }

    /// Une partie d'avant la régie a laissé des enfants allumés sous un parent éteint, et l'inverse.
    /// Chacun reprend l'état que son parent lui donne.
    fn reconcile(&mut self) {
        let stage = self.stage.clone();
        // De proche en proche : aucun fil du jeu n'a plus de trois maillons.
        for _ in 0..4 {
            for (parent, form, opposite) in stage.ties() {
                let lit = self.is_enabled(parent);
                let enabled = match lit == !stage.is_dormant(parent) {
                    true => !stage.is_dormant(form),
                    false => lit != opposite,
                };
                if self.is_enabled(form) != enabled {
                    self.objects.entry(form).or_insert(ObjectState { enabled, deleted: false }).enabled = enabled;
                }
            }
        }
    }

    /// La référence est-elle allumée ? Tant qu'aucun script n'y a touché, c'est le plugin qui le dit.
    pub(super) fn is_enabled(&self, form: u32) -> bool {
        self.objects.get(&form).map_or(!self.stage.is_dormant(form), |o| o.enabled)
    }

    pub fn snapshot(&self) -> MachineSave {
        MachineSave {
            health: self.combat.health.clone(),
            limbs: self.combat.limbs.clone(),
            dealt: self.combat.dealt.clone(),
            law: Some(self.law.record.clone()),
            things: self.things.clone(),
            wardrobe: self.wardrobe.clone(),
            posts: self.posts.clone(),
            lists: self.talk.form_lists.added.clone(),
            slumber: self.slumber.clone(),
            ledger: self.ledger.clone(),
            stagecraft: self.stagecraft.clone(),
            calendar: self.calendar.clone(),
            winnings: self.winnings.clone(),
            stowed: self.gear.stowed.clone(),
            wrecks: self.wrecks.clone(),
            bag: self.bag.clone(),
            strays: self.strays.clone(),
            absences: self.absences.clone(),
            player: self.player.clone(), quests: self.quests.clone(),
            // L'ordre des rangs dépend de l'itération des HashMap au liage.
            globals: self.global_names.iter().cloned().zip(self.globals.iter().copied()).collect(),
            memory: self.memory.clone(), objects: self.objects.clone(),
            last_run: self.last_run.clone(), clock: self.clock, rng: self.rng.0,
            staged: true,
            visuals: self.visuals.clone(),
        }
    }

    /// Le même retour en arrière, mais sur une machine qui a déjà vécu : rien de ce qu'elle a commencé depuis ne reste.
    #[cfg(test)]
    pub(crate) fn rewind(&mut self, saved: MachineSave) {
        self.quests.clear();
        self.combat.forget_fights();
        self.objects = saved.objects.clone();
        self.posts = saved.posts.clone();
        self.restore(saved);
    }

    pub fn restore(&mut self, saved: MachineSave) {
        self.combat.health = saved.health;
        self.combat.limbs = saved.limbs;
        self.combat.dealt = saved.dealt;
        self.slumber = saved.slumber;
        self.ledger = saved.ledger;
        self.stagecraft = saved.stagecraft;
        self.calendar = saved.calendar;
        self.winnings = saved.winnings;
        self.gear.stowed = saved.stowed;
        self.wrecks = saved.wrecks;
        self.bag.restore(saved.bag);
        self.strays = saved.strays;
        self.absences = saved.absences;
        self.things.restore(saved.things);
        self.wardrobe = saved.wardrobe;
        self.player = saved.player;
        self.restore_law(saved.law);
        self.talk.form_lists.added = saved.lists;
        for (form, at) in saved.posts {
            self.post(form, at);
        }
        self.quests.extend(saved.quests);
        for (name, value) in self.global_names.iter().zip(&mut self.globals) {
            if let Some(v) = saved.globals.get(name) {
                *value = *v;
            }
        }
        self.memory = saved.memory;
        self.objects.extend(saved.objects);
        if !saved.staged {
            self.reconcile();
        }
        self.last_run = saved.last_run;
        self.clock = saved.clock;
        if saved.rng != 0 { self.rng.0 = saved.rng; }
        self.visuals = saved.visuals;
        self.effects.clear();
        self.exposure.forget();
        self.refresh_body();
        self.wake_strays();
    }

    pub fn instance_count(&self) -> usize {
        self.instances.len()
    }

    pub fn routine_count(&self) -> usize {
        self.routines.len()
    }

    pub fn quests(&self) -> &HashMap<u32, QuestState> {
        &self.quests
    }

    /// L'horloge de jeu cumulée, en secondes.
    pub fn clock(&self) -> f32 {
        self.clock
    }

    pub fn player(&self) -> &PlayerState {
        &self.player
    }

    /// Met des objets dans le sac du joueur, ou en retire si `count` est négatif.
    ///
    /// C'est le même compte que celui qu'`AddItem` et `GetItemCount` manipulent : un objet donné
    /// par la console ou ramassé par terre est vu des scripts exactement comme s'ils l'avaient
    /// donné eux-mêmes. Une ligne qui tombe à zéro disparaît, au lieu de rester affichée vide.
    pub fn give(&mut self, item: u32, count: i32) {
        self.move_in_bag(item, count);
    }

    /// Le même. Rend l'état de ce qui est parti, pour ce qui s'use.
    fn move_in_bag(&mut self, item: u32, count: i32) -> Vec<f32> {
        let gone = self.part_with(item, -count);
        if count > 0 {
            self.gathered(item, count);
        }
        let held = self.player.inventory.entry(item).or_insert(0);
        *held = (*held + count).max(0);
        let left = *held;
        self.note_item(bag::Fate::Added, item, self.player_form, count);
        if left == 0 {
            self.player.inventory.remove(&item);
            // Ce qui n'est plus dans le sac ne se porte plus.
            self.take_off(item);
            if self.player.weapon == item {
                self.equip_weapon(0);
            }
        }
        gone
    }

    /// Une note rejoint celles du joueur, une seule fois.
    pub fn learn_note(&mut self, note: u32) {
        if note != 0 && !self.player.notes.contains(&note) {
            self.player.notes.push(note);
        }
    }

    /// Le joueur possède-t-il cet objet, ou cette note ?
    pub fn has(&self, item: u32) -> bool {
        item != 0 && (self.player.inventory.contains_key(&item) || self.player.notes.contains(&item))
    }

    /// Le joueur ramasse une référence posée : ses exemplaires entrent dans le sac — dans les
    /// notes, pour une note — et elle cesse d'exister dans le monde.
    ///
    /// Elle est marquée supprimée et non désactivée : un `Enable` de script ne doit pas pouvoir
    /// faire réapparaître sur l'étagère la bouteille qu'on a dans la poche.
    pub fn pick_up(&mut self, form: u32, item: u32, count: i32, note: bool) {
        if self.take_back(form) {
            return;
        }
        match note {
            true => self.learn_note(item),
            false => {
                self.carry_memory(form, item);
                self.give(item, count.max(1));
                let state = self.gear.made.lying(form, item);
                self.receive(item, count.max(1), |_| state);
            }
        }
        if let Some(state) = self.object_or_actor(form) {
            state.deleted = true;
        }
    }

    /// `Enable` et `Disable` : la référence entre en scène ou en sort, et celles qui la suivent avec
    /// elle.
    pub fn show(&mut self, form: u32, visible: bool) {
        let stage = self.stage.clone();
        let mut pending = std::collections::VecDeque::from([(form, visible)]);
        let mut seen = HashSet::from([form]);
        while let Some((form, visible)) = pending.pop_front() {
            if let Some(state) = self.object_or_actor(form)
                && state.enabled != visible
            {
                state.enabled = visible;
                self.effects.push(Effect::Shown { form, visible });
            }
            let followers = stage.followers(form).iter().filter(|(follower, _)| seen.insert(*follower));
            pending.extend(followers.map(|&(follower, opposite)| (follower, visible != opposite)));
        }
    }

    /// Où se trouve une référence : 0 dans la Mojave, sinon le FormID de sa pièce ou de son monde.
    fn place_of(&self, form: u32) -> Option<u32> {
        if form == self.player_form {
            return Some(self.now.here);
        }
        self.posts
            .get(&form)
            .map(|at| at.place)
            .or_else(|| self.instance(form).map(|i| i.here))
            .or_else(|| self.dwellings.get(&form).copied())
            .or_else(|| self.places.get(&form).map(|at| at.place))
            .or_else(|| self.stray(form).map(|stray| stray.place))
    }

    /// Cet habitant est-il en ce moment dans ce lieu ? Un script a pu l'envoyer ailleurs, ou l'y
    /// faire venir.
    pub fn is_at(&self, form: u32, place: u32) -> bool {
        self.place_of(form).is_none_or(|at| at == place)
    }

    /// La distance entre deux références, ou `None` si la place de l'une est inconnue. Deux lieux
    /// ont chacun leur repère : rien n'y est proche de l'autre.
    fn distance_to(&self, from: u32, to: u32) -> Option<f32> {
        if !self.place_of(to).is_none_or(|place| self.is_at(from, place)) {
            return Some(1.0e9);
        }
        Some(distance(self.where_is(from)?, self.where_is(to)?))
    }

    /// Note où en sont les habitants du lieu où est le joueur : les scripts mesurent leur distance.
    pub fn follow(&mut self, residents: Vec<(u32, [f32; 3])>) {
        self.residents.clear();
        self.bystanders.clear();
        self.bystanders.extend(residents.iter().map(|&(form, _)| form));
        for (form, position) in residents {
            match self.by_form.get(&form) {
                Some(&index) => self.instances[index].position = position,
                None => _ = self.residents.insert(form, position),
            }
        }
    }

    /// Ceux que les scripts ont changés de place.
    pub fn posts(&self) -> &HashMap<u32, esm::Standing> {
        &self.posts
    }

    /// Dit où se tient désormais cette référence.
    pub fn post(&mut self, form: u32, at: esm::Standing) {
        self.posts.insert(form, at);
        self.residents.remove(&form);
        if let Some(&index) = self.by_form.get(&form) {
            let instance = &mut self.instances[index];
            (instance.here, instance.position, instance.awake) = (at.place, at.position, false);
        }
    }

    /// Où se tient une référence, avec son lieu et son cap.
    pub fn whereabouts(&self, form: u32) -> Option<esm::Standing> {
        let position = self.where_is(form)?;
        let yaw = [self.posts.get(&form), self.places.get(&form)].into_iter().flatten().next().map_or(0.0, |at| at.yaw);
        Some(esm::Standing { place: self.place_of(form)?, position, yaw })
    }

    /// Freeside et le Strip sont des lieux à part, mais on y est dehors.
    fn is_indoors(&self, form: u32) -> bool {
        self.place_of(form).is_some_and(|place| place != 0 && !self.open_worlds.contains(&place))
    }

    /// `GetInWorldspace` : le monde où l'on est. Sous un toit, on n'est dans aucun.
    fn is_in_world(&self, form: u32, world: u32) -> bool {
        match self.place_of(form) {
            Some(0) => !self.open_worlds.contains(&world),
            place => place == Some(world),
        }
    }

    /// La valeur d'une variable d'instance, par son rang.
    ///
    /// Surface d'inspection : c'est par elle que les tests constatent qu'un script a réellement
    /// tourné, faute de quoi ils ne vérifieraient que l'absence de panique.
    #[allow(dead_code)]
    pub fn variable(&self, form: u32, slot: u16) -> Value {
        self.memory
            .get(&form)
            .and_then(|cells| cells.get(slot as usize))
            .copied()
            .unwrap_or(Value::ZERO)
    }

    /// Abaisse le plafond d'instructions par image.
    ///
    /// Sert à éprouver le garde-fou sans écrire un script réellement infini, et à le resserrer si
    /// une machine modeste peinait.
    #[allow(dead_code)]
    pub fn cap_budget(&mut self, ceiling: u32) {
        self.ceiling = ceiling.max(1);
    }

    /// Les effets accumulés depuis le dernier appel, à appliquer puis oublier.
    pub fn drain_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    /// Un tour de jeu : les objets proches, puis les quêtes qui sont à l'heure.
    ///
    /// Rend le nombre d'instances qui ont réellement tourné, pour pouvoir le mesurer plutôt que
    /// l'espérer.
    pub fn tick(&mut self, frame: Frame) -> usize {
        self.now = frame;
        self.tick_calendar();
        let frame = self.now;
        self.clock += frame.delta;
        self.budget = self.ceiling;
        self.tick_body(frame.delta);
        self.tick_wrecks(frame.delta);
        self.tick_law(frame.delta);
        self.slumber.rest(frame.delta);
        self.hand_out();
        self.tick_bag();
        self.tick_renewal();

        let mut ran = 0;
        for index in 0..self.instances.len() {
            let instance = &self.instances[index];
            let form = instance.form;
            // Le bon lieu d'abord, la distance ensuite : une pièce close et la Mojave peuvent
            // occuper les mêmes coordonnées, et le second test seul y confondrait les deux.
            let near = instance.here == frame.here
                && distance(instance.position, frame.player) <= ACTIVE_RANGE;
            let alive = self.objects.get(&form).is_some_and(|o| o.enabled && !o.deleted);

            if !near || !alive {
                self.instances[index].awake = false;
                continue;
            }
            // La référence vient d'entrer en scène.
            if !self.instances[index].awake {
                self.instances[index].awake = true;
                self.last_run.insert(form, self.clock);
                self.fire(form, &Event::OnLoad, 0);
            }
            if self.run_event(form, &Event::GameMode) {
                ran += 1;
            }
        }

        // Les quêtes ne tournent pas à l'image : chacune a sa cadence, cinq secondes par défaut.
        // C'est ce qui fait qu'un jeu peut porter 436 quêtes sans que le temps d'image s'en
        // ressente — au plus une poignée d'entre elles sont à l'heure au même tour.
        for quest in self.quests.keys().copied().collect::<Vec<_>>() {
            let Some(state) = self.quests.get_mut(&quest) else { continue };
            if !state.running {
                continue;
            }
            state.countdown -= frame.delta;
            if state.countdown > 0.0 {
                continue;
            }
            state.countdown = state.delay;
            if self.run_event(quest, &Event::GameMode) {
                ran += 1;
            }
        }
        ran
    }

    /// Consulter la routine liée sans exécuter le script sous le réticule.
    pub fn has_activation_handler(&self, form: u32) -> bool {
        self.script_of(form)
            .and_then(|id| self.routines.get(&id))
            .is_some_and(|r| r.handler(&Event::OnActivate).is_some())
    }

    /// Le joueur active une référence.
    pub fn activate(&mut self, form: u32, by: u32) -> Activation {
        let before = self.activations;
        let outer = std::mem::replace(&mut self.activating, form);
        let answered = self.fire(form, &Event::OnActivate, by);
        self.activating = outer;
        if !answered {
            return Activation::Default;
        }
        match self.activations > before {
            true => Activation::HandledThenDefault,
            false => Activation::Handled,
        }
    }

    /// Tire un événement sur une référence, et dit si un bloc y a répondu.
    pub fn fire(&mut self, form: u32, event: &Event, action: u32) -> bool {
        self.budget = self.budget.max(1);
        self.run_with(form, event, action)
    }

    fn run_event(&mut self, form: u32, event: &Event) -> bool {
        self.run_with(form, event, 0)
    }

    fn run_with(&mut self, form: u32, event: &Event, action: u32) -> bool {
        let Some(script) = self.script_of(form) else { return false };
        let Some(routine) = self.routines.get(&script).cloned() else { return false };
        if routine.handler(event).is_none() {
            return false;
        }

        // Depuis le tour précédent *de ce script*, et non depuis l'image précédente. La
        // différence n'est pas cosmétique : un script de quête qui tourne toutes les cinq
        // secondes verrait s'écouler une seconde là où cinq ont passé, et tous les
        // compte-à-rebours du jeu s'en trouveraient cinq fois trop lents.
        let last = self.last_run.insert(form, self.clock).unwrap_or(self.clock - self.now.delta);
        let elapsed = (self.clock - last).max(0.0);
        for handler in routine.handlers(event) {
            let slots = self.memory.remove(&form).unwrap_or_else(|| vec![Value::ZERO; routine.variables.len()]);
            let context = Context { self_ref: form, action, slots, elapsed, routine: routine.clone() };
            self.execute_body(&handler.body, context);
        }
        true
    }

    /// Joue les entrées d'une étape dont les conditions tiennent : la quête s'achève ou échoue si
    /// l'une le dit, et son code tourne.
    fn run_stage_result(&mut self, quest: u32, stage: u16) {
        let Some(entries) = self.stage_results.get(&(quest, stage)).cloned() else { return };
        for entry in entries.iter() {
            if !self.holds(&entry.conditions, self.player_form, self.player_form) {
                continue;
            }
            // La première fin est la bonne : une quête réussie n'échoue plus.
            if let Some(state) = self.quests.get_mut(&quest).filter(|state| !state.over()) {
                (state.completed, state.failed) = (entry.completes, entry.fails && !entry.completes);
            }
            if !entry.steps.is_empty() {
                self.run_stage_steps(quest, &entry.steps);
            }
        }
    }

    fn run_stage_steps(&mut self, quest: u32, steps: &[Step]) {
        let slots = self.memory.remove(&quest).unwrap_or_default();
        let routine = self
            .script_of(quest)
            .and_then(|s| self.routines.get(&s).cloned())
            .unwrap_or_else(|| Arc::new(Routine { name: String::new(), variables: Vec::new(), blocks: Vec::new() }));
        let mut slots = slots;
        slots.resize(routine.variables.len().max(slots.len()), Value::ZERO);
        let context = Context {
            self_ref: quest,
            action: 0,
            slots,
            elapsed: self.now.delta,
            routine,
        };
        self.execute_body(steps, context);
    }

    fn script_of(&self, form: u32) -> Option<u32> {
        if let Some(&index) = self.by_form.get(&form) {
            return Some(self.instances[index].script);
        }
        self.quest_scripts.get(&form).copied()
    }

    // --- L'exécution proprement dite -----------------------------------------------------------

    fn block(&mut self, body: &[Step], context: &mut Context) -> Flow {
        for step in body {
            if self.budget == 0 {
                if !self.starved {
                    self.starved = true;
                    eprintln!(
                        "[Script] Plafond de {BUDGET} instructions atteint : un script tourne en \
                         rond. Le jeu continue, en retard plutôt qu'arrêté."
                    );
                }
                return Flow::Stop;
            }
            self.budget -= 1;

            match step {
                Step::Return => return Flow::Stop,
                Step::Do(code) => {
                    self.eval(code, context);
                }
                Step::Set { slot, value } => {
                    let value = self.eval(value, context);
                    self.store(slot, value, context);
                }
                Step::If { branches, otherwise } => {
                    let mut taken = false;
                    for (condition, body) in branches {
                        if self.eval(condition, context).truth() {
                            taken = true;
                            if self.block(body, context) == Flow::Stop {
                                return Flow::Stop;
                            }
                            break;
                        }
                    }
                    if !taken && self.block(otherwise, context) == Flow::Stop {
                        return Flow::Stop;
                    }
                }
            }
        }
        Flow::Go
    }

    fn store(&mut self, slot: &Slot, value: Value, context: &mut Context) {
        match slot {
            Slot::Local(rank) => {
                // Le langage tronque à l'affectation quand la variable est entière : un script
                // qui compte `set i to i + 0.5` ne bougera jamais, et c'est ce que fait le jeu.
                let kind = super::link::kind_of(&context.routine.variables, *rank);
                let value = match (kind, value) {
                    (VarKind::Integer, Value::Number(n)) => Value::Number(n.trunc()),
                    _ => value,
                };
                if let Some(cell) = context.slots.get_mut(*rank as usize) {
                    *cell = value;
                }
            }
            Slot::Remote { owner, slot } => {
                let form = self.owner_form(*owner, context);
                if form == 0 {
                    return;
                }
                // Tronquée ici aussi : le caissier du casino divise les jetons du joueur par le prix d'un
                // billet dans une variable entière d'une quête, puis multiplie ce qu'il y relit.
                let routine = self.script_of(form).and_then(|script| self.routines.get(&script));
                let kind = routine.and_then(|r| r.variables.get(*slot as usize)).map(|v| v.kind);
                let value = match (kind, value) {
                    (Some(VarKind::Integer), Value::Number(n)) => Value::Number(n.trunc()),
                    _ => value,
                };
                // Un script qui se nomme lui-même — `set VCG01.bRunTimer to 1` dans le code
                // d'une étape de `VCG01` — écrit dans ses propres cases, que l'exécution tient
                // hors de la mémoire le temps du tour : écrire dans la mémoire serait écrit dans
                // une copie, écrasée au retour. La scène de Doc restait ainsi figée à l'étape 0.
                if form == context.self_ref {
                    if context.slots.len() <= *slot as usize {
                        context.slots.resize(*slot as usize + 1, Value::ZERO);
                    }
                    context.slots[*slot as usize] = value;
                    return;
                }
                let size = self
                    .script_of(form)
                    .and_then(|s| self.routines.get(&s))
                    .map_or(0, |r| r.variables.len());
                let cells = self.memory.entry(form).or_insert_with(|| vec![Value::ZERO; size]);
                if cells.len() <= *slot as usize {
                    cells.resize(*slot as usize + 1, Value::ZERO);
                }
                cells[*slot as usize] = value;
            }
            Slot::Global(rank) => {
                if let Some(cell) = self.globals.get_mut(*rank as usize) {
                    *cell = value.number();
                }
            }
            Slot::Nowhere(_) => {}
        }
    }

    fn eval(&mut self, code: &Code, context: &mut Context) -> Value {
        match code {
            Code::Number(n) => Value::Number(*n),
            Code::Text(_) | Code::Word(_) => Value::ZERO,
            Code::Form(form) => Value::Ref(*form),
            Code::Local(rank) => context.slots.get(*rank as usize).copied().unwrap_or(Value::ZERO),
            Code::Global(rank) => Value::Number(self.globals.get(*rank as usize).copied().unwrap_or(0.0)),
            Code::Remote { owner, slot } => {
                let form = self.owner_form(*owner, context);
                if form == context.self_ref {
                    return context.slots.get(*slot as usize).copied().unwrap_or(Value::ZERO);
                }
                self.memory
                    .get(&form)
                    .and_then(|cells| cells.get(*slot as usize))
                    .copied()
                    .unwrap_or(Value::ZERO)
            }
            Code::Unary { op, value } => {
                let value = self.eval(value, context).number();
                match op {
                    UnaryOp::Neg => Value::Number(-value),
                }
            }
            Code::Binary { op, left, right } => {
                let a = self.eval(left, context);
                let b = self.eval(right, context);
                binary(*op, a, b)
            }
            Code::Call { func, on, args } => {
                let on = on.map(|owner| self.owner_form(owner, context)).unwrap_or(context.self_ref);
                let values: Vec<Value> = args.iter().map(|a| self.eval(a, context)).collect();
                self.call(*func, on, &values, args, context)
            }
        }
    }

    fn owner_form(&self, owner: Owner, context: &Context) -> u32 {
        match owner {
            Owner::Form(form) => form,
            Owner::Local(rank) => context.slots.get(rank as usize).map_or(0, |v| v.form()),
            Owner::Nobody => 0,
        }
    }
}

// --- Les fonctions du moteur -------------------------------------------------------------------

impl Machine {
    /// Exécute une fonction du moteur.
    ///
    /// `raw` est nécessaire en plus des valeurs déjà calculées : quelques fonctions ne veulent pas
    /// la valeur de leur argument mais l'argument lui-même — le `X` de `GetPos X` est un mot-clé,
    /// le nom d'un `GetGameSetting` n'a aucune valeur numérique.
    fn call(
        &mut self,
        func: Func,
        on: u32,
        values: &[Value],
        raw: &[Code],
        context: &mut Context,
    ) -> Value {
        let num = |i: usize| values.get(i).copied().unwrap_or(Value::ZERO).number();
        let form = |i: usize| values.get(i).copied().unwrap_or(Value::ZERO).form();
        let word = |i: usize| match raw.get(i) {
            Some(Code::Word(w)) => w.clone(),
            Some(Code::Text(t)) => t.clone(),
            _ => String::new(),
        };

        match func {
            // --- Quêtes : la moitié des appels du jeu, et rien à simuler. ---
            Func::SetStage => Value::of(self.set_stage(form(0), num(1) as u16)),
            Func::GetStage => Value::Number(self.quests.get(&form(0)).map_or(0.0, |q| q.stage as f32)),
            Func::GetStageDone => Value::of(
                self.quests
                    .get(&form(0))
                    .is_some_and(|q| q.stages_done.contains(&(num(1) as u16))),
            ),
            Func::SetObjectiveDisplayed => {
                let (quest, index, shown) = (form(0), num(1) as i32, num(2) != 0.0);
                if let Some(state) = self.quests.get_mut(&quest) {
                    // Un objectif montré démarre la quête : `VMQYesMan01` n'est lancée par rien d'autre, et
                    // la suite du plan de Benny attend qu'elle tourne.
                    state.running |= shown && !state.over();
                    match shown {
                        true => state.objectives_displayed.insert(index),
                        false => state.objectives_displayed.remove(&index),
                    };
                }
                Value::ZERO
            }
            Func::SetObjectiveCompleted => {
                let (quest, index, done) = (form(0), num(1) as i32, num(2) != 0.0);
                if let Some(state) = self.quests.get_mut(&quest) {
                    match done {
                        true => state.objectives_completed.insert(index),
                        false => state.objectives_completed.remove(&index),
                    };
                }
                Value::ZERO
            }
            Func::GetObjectiveDisplayed => Value::of(
                self.quests
                    .get(&form(0))
                    .is_some_and(|q| q.objectives_displayed.contains(&(num(1) as i32))),
            ),
            Func::GetObjectiveCompleted => Value::of(
                self.quests
                    .get(&form(0))
                    .is_some_and(|q| q.objectives_completed.contains(&(num(1) as i32))),
            ),
            Func::StartQuest => {
                if let Some(state) = self.quests.get_mut(&form(0)) {
                    state.running = true;
                    state.countdown = 0.0;
                }
                Value::ZERO
            }
            Func::StopQuest => {
                if let Some(state) = self.quests.get_mut(&form(0)) {
                    state.running = false;
                }
                Value::ZERO
            }
            Func::CompleteQuest => {
                if let Some(state) = self.quests.get_mut(&form(0)) {
                    // Elle tourne encore : le jeu l'arrête à part, d'un `StopQuest`.
                    if !std::mem::replace(&mut state.completed, true) {
                        self.tally(feats::stat::QUESTS, 1.0);
                    }
                }
                Value::ZERO
            }
            // Cocher tous les objectifs d'un coup : de la comptabilité pure, comme le reste de
            // cette famille. C'est ainsi que le jeu solde une quête dont les branches se
            // terminent ensemble.
            Func::CompleteAllObjectives => {
                if let Some(state) = self.quests.get_mut(&form(0)) {
                    let shown: Vec<i32> = state.objectives_displayed.iter().copied().collect();
                    state.objectives_completed.extend(shown);
                }
                Value::ZERO
            }
            Func::GetQuestRunning => Value::of(self.quests.get(&form(0)).is_some_and(|q| q.running)),
            Func::GetQuestCompleted => Value::of(self.quests.get(&form(0)).is_some_and(|q| q.completed)),
            Func::SetQuestDelay => {
                if let Some(state) = self.quests.get_mut(&form(0)) {
                    state.delay = num(1).max(0.0);
                }
                Value::ZERO
            }

            // --- Le monde. ---
            // `Ref.Activate Player` : une autre référence est activée, et son propre script
            // répond. C'est ainsi que Doc fait surgir la question du mode Hardcore, portée par
            // une référence posée dans sa maison.
            Func::Activate if on != 0 && on != context.self_ref => {
                let by = if form(0) != 0 { form(0) } else { context.self_ref };
                self.activate_other(on, by);
                Value::ZERO
            }
            Func::Activate => {
                // On ne relance pas le script : compter suffit. C'est ce compteur que lit
                // `activate` pour savoir si le script a relayé l'activation au moteur.
                self.activations += 1;
                // Hors de son `OnActivate`, un script qui s'active lui-même reprend un geste qu'il
                // avait retenu : 23 le font après avoir lu un bouton, dont la grille de la Sierra
                // Madre et l'ascenseur du Bison Steve.
                if on == context.self_ref && self.activating != on {
                    self.effects.push(Effect::Resume(on));
                }
                Value::ZERO
            }
            Func::GetDead => Value::of(self.is_dead(on)),
            Func::SetUnconscious => {
                self.set_unconscious(on, num(0) != 0.0);
                Value::ZERO
            }
            Func::GetUnconscious => Value::of(self.is_unconscious(on)),
            Func::GetKnockedState => Value::of(self.is_down(on)),
            Func::GetHealthPercentage => Value::Number(self.health_fraction(on)),
            Func::Kill | Func::KillActor => {
                self.kill(on, form(0));
                Value::ZERO
            }
            Func::Resurrect => {
                self.resurrect(on);
                Value::ZERO
            }
            // Une caractéristique se nomme par un mot (`getav strength`). On lit le
            // nom lui-même, car sa valeur numérique serait nulle.
            Func::GetAV | Func::GetBaseAV => {
                let code = match raw.first() {
                    Some(Code::Word(name)) => talk::actor_value_code(name),
                    _ => Some(num(0) as u32),
                };
                match (on == self.player_form, code) {
                    (_, Some(code)) if limbs::LIMBS.contains(&code) => {
                        Value::Number(if func == Func::GetBaseAV { 100. } else { self.limb(on, code) })
                    }
                    (_, Some(16)) => Value::Number(self.health_value(on, func == Func::GetBaseAV)),
                    (_, Some(23)) => Value::Number(self.karma_of(on)),
                    (true, Some(code)) if func == Func::GetBaseAV => Value::Number(self.permanent(code)),
                    (true, Some(code)) => Value::Number(self.player_value(code)),
                    (false, Some(code)) if self.own_value(on, code, false).is_some() => {
                        Value::Number(self.own_value(on, code, func == Func::GetBaseAV).unwrap_or(0.0))
                    }
                    // Un personnage du plugin a la moyenne : c'est ce que ses fiches
                    // donnent à peu près, et c'est ce qui ne déclenche aucune réplique de
                    // seuil.
                    _ => Value::Number(5.0),
                }
            }
            Func::SetAV | Func::ForceAV | Func::ModAV | Func::RestoreAV | Func::DamageActorValue | Func::AddPerk
            | Func::RemovePerk | Func::AddSpell | Func::RemoveSpell | Func::CastImmediateOnSelf
            | Func::GetXPForNextLevel | Func::AddTagSkills | Func::AddSpecialPoints
            | Func::SetSpecialPoints | Func::SetLevel | Func::ResetXP | Func::ShowAllMapMarkers => self.call_body(func, on, values, raw),
            Func::GetSelf => Value::Ref(context.self_ref),
            Func::GetActionRef => Value::Ref(context.action),
            Func::IsActionRef => Value::of(context.action != 0 && context.action == form(0)),
            Func::GetLinkedRef => Value::Ref(self.instance(on).map_or(0, |i| i.linked)),
            Func::Enable | Func::Disable => {
                self.show(on, func == Func::Enable);
                Value::ZERO
            }
            Func::GetDisabled => Value::of(!self.is_enabled(on)),
            Func::MarkForDelete => {
                if let Some(state) = self.object_or_actor(on) {
                    state.deleted = true;
                }
                self.effects.push(Effect::Removed(on));
                Value::ZERO
            }
            Func::PlaceAtMe => self.call_place(on, values),
            Func::GetIsID => Value::of(self.base_of(on) == form(0)),
            Func::IsInInterior => Value::of(self.is_indoors(on)),
            // « Cette référence est-elle dans cette cellule-là ? » L'argument est le nom
            // d'éditeur d'une `CELL`, que le liage a déjà résolu en FormID. Seules les cellules
            // closes en portent un ici : une référence du dehors répond donc toujours faux, ce qui
            // est correct — les 30 096 cellules extérieures de la Mojave n'ont pas de nom, et
            // aucun script du jeu n'en nomme une.
            Func::GetInWorldspace => Value::of(self.is_in_world(on, form(0))),
            Func::GetParentRef => Value::Ref(self.stage.parent(on)),
            // Une liste range des objets de base, parfois des références.
            Func::IsInList => {
                let base = self.base_of(on);
                Value::of([on, base].iter().any(|&it| self.talk.form_lists.contains(form(0), it)))
            }
            Func::AddFormToFormList => {
                self.talk.form_lists.add(form(0), form(1));
                Value::ZERO
            }
            Func::GetInCell => Value::of(form(0) != 0 && self.place_of(on) == Some(form(0))),
            Func::GetDistance => self.distance_to(on, form(0)).map_or(Value::ZERO, Value::Number),
            Func::GetPos => {
                let axis = word(0).to_ascii_lowercase();
                let index = match axis.as_str() {
                    "x" => 0,
                    "y" => 1,
                    _ => 2,
                };
                Value::Number(self.where_is(on).map_or(0.0, |p| p[index]))
            }
            Func::IncrementScriptedChallenge | Func::UnlockChallenge | Func::RemoveRecurringFromChallenge
            | Func::GetChallengeCompleted | Func::GetPcMiscStat | Func::ModPcMiscStat => self.call_feats(func, values, raw),
            Func::GetWeaponHealthPerc | Func::SetWeaponHealthPerc | Func::ModWeaponHealthPerc => {
                self.call_wear(func, on, &values)
            }
            Func::IsPcSleeping | Func::WakeUpPc | Func::ShowSleepWaitMenu | Func::SetPcSleepHours => {
                self.call_calendar(func, on, &values)
            }
            Func::EnterTrigger | Func::SetActorFullName | Func::SetPos | Func::SetAngle | Func::Rotate
            | Func::ForceWeather | Func::ReleaseWeather | Func::AutoSave | Func::EnableFastTravel
            | Func::AddItemHealthPercent | Func::RemoveAllTypedItems | Func::ResetInventory
            | Func::SetActorAlpha | Func::PushActorAway | Func::SetBroadcastState | Func::PipBoyRadio
            | Func::SetTalkingActivatorActor | Func::StartRadioConversation | Func::DetonatePlacedExplosives
            | Func::FireWeapon | Func::UseWeapon | Func::AddItemToLeveledList
            | Func::PipBoyRadioOff | Func::ForceTerminalBack | Func::ForceFlee | Func::ResetQuest
            | Func::SetPlayerTagSkill | Func::DispelAllSpells | Func::Dispel | Func::DamageObject => {
                self.call_stagecraft(func, on, values, raw)
            }
            Func::MoveTo => {
                if let Some(mut at) = self.whereabouts(form(0)) {
                    for (axis, value) in at.position.iter_mut().enumerate() {
                        *value += num(axis + 1);
                    }
                    // Sur-le-champ : la ligne suivante demande souvent qu'un autre le rejoigne.
                    match on == self.player_form {
                        true => (self.now.here, self.now.player) = (at.place, at.position),
                        false => self.post(on, at),
                    }
                    self.effects.push(Effect::Moved { form: on, at });
                }
                Value::ZERO
            }

            // --- Le joueur. ---
            Func::ShowMessage if self.talk.boxes.contains(&form(0)) => {
                self.effects.push(Effect::Ask { message: form(0), owner: context.self_ref });
                Value::ZERO
            }
            Func::ShowMessage | Func::MessageBox => {
                let text = match func {
                    Func::MessageBox => word(0),
                    _ => self.messages.get(&form(0)).cloned().unwrap_or_else(|| {
                        // Faute de corps, le titre : mieux vaut un nom qu'un silence.
                        self.names.get(&form(0)).cloned().unwrap_or_default()
                    }),
                };
                if !text.is_empty() {
                    self.effects.push(Effect::Message(text));
                }
                Value::ZERO
            }
            // Un avertissement est un message dont le texte est écrit sur place.
            Func::ShowWarning => {
                let text = word(0);
                if !text.is_empty() {
                    self.effects.push(Effect::Message(text));
                }
                Value::ZERO
            }
            // -1 signifie « aucun bouton pressé pour l'instant », et c'est exactement vrai tant
            // qu'aucune boîte à boutons n'est affichée. Un script qui attend attendra.
            Func::GetButtonPressed => {
                Value::Number(self.talk.buttons.remove(&context.self_ref).map_or(-1.0, |b| b as f32))
            }
            Func::RewardXP => {
                self.gain_xp(num(0) as i32);
                Value::ZERO
            }
            // --- Le karma, la réputation, les factions et le crime : voir `crime`. ---
            Func::RewardKarma | Func::AddReputation | Func::AddReputationExact | Func::RemoveReputation
            | Func::SetReputation | Func::GetReputation | Func::GetReputationThreshold | Func::SetEnemy
            | Func::SetAlly | Func::AddToFaction | Func::RemoveFromFaction | Func::SetFactionRank
            | Func::RemoveFromAllFactions | Func::GetInFaction | Func::SetPCEnemyOfFaction
            | Func::ClearFactionPlayerEnemyFlag | Func::GetPCEnemyOfFaction | Func::SetOwnership
            | Func::SetCellOwnership | Func::ClearOwnership | Func::IgnoreCrime | Func::SendAssaultAlarm
            | Func::SendTrespassAlarm | Func::StopCombatAlarmOnActor | Func::StopCombat
            | Func::GetDetected | Func::IsSneaking => self.call_law(func, on, values),
            // --- Les serrures, les portes et les coffres : voir `things`. ---
            Func::AddItem | Func::RemoveItem | Func::GetItemCount | Func::RemoveAllItems | Func::Lock
            | Func::Unlock | Func::GetLocked | Func::GetLockLevel | Func::GetOpenState | Func::SetOpenState
            | Func::SwapTexture | Func::PlayMagicShader | Func::StopMagicShader | Func::SetRumble | Func::SetSecuritronExpression | Func::ExitGame | Func::PlayGroup | Func::IsAnimPlaying | Func::PlaySound | Func::PlaySound3D | Func::PlayMusic | Func::ShowBarterMenu | Func::ShowRecipeMenu | Func::ShowRepairMenu => {
                self.call_things(func, on, values, raw)
            }
            Func::AddNote => {
                self.learn_note(form(0));
                Value::ZERO
            }
            Func::RemoveNote => {
                self.player.notes.retain(|&note| note != form(0));
                Value::ZERO
            }
            Func::GetHasNote => Value::of(self.player.notes.contains(&form(0))),
            Func::ResetHealth => {
                self.reset_health(on);
                Value::ZERO
            }
            Func::ShowMap => {
                self.effects.push(Effect::MapMarker { form: form(0), open: num(1) != 0.0 });
                Value::ZERO
            }
            // Le premier argument dit si les jambes sont concernées ; sans argument, tout l'est.
            // L'étape 0 de `VCG01` en dépend : `EnablePlayerControls 0 0 0 0 1` rend le regard
            // seul, puis `DisablePlayerControls 1 1 1 1 0 0 1` retire tout le reste — lire ces
            // deux lignes comme « tout rendre » puis « tout retirer » laisserait le joueur
            // sortir du lit avant que Doc ait dit un mot.
            Func::DisablePlayerControls | Func::EnablePlayerControls => {
                let disabled = func == Func::DisablePlayerControls;
                if values.is_empty() || num(0) != 0.0 {
                    self.player.controls_disabled = disabled;
                    self.effects.push(Effect::PlayerControls(!disabled));
                }
                Value::ZERO
            }
            Func::SetInCharGen => {
                self.player.staged = num(0) != 0.0;
                Value::ZERO
            }
            Func::GetPlayerControlsDisabled => Value::of(self.player.controls_disabled),
            Func::GetPlayerLevel => Value::Number(self.combat.level as f32),

            // --- Le temps et le hasard. ---
            //
            // `GetSecondsPassed` compte depuis le tour précédent *de ce script*, et non depuis
            // l'image précédente : un script de quête qui tourne toutes les cinq secondes doit
            // lire cinq, sinon tous les compte-à-rebours du jeu s'écoulent trois cents fois trop
            // lentement.
            Func::GetSecondsPassed => Value::Number(context.elapsed),
            Func::GameDaysPassed => Value::Number(self.now.days),
            Func::GetCurrentTime => Value::Number(self.now.hour),
            Func::GetDayOfWeek => Value::Number((self.now.days as i32 % 7) as f32),
            Func::GetRandomPercent => Value::Number(self.rng.percent()),

            // --- Arithmétique et réglages. ---
            Func::Abs => Value::Number(num(0).abs()),
            Func::GetGameSetting => {
                Value::Number(self.settings.get(&word(0).to_ascii_lowercase()).copied().unwrap_or(0.0))
            }
            // L'argument s'est déjà résolu en `Code::Global` au liage : sa valeur est la réponse.
            Func::GetGlobalValue => values.first().copied().unwrap_or(Value::ZERO),
            Func::SetGlobalValue => {
                if let Some(Code::Global(rank)) = raw.first() {
                    if let Some(cell) = self.globals.get_mut(*rank as usize) {
                        *cell = num(1);
                    }
                }
                Value::ZERO
            }

            // --- Les effets d'image : voir `image`. ---
            Func::ApplyImageSpaceModifier => {
                self.show_effect(form(0), if values.len() > 1 { num(1) } else { 1.0 });
                Value::ZERO
            }
            Func::RemoveImageSpaceModifier => {
                self.drop_effect(form(0));
                Value::ZERO
            }
            Func::IsImagespaceActive => Value::of(self.shows_effect(form(0))),

            // --- Le dialogue, l'IA et la création du personnage : voir `talk`. ---
            Func::ResetAI | Func::AddScriptPackage | Func::RemoveScriptPackage if on != self.player_form => {
                self.call_ask(func, on, values, context.self_ref)
            }
            Func::Say | Func::SayTo | Func::StartConversation | Func::EVP | Func::ResetAI
            | Func::AddScriptPackage | Func::RemoveScriptPackage | Func::IsCurrentFurnitureRef
            | Func::IsTalking | Func::IsPlayerTagSkill | Func::GetIsSex | Func::SexChange
            | Func::GetPlayerName | Func::ShowRaceMenu | Func::ShowLoveTesterMenu
            | Func::SetTagSkills | Func::ShowTraitMenu | Func::SetHardcore | Func::IsHardcore | Func::HasPerk
            | Func::PlayIdle | Func::Look | Func::StopLook => {
                self.call_talk(func, on, values, raw, context)
            }

            // --- Les armes : voir `arms`. ---
            Func::IsWeaponOut | Func::GetWeaponAnimType | Func::GetEquipped
            | Func::EquipItem | Func::UnequipItem => {
                self.call_arms(func, on, values)
            }

            // --- Le combat : voir `combat`. ---
            Func::StartCombat => self.call_start_combat(on, values),

            Func::GetPCIsSex => Value::of(self.player.female == word(0).eq_ignore_ascii_case("female")),
            Func::GetCasinoWinningsLevel | Func::ShowBlackjackMenu | Func::ShowSlotMachineMenu | Func::ShowRouletteMenu => {
                self.call_gambling(func, values)
            }
            // Le reste de ce que les scripts demandent : voir `ask`, qui signale ce qu'il ne tient pas.
            other => self.call_ask(other, on, values, context.self_ref),
        }
    }

    /// Fait franchir une étape à une quête, et rend `true` si c'est la première fois.
    ///
    /// Publique parce que la console s'en sert pour vérifier une quête sans la jouer — et elle
    /// passe par ici, et non par un raccourci, pour que ce qui se produit alors soit exactement
    /// ce que `SetStage` produirait.
    pub fn set_stage(&mut self, quest: u32, stage: u16) -> bool {
        // Une étape que la quête n'a pas ne se franchit pas.
        if !self.stage_results.contains_key(&(quest, stage)) {
            return false;
        }
        let Some(state) = self.quests.get_mut(&quest) else { return false };
        // Franchir une étape démarre la quête : c'est ainsi que la plupart des quêtes du jeu
        // commencent, sans jamais passer par `StartQuest`.
        state.running = true;
        state.stage = state.stage.max(stage);
        if !state.stages_done.insert(stage) && !self.repeating.contains(&quest) {
            return false;
        }
        self.effects.push(Effect::StageReached { quest, stage });
        self.run_stage_result(quest, stage);
        true
    }

    /// Signale une fonction non tenue, une seule fois par partie.
    ///
    /// Une seule fois, et c'est tout l'intérêt : signalée à chaque image, elle noierait la sortie
    /// et coûterait plus cher que le script lui-même.
    fn unmet(&mut self, func: Func) -> Value {
        if self.announced.insert(func) {
            let reason = match func.support() {
                super::func::Support::Pending(why) => why,
                super::func::Support::Kept => "aucun effet écrit",
            };
            let line = format!("{} : {reason}", func.label());
            eprintln!("[Script] {line} — rend 0.");
            self.missing.push(line);
        }
        Value::ZERO
    }

    fn instance(&self, form: u32) -> Option<&Instance> {
        self.by_form.get(&form).map(|&index| &self.instances[index])
    }

    /// Où se trouve une référence.
    ///
    /// Le joueur n'est pas une instance scriptée — il ne figure donc pas dans `by_form` — mais il
    /// est la cible la plus fréquente de `GetDistance` de tout le plugin.
    fn where_is(&self, form: u32) -> Option<[f32; 3]> {
        if form == self.player_form {
            return Some(self.now.player);
        }
        self.instance(form)
            .map(|instance| instance.position)
            .or_else(|| self.residents.get(&form).copied())
            .or_else(|| self.posts.get(&form).map(|at| at.position))
            .or_else(|| self.places.get(&form).map(|at| at.position))
            .or_else(|| self.stray(form).map(|stray| [stray.pose[3][0], stray.pose[3][1], stray.pose[3][2]]))
    }

    /// Les fonctions reconnues mais non tenues rencontrées jusqu'ici.
    pub fn unmet_functions(&self) -> &[String] {
        &self.missing
    }
}

/// Ce qu'un bloc laisse faire à la suite.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flow {
    Go,
    Stop,
}

/// Le contexte d'un script en train de tourner.
struct Context {
    /// La référence sur laquelle le script tourne : le `GetSelf` du langage.
    self_ref: u32,
    /// Qui a déclenché l'événement : le `GetActionRef`.
    action: u32,
    slots: Vec<Value>,
    /// Secondes écoulées depuis le tour précédent *de ce script*.
    elapsed: f32,
    routine: Arc<Routine>,
}

fn binary(op: BinOp, a: Value, b: Value) -> Value {
    let (x, y) = (a.number(), b.number());
    match op {
        BinOp::Add => Value::Number(x + y),
        BinOp::Sub => Value::Number(x - y),
        BinOp::Mul => Value::Number(x * y),
        // Le jeu ne plante pas sur une division par zéro : il rend zéro.
        BinOp::Div => Value::Number(if y == 0.0 { 0.0 } else { x / y }),
        BinOp::Rem => Value::Number(if y == 0.0 { 0.0 } else { x % y }),
        // Deux références se comparent par identité, pas par leur valeur numérique.
        BinOp::Eq => match (a, b) {
            (Value::Ref(p), Value::Ref(q)) => Value::of(p == q),
            _ => Value::of(x == y),
        },
        BinOp::Ne => match (a, b) {
            (Value::Ref(p), Value::Ref(q)) => Value::of(p != q),
            _ => Value::of(x != y),
        },
        BinOp::Lt => Value::of(x < y),
        BinOp::Le => Value::of(x <= y),
        BinOp::Gt => Value::of(x > y),
        BinOp::Ge => Value::of(x >= y),
        BinOp::And => Value::of(a.truth() && b.truth()),
        BinOp::Or => Value::of(a.truth() || b.truth()),
    }
}

fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    let d: [f32; 3] = std::array::from_fn(|i| a[i] - b[i]);
    (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt()
}

/// Un générateur suffisant pour `GetRandomPercent`.
///
/// Xorshift : ce n'est pas celui du jeu, et ça n'a pas d'importance — aucun script ne dépend de
/// la suite exacte, seulement de sa répartition.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Rng {
        Rng(seed | 1)
    }

    /// Trente et un bits au hasard, pour choisir dans une liste.
    fn draw(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 33) as u32
    }

    fn percent(&mut self) -> f32 {
        // Le f32 ne distingue plus deux entiers voisins au-delà de 2^24.
        // Réduire d'abord, sinon presque tous les résultats sont des multiples de quatre.
        (self.draw() % 100) as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::formats::esm::{Quest, QuestLogEntry, QuestStage, Reference, Script, ScriptKind};

    #[test]
    fn a_percentage_keeps_the_low_bits_and_uses_one_draw() {
        let mut raw = Rng::new(0x5EED_1234_ABCD_0001);
        let mut rolls = Rng::new(raw.0);
        for _ in 0..256 {
            let expected = raw.draw() % 100;
            assert_eq!(rolls.percent(), expected as f32);
            assert_eq!(rolls.0, raw.0);
        }
    }

    const SCRIPT: u32 = 0x9000;
    const QUEST: u32 = 0x1000;
    const DOOR: u32 = 0x2000;

    /// Un plugin réduit à ce qu'il faut : un script, et de quoi le nommer.
    fn plugin(source: &str, variables: &[&str]) -> EsmContents {
        let mut esm = EsmContents::default();
        esm.forms_by_name.insert("playerref".into(), 0x14);
        esm.forms_by_name.insert("maquete".into(), QUEST);
        esm.forms_by_name.insert("laporte".into(), DOOR);
        esm.scripts.insert(
            SCRIPT,
            Script {
                editor_id: "MonScript".into(),
                kind: ScriptKind::Object,
                source: source.into(),
                variables: variables.iter().map(|v| v.to_string()).collect(),
                indices: Vec::new(),
            },
        );
        esm
    }

    fn with_quest(mut esm: EsmContents, quest: Quest) -> EsmContents {
        esm.quests.insert(QUEST, quest);
        esm
    }

    fn quest(stages: Vec<QuestStage>) -> Quest {
        Quest {
            editor_id: "MaQuete".into(),
            name: "Ma quête".into(),
            script: 0,
            start_enabled: false,
            repeats: false,
            priority: 0,
            delay: 0.0,
            stages,
            objectives: Vec::new(),
        }
    }

    fn stage(index: u16, result: &str) -> QuestStage {
        QuestStage {
            index,
            entries: vec![QuestLogEntry {
                text: String::new(),
                result: result.into(),
                completes: false,
                fails: false,
                conditions: Vec::new(),
            }],
        }
    }

    #[test]
    fn reporting_a_load_keeps_bad_scripts_and_empty_stages_distinct() {
        let mut esm = plugin("scn S\nshort x\nbegin GameMode\nDisable\nend\n", &["y"]);
        let mut broken = esm.scripts[&SCRIPT].clone();
        broken.editor_id = "Coupe".into();
        broken.source = "scn S\nbegin GameMode\nDisable\n".into();
        esm.scripts.insert(SCRIPT + 1, broken);
        let stages = vec![stage(1, " \n"), stage(2, "set to 1\n"), stage(3, "Disable\n")];
        let esm = with_quest(esm, quest(stages));
        let (machine, read) = Machine::load_with_analysis(&esm);
        assert_eq!((read.blocks, read.statements, read.disagreements), (1, 1, 1));
        assert_eq!((read.failures.len(), read.fragments, read.fragment_failures.len()), (1, 2, 1));
        assert!(read.failures[0].starts_with("Coupe ("));
        assert!(read.fragment_failures[0].starts_with("MaQuete étape 2 ("));
        assert_eq!(machine.routines, Machine::load(&esm).routines);
        assert_eq!(machine.routine_count(), 1);
        assert!(machine.stage_results[&(QUEST, 2)][0].steps.is_empty());
        assert_eq!(machine.stage_results[&(QUEST, 3)][0].steps.len(), 1);
    }

    fn reference(form: u32, position: [f32; 3]) -> Reference {
        Reference {
            form_id: form,
            base_id: 0x500,
            position,
            rotation: [0.0; 3],
            scale: 1.0,
            worldspace: 0x3C,
            cell: None,
            cell_form: 0,
            initially_disabled: false,
            teleport: None,
            linked: 0,
            radius_delta: None,
            count: 1,
            primitive: None,
        }
    }

    fn here() -> Frame {
        Frame { delta: 1.0, ..Frame::default() }
    }

    /// La porte de la Ligne de partage : elle demande, puis s'ouvre au second bouton.
    #[test]
    fn an_answer_reaches_the_menu_block_and_may_resume_the_activation() {
        let source = "scn S\nshort iPick\nbegin MenuMode 1001\nset iPick to GetButtonPressed\n\
                      if iPick == 1\nActivate\nendif\nend\nbegin GameMode\nend\n";
        let mut machine = Machine::load(&plugin(source, &["iPick"]));
        machine.place(&reference(0x100, [0.0; 3]), SCRIPT);
        machine.answer(0x100, 0);
        assert!(machine.drain_effects().is_empty(), "« Partir » laisse la porte fermée");
        machine.answer(0x100, 1);
        assert_eq!(machine.drain_effects(), [Effect::Resume(0x100)]);
        assert_eq!(machine.variable(0x100, 0), Value::Number(1.0));
    }

    /// Une référence d'une cellule close, au même endroit qu'une du dehors.
    fn indoors(form: u32, cell: u32, position: [f32; 3]) -> Reference {
        Reference { worldspace: 0, cell_form: cell, ..reference(form, position) }
    }

    /// Le piège des repères qui se recouvrent : les 388 cellules closes du jeu partagent un
    /// système de coordonnées avec la Mojave. Un script du Prospector Saloon ne doit pas se
    /// réveiller parce que le joueur passe au point de la carte qui porte les mêmes chiffres — la
    /// distance seule ne saurait pas l'en empêcher, et le moteur d'origine ne fait vivre que la
    /// cellule où l'on se trouve.
    #[test]
    fn a_script_in_a_closed_cell_sleeps_while_one_stands_outside() {
        let esm = plugin("scn S\nshort iTick\nbegin GameMode\nset iTick to iTick + 1\nend\n", &["iTick"]);
        let mut machine = Machine::load(&esm);
        machine.place(&indoors(0x100, 0x106185, [0.0; 3]), SCRIPT);

        // Dehors, aux mêmes coordonnées : rien ne doit tourner.
        for _ in 0..3 {
            machine.tick(here());
        }
        assert_eq!(machine.variable(0x100, 0), Value::ZERO, "le saloon ne pense pas depuis le désert");

        // Une fois entré, le même point de l'espace réveille le script.
        let inside = Frame { here: 0x106185, ..here() };
        for _ in 0..3 {
            machine.tick(inside);
        }
        assert_eq!(machine.variable(0x100, 0), Value::Number(3.0));
    }

    /// Seul le sac du joueur existe : ce qu'un script donne à un autre — un `AddItem` nu dans le
    /// script d'un coffre vise le coffre — ne doit pas atterrir dans le Pip-Boy.
    #[test]
    fn only_the_player_receives_items() {
        let mut esm = plugin(
            "scn S\nbegin GameMode\nplayer.AddItem Bouteille 3\nAddItem Bouteille 50\n\
             player.RemoveItem Bouteille 1\nend\n",
            &[],
        );
        esm.forms_by_name.insert("bouteille".into(), 0x777);
        let mut machine = Machine::load(&esm);
        machine.place(&reference(0x100, [0.0; 3]), SCRIPT);
        machine.tick(here());
        assert_eq!(machine.player().inventory.get(&0x777), Some(&2), "3 donnés, 1 repris, 50 ailleurs");
    }

    /// Ramasser retire la référence du monde — ses scripts cessent — et en verse le compte au sac.
    /// Une ligne qui tombe à zéro disparaît plutôt que de rester affichée vide.
    #[test]
    fn picking_up_moves_a_reference_into_the_bag() {
        let esm = plugin("scn S\nshort iTick\nbegin GameMode\nset iTick to iTick + 1\nend\n", &["iTick"]);
        let mut machine = Machine::load(&esm);
        machine.place(&reference(0x100, [0.0; 3]), SCRIPT);
        machine.tick(here());

        machine.pick_up(0x100, 0x500, 24, false);
        machine.tick(here());
        assert_eq!(machine.variable(0x100, 0), Value::Number(1.0), "plus rien ne tourne une fois ramassé");
        assert_eq!(machine.player().inventory.get(&0x500), Some(&24));

        machine.give(0x500, -30);
        assert!(!machine.player().inventory.contains_key(&0x500));

        machine.pick_up(0x101, 0x600, 1, true);
        machine.pick_up(0x102, 0x600, 1, true);
        assert_eq!(machine.player().notes, [0x600], "une note ne se lit qu'une fois");
    }

    /// `GetInCell` désigne une cellule par son nom d'éditeur, que le liage résout en FormID.
    #[test]
    fn get_in_cell_answers_for_the_cell_that_holds_the_reference() {
        let esm = plugin(
            "scn S\nshort iHere\nbegin GameMode\nset iHere to GetInCell GSProspectorSaloonInterior\nend\n",
            &["iHere"],
        );
        let mut esm = esm;
        esm.forms_by_name.insert("gsprospectorsalooninterior".into(), 0x106185);
        let mut machine = Machine::load(&esm);
        machine.place(&indoors(0x100, 0x106185, [0.0; 3]), SCRIPT);
        machine.place(&indoors(0x101, 0x999999, [0.0; 3]), SCRIPT);

        machine.tick(Frame { here: 0x106185, ..here() });
        assert_eq!(machine.variable(0x100, 0), Value::Number(1.0));

        machine.tick(Frame { here: 0x999999, ..here() });
        assert_eq!(machine.variable(0x101, 0), Value::ZERO, "une autre cellule répond non");
    }

    /// Une régie : 0x200 commande 0x201, qui le suit, et 0x202, qui fait l'inverse ; 0x203 suit 0x201.
    fn staged(source: &str) -> EsmContents {
        let mut esm = plugin(source, &["x"]);
        esm.forms_by_name.insert("camp".into(), 0x200);
        let ties = [(0x200, 0x201, false), (0x200, 0x202, true), (0x201, 0x203, false)];
        esm.stage = Arc::new(esm::stage::Stage::sample(&[0x200, 0x201, 0x203], &ties));
        esm
    }

    #[test]
    fn enabling_a_parent_brings_its_followers_and_dismisses_the_others() {
        let mut machine = Machine::load(&staged("scn S\nshort x\nbegin GameMode\nCamp.Enable\nset x to Camp.GetDisabled\nend\n"));
        let lit = |m: &Machine| [0x200, 0x201, 0x202, 0x203, 0x999].map(|form| m.is_present(form));
        assert_eq!(lit(&machine), [false, false, true, false, true], "le plugin dit qui se montre au départ");
        machine.place(&reference(0x100, [0.0; 3]), SCRIPT);
        machine.tick(here());
        assert_eq!(lit(&machine), [true, true, false, true, true]);
        assert_eq!(machine.variable(0x100, 0), Value::ZERO);
        let shown: Vec<(u32, bool)> = machine
            .effects
            .iter()
            .filter_map(|e| match e {
                Effect::Shown { form, visible } => Some((*form, *visible)),
                _ => None,
            })
            .collect();
        assert_eq!(shown, [(0x200, true), (0x201, true), (0x202, false), (0x203, true)]);

        // Et la partie s'en souvient.
        let mut again = Machine::load(&staged("scn S\nshort x\nbegin GameMode\nend\n"));
        again.restore(machine.snapshot());
        assert_eq!(lit(&again), [true, true, false, true, true]);
    }

    /// Une partie d'avant la régie ne savait pas que les enfants suivent : elle a pu en laisser
    /// d'allumés sous un parent éteint.
    #[test]
    fn an_older_save_puts_followers_back_behind_their_parent() {
        let mut machine = Machine::load(&staged("scn S\nshort x\nbegin GameMode\nend\n"));
        for (form, enabled) in [(0x201, true), (0x202, true)] {
            machine.objects.insert(form, ObjectState { enabled, deleted: false });
        }
        let mut old = machine.snapshot();
        old.staged = false;
        machine.restore(old);
        assert_eq!([0x201, 0x202, 0x203].map(|form| machine.is_present(form)), [false, true, false]);
    }

    /// Un `MoveTo` change de lieu, et la ligne suivante le voit déjà.
    #[test]
    fn a_script_sends_someone_to_another_world() {
        let mut esm = plugin(
            "scn S\nshort x\nbegin GameMode\nLaPorte.MoveTo Strip 0 0 8\nset x to LaPorte.GetInWorldspace StripWorld\nend\n",
            &["x"],
        );
        esm.forms_by_name.insert("strip".into(), 0x300);
        esm.forms_by_name.insert("stripworld".into(), 0x400);
        esm.interiors.insert(0x400, esm::Interior { open: true, ..Default::default() });
        let at = |place, position| esm::Standing { place, position, yaw: 1.5 };
        esm.places = Arc::new([(DOOR, at(0, [0.0; 3])), (0x300, at(0x400, [10.0, 20.0, 30.0]))].into());
        let mut machine = Machine::load(&esm);
        machine.place(&reference(0x100, [0.0; 3]), SCRIPT);
        assert!(machine.is_at(DOOR, 0));
        machine.tick(here());
        assert_eq!(machine.variable(0x100, 0), Value::Number(1.0));
        assert!(machine.is_at(DOOR, 0x400) && !machine.is_indoors(DOOR));
        let moved = machine.effects.iter().find_map(|e| match e {
            Effect::Moved { form, at } => Some((*form, at.place, at.position)),
            _ => None,
        });
        assert_eq!(moved, Some((DOOR, 0x400, [10.0, 20.0, 38.0])));
        let mut again = Machine::load(&esm);
        again.restore(machine.snapshot());
        assert!(again.is_at(DOOR, 0x400));
    }

    /// Ce que la machine doit savoir faire de plus simple : compter, d'une image sur l'autre.
    #[test]
    fn a_gamemode_block_runs_every_frame_and_remembers() {
        let esm = plugin("scn S\nshort iTick\nbegin GameMode\nset iTick to iTick + 1\nend\n", &["iTick"]);
        let mut machine = Machine::load(&esm);
        machine.place(&reference(0x100, [0.0; 3]), SCRIPT);

        for _ in 0..3 {
            machine.tick(here());
        }
        assert_eq!(machine.variable(0x100, 0), Value::Number(3.0));
    }

    /// La promesse du modèle : deux exemplaires du même script ne partagent pas leurs compteurs.
    /// C'est ce qui fait qu'un `DoOnce` posé sur trente portes s'y déclenche trente fois.
    #[test]
    fn two_references_of_one_script_count_apart() {
        let esm = plugin("scn S\nshort iTick\nbegin GameMode\nset iTick to iTick + 1\nend\n", &["iTick"]);
        let mut machine = Machine::load(&esm);
        machine.place(&reference(0x100, [0.0; 3]), SCRIPT);
        machine.place(&reference(0x101, [500.0, 0.0, 0.0]), SCRIPT);

        machine.tick(here());
        machine.tick(here());
        // La seconde est posée plus loin mais reste à portée : les deux ont tourné deux fois,
        // chacune sur son propre compteur.
        assert_eq!(machine.variable(0x100, 0), Value::Number(2.0));
        assert_eq!(machine.variable(0x101, 0), Value::Number(2.0));
    }

    /// Le vrai moteur ne fait vivre que les cellules chargées. Sans cette règle, les 87 089 lignes
    /// de source des 1 160 références à bloc `GameMode` tourneraient toutes, à chaque image.
    #[test]
    fn a_distant_reference_sleeps() {
        let esm = plugin("scn S\nshort iTick\nbegin GameMode\nset iTick to iTick + 1\nend\n", &["iTick"]);
        let mut machine = Machine::load(&esm);
        machine.place(&reference(0x100, [ACTIVE_RANGE * 2.0, 0.0, 0.0]), SCRIPT);

        assert_eq!(machine.tick(here()), 0, "rien ne doit tourner si loin");
        assert_eq!(machine.variable(0x100, 0), Value::ZERO);

        // Le joueur s'approche : la référence se réveille.
        let mut near = here();
        near.player = [ACTIVE_RANGE * 2.0, 0.0, 0.0];
        assert_eq!(machine.tick(near), 1);
        assert_eq!(machine.variable(0x100, 0), Value::Number(1.0));
    }

    #[test]
    fn onload_fires_once_when_the_reference_enters_the_scene() {
        let esm = plugin(
            "scn S\nshort iLoads\nbegin OnLoad\nset iLoads to iLoads + 1\nend\nbegin GameMode\nend\n",
            &["iLoads"],
        );
        let mut machine = Machine::load(&esm);
        machine.place(&reference(0x100, [0.0; 3]), SCRIPT);

        machine.tick(here());
        machine.tick(here());
        machine.tick(here());
        assert_eq!(machine.variable(0x100, 0), Value::Number(1.0), "une entrée en scène, une seule");
    }

    /// La fonction la plus structurante du jeu : elle franchit l'étape, la note, prévient le
    /// journal, et exécute le code que l'étape porte.
    #[test]
    fn setstage_advances_the_quest_and_runs_what_the_stage_carries() {
        let esm = with_quest(
            plugin("scn S\nbegin GameMode\nSetStage MaQuete 10\nend\n", &[]),
            quest(vec![stage(10, "RewardXP 250\n")]),
        );
        let mut machine = Machine::load(&esm);
        machine.place(&reference(0x100, [0.0; 3]), SCRIPT);

        machine.tick(here());
        let state = &machine.quests()[&QUEST];
        assert_eq!(state.stage, 10);
        assert!(state.running, "franchir une étape démarre la quête");
        assert!(state.stages_done.contains(&10));
        assert_eq!(machine.player().xp, 250, "le code de l'étape a tourné");
        assert!(machine.drain_effects().contains(&Effect::StageReached { quest: QUEST, stage: 10 }));
    }

    /// Une étape déjà franchie ne se refranchit pas : sinon le code de l'étape tournerait à
    /// chaque image et le joueur gagnerait 250 points d'expérience soixante fois par seconde.
    #[test]
    fn a_stage_is_only_crossed_once() {
        let esm = with_quest(
            plugin("scn S\nbegin GameMode\nSetStage MaQuete 10\nend\n", &[]),
            quest(vec![stage(10, "RewardXP 250\n")]),
        );
        let mut machine = Machine::load(&esm);
        machine.place(&reference(0x100, [0.0; 3]), SCRIPT);

        for _ in 0..10 {
            machine.tick(here());
        }
        assert_eq!(machine.player().xp, 250);
    }

    /// Une étape peut finir la quête ou la faire échouer, et porter plusieurs entrées dont seules valent
    /// celles qui remplissent leurs conditions.
    #[test]
    fn a_stage_ends_its_quest_when_its_conditions_hold() {
        use crate::formats::esm::dialogue::{Compare, Condition, Operand, RunOn};
        let entry = |result: &str, completes, fails, conditions| QuestLogEntry {
            text: String::new(),
            result: result.into(),
            completes,
            fails,
            conditions,
        };
        // GetGlobalValue(0) == 1 ne tient pas : cette entrée-là se tait.
        let never = Condition {
            compare: Compare::Equal,
            or: false,
            operand: Operand::Number(1.0),
            function: 74,
            params: [0; 2],
            run_on: RunOn::Subject,
        };
        let end = QuestStage {
            index: 20,
            entries: vec![entry("RewardXP 7\n", false, true, vec![never]), entry("RewardXP 50\n", true, false, Vec::new())],
        };
        let esm = with_quest(plugin("scn S\nbegin GameMode\nend\n", &[]), quest(vec![stage(10, ""), end]));
        let mut machine = Machine::load(&esm);
        assert!(!machine.set_stage(QUEST, 15), "la quête n'a pas d'étape 15");
        assert!(!machine.quests()[&QUEST].running);
        machine.set_stage(QUEST, 20);
        let state = &machine.quests()[&QUEST];
        assert_eq!((state.completed, state.failed, state.running), (true, false, true));
        assert_eq!(machine.player().xp, 50);
        machine.set_stage(QUEST, 10);
        assert_eq!(machine.quests()[&QUEST].stage, 20, "on ne revient pas en arrière");
        assert!(machine.quests()[&QUEST].stages_done.contains(&10), "mais l'étape est faite");
    }

    /// Une quête marquée « étapes répétables » rejoue la sienne à chaque appel.
    #[test]
    fn a_repeating_quest_plays_its_stage_again() {
        let quest = Quest { repeats: true, ..quest(vec![stage(10, "RewardXP 5\n")]) };
        let mut machine = Machine::load(&with_quest(plugin("scn S\nbegin GameMode\nend\n", &[]), quest));
        for _ in 0..3 {
            machine.set_stage(QUEST, 10);
        }
        assert_eq!(machine.player().xp, 15);
    }

    /// Un objet ramassé fait tourner son script, une fois par exemplaire, au tour suivant ; et il peut se
    /// retirer lui-même.
    #[test]
    fn an_item_answers_when_it_enters_the_bag() {
        const ITEM: u32 = 0x700;
        let source = "scn S\nshort n\nbegin OnAdd Player\nset n to n + 1\nRewardXP 10\nif n == 2\nRemoveMe\nendif\nend\n\
                      begin GameMode\nif GetContainer == Player\nRewardXP 100\nendif\nend\n";
        let mut esm = plugin(source, &["n"]);
        esm.object_scripts.insert(ITEM, SCRIPT);
        esm.forms_by_name.insert("player".into(), 0x7);
        let mut machine = Machine::load(&esm);
        machine.give(ITEM, 2);
        assert_eq!(machine.player().xp, 0, "la réplique qui le donne finit d'abord");
        machine.tick(here());
        assert_eq!(machine.player().xp, 120, "deux ajouts, puis un tour dans le sac");
        assert_eq!(machine.player().inventory.get(&ITEM), Some(&1), "le second s'est retiré");
        machine.give(ITEM, -1);
        machine.tick(here());
        assert_eq!(machine.player().xp, 120, "parti, il ne vit plus");
    }

    /// Une tenue prévient quand on l'enfile et quand on la retire.
    #[test]
    fn an_outfit_answers_when_worn_and_taken_off() {
        const COAT: u32 = 0x701;
        let source = "scn S\nbegin OnEquip Player\nRewardXP 10\nend\nbegin OnUnequip Player\nRewardXP 1\nend\n";
        let mut esm = plugin(source, &[]);
        esm.object_scripts.insert(COAT, SCRIPT);
        let mut machine = Machine::load(&esm);
        machine.note_item(bag::Fate::Equipped, COAT, 0x14, 1);
        machine.note_item(bag::Fate::Unequipped, COAT, 0x14, 1);
        machine.note_item(bag::Fate::Equipped, 0x702, 0x14, 1);
        machine.tick(here());
        assert_eq!(machine.player().xp, 11, "et un objet sans script se tait");
    }

    /// Un ordre passe devant l'emploi du temps, dure jusqu'à ce qu'il soit rempli, et le dit.
    #[test]
    fn an_order_lasts_until_it_is_fulfilled() {
        const WHO: u32 = 0x100;
        const MARCH: u32 = 0x800;
        let source = "scn S\nshort doOnce\nbegin GameMode\nif doOnce == 0\nset doOnce to 1\nAddScriptPackage LaMarche\nendif\nend\n\
                      begin OnPackageStart LaMarche\nRewardXP 1\nend\nbegin OnPackageDone LaMarche\nRewardXP 10\nend\n";
        let mut esm = plugin(source, &["doOnce"]);
        esm.forms_by_name.insert("lamarche".into(), MARCH);
        let mut machine = Machine::load(&esm);
        machine.place(&reference(WHO, [0.0; 3]), SCRIPT);
        machine.tick(here());
        assert_eq!(machine.order_of(WHO), Some(MARCH));
        assert_eq!(machine.drain_effects(), [Effect::Reconsider(WHO)]);
        machine.set_package(WHO, MARCH);
        assert_eq!(machine.player().xp, 1);
        assert!(!machine.fulfil(WHO, 0x801), "un autre paquet ne le remplit pas");
        assert!(machine.fulfil(WHO, MARCH));
        assert_eq!((machine.player().xp, machine.order_of(WHO)), (11, None));
    }

    /// Un objectif s'affiche, se coche, et se relit — c'est tout ce que demandent les trois
    /// fonctions les plus appelées du jeu.
    #[test]
    fn objectives_can_be_shown_completed_and_read_back() {
        let esm = with_quest(
            plugin(
                "scn S\nshort bSeen\nbegin GameMode\n\
                 SetObjectiveDisplayed MaQuete 10 1\nSetObjectiveCompleted MaQuete 10 1\n\
                 set bSeen to GetObjectiveCompleted MaQuete 10\nend\n",
                &["bSeen"],
            ),
            quest(Vec::new()),
        );
        let mut machine = Machine::load(&esm);
        machine.place(&reference(0x100, [0.0; 3]), SCRIPT);

        machine.tick(here());
        assert_eq!(machine.variable(0x100, 0), Value::Number(1.0));
        let state = &machine.quests()[&QUEST];
        assert!(state.objectives_displayed.contains(&10));
        assert!(state.objectives_completed.contains(&10));
    }

    /// Le garde-fou. Un script qui boucle doit mettre le jeu en retard, jamais l'arrêter.
    #[test]
    fn a_runaway_script_hits_the_ceiling_instead_of_freezing() {
        // `while` n'existe pas dans ce langage : une boucle s'y écrit avec un `Label`/`Goto`, que
        // l'analyseur ne connaît pas. On éprouve donc le plafond en le rabaissant sur un script
        // long mais fini — ce qui vérifie exactement la même chose : que l'exécution s'arrête.
        let body = "set iTick to iTick + 1\n".repeat(50);
        let esm = plugin(&format!("scn S\nshort iTick\nbegin GameMode\n{body}end\n"), &["iTick"]);
        let mut machine = Machine::load(&esm);
        machine.place(&reference(0x100, [0.0; 3]), SCRIPT);

        machine.cap_budget(20);
        machine.tick(here());
        assert!(machine.starved, "le plafond doit se signaler");
        assert_eq!(
            machine.variable(0x100, 0),
            Value::Number(20.0),
            "l'exécution s'arrête au plafond, elle ne le dépasse pas"
        );
    }

    /// Une fonction non tenue rend 0 — et le dit une fois, pas à chaque image.
    #[test]
    fn an_unmet_function_answers_zero_and_says_so_once() {
        let esm = plugin("scn S\nshort x\nbegin GameMode\nset x to PlayBink\nend\n", &["x"]);
        let mut machine = Machine::load(&esm);
        machine.place(&reference(0x100, [0.0; 3]), SCRIPT);

        for _ in 0..5 {
            machine.tick(here());
        }
        assert_eq!(machine.variable(0x100, 0), Value::ZERO);
        assert_eq!(machine.unmet_functions().len(), 1, "signalée une fois pour cinq images");
        assert!(machine.unmet_functions()[0].contains("playbink"));
    }

    /// Une quête ne tourne pas à l'image : elle a sa cadence, et `GetSecondsPassed` doit la
    /// refléter. Sinon tous les compte-à-rebours du jeu s'écoulent au mauvais rythme.
    #[test]
    fn a_quest_script_runs_at_its_own_pace() {
        let mut esm = plugin(
            "scn Q\nfloat fWaited\nbegin GameMode\nset fWaited to fWaited + GetSecondsPassed\nend\n",
            &["fWaited"],
        );
        esm.quests.insert(QUEST, Quest { start_enabled: true, delay: 5.0, ..quest(Vec::new()) });
        esm.object_scripts.insert(QUEST, SCRIPT);
        let mut machine = Machine::load(&esm);

        // Onze secondes de jeu, une seconde par image.
        for _ in 0..11 {
            machine.tick(here());
        }
        let Value::Number(waited) = machine.variable(QUEST, 0) else {
            panic!("un flottant");
        };
        // Le script n'a tourné que trois fois — à 1 s, 6 s et 11 s — mais il doit avoir compté
        // les onze secondes. C'est l'invariant qui compte : quelle que soit sa cadence, la somme
        // des `GetSecondsPassed` d'un script égale le temps réellement écoulé. Sans elle, un
        // compte-à-rebours de quête s'écoulerait cinq fois trop lentement.
        assert!((waited - 11.0).abs() < 1e-3, "attendu 11 s cumulées, obtenu {waited}");
    }

    #[test]
    fn a_script_can_switch_a_distant_reference_without_a_script() {
        let esm = plugin(
            "scn S\nbegin GameMode\nif LaPorte.GetDisabled\nLaPorte.Enable\nelse\nLaPorte.Disable\nendif\nend\n",
            &[],
        );
        let mut machine = Machine::load(&esm);
        machine.register_object(DOOR, false);
        machine.place(&reference(0x100, [0.; 3]), SCRIPT);
        machine.tick(here());
        assert!(machine.drain_effects().contains(&Effect::Shown { form: DOOR, visible: true }));

        let mut loaded = Machine::load(&esm);
        loaded.restore(machine.snapshot());
        loaded.register_object(DOOR, false);
        loaded.place(&reference(0x100, [0.; 3]), SCRIPT);
        loaded.tick(here());
        assert!(loaded.drain_effects().contains(&Effect::Shown { form: DOOR, visible: false }));
    }

    /// `Disable` cache l'objet, le signale, et l'endort : un objet éteint ne pense plus.
    #[test]
    fn a_disabled_object_vanishes_and_stops_thinking() {
        let esm = plugin(
            "scn S\nshort iTick\nbegin GameMode\nset iTick to iTick + 1\nDisable\nend\n",
            &["iTick"],
        );
        let mut machine = Machine::load(&esm);
        machine.place(&reference(0x100, [0.0; 3]), SCRIPT);

        machine.tick(here());
        assert!(machine.drain_effects().contains(&Effect::Shown { form: 0x100, visible: false }));
        machine.tick(here());
        machine.tick(here());
        assert_eq!(machine.variable(0x100, 0), Value::Number(1.0), "un seul tour avant l'extinction");
    }

    /// Le langage tronque à l'affectation quand la variable est entière. Un script qui compte
    /// `set i to i + 0.5` sur une `short` ne bougera jamais — et c'est le vrai comportement.
    #[test]
    fn an_integer_variable_truncates_what_it_receives() {
        let esm = plugin(
            "scn S\nshort iEntier\nfloat fReel\nbegin GameMode\n\
             set iEntier to 2.7\nset fReel to 2.7\nend\n",
            &["iEntier", "fReel"],
        );
        let mut machine = Machine::load(&esm);
        machine.place(&reference(0x100, [0.0; 3]), SCRIPT);

        machine.tick(here());
        assert_eq!(machine.variable(0x100, 0), Value::Number(2.0));
        assert_eq!(machine.variable(0x100, 1), Value::Number(2.7));
    }

    /// Trois réponses possibles à une activation, et elles ne veulent pas dire la même chose :
    /// un script qui ne rappelle pas `Activate` *interdit* au moteur d'ouvrir la porte.
    #[test]
    fn activation_says_whether_the_script_took_over() {
        let silent = plugin("scn S\nbegin OnActivate\nend\n", &[]);
        let mut machine = Machine::load(&silent);
        machine.place(&reference(0x100, [0.0; 3]), SCRIPT);
        assert!(machine.has_activation_handler(0x100));
        assert_eq!(machine.activate(0x100, 0x14), Activation::Handled);

        let relaying = plugin("scn S\nbegin OnActivate\nActivate\nend\n", &[]);
        let mut machine = Machine::load(&relaying);
        machine.place(&reference(0x100, [0.0; 3]), SCRIPT);
        assert_eq!(machine.activate(0x100, 0x14), Activation::HandledThenDefault);

        // Une référence sans bloc `OnActivate` laisse le moteur faire.
        let mute = plugin("scn S\nbegin GameMode\nend\n", &[]);
        let mut machine = Machine::load(&mute);
        machine.place(&reference(0x100, [0.0; 3]), SCRIPT);
        assert!(!machine.has_activation_handler(0x100));
        assert_eq!(machine.activate(0x100, 0x14), Activation::Default);
    }

    /// Le légat Lanius a deux blocs `OnActivate`, et ne félicite le joueur que dans le second. Le
    /// `Return` de l'un n'arrête pas l'autre.
    #[test]
    fn a_script_plays_every_block_of_an_event() {
        let esm = plugin("scn S\nshort n\nbegin OnActivate\nset n to n + 1\nreturn\nend\nbegin OnActivate\nset n to n + 10\nend\n", &["n"]);
        let mut machine = Machine::load(&esm);
        machine.place(&reference(0x100, [0.0; 3]), SCRIPT);
        machine.activate(0x100, 0x14);
        assert_eq!(machine.variable(0x100, 0), Value::Number(11.0));
    }

    /// `GetActionRef` et `IsActionRef` disent qui a activé. C'est par là que passent les 376
    /// `if IsActionRef player` du plugin.
    #[test]
    fn a_script_knows_who_activated_it() {
        let esm = plugin(
            "scn S\nshort bParLeJoueur\nbegin OnActivate\nset bParLeJoueur to IsActionRef player\nend\n",
            &["bParLeJoueur"],
        );
        let mut machine = Machine::load(&esm);
        machine.place(&reference(0x100, [0.0; 3]), SCRIPT);

        machine.activate(0x100, 0x14);
        assert_eq!(machine.variable(0x100, 0), Value::Number(1.0));

        machine.activate(0x100, 0x999);
        assert_eq!(machine.variable(0x100, 0), Value::ZERO);
    }

    /// Une référence en désigne une autre par son nom, et lit la variable de son script.
    #[test]
    fn a_script_reads_another_scripts_variable() {
        let mut esm = plugin(
            "scn S\nshort vu\nbegin GameMode\nset vu to MaQuete.iCompteur\nend\n",
            &["vu"],
        );
        esm.object_scripts.insert(QUEST, 0x9001);
        esm.scripts.insert(
            0x9001,
            Script {
                editor_id: "QScript".into(),
                kind: ScriptKind::Quest,
                source: "scn QScript\nshort iCompteur\nbegin GameMode\nset iCompteur to 7\nend\n".into(),
                variables: vec!["iCompteur".into()],
                indices: Vec::new(),
            },
        );
        esm.quests.insert(QUEST, Quest { start_enabled: true, ..quest(Vec::new()) });
        let mut machine = Machine::load(&esm);
        machine.place(&reference(0x100, [0.0; 3]), SCRIPT);

        // Deux tours : le premier fait tourner la quête, le second laisse l'objet la relire.
        machine.tick(here());
        machine.tick(here());
        assert_eq!(machine.variable(0x100, 0), Value::Number(7.0));
    }

    #[test]
    fn showmessage_delivers_the_text_of_the_message_record() {
        let mut esm = plugin("scn S\nbegin GameMode\nShowMessage LeMot\nend\n", &[]);
        esm.forms_by_name.insert("lemot".into(), 0x700);
        esm.messages.insert(0x700, "Vous avez trouvé une clé.".into());
        let mut machine = Machine::load(&esm);
        machine.place(&reference(0x100, [0.0; 3]), SCRIPT);

        machine.tick(here());
        assert_eq!(
            machine.drain_effects(),
            [Effect::Message("Vous avez trouvé une clé.".into())]
        );
    }

    /// Le liage n'accélère rien s'il se trompe de nom : on vérifie que la mesure de couverture
    /// compte bien des appels, et qu'elle voit les manques.
    #[test]
    fn the_report_measures_coverage_over_real_calls() {
        let esm = plugin(
            "scn S\nbegin GameMode\nRewardXP 10\nRewardKarma 5\nAddAchievement 1\nend\n",
            &[],
        );
        let machine = Machine::load(&esm);
        assert_eq!(machine.report.kept, 2);
        assert_eq!(machine.report.pending, 1);
    }
}
