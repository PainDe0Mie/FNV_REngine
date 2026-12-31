//! Les conversations : qui dit quoi, avec quelle voix, et ce que le joueur peut répondre.
//!
//! Deux façons de parler coexistent dans le jeu, et ce module les tient toutes deux :
//!
//! - **`SayTo`**, lancé par script : le personnage dit une réplique sans que rien ne s'ouvre. Le
//!   joueur la lit en sous-titre et garde la main. C'est tout le réveil chez Doc Mitchell —
//!   quinze répliques de `VCG01Intro`, dont chacune, une fois dite, lance la suivante par son
//!   propre code de fin (`DocMitchellREF.SayTo Player VCG01Intro`).
//! - **La conversation**, ouverte par `StartConversation` ou quand le joueur active quelqu'un :
//!   le menu de dialogue d'origine s'affiche, la réplique de salut (`GREETING`) se dit, puis le
//!   joueur choisit parmi les sujets qu'elle propose. Le test psychologique de Doc en est une,
//!   dont chaque réponse incrémente un compteur de la quête `VCG01Test`.
//!
//! Dans les deux cas, la réplique dite est **la première du sujet dont les conditions tiennent**,
//! sa quête étant en cours et la réplique n'ayant pas déjà été dite si elle ne se dit qu'une fois.
//!
//! Une troisième s'y ajoute, sans le joueur : **l'aparté**, où deux habitants se renvoient la parole.
//! Il n'ouvre rien et cède à tout : voir [`Dialogue::chat`].
//!
//! Le reste — avancer la quête, donner le Pip-Boy, ouvrir la porte — est dans le code des
//! répliques, que la machine de script exécute. Ce module ne connaît aucune quête.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use crate::audio::decode::{self, Clip};
use crate::formats::esm::dialogue::{Info, RunOn, info_flags, topic_kind};
use crate::formats::esm::EsmContents;
use crate::formats::lip;
use crate::vfs::VirtualFileSystem;

use super::script::Machine;

/// Ce que le jeu demande au son : lancer la voix d'une phrase, ou se taire.
pub enum Cue {
    Play(Option<Arc<Clip>>),
    Silence,
}

/// Un sujet proposé au joueur.
#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    pub topic: u32,
    pub(super) info: u32,
    pub text: String,
}

impl Choice {
    fn read(contents: &EsmContents, topic: u32, info: u32) -> Option<Self> {
        let prompt = &contents.infos.get(&info)?.prompt;
        let text = if prompt.is_empty() { &contents.topics.get(&topic)?.text } else { prompt };
        Some(Self { topic, info, text: text.clone() })
    }
}

/// La phrase qui se dit.
#[derive(Debug, Clone)]
pub struct Line {
    pub info: u32,
    pub response: usize,
    pub text: String,
    elapsed: f32,
    duration: f32,
    lip: Option<lip::Lip>,
    emotion: u32,
    intensity: i32,
}

/// Une phrase en train de se dire, pour ce que le corps en fait.
#[derive(Clone, Copy, Debug)]
pub struct Utterance {
    pub speaker: u32,
    pub target: u32,
    pub info: u32,
    /// Le rang de la phrase dans sa réplique.
    pub response: usize,
    pub emotion: u32,
    /// Ce qu'il en reste, en secondes.
    pub left: f32,
}

/// L'état du visage à cette image. La voix peut manquer alors que le
/// plugin indique tout de même une émotion pour le sous-titre.
#[derive(Clone, Copy, Debug, Default)]
pub struct Expression {
    pub voice: Option<lip::Weights>,
    pub emotion: u32,
    pub strength: f32,
}

impl Line {
    fn expression(&self) -> Expression {
        // Entrer et sortir de l'émotion avec la phrase pour éviter une
        // coupure entre deux répliques. La bouche suit sa propre courbe.
        let fade = (self.elapsed / 0.15).min((self.duration - self.elapsed) / 0.2).clamp(0., 1.);
        Expression {
            voice: self.lip.as_ref().and_then(|lip| lip.sample(self.elapsed)),
            emotion: self.emotion,
            strength: self.intensity.clamp(0, 100) as f32 * 0.01 * fade,
        }
    }
}

/// Une conversation en cours.
#[derive(Debug, Clone)]
pub struct Conversation {
    pub speaker: u32,
    pub target: u32,
    /// Le nom du locuteur, tel que le menu l'affiche.
    pub name: String,
    /// `true` si le menu de dialogue est ouvert ; `false` pour un `SayTo`, en sous-titre.
    pub menu: bool,
    pub line: Option<Line>,
    /// Les sujets offerts, quand personne ne parle.
    pub choices: Vec<Choice>,
    pub selected: usize,
    /// La réplique attend une de ces réponses : on ne s'en va pas sans la donner.
    imposed: bool,
}

/// Où en est un aparté.
#[derive(Debug, Clone, Default)]
struct Aside {
    /// Les répliques déjà dites : personne ne répète ce qu'on vient de lui dire.
    said: Vec<u32>,
}

/// Le plus de répliques qu'échangent deux habitants. Les suites que le plugin relie en comptent trois
/// chez les Kings et cinq au plus, à Nellis ; celles des enfants reviennent sur `HELLO`, et tourneraient
/// en rond.
const ASIDE_TURNS: usize = 6;

/// Le dialogue de la partie.
pub struct Dialogue {
    greeting: u32,
    /// Le sujet des phrases lancées à qui passe (`HELLO`).
    hello: u32,
    /// Les sujets qui s'affichent d'eux-mêmes, rangés par quête : on n'en examine que ceux des
    /// quêtes en cours, et non les 18 215 sujets du plugin à chaque ouverture du menu.
    by_quest: HashMap<u32, Vec<u32>>,
    /// Les sujets que des répliques ont fait connaître au joueur.
    known: HashSet<u32>,
    /// Les `SayTo` en attente : (locuteur, sujet, cible).
    pending: VecDeque<(u32, u32, u32)>,
    pub current: Option<Conversation>,
    /// `current` est un aparté entre deux habitants.
    aside: Option<Aside>,
    /// `current` est un cri de combat : tout le reste passe avant.
    shouting: bool,
    /// Ce que le son doit faire à la prochaine image.
    pub cue: Option<Cue>,
}

/// Seules les références voyagent avec la partie. La langue, la voix et le
/// mouvement des lèvres viennent de l'installation qui la reprend.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct DialogueSave {
    known: HashSet<u32>,
    pending: VecDeque<(u32, u32, u32)>,
    current: Option<SavedTurn>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct SavedTurn {
    speaker: u32,
    target: u32,
    menu: bool,
    line: Option<(u32, usize)>,
    choices: Vec<(u32, u32)>,
    selected: usize,
    #[serde(default)]
    imposed: bool,
}

/// Le texte affiché seul se lit à cette vitesse, en caractères par seconde, quand la phrase n'a
/// pas de voix enregistrée.
const READING_SPEED: f32 = 15.0;

pub(super) fn reading_time(text: &str) -> f32 {
    (text.chars().count() as f32 / READING_SPEED).clamp(2.0, 10.0)
}
/// Le souffle après une phrase dite, avant la suivante.
const PAUSE: f32 = 0.35;

impl Dialogue {
    pub fn new(contents: &EsmContents) -> Dialogue {
        let mut by_quest: HashMap<u32, Vec<u32>> = HashMap::new();
        for (&id, topic) in &contents.topics {
            if topic.kind != topic_kind::TOPIC || !topic.top_level {
                continue;
            }
            let quests: HashSet<u32> =
                topic.infos.iter().filter_map(|i| contents.infos.get(i)).map(|i| i.quest).collect();
            for quest in quests {
                by_quest.entry(quest).or_default().push(id);
            }
        }
        Dialogue {
            greeting: contents.forms_by_name.get("greeting").copied().unwrap_or(0),
            hello: contents.forms_by_name.get("hello").copied().unwrap_or(0),
            by_quest,
            known: HashSet::new(),
            pending: VecDeque::new(),
            current: None,
            aside: None,
            shouting: false,
            cue: None,
        }
    }

    pub(crate) fn snapshot(&self) -> Option<DialogueSave> {
        // Deux passants qui causent ne reprennent pas leur phrase au chargement, ni qui se bat son cri.
        let current = self.current.as_ref().filter(|_| self.aside.is_none() && !self.shouting);
        if current.is_none() && self.pending.is_empty() && self.known.is_empty() {
            return None;
        }
        Some(DialogueSave {
            known: self.known.clone(),
            pending: self.pending.clone(),
            current: current.map(|c| SavedTurn {
                speaker: c.speaker, target: c.target, menu: c.menu,
                line: c.line.as_ref().map(|l| (l.info, l.response)),
                choices: c.choices.iter().map(|v| (v.topic, v.info)).collect(),
                selected: c.selected,
                imposed: c.imposed,
            }),
        })
    }

    /// Un choix déjà offert ne doit pas relancer les tirages de ses conditions.
    /// Une phrase reprend au début de son audio, sans rejouer le script de début.
    pub(crate) fn restore(
        &mut self, saved: DialogueSave, contents: &EsmContents, machine: &mut Machine, vfs: &VirtualFileSystem,
    ) {
        self.known = saved.known;
        self.known.retain(|id| contents.topics.contains_key(id));
        self.pending = saved.pending;
        self.pending.retain(|&(who, topic, _)| machine.can_target(who) && contents.topics.contains_key(&topic));
        let Some(turn) = saved.current else { return };
        let speaker = turn.speaker;
        if machine.base_of(speaker) == 0 || !machine.can_target(speaker) {
            return;
        }
        let mut choices = Vec::new();
        let mut selected = 0;
        for (i, (topic, info)) in turn.choices.into_iter().enumerate() {
            if contents.topics.get(&topic).is_some_and(|t| t.infos.contains(&info))
                && let Some(choice) = Choice::read(contents, topic, info)
            {
                if i == turn.selected {
                    selected = choices.len();
                }
                choices.push(choice);
            }
        }
        if turn.line.is_none() && (choices.is_empty() || !turn.menu) {
            return;
        }
        self.current = Some(Conversation {
            speaker, target: turn.target, name: speaker_name(machine, speaker),
            menu: turn.menu, line: None, choices, selected, imposed: turn.imposed,
        });
        if let Some((info, response)) = turn.line
            && (!machine.said(info) || !self.speak(info, response, contents, machine, vfs))
        {
            self.end(machine);
            return;
        }
        machine.set_talking(speaker);
    }

    /// Le menu de dialogue est-il ouvert ? Le jeu est alors en mode menu : les scripts de
    /// `GameMode` ne tournent plus, et les minuteries de quête attendent.
    pub fn menu_open(&self) -> bool {
        self.current.as_ref().is_some_and(|c| c.menu)
    }

    /// Le sous-titre d'un `SayTo` : nom du locuteur et phrase.
    pub fn subtitle(&self) -> Option<(&str, &str)> {
        let conversation = self.current.as_ref().filter(|c| !c.menu)?;
        let line = conversation.line.as_ref()?;
        Some((conversation.name.as_str(), line.text.as_str()))
    }

    /// Le locuteur est une référence placée, plusieurs habitants pouvant
    /// partager le même visage. Au choix d'une réponse, personne ne parle.
    pub fn expression(&self) -> Option<(u32, Expression)> {
        let current = self.current.as_ref()?;
        Some((current.speaker, current.line.as_ref()?.expression()))
    }

    /// Celui à qui le joueur parle, y compris pendant qu'il choisit sa réponse et que tout le monde se tait.
    pub fn partner(&self) -> Option<u32> {
        self.current.as_ref().filter(|c| c.menu).map(|c| c.speaker)
    }

    /// La phrase qui se dit en ce moment, et par qui.
    pub fn utterance(&self) -> Option<Utterance> {
        let current = self.current.as_ref()?;
        let line = current.line.as_ref()?;
        Some(Utterance {
            speaker: current.speaker,
            target: current.target,
            info: line.info,
            response: line.response,
            emotion: line.emotion,
            left: line.duration - line.elapsed,
        })
    }

    /// Fait parler deux habitants entre eux : `speaker` salue `other`, qui lui répond, et ainsi de
    /// suite. Rend `false` si quelqu'un parle déjà ou si `speaker` n'a rien à lui dire.
    ///
    /// Le salut est un `HELLO`, le même sujet que pour le joueur : la Confrérie de l'Acier y salue
    /// chacun par son grade (« Paladin. », « Salutations, Aîné. »), ce que nulle réplique ne ferait
    /// pour le joueur. 27 de ces saluts nomment les sujets de la réponse ; à un Kings qui demande
    /// « Alors, des projets ? », l'autre dit les siens.
    ///
    /// Après un salut sans suite, l'autre rend le sien, et l'on se quitte là. Ce dernier point est une
    /// approximation : nous ne savons pas comment l'exécutable enchaîne quand le plugin ne dit rien.
    pub fn chat(&mut self, speaker: u32, other: u32, contents: &EsmContents, machine: &mut Machine, vfs: &VirtualFileSystem) -> bool {
        if self.current.is_some() || !self.pending.is_empty() {
            return false;
        }
        self.aside = Some(Aside::default());
        let spoke = self
            .pick_aside(self.hello, speaker, other, contents, machine)
            .is_some_and(|id| self.take_turn(speaker, other, id, contents, machine, vfs));
        if !spoke {
            self.aside = None;
        }
        spoke
    }

    /// Les deux habitants en aparté : celui qui parle, et celui qui écoute.
    pub fn aside(&self) -> Option<(u32, u32)> {
        self.aside.as_ref().and(self.current.as_ref()).map(|c| (c.speaker, c.target))
    }

    /// Celui dont la voix vient de l'endroit où il est : ni une conversation avec le joueur, ni une réplique
    /// de quête, qu'il doit entendre où qu'il soit.
    pub fn from_afar(&self) -> Option<u32> {
        let current = self.current.as_ref()?;
        (self.aside.is_some() || self.shouting).then_some(current.speaker)
    }

    /// `AddTopic` : un sujet que le joueur pourra désormais aborder.
    pub fn learn(&mut self, topic: u32) {
        self.known.insert(topic);
    }

    /// Coupe court à l'aparté, au milieu d'un mot s'il le faut.
    pub fn break_off(&mut self, machine: &mut Machine) {
        if self.aside.is_some() || self.shouting {
            self.end(machine);
        }
    }

    /// Une réplique que `speaker` peut dire à un autre habitant.
    fn pick_aside(&self, topic: u32, speaker: u32, other: u32, contents: &EsmContents, machine: &mut Machine) -> Option<u32> {
        let said = self.aside.as_ref().map_or(&[][..], |a| &a.said);
        let heard = |info: &Info| said.iter().filter_map(|id| contents.infos.get(id)).any(|past| same_words(past, info));
        let player = machine.player_form();
        self.pick_among(topic, speaker, other, contents, machine, &|_, info| suits_aside(info, player) && !heard(info))
    }

    fn take_turn(&mut self, speaker: u32, other: u32, id: u32, contents: &EsmContents, machine: &mut Machine, vfs: &VirtualFileSystem) -> bool {
        if let Some(aside) = self.aside.as_mut() {
            aside.said.push(id);
        }
        self.current = Some(Conversation {
            speaker,
            target: other,
            name: speaker_name(machine, speaker),
            menu: false,
            line: None,
            choices: Vec::new(),
            selected: 0,
            imposed: false,
        });
        if self.begin(id, contents, machine, vfs) {
            return true;
        }
        self.end(machine);
        false
    }

    /// Dans un aparté, à l'autre de parler. Rend `false` quand tout est dit.
    fn answer(&mut self, links: &[u32], contents: &EsmContents, machine: &mut Machine, vfs: &VirtualFileSystem) -> bool {
        let (Some(aside), Some(current)) = (&self.aside, &self.current) else { return false };
        let (speaker, other, turns) = (current.speaker, current.target, aside.said.len());
        let hello = [self.hello];
        let topics = match links {
            [] if turns == 1 => &hello[..],
            links => links,
        };
        if turns >= ASIDE_TURNS {
            return false;
        }
        let ready: Vec<u32> = topics.iter().filter_map(|&topic| self.pick_aside(topic, other, speaker, contents, machine)).collect();
        machine.draw(&ready).is_some_and(|id| self.take_turn(other, speaker, id, contents, machine, vfs))
    }

    /// Range un `SayTo` : il se dira quand la phrase en cours sera finie.
    pub fn say(&mut self, speaker: u32, topic: u32, target: u32) {
        self.pending.push_back((speaker, topic, target));
    }

    /// Ouvre une conversation sur `topic`, ou sur la salutation.
    pub fn converse(
        &mut self,
        speaker: u32,
        target: u32,
        topic: u32,
        contents: &EsmContents,
        machine: &mut Machine,
        vfs: &VirtualFileSystem,
    ) -> bool {
        if self.menu_open() {
            return false;
        }
        let topic = if topic != 0 { topic } else { self.greeting };
        (self.aside, self.shouting) = (None, false);
        self.current = Some(Conversation {
            speaker,
            target,
            name: speaker_name(machine, speaker),
            menu: true,
            line: None,
            choices: Vec::new(),
            selected: 0,
            imposed: false,
        });
        if self.start(topic, contents, machine, vfs) {
            return true;
        }
        // Rien à dire pour ce sujet : la liste des sujets, ou rien du tout.
        self.offer_topics(contents, machine);
        if self.current.as_ref().is_some_and(|c| c.choices.is_empty()) {
            self.end(machine);
            return false;
        }
        true
    }

    /// Avance le temps : la phrase en cours se termine-t-elle, un `SayTo` attend-il ?
    pub fn update(&mut self, dt: f32, contents: &EsmContents, machine: &mut Machine, vfs: &VirtualFileSystem) {
        // Une quête a quelque chose à faire dire : les bavards se taisent.
        if !self.pending.is_empty() {
            self.break_off(machine);
        }
        let mut finished = false;
        if let Some(line) = self.current.as_mut().and_then(|c| c.line.as_mut()) {
            line.elapsed += dt;
            finished = line.elapsed >= line.duration;
        }
        if finished {
            self.next(contents, machine, vfs);
        }
        let speaking = self.current.as_ref().is_some_and(|c| c.line.is_some());
        if speaking {
            return;
        }
        // Un `SayTo` attend : il se dit dans la conversation ouverte avec le même personnage,
        // ou en sous-titre s'il n'y en a pas.
        while let Some(&(speaker, topic, target)) = self.pending.front() {
            match &self.current {
                Some(c) if c.speaker != speaker => return,
                Some(_) => {}
                None => {
                    self.current = Some(Conversation {
                        speaker,
                        target,
                        name: speaker_name(machine, speaker),
                        menu: false,
                        line: None,
                        choices: Vec::new(),
                        selected: 0,
                        imposed: false,
                    });
                }
            }
            self.pending.pop_front();
            if self.start(topic, contents, machine, vfs) {
                return;
            }
            if !self.menu_open() {
                self.end(machine);
                // Rien à dire n'est pas un silence sans fin : le script reprend la main, sans quoi le
                // diaporama de la fin s'arrête sur la première communauté dont le sort n'est pas écrit.
                machine.has_spoken(speaker, topic);
            }
        }
    }

    /// Passe la phrase en cours, comme un clic dans le jeu.
    pub fn skip(&mut self, contents: &EsmContents, machine: &mut Machine, vfs: &VirtualFileSystem) {
        if self.current.as_ref().is_some_and(|c| c.line.is_some()) {
            self.next(contents, machine, vfs);
        }
    }

    pub fn select(&mut self, delta: i32) {
        if let Some(c) = self.current.as_mut().filter(|c| c.line.is_none() && !c.choices.is_empty()) {
            c.selected = (c.selected as i32 + delta).rem_euclid(c.choices.len() as i32) as usize;
        }
    }

    pub fn hover(&mut self, index: usize) {
        if let Some(c) = self.current.as_mut().filter(|c| index < c.choices.len()) {
            c.selected = index;
        }
    }

    /// Le joueur choisit le sujet en surbrillance.
    pub fn choose(&mut self, contents: &EsmContents, machine: &mut Machine, vfs: &VirtualFileSystem) {
        // La réplique est tirée quand la liste s'affiche : un second tirage pourrait en dire une
        // autre que celle dont le joueur a lu l'accroche.
        let Some(info) = self
            .current
            .as_ref()
            .filter(|c| c.line.is_none())
            .and_then(|c| c.choices.get(c.selected))
            .map(|choice| choice.info)
        else {
            return;
        };
        if let Some(c) = self.current.as_mut() {
            c.choices.clear();
        }
        if !self.begin(info, contents, machine, vfs) {
            self.offer_topics(contents, machine);
        }
    }

    /// Quitte la conversation avec Tab, seulement quand on a la main et que rien n'attend de réponse.
    ///
    /// M. House prend le Jeton de platine, puis attend une réponse : ses trois répliques lancent l'étape 25 de
    /// sa quête, et aucune ne se redit. S'en aller là condamnait toute son histoire.
    pub fn leave(&mut self, machine: &mut Machine) {
        if self.current.as_ref().is_some_and(|c| c.menu && c.line.is_none() && !(c.imposed && !c.choices.is_empty())) {
            self.end(machine);
        }
    }

    /// Celui qui se bat ne bavarde plus, fût-il au milieu d'un mot : 33 scripts lancent un combat depuis une
    /// réplique. La phrase en cours d'un aparté, elle, se finit d'elle-même.
    pub fn break_for_combat(&mut self, machine: &mut Machine) {
        let player = machine.player_form();
        let fights = |who: u32| who != player && machine.combat_target(who) == Some(player);
        if self.current.as_ref().is_some_and(|c| c.menu && fights(c.speaker)) {
            self.end(machine);
        }
    }

    // --- Rouages ---------------------------------------------------------------------------

    /// La réplique qui se dirait : la première du sujet dont tout tient, ou une au hasard du
    /// groupe qu'elle ouvre.
    ///
    /// 2 290 des 5 300 salutations du jeu et 1 014 des 1 074 `HELLO` sont tirées au sort. Prendre
    /// toujours la première faisait dire la même phrase à toute une ville. Un groupe s'arrête à
    /// sa marque de fin, à la première réplique ordinaire, ou à la quête suivante : les
    /// salutations de remplissage ne se mêlent pas à celles d'un personnage.
    fn pick(&self, topic: u32, speaker: u32, target: u32, contents: &EsmContents, machine: &mut Machine) -> Option<u32> {
        self.pick_among(topic, speaker, target, contents, machine, &|_, _| true)
    }

    /// `speaker` a-t-il quelque chose à répondre au joueur sur ce sujet ?
    pub fn answers(&self, topic: u32, speaker: u32, contents: &EsmContents, machine: &mut Machine) -> bool {
        self.pick(topic, speaker, machine.player_form(), contents, machine).is_some()
    }

    /// La même, parmi les seules répliques que `keep` retient.
    fn pick_among(
        &self, topic: u32, speaker: u32, target: u32, contents: &EsmContents, machine: &mut Machine, keep: &dyn Fn(u32, &Info) -> bool,
    ) -> Option<u32> {
        let topic = contents.topics.get(&topic)?;
        // Une quête vaut pour toutes ses répliques, qui se suivent : on ne l'interroge qu'une fois.
        let mut open: HashMap<u32, bool> = HashMap::new();
        let mut drawn = Vec::new();
        let mut group = 0;
        for &id in &topic.infos {
            let Some(info) = contents.infos.get(&id) else { continue };
            let random = info.has(info_flags::RANDOM);
            if !drawn.is_empty() && (!random || info.quest != group) {
                break;
            }
            let quest = info.quest;
            let allowed = match open.get(&quest) {
                Some(&allowed) => allowed,
                None => {
                    let allowed = quest == 0
                        || machine.quest_running(quest)
                            && contents.quest_conditions.get(&quest).is_none_or(|c| machine.holds(c, speaker, target));
                    open.insert(quest, allowed);
                    allowed
                }
            };
            let held = allowed
                && keep(id, info)
                && !(info.has(info_flags::SAY_ONCE) && machine.said(id))
                && machine.holds(&info.conditions, speaker, target);
            if held && !random {
                return Some(id);
            }
            if held {
                group = quest;
                drawn.push(id);
            }
            if info.has(info_flags::RANDOM_END) && !drawn.is_empty() {
                break;
            }
        }
        machine.draw(&drawn)
    }

    /// Lance une phrase à quelqu'un qui passe, sans ouvrir de conversation. Rend `false` si
    /// quelqu'un parle déjà ou si `speaker` n'a rien à dire.
    pub fn hail(&mut self, speaker: u32, target: u32, contents: &EsmContents, machine: &mut Machine, vfs: &VirtualFileSystem) -> bool {
        if self.current.is_some() || !self.pending.is_empty() {
            return false;
        }
        let Some(id) = self.pick(self.hello, speaker, target, contents, machine) else { return false };
        // Une réplique qui ouvre des choix est le début d'une vraie conversation, que le joueur
        // n'a pas demandée.
        if contents.infos.get(&id).is_none_or(|info| !info.choices.is_empty()) {
            return false;
        }
        self.current = Some(Conversation {
            speaker,
            target,
            name: speaker_name(machine, speaker),
            menu: false,
            line: None,
            choices: Vec::new(),
            selected: 0,
            imposed: false,
        });
        if self.begin(id, contents, machine, vfs) {
            return true;
        }
        self.end(machine);
        false
    }

    /// Un cri de combat. Rend `false` si quelqu'un parle déjà ou si `speaker` n'a rien à crier. Un aparté
    /// s'interrompt pour lui, et un `last` mot coupe le cri d'un autre.
    #[allow(clippy::too_many_arguments)]
    pub fn shout(
        &mut self, speaker: u32, topic: u32, target: u32, last: bool, contents: &EsmContents, machine: &mut Machine, vfs: &VirtualFileSystem,
    ) -> bool {
        let yields = self.aside.is_some() || self.shouting && last;
        if self.current.is_some() && !yields || !self.pending.is_empty() {
            return false;
        }
        let Some(id) = self.pick(topic, speaker, target, contents, machine) else { return false };
        self.break_off(machine);
        self.current = Some(Conversation {
            speaker,
            target,
            name: speaker_name(machine, speaker),
            menu: false,
            line: None,
            choices: Vec::new(),
            selected: 0,
            imposed: false,
        });
        self.shouting = true;
        if self.begin(id, contents, machine, vfs) {
            return true;
        }
        self.end(machine);
        false
    }

    /// Commence la réplique du sujet, et dit s'il y en avait une.
    fn start(&mut self, topic: u32, contents: &EsmContents, machine: &mut Machine, vfs: &VirtualFileSystem) -> bool {
        let Some((speaker, target)) = self.current.as_ref().map(|c| (c.speaker, c.target)) else { return false };
        let Some(id) = self.pick(topic, speaker, target, contents, machine) else { return false };
        self.begin(id, contents, machine, vfs)
    }

    /// Commence une réplique précise.
    fn begin(&mut self, id: u32, contents: &EsmContents, machine: &mut Machine, vfs: &VirtualFileSystem) -> bool {
        let Some(speaker) = self.current.as_ref().map(|c| c.speaker) else { return false };
        // Un « Salut. » lancé en passant n'est pas une conversation : `GetTalkedToPC` reste faux, et
        // la première vraie rencontre garde ses présentations.
        let passing = self.aside.is_some()
            || self.shouting
            || self.hello != 0 && contents.infos.get(&id).is_some_and(|info| info.topic == self.hello);
        machine.mark_said(id, if passing { 0 } else { speaker });
        machine.set_talking(speaker);
        machine.run_info(id, false, speaker);
        self.speak(id, 0, contents, machine, vfs)
    }

    /// Fait dire la phrase `response` de la réplique.
    fn speak(&mut self, id: u32, response: usize, contents: &EsmContents, machine: &Machine, vfs: &VirtualFileSystem) -> bool {
        let Some(info) = contents.infos.get(&id) else { return false };
        let Some(phrase) = info.responses.get(response) else { return false };
        let Some(conversation) = self.current.as_mut() else { return false };
        let path = voice(contents, machine, conversation.speaker, id, phrase.number);
        let clip = path.as_deref().and_then(|path| vfs.read(path).ok())
            .and_then(|bytes| decode::decode(&bytes));
        // La durée de lecture d'un sous-titre sans voix ne donne aucune
        // indication sur le rythme de ses syllabes.
        let lip = clip.as_ref().and_then(|_| {
            let stem = path.as_deref()?.strip_suffix(".ogg")?;
            lip::parse(&vfs.read(&format!("{stem}.lip")).ok()?)
        });
        let duration = match &clip {
            Some(clip) => clip.seconds() + PAUSE,
            None => reading_time(&phrase.text),
        };
        conversation.line = Some(Line {
            info: id, response, text: phrase.text.clone(), elapsed: 0.0, duration,
            lip, emotion: phrase.emotion, intensity: phrase.intensity,
        });
        conversation.choices.clear();
        self.cue = Some(Cue::Play(clip));
        true
    }

    /// La phrase est dite : la suivante, ou la fin de la réplique.
    fn next(&mut self, contents: &EsmContents, machine: &mut Machine, vfs: &VirtualFileSystem) {
        let Some(line) = self.current.as_mut().and_then(|c| c.line.take()) else { return };
        if self.speak(line.info, line.response + 1, contents, machine, vfs) {
            return;
        }
        self.cue = Some(Cue::Silence);
        let Some(info) = contents.infos.get(&line.info) else { return };
        let speaker = self.current.as_ref().map_or(0, |c| c.speaker);
        self.known.extend(info.adds.iter().copied());
        machine.run_info(line.info, true, speaker);
        if !self.menu_open() {
            machine.has_spoken(speaker, info.topic);
        }

        // Une relance : le locuteur continue sans attendre.
        let (target, menu) = self.current.as_ref().map_or((0, false), |c| (c.target, c.menu));
        for &next in &info.follow_ups {
            let Some(follow) = contents.infos.get(&next) else { continue };
            if follow.has(info_flags::SAY_ONCE) && machine.said(next) {
                continue;
            }
            if machine.holds(&follow.conditions, speaker, target) && self.begin(next, contents, machine, vfs) {
                return;
            }
        }

        if self.shouting {
            return self.end(machine);
        }
        // Presque tous les `HELLO` portent la marque d'adieu, même ceux qui nomment leur réponse : elle
        // ne vaut que pour le menu du joueur.
        if self.aside.is_some() {
            if !self.answer(&info.choices, contents, machine, vfs) {
                self.end(machine);
            }
            return;
        }
        if info.has(info_flags::GOODBYE) {
            if menu || self.pending.is_empty() {
                self.end(machine);
            }
            return;
        }
        // Ce qui se dit à un autre habitant n'attend rien du joueur. Jerry du 188 cherche ses rimes tout
        // seul, et chacune de ses 7 phrases en nomme une autre : elles lui auraient ouvert un menu.
        let to_player = menu || target == 0 || target == machine.player_form();
        if to_player && !info.choices.is_empty() {
            let choices = self.offer(&info.choices, contents, machine);
            if let Some(c) = self.current.as_mut() {
                c.imposed = !choices.is_empty();
                // Des réponses à choisir ouvrent le menu, même après un `SayTo`.
                c.menu |= !choices.is_empty();
                c.choices = choices;
                c.selected = 0;
            }
            if self.current.as_ref().is_some_and(|c| !c.choices.is_empty()) {
                return;
            }
        }
        match menu {
            // Un `SayTo` du même personnage a pu être demandé par le code de fin : il prendra
            // la suite dans cette conversation.
            true if self.pending.front().is_some_and(|p| p.0 == speaker) => {}
            true => {
                self.offer_topics(contents, machine);
                if self.current.as_ref().is_some_and(|c| c.choices.is_empty()) {
                    self.end(machine);
                }
            }
            false if self.pending.front().is_some_and(|p| p.0 == speaker) => {}
            false => self.end(machine),
        }
    }

    /// Les sujets parmi `topics` qui ont quelque chose à dire.
    fn offer(&self, topics: &[u32], contents: &EsmContents, machine: &mut Machine) -> Vec<Choice> {
        let Some((speaker, target)) = self.current.as_ref().map(|c| (c.speaker, c.target)) else { return Vec::new() };
        topics
            .iter()
            .filter_map(|&topic| {
                let info = self.pick(topic, speaker, target, contents, machine)?;
                Choice::read(contents, topic, info)
            })
            .collect()
    }

    /// La liste des sujets de la conversation : ceux que le joueur connaît et ceux qui
    /// s'affichent d'eux-mêmes, des quêtes en cours.
    fn offer_topics(&mut self, contents: &EsmContents, machine: &mut Machine) {
        let mut topics: Vec<u32> = self.known.iter().copied().collect();
        for (quest, list) in &self.by_quest {
            if *quest == 0 || machine.quest_running(*quest) {
                topics.extend(list.iter().copied());
            }
        }
        topics.retain(|t| *t != self.greeting && contents.topics.get(t).is_some_and(|t| t.kind == topic_kind::TOPIC));
        topics.sort_by(|a, b| {
            let (a, b) = (&contents.topics[a], &contents.topics[b]);
            b.priority.total_cmp(&a.priority).then_with(|| a.text.cmp(&b.text))
        });
        topics.dedup();
        let choices = self.offer(&topics, contents, machine);
        if let Some(c) = self.current.as_mut() {
            c.imposed = false;
            c.choices = choices;
            c.selected = 0;
        }
    }

    fn end(&mut self, machine: &mut Machine) {
        self.current = None;
        self.aside = None;
        self.shouting = false;
        self.cue = Some(Cue::Silence);
        machine.set_talking(0);
    }
}

/// Une réplique que l'on peut dire à un autre que le joueur.
///
/// 165 des 1 074 `HELLO` interrogent le joueur lui-même : sa réputation, son sexe, sa race, ou s'il a
/// déjà parlé à celui-ci. Leurs conditions tiendraient aussi face à un voisin, et un garde de la RNC
/// féliciterait le cuisinier de ses exploits. Celles qui ne se disent qu'une fois l'attendent aussi :
/// 33, dont 14 font avancer une quête. Une quinzaine n'a qu'un espace pour texte.
fn suits_aside(info: &Info, player: u32) -> bool {
    /// `GetTalkedToPC`, `GetPCIsRace`, `GetPCIsSex`, `GetReputation`, `GetReputationPct`.
    const OF_PLAYER: [u16; 5] = [50, 130, 131, 573, 575];
    !info.has(info_flags::SAY_ONCE)
        && info.responses.first().is_some_and(|phrase| phrase.text.chars().any(char::is_alphanumeric))
        && !info.conditions.iter().any(|c| OF_PLAYER.contains(&c.function) || c.run_on == RunOn::Reference(player))
}

fn same_words(a: &Info, b: &Info) -> bool {
    a.responses.iter().map(|r| &r.text).eq(b.responses.iter().map(|r| &r.text))
}

fn speaker_name(machine: &Machine, speaker: u32) -> String {
    machine.known_as(speaker).unwrap_or_default().to_string()
}

/// Le chemin du fichier de voix d'une phrase.
///
/// `sound\voice\<plugin>\<type de voix>\<quête>_<sujet>_<réplique>_<phrase>.ogg`, les noms en
/// minuscules. La quête et le sujet partagent 25 caractères. La limite de 10 pour la quête
/// ne s'applique qu'en cas de dépassement. La poser d'office masquait 11 819 fichiers de voix
/// sur les 52 609 rattachés à une réponse dans l'archive française, dont 121 annonces radio.
pub fn voice(contents: &EsmContents, machine: &Machine, speaker: u32, info: u32, number: u8) -> Option<String> {
    let own = machine.facts_of(machine.voice_behind(speaker)).map(|facts| facts.voice);
    let voice = own.or_else(|| contents.talkers.get(&machine.base_of(speaker)).copied()).filter(|&voice| voice != 0)?;
    voice_path(contents, voice, info, number)
}

pub(super) fn voice_path(contents: &EsmContents, voice: u32, info: u32, number: u8) -> Option<String> {
    let folder = contents.voice_types.get(&voice)?.to_lowercase();
    let entry = contents.infos.get(&info)?;
    let quest = contents.quests.get(&entry.quest).map(|q| q.editor_id.to_lowercase()).unwrap_or_default();
    let topic = contents.topics.get(&entry.topic).map(|t| t.editor_id.to_lowercase()).unwrap_or_default();
    let (quest, topic) = truncate_names(&quest, &topic);
    let (plugin, info) = contents.filed_under(info);
    Some(format!("sound\\voice\\{plugin}\\{folder}\\{quest}_{topic}_{info:08x}_{number}.ogg"))
}

fn truncate_names(quest: &str, topic: &str) -> (String, String) {
    if quest.chars().count() + topic.chars().count() <= 25 {
        return (quest.to_owned(), topic.to_owned());
    }
    let quest: String = quest.chars().take(10).collect();
    let room = 25usize.saturating_sub(quest.chars().count());
    (quest, topic.chars().take(room).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conversation() -> (EsmContents, Machine, Dialogue) {
        use crate::formats::esm::{Info, Topic, dialogue::Response};
        let mut esm = EsmContents::default();
        esm.forms_by_name.insert("jeton".into(), 99);
        for (topic, info) in [(1, 11), (2, 12), (3, 13)] {
            esm.topics.insert(topic, Topic {
                text: format!("Sujet {topic}"), infos: vec![info], ..Default::default()
            });
            esm.infos.insert(info, Info {
                topic, responses: vec![Response { text: format!("Texte {info}"), ..Default::default() }],
                ..Default::default()
            });
        }
        let opening = esm.infos.get_mut(&11).unwrap();
        opening.choices = vec![2, 3];
        opening.adds = vec![2];
        opening.begin = "player.AddItem Jeton 1".into();
        opening.end = "player.AddItem Jeton 2".into();
        let mut machine = Machine::load(&esm);
        let player = machine.player_form();
        let mut d = Dialogue::new(&esm);
        assert!(d.snapshot().is_none());
        assert!(d.converse(player, player, 1, &esm, &mut machine, &VirtualFileSystem::default()));
        (esm, machine, d)
    }

    #[test]
    fn an_expected_answer_cannot_be_walked_away_from() {
        let (esm, mut machine, mut dialogue) = conversation();
        dialogue.skip(&esm, &mut machine, &VirtualFileSystem::default());
        dialogue.leave(&mut machine);
        assert!(dialogue.menu_open(), "la réplique attend une réponse");
        dialogue.current.as_mut().unwrap().imposed = false;
        dialogue.leave(&mut machine);
        assert!(!dialogue.menu_open());
    }

    #[test]
    fn a_line_resumes_without_repeating_its_script() {
        let (esm, mut machine, mut dialogue) = conversation();
        let vfs = VirtualFileSystem::default();
        let player = machine.player_form();
        dialogue.say(player, 2, player);
        let mut after = Dialogue::new(&esm);
        after.restore(dialogue.snapshot().unwrap(), &esm, &mut machine, &vfs);
        assert_eq!(after.pending.front(), Some(&(player, 2, player)));
        assert_eq!(machine.player().inventory.get(&99), Some(&1));
        assert_eq!(after.current.as_ref().unwrap().line.as_ref().unwrap().info, 11);
        after.skip(&esm, &mut machine, &vfs);
        assert_eq!(machine.player().inventory.get(&99), Some(&3));
    }

    #[test]
    fn a_saved_choice_keeps_its_selection_and_reads_the_current_language() {
        let (mut esm, mut machine, mut dialogue) = conversation();
        let vfs = VirtualFileSystem::default();
        dialogue.skip(&esm, &mut machine, &vfs);
        dialogue.select(1);
        let data = serde_json::to_string(&dialogue.snapshot().unwrap()).unwrap();
        assert!(!data.contains("Sujet"));
        esm.infos.get_mut(&13).unwrap().prompt = "Réponse".into();
        let mut after = Dialogue::new(&esm);
        after.restore(serde_json::from_str(&data).unwrap(), &esm, &mut machine, &vfs);
        assert!(after.known.contains(&2));
        let current = after.current.as_ref().unwrap();
        assert_eq!(current.selected, 1);
        assert_eq!(current.choices[1].text, "Réponse");
        after.choose(&esm, &mut machine, &vfs);
        assert!(machine.said(13) && !machine.said(12));

        // Un sujet disparu ne décale pas la sélection. Sans réponse, aucun menu bloqué.
        esm.topics.remove(&2);
        let mut fewer = Dialogue::new(&esm);
        fewer.restore(serde_json::from_str(&data).unwrap(), &esm, &mut machine, &vfs);
        let current = fewer.current.unwrap();
        assert_eq!(current.choices[current.selected].topic, 3);
        esm.topics.remove(&3);
        let mut empty = Dialogue::new(&esm);
        empty.restore(serde_json::from_str(&data).unwrap(), &esm, &mut machine, &vfs);
        assert!(empty.current.is_none());
    }

    /// La quête d'abord, ses conditions ensuite, puis le tirage dans le groupe que la première
    /// réplique tenue ouvre.
    #[test]
    fn a_quest_keeps_its_lines_and_a_random_group_varies() {
        use crate::formats::esm::{Info, Quest, Topic, dialogue::{Compare, Condition, Operand, Response, RunOn}};
        let mut esm = EsmContents::default();
        esm.forms_by_name.insert("hello".into(), 1);
        for (quest, voice) in [(50, 1.0), (51, 0.0)] {
            esm.quests.insert(quest, Quest {
                editor_id: String::new(), name: String::new(), script: 0, start_enabled: true, repeats: false, priority: 0, delay: 5.0,
                stages: Vec::new(), objectives: Vec::new(),
            });
            // GetIsID : le joueur est bien lui-même, donc seul « vaut 1 » tient.
            esm.quest_conditions.insert(quest, vec![Condition {
                function: 72, params: [7, 0], compare: Compare::Equal, operand: Operand::Number(voice),
                run_on: RunOn::Subject, or: false,
            }]);
        }
        let random = info_flags::RANDOM;
        let lines = [(20, 51, 0), (21, 50, random), (22, 50, random), (23, 50, random | info_flags::RANDOM_END), (24, 50, 0)];
        esm.topics.insert(1, Topic { infos: lines.iter().map(|l| l.0).collect(), ..Default::default() });
        for (id, quest, flags) in lines {
            esm.infos.insert(id, Info { topic: 1, quest, flags, responses: vec![Response::default()], ..Default::default() });
        }
        let mut machine = Machine::load(&esm);
        let player = machine.player_form();
        esm.quest_conditions.values_mut().for_each(|c| c[0].params[0] = machine.base_of(player));
        let mut dialogue = Dialogue::new(&esm);
        let drawn: HashSet<u32> = (0..200).filter_map(|_| dialogue.pick(1, player, player, &esm, &mut machine)).collect();
        assert_eq!(drawn, HashSet::from([21, 22, 23]));

        // Un mot en passant n'ouvre aucun menu, ne coupe personne et ne vaut pas une rencontre.
        let vfs = VirtualFileSystem::default();
        assert!(dialogue.hail(player, player, &esm, &mut machine, &vfs));
        assert!(!dialogue.menu_open() && !machine.player().talked.contains(&player));
        assert!(!dialogue.hail(player, player, &esm, &mut machine, &vfs));
    }

    #[test]
    fn a_shout_yields_to_quests_and_to_the_dying() {
        let (esm, mut machine, mut dialogue) = neighbours();
        let vfs = VirtualFileSystem::default();
        let shout = |d: &mut Dialogue, m: &mut Machine, who, last| d.shout(who, 2, 41, last, &esm, m, &vfs);
        // Un aparté se tait devant un cri, et la réponse qu'il appelle n'ouvre aucun menu.
        assert!(dialogue.chat(40, 41, &esm, &mut machine, &vfs));
        assert!(shout(&mut dialogue, &mut machine, 40, false));
        assert_eq!((dialogue.aside(), dialogue.from_afar()), (None, Some(40)));
        assert!(!machine.player().talked.contains(&40), "un cri n'est pas une rencontre");
        // Un seul crie à la fois, sauf celui qui meurt.
        assert!(!shout(&mut dialogue, &mut machine, 42, false));
        assert!(shout(&mut dialogue, &mut machine, 42, true));
        assert_eq!(dialogue.from_afar(), Some(42));
        dialogue.update(60.0, &esm, &mut machine, &vfs);
        assert!(dialogue.current.is_none(), "le cri fini, plus personne ne parle");
        // Une réplique de quête le coupe, et ne se laisse pas couper.
        assert!(shout(&mut dialogue, &mut machine, 40, false));
        dialogue.say(43, 3, machine.player_form());
        dialogue.update(0.01, &esm, &mut machine, &vfs);
        assert_eq!((dialogue.current.as_ref().map(|c| c.speaker), dialogue.from_afar()), (Some(43), None));
        assert!(!shout(&mut dialogue, &mut machine, 40, true));
    }

    /// Deux voisins (40 et 41) et de quoi se dire : un salut qui appelle une réponse, un salut réservé
    /// au joueur, et un autre qu'on ne dit qu'une fois.
    fn neighbours() -> (EsmContents, Machine, Dialogue) {
        use crate::formats::esm::{Topic, dialogue::{Compare, Condition, Operand, Response}};
        let mut esm = EsmContents::default();
        esm.forms_by_name.insert("hello".into(), 1);
        let talked = Condition {
            function: 50, params: [0, 0], compare: Compare::Equal, operand: Operand::Number(0.0), run_on: RunOn::Subject, or: false,
        };
        let mut say = |id: u32, topic: u32, text: &str, flags: u16, conditions: Vec<Condition>, choices: Vec<u32>| {
            esm.topics.entry(topic).or_insert_with(Topic::default).infos.push(id);
            let responses = vec![Response { text: text.into(), ..Default::default() }];
            esm.infos.insert(id, Info { topic, flags, conditions, choices, responses, ..Default::default() });
        };
        let hello = info_flags::RANDOM | info_flags::GOODBYE;
        say(10, 1, "Vous, je vous connais.", hello, vec![talked], vec![]);
        say(11, 1, "Une seule fois.", hello | info_flags::SAY_ONCE, vec![], vec![]);
        say(12, 1, " ", hello, vec![], vec![]);
        say(13, 1, "Alors, des projets ?", hello, vec![], vec![2]);
        say(20, 2, "Rien. Et toi ?", info_flags::GOODBYE, vec![], vec![3]);
        say(30, 3, "Rien non plus.", info_flags::GOODBYE, vec![], vec![]);
        let machine = Machine::load(&esm);
        let dialogue = Dialogue::new(&esm);
        (esm, machine, dialogue)
    }

    #[test]
    fn two_neighbours_answer_each_other_until_nothing_is_left_to_say() {
        let (esm, mut machine, mut dialogue) = neighbours();
        let vfs = VirtualFileSystem::default();
        assert!(dialogue.chat(40, 41, &esm, &mut machine, &vfs));
        assert!(!dialogue.menu_open() && dialogue.snapshot().is_none());
        // Chacun son tour, et l'adieu de la première réplique n'empêche pas la réponse.
        let mut heard = Vec::new();
        while let Some((speaker, listener)) = dialogue.aside() {
            heard.push((speaker, listener, dialogue.subtitle().unwrap().1.to_string()));
            dialogue.skip(&esm, &mut machine, &vfs);
        }
        let heard: Vec<_> = heard.iter().map(|(a, b, text)| (*a, *b, text.as_str())).collect();
        assert_eq!(heard, [(40, 41, "Alors, des projets ?"), (41, 40, "Rien. Et toi ?"), (40, 41, "Rien non plus.")]);
        assert!(dialogue.current.is_none());
        // Ils n'ont pas parlé au joueur.
        assert!(machine.player().talked.is_empty());
    }

    #[test]
    fn a_greeting_without_a_reply_is_returned_in_other_words() {
        let (mut esm, mut machine, mut dialogue) = neighbours();
        let vfs = VirtualFileSystem::default();
        esm.infos.get_mut(&13).unwrap().choices.clear();
        assert!(dialogue.chat(40, 41, &esm, &mut machine, &vfs));
        dialogue.skip(&esm, &mut machine, &vfs);
        assert_eq!(dialogue.aside(), None, "il n'a que les mêmes mots à rendre");
        let mut other = esm.infos[&13].clone();
        other.responses[0].text = "Salut.".into();
        esm.infos.insert(14, other);
        esm.topics.get_mut(&1).unwrap().infos.push(14);
        assert!(dialogue.chat(40, 41, &esm, &mut machine, &vfs));
        dialogue.skip(&esm, &mut machine, &vfs);
        assert_eq!(dialogue.aside(), Some((41, 40)));
        dialogue.skip(&esm, &mut machine, &vfs);
        assert_eq!(dialogue.aside(), None);
    }

    #[test]
    fn a_quest_and_the_player_cut_neighbours_short() {
        let (esm, mut machine, mut dialogue) = neighbours();
        let vfs = VirtualFileSystem::default();
        assert!(dialogue.chat(40, 41, &esm, &mut machine, &vfs));
        dialogue.say(42, 3, 41);
        assert!(!dialogue.chat(40, 41, &esm, &mut machine, &vfs));
        dialogue.update(0.01, &esm, &mut machine, &vfs);
        assert_eq!((dialogue.aside(), dialogue.current.as_ref().map(|c| c.speaker)), (None, Some(42)));
        dialogue.skip(&esm, &mut machine, &vfs);
        assert!(dialogue.current.is_none());

        assert!(dialogue.chat(40, 41, &esm, &mut machine, &vfs));
        let player = machine.player_form();
        assert!(dialogue.converse(41, player, 3, &esm, &mut machine, &vfs));
        assert!(dialogue.menu_open() && dialogue.aside().is_none());
    }

    #[test]
    fn what_is_said_to_a_neighbour_never_opens_the_players_menu() {
        let (mut esm, mut machine, mut dialogue) = neighbours();
        let vfs = VirtualFileSystem::default();
        // Sans la marque d'adieu, « Rien. Et toi ? » appelle une réponse.
        esm.infos.get_mut(&20).unwrap().flags = 0;
        // Au voisin, à soi-même, puis au joueur : seul le dernier a de quoi répondre.
        for (target, answers) in [(41, false), (40, false), (machine.player_form(), true)] {
            dialogue.say(40, 2, target);
            dialogue.update(0.01, &esm, &mut machine, &vfs);
            assert_eq!(dialogue.current.as_ref().map(|c| c.speaker), Some(40));
            dialogue.skip(&esm, &mut machine, &vfs);
            assert_eq!((dialogue.menu_open(), dialogue.current.is_some()), (answers, answers), "{target}");
        }
    }

    /// Les gens du jeu ont tous de quoi crier en se battant : on prend chaque habitant placé, une voix de
    /// chaque sorte, et l'on compte ceux qui restent muets.
    #[test]
    #[ignore = "nécessite les données Steam de Fallout New Vegas"]
    fn installed_fighters_have_something_to_shout() {
        let data = crate::vfs::installed_data();
        let contents = crate::formats::esm::load(&data.join("FalloutNV.esm")).unwrap();
        let mut machine = Machine::load(&contents);
        let dialogue = Dialogue::new(&contents);
        let mut voices: HashMap<u32, u32> = HashMap::new();
        let mut placed: Vec<(u32, u32)> = contents.bases.iter().map(|(&form, &base)| (form, base)).collect();
        placed.sort_unstable();
        for (form, base) in placed {
            if let Some(actor) = contents.actors.get(&base).filter(|a| a.voice != 0 && contents.races.contains_key(&a.race)) {
                voices.entry(actor.voice).or_insert(form);
            }
        }
        let player = machine.player_form();
        for topic in ["Attack", "Hit", "Death", "DeathResponse", "NormalToCombat", "CombatToNormal"] {
            let id = machine.cry_topic(topic);
            assert_ne!(id, 0, "{topic}");
            let mute: Vec<String> = voices
                .iter()
                .filter(|&(_, &who)| dialogue.pick(id, who, player, &contents, &mut machine).is_none())
                .map(|(voice, who)| format!("{voice:X}/{who:X}"))
                .collect();
            println!("[Cris] {topic} : {} voix sur {} muettes : {}", mute.len(), voices.len(), mute.join(" "));
            assert!(mute.len() * 2 < voices.len(), "{topic}");
        }
    }

    /// Un Kings demande à un autre s'il a des projets, et l'autre lui répond sur les siens. À cent
    /// tirages, aucun des deux ne parle du joueur.
    #[test]
    #[ignore = "nécessite les données Steam de Fallout New Vegas"]
    fn installed_kings_talk_about_tonight() {
        let data = crate::vfs::installed_data();
        let contents = crate::formats::esm::load(&data.join("FalloutNV.esm")).unwrap();
        let vfs = VirtualFileSystem::mount(data).unwrap();
        let mut machine = Machine::load(&contents);
        let mut dialogue = Dialogue::new(&contents);
        // Pacer, et l'un des Kings de l'école.
        let (pacer, king) = (0x10e0ce, 0x11849a);
        let hello = contents.forms_by_name["hello"];
        let (mut replies, mut longest) = (HashSet::new(), 0);
        for _ in 0..100 {
            assert!(dialogue.chat(pacer, king, &contents, &mut machine, &vfs));
            let mut turns = 0;
            while let Some((speaker, _)) = dialogue.aside() {
                let line = dialogue.current.as_ref().unwrap().line.as_ref().unwrap();
                let info = &contents.infos[&line.info];
                assert!(suits_aside(info, machine.player_form()), "« {} »", line.text);
                if line.response == 0 {
                    assert_eq!(speaker, if turns % 2 == 0 { pacer } else { king });
                    turns += 1;
                    if info.topic != hello {
                        replies.insert(contents.topics[&info.topic].editor_id.clone());
                    }
                }
                dialogue.skip(&contents, &mut machine, &vfs);
            }
            longest = longest.max(turns);
        }
        println!("{replies:?}, {longest} répliques au plus");
        assert!(replies.contains("KingsUpTo") && replies.contains("WranglerResponses"));
        assert_eq!(longest, 3);
        assert!(!machine.player().talked.contains(&pacer));
    }

    #[test]
    fn a_long_quest_only_shrinks_when_both_names_overflow() {
        let names = |topic: &str| truncate_names("radionewvegas", topic);
        assert_eq!(names("radiohello"), ("radionewvegas".into(), "radiohello".into()));
        assert_eq!(names("rnvnewsstory"), ("radionewvegas".into(), "rnvnewsstory".into()));
        assert_eq!(names("rnvnewsstory2"), ("radionewve".into(), "rnvnewsstory2".into()));
        assert_eq!(names("rnvmusicintrospecific"), ("radionewve".into(), "rnvmusicintrosp".into()));
    }

    #[test]
    fn voice_names_share_twenty_five_characters() {
        assert_eq!(
            truncate_names("vcg01", "vcg01docmitchelltopic000"),
            ("vcg01".to_string(), "vcg01docmitchelltopi".to_string())
        );
        assert_eq!(truncate_names("vcg01", "greeting"), ("vcg01".to_string(), "greeting".to_string()));
    }

    #[test]
    fn a_silent_response_keeps_the_emotion_only_while_it_is_spoken() {
        let mut line = Line {
            info: 1, response: 0, text: String::new(), elapsed: 0., duration: 2.,
            lip: None, emotion: 6, intensity: 60,
        };
        assert_eq!(line.expression().strength, 0.);
        line.elapsed = 1.;
        let face = line.expression();
        assert_eq!(face.emotion, 6);
        assert!(face.voice.is_none());
        assert!((face.strength - 0.6).abs() < 0.001);
        line.intensity = 125;
        assert_eq!(line.expression().strength, 1.);
        line.intensity = -20;
        assert_eq!(line.expression().strength, 0.);
        line.intensity = 60;
        line.elapsed = 1.9;
        assert!((line.expression().strength - 0.3).abs() < 0.001);
        line.elapsed = 2.;
        assert_eq!(line.expression().strength, 0.);
    }

    #[test]
    #[ignore = "nécessite les voix et le plugin de Fallout New Vegas"]
    fn installed_face_tracks_the_line_and_stops_on_skip() {
        let data = std::env::var_os("FNV_DATA").map(std::path::PathBuf::from)
            .unwrap_or_else(crate::vfs::default_data_path);
        let contents = crate::formats::esm::load(&data.join(crate::DEFAULT_ESM)).unwrap();
        let vfs = VirtualFileSystem::mount(&data).unwrap();
        let mut machine = Machine::load(&contents);
        let mut dialogue = Dialogue::new(&contents);
        let speaker = contents.forms_by_name["docmitchellref"];
        dialogue.current = Some(Conversation {
            speaker, target: machine.player_form(), name: String::new(), menu: false,
            line: None, choices: Vec::new(), selected: 0,
 imposed: false,
        });
        // Une vraie phrase de surprise du réveil, échantillonnée sans carte son.
        assert!(dialogue.speak(0x104bef, 0, &contents, &machine, &vfs));
        let Some(Cue::Play(Some(clip))) = &dialogue.cue else { panic!("voix absente") };
        let frames = (clip.seconds() * 30.) as usize;
        let mut moved = false;
        for _ in 0..frames {
            dialogue.update(1. / 30., &contents, &mut machine, &vfs);
            let (who, pose) = dialogue.expression().unwrap();
            assert_eq!((who, pose.emotion), (speaker, 6));
            if let Some(w) = pose.voice {
                moved |= w[..16].iter().any(|&v| v > 0.1);
            }
        }
        assert!(moved);
        dialogue.skip(&contents, &mut machine, &vfs);
        assert!(dialogue.expression().is_none());
    }

    /// Joue le réveil chez Doc Mitchell sur les vraies données, sans rendu ni joueur : la quête
    /// seule, sa minuterie, les répliques qu'elle fait dire, et le nom qu'elle demande.
    /// L'interphone de Hidden Valley et le panneau du barrage Hoover parlent avec la voix de quelqu'un qui
    /// n'est pas là.
    #[test]
    #[ignore = "nécessite les données Steam de Fallout New Vegas"]
    fn installed_intercoms_lend_their_voice() {
        let data = crate::vfs::installed_data();
        let contents = crate::formats::esm::load(&data.join("FalloutNV.esm")).unwrap();
        let vfs = VirtualFileSystem::mount(data).unwrap();
        let mut machine = Machine::load(&contents);
        let (player, named) = (machine.player_form(), |name: &str| contents.forms_by_name[name]);
        let device = named("hvintercomref");
        assert!(contents.talkers.contains_key(&contents.bases[&device]));
        assert_eq!(&contents.base_objects[&contents.bases[&device]].kind, b"TACT", "il se voit et se vise");
        let placed = contents.references.iter().chain(contents.interiors.values().flat_map(|c| &c.references)).find(|r| r.form_id == device).unwrap();
        machine.place(placed, contents.object_scripts[&placed.base_id]);
        assert_eq!(machine.voice_behind(device), device);
        machine.activate(device, player);
        assert_eq!(machine.voice_behind(device), named("ramosref"));
        let mut dialogue = Dialogue::new(&contents);
        assert!(dialogue.converse(named("ramosref"), player, 0, &contents, &mut machine, &vfs));
        let line = dialogue.current.as_ref().and_then(|c| c.line.as_ref()).unwrap();
        println!("[Interphone] {}", line.text);
        // Au barrage, la quête branche elle-même le panneau.
        machine.set_stage(named("vhdindependentbattle"), 10);
        let panel = named("vhdmaincontrolpanel1ref");
        println!("[Barrage] {:08X}", machine.voice_behind(panel));
    }

    #[test]
    #[ignore = "nécessite les données Steam de Fallout New Vegas"]
    fn installed_wake_up_scene_follows_the_quest() {
        use crate::game::script::{Effect, Frame, Menu};
        let data = crate::vfs::installed_data();
        let contents = crate::formats::esm::load(&data.join("FalloutNV.esm")).unwrap();
        let vfs = VirtualFileSystem::mount(data).unwrap();
        let mut machine = Machine::load(&contents);
        let mut dialogue = Dialogue::new(&contents);
        let quest = contents.forms_by_name["vcg01"];
        let here = contents.forms_by_name["gsdocmitchellhouse"];
        machine.set_stage(quest, 0);
        let (mut lines, mut voiced, mut named) = (Vec::new(), 0, false);
        for _ in 0..(90 * 10) {
            machine.tick(Frame { delta: 0.1, hour: 9.0, days: 0.0, player: [0.0; 3], here, facing: 0.0 });
            for effect in machine.drain_effects() {
                match effect {
                    Effect::Say { speaker, topic, target } => dialogue.say(speaker, topic, target),
                    Effect::Open(Menu::Name) => {
                        named = true;
                        machine.menu_closed(Menu::Name);
                    }
                    Effect::Open(menu) => machine.menu_closed(menu),
                    Effect::Ask { owner, .. } => machine.answer(owner, 0),
                    _ => {}
                }
            }
            dialogue.update(0.1, &contents, &mut machine, &vfs);
            if let Some(Cue::Play(clip)) = dialogue.cue.take() {
                voiced += usize::from(clip.is_some());
            }
            if let Some((_, text)) = dialogue.subtitle() {
                if lines.last() != Some(&text.to_string()) {
                    lines.push(text.to_string());
                }
            }
        }
        let stage = machine.quests()[&quest].stage;
        println!("étape {stage}, {} répliques dont {voiced} voix :", lines.len());
        for line in &lines {
            println!("  « {line} »");
        }
        assert!(named, "le nom est demandé");
        assert!(stage >= 36, "la quête atteint le Reflectron : étape {stage}");
        assert!(lines.len() >= 8 && voiced >= 8);
    }

    /// Toute la scène de Doc Mitchell, du réveil à la sortie, sur les vraies données. Le joueur
    /// et Doc n'ont pas de corps ici : leurs gestes — entrer dans un volume, activer le testeur,
    /// s'asseoir — sont joués au moment où le jeu les attendrait, et tout le reste est la quête.
    #[test]
    #[ignore = "nécessite les données Steam de Fallout New Vegas"]
    fn installed_doc_mitchell_scene_runs_to_its_end() {
        doc_mitchell_scene(false);
    }

    #[test]
    #[ignore = "nécessite les données Steam de Fallout New Vegas"]
    fn installed_doc_mitchell_resumes_mid_sentence_and_mid_question() {
        doc_mitchell_scene(true);
    }

    fn doc_mitchell_scene(resume: bool) {
        use crate::game::script::{Effect, Frame};
        let data = crate::vfs::installed_data();
        let contents = crate::formats::esm::load(&data.join("FalloutNV.esm")).unwrap();
        let vfs = VirtualFileSystem::mount(data).unwrap();
        let id = |name: &str| contents.forms_by_name[name];
        let here = id("gsdocmitchellhouse");
        let room = &contents.interiors[&here];
        let load = || {
            let mut machine = Machine::load(&contents);
            for r in room.references.iter().chain(&room.actors) {
                if let Some(&script) = contents.object_scripts.get(&r.base_id) {
                    machine.place(r, script);
                }
            }
            machine
        };
        let mut machine = load();
        let (mut line, mut question) = (false, false);
        let script_name = |form: u32| {
            contents.forms_by_name.iter().find(|&(_, &f)| f == form).map(|(n, _)| n.clone()).unwrap_or_default()
        };
        let scripted = |name: &str| {
            room.references
                .iter()
                .find(|r| contents.object_scripts.get(&r.base_id).is_some_and(|&s| script_name(s) == name))
                .unwrap_or_else(|| panic!("{name}"))
        };
        let at = |name: &str| room.references.iter().find(|r| r.form_id == id(name)).unwrap().position;
        let lift = |p: [f32; 3]| [p[0], p[1], p[2] + 40.0];
        let (quest, doc, player) = (id("vcg01"), id("docmitchellref"), machine.player_form());
        let tester_trigger = scripted("vcg01vigortestertriggerscript");
        let tester = scripted("vcg01vigortesterscript");
        let exit = scripted("gsdocmitchellexittriggerscript");
        let (chair, couch) = (id("docmitchellchairref"), id("docmitchellcouchref"));

        let mut dialogue = Dialogue::new(&contents);
        machine.set_stage(quest, 0);
        let mut spoken = 0;
        let mut you = at("gsdocmitchellbesidemarker");
        let mut doc_at = room.actors.iter().find(|r| r.form_id == doc).unwrap().position;
        let mut stages = Vec::new();
        let (mut tested, mut farewell) = (false, false);
        for _ in 0..(600 * 10) {
            let stage = machine.quests()[&quest].stage;
            if stages.last() != Some(&stage) {
                stages.push(stage);
            }
            if stage >= 200 {
                break;
            }
            // Ce que le joueur et Doc feraient à cet instant.
            match stage {
                55 => you = tester_trigger.position,
                60 if !tested && machine.quests()[&quest].objectives_displayed.contains(&30) => {
                    machine.activate(tester.form_id, player);
                    tested = true;
                }
                80..110 => {
                    doc_at = at("docmitchellchairref");
                    machine.sit(doc, chair);
                    you = at("docmitchellcouchref");
                    machine.sit(player, couch);
                }
                110..115 => {
                    machine.sit(player, 0);
                    you = exit.position;
                }
                _ => {}
            }
            machine.tick(Frame { delta: 0.1, hour: 9.0, days: 0.0, player: you, here, facing: 0.0 });
            machine.triggers(&[(player, lift(you)), (doc, lift(doc_at))]);
            for effect in machine.drain_effects() {
                match effect {
                    Effect::Say { speaker, topic, target } => dialogue.say(speaker, topic, target),
                    Effect::Converse { speaker, target, topic } => {
                        dialogue.converse(speaker, target, topic, &contents, &mut machine, &vfs);
                    }
                    Effect::Open(menu) => machine.menu_closed(menu),
                    Effect::Ask { owner, .. } => machine.answer(owner, 0),
                    _ => {}
                }
            }
            // Le paquet d'adieu de Doc : à la porte, il aborde le joueur.
            if stage >= 115 && dialogue.current.is_none() && !farewell {
                farewell = true;
                dialogue.converse(doc, player, 0, &contents, &mut machine, &vfs);
            }
            dialogue.update(0.1, &contents, &mut machine, &vfs);
            if let Some(Cue::Play(Some(_))) = dialogue.cue.take() {
                spoken += 1;
            }
            // Le joueur écoute un instant, puis passe : sans quoi les 600 secondes ne
            // suffiraient pas à tout entendre.
            if dialogue.current.as_ref().and_then(|c| c.line.as_ref()).is_some_and(|l| l.elapsed > 0.5) {
                dialogue.skip(&contents, &mut machine, &vfs);
            }
            if resume && (80..90).contains(&stage)
                && let Some(c) = &dialogue.current
                && ((!line && c.line.is_some()) || (!question && !c.choices.is_empty()))
            {
                line |= c.line.is_some();
                question |= !c.choices.is_empty();
                let choices = c.choices.clone();
                let data = serde_json::to_vec(&(machine.snapshot(), dialogue.snapshot().unwrap())).unwrap();
                let (state, turn) = serde_json::from_slice(&data).unwrap();
                machine = load();
                machine.restore(state);
                dialogue = Dialogue::new(&contents);
                dialogue.restore(turn, &contents, &mut machine, &vfs);
                assert_eq!(dialogue.current.as_ref().unwrap().choices, choices);
            }
            dialogue.choose(&contents, &mut machine, &vfs);
        }
        println!("étapes : {stages:?}, {spoken} phrases dites avec leur voix");
        assert!(!resume || (line && question));
        assert!(stages.contains(&90), "le test psychologique se termine");
        assert!(stages.contains(&200), "la quête s'achève : {stages:?}");
    }
}
