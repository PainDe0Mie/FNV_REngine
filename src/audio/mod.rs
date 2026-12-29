//! Le son du jeu : ce qu'on entend, d'où ça vient, et quand ça se déclenche.
//!
//! Le partage entre les fils d'exécution est celui-ci, et il n'y en a pas d'autre :
//!
//! ```text
//!   fil du jeu                          file de commandes         fil de la carte son
//!   ----------                          -----------------         -------------------
//!   choisit quoi jouer          --->    Start / Stop / Move  --->  mélange, spatialise
//!   lit les archives, décode            (pointeurs seulement)      ne lit rien, n'alloue rien
//!   trie les émetteurs par distance
//! ```
//!
//! Tout ce qui peut prendre du temps — ouvrir une archive, décoder un Vorbis, parcourir 90 000
//! émetteurs — se fait du côté du jeu. Le fil de la carte son ne reçoit que des tableaux déjà
//! décodés et des positions ; il ne doit jamais attendre quoi que ce soit, sous peine de laisser
//! un blanc parfaitement audible dans la sortie.

pub mod ambience;
pub mod bank;
pub mod decode;
pub mod desk;
pub mod loader;
pub mod mixer;
pub mod music;
pub mod settings;
#[cfg(test)]
mod installed;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::mpsc::{Sender, channel};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use crate::formats::esm::{EsmContents, MusicTrack, Sound, havok_material};
use crate::vfs::VirtualFileSystem;
use bank::SoundBank;
use mixer::{Bus, Command, Falloff, Levels, Listener, Mixer, Start};
use ambience::Ambience;
use decode::Clip;
use desk::{Desk, Moment};
use loader::Loader;
use music::Conductor;

/// Nombre maximal d'émetteurs du décor entendus en même temps.
///
/// Le monde en compte des dizaines de milliers ; l'oreille n'en démêle pas vingt. Le tri par
/// distance se fait côté jeu, une fois par dixième de seconde, et seuls les plus proches
/// occupent une voix.
const MAX_EMITTERS: usize = 24;

/// Le thème du menu principal.
///
/// Seul morceau que le moteur nomme en dur, faute que quoi que ce soit d'autre le nomme : ni
/// record `MUSC`, ni réglage du `.ini`. Le jeu d'origine le désigne dans la description XML de son
/// interface, que le moteur ne lit pas encore.
const MAIN_TITLE: &str = "music\\special\\maintitle.mp3";

/// La chute du joueur. Le fichier est là, mais le record qui devrait le nommer (`DefaultDeath`) désigne
/// encore `special\\death.mp3`, celui de Fallout 3, absent des archives.
const DEATH: &str = "music\\scr\\mus_scr_deathstinger.mp3";

/// De combien une conversation baisse la musique, et en combien de temps elle la baisse puis la rend
/// (`[Audio] fDialogueFadeDecibels`, `fDialogueFadeSecondsOut` et `In` de `Fallout_default.ini`).
const HUSH: f32 = 0.501;
const HUSH_TIME: (f32, f32) = (1.0, 2.0);

/// Période de réexamen des émetteurs, en secondes.
///
/// Dix fois par seconde suffit : à la course, le personnage parcourt moins de deux mètres dans
/// l'intervalle, bien moins que la moindre portée sonore.
const EMITTER_REVIEW: f32 = 0.1;

/// Un son posé dans le monde par une référence.
#[derive(Debug, Clone, Copy)]
pub struct Emitter {
    /// FormID du record `SOUN`.
    pub sound: u32,
    pub position: [f32; 3],
    /// La référence qui le pose, qu'un script peut faire taire.
    pub form: u32,
}

/// Ce que l'audio retient du plugin, extrait au chargement d'une zone.
///
/// Une copie, et non un emprunt : le plugin entier — trois cent mille références, vingt-neuf
/// mille reliefs — est libéré dès la fin du chargement, alors que ces trois tables doivent vivre
/// aussi longtemps que la partie. Elles pèsent moins d'un demi-mégaoctet.
#[derive(Debug, Default, Clone)]
pub struct SoundData {
    pub sounds: HashMap<u32, Sound>,
    /// Sons par identifiant d'éditeur en minuscules : c'est ainsi qu'on retrouve les pas.
    pub by_name: HashMap<String, u32>,
    pub music: HashMap<u32, MusicTrack>,
}

impl SoundData {
    pub fn from_esm(contents: &EsmContents) -> Self {
        Self {
            sounds: contents.sounds.clone(),
            by_name: contents.sounds_by_name.clone(),
            music: contents.music.clone(),
        }
    }
}

/// Ce qu'une voix d'émetteur occupe : son rang dans la liste, et son identifiant de mélangeur.
#[derive(Debug, Clone, Copy)]
struct Active {
    emitter: usize,
    voice: u64,
    /// Secondes avant le prochain déclenchement, pour les sons intermittents.
    next: f32,
}

/// L'état du marcheur, tel que l'audio a besoin de le connaître.
#[derive(Debug, Clone, Copy, Default)]
pub struct Walk {
    /// Distance parcourue au sol depuis la dernière image, en unités.
    pub travelled: f32,
    pub on_ground: bool,
    pub sprinting: bool,
    pub sneaking: bool,
    /// Matière du sol foulé, telle que le terrain la déclare.
    pub material: Option<u8>,
}

/// Le moteur audio.
pub struct Audio {
    /// Gardé vivant : sa destruction arrête la carte son.
    _stream: Option<cpal::Stream>,
    commands: Sender<Command>,
    bank: Option<SoundBank>,
    rate: u32,

    /// Sons du plugin, recopiés à l'entrée dans une zone.
    sounds: HashMap<u32, Sound>,
    /// Sons indexés par identifiant d'éditeur en minuscules — c'est ainsi qu'on retrouve les pas.
    by_name: HashMap<String, u32>,
    emitters: Vec<Emitter>,
    /// Ceux qui ne sont pas en scène.
    hushed: HashSet<u32>,
    active: Vec<Active>,
    music: Conductor,
    ambience: Ambience,
    loader: Loader,
    /// Les volumes des options, et ce qu'une conversation laisse de la musique.
    levels: Levels,
    hushing: f32,
    hour: f32,
    /// Aucune station, station entre deux morceaux (0) ou numéro de la voix en cours.
    radio: Option<u64>,

    next_voice: u64,
    since_review: f32,
    /// Distance parcourue depuis le dernier pas.
    stride: f32,
    /// Le pied gauche est le prochain à toucher terre.
    left_foot: bool,
    /// Depuis combien de temps les pieds ne touchent plus rien.
    airborne: f32,
    started: bool,
}

impl Audio {
    /// Un moteur audio qui ne joue rien et n'ouvre aucun périphérique.
    ///
    /// Sert de valeur de départ le temps que les réglages du jeu soient lus, et de repli pour les
    /// modes qui n'ont rien à faire entendre — une capture d'écran, un banc d'essai.
    pub fn silent() -> Self {
        Self::build(Levels::default(), false)
    }

    #[cfg(test)]
    pub(crate) fn test_output() -> (Self, std::sync::mpsc::Receiver<Command>) {
        let mut audio = Self::silent();
        let (tx, rx) = channel();
        audio.started = true;
        audio.commands = tx;
        (audio, rx)
    }

    /// Ouvre la carte son. Le moteur reste utilisable si elle échoue : il sera simplement muet.
    pub fn new(levels: Levels) -> Self {
        Self::build(levels, true)
    }

    pub fn set_levels(&mut self, levels: Levels) {
        self.levels = levels;
        let music = levels.music * self.hushing;
        let _ = self.commands.send(Command::Levels(Levels { music, ..levels }));
    }

    fn build(levels: Levels, open: bool) -> Self {
        let (commands, orders) = channel::<Command>();

        let mut audio = Self {
            _stream: None,
            commands,
            bank: None,
            rate: 48_000,
            sounds: HashMap::new(),
            by_name: HashMap::new(),
            emitters: Vec::new(),
            hushed: HashSet::new(),
            active: Vec::new(),
            music: Conductor::default(),
            ambience: Ambience::default(),
            loader: Loader::default(),
            levels,
            hushing: 1.0,
            hour: 12.0,
            radio: None,
            next_voice: 1,
            since_review: EMITTER_REVIEW,
            stride: 0.0,
            left_foot: true,
            airborne: 0.0,
            started: false,
        };

        match open.then(|| open_device(orders)).flatten() {
            Some((stream, rate)) => {
                audio.rate = rate;
                audio._stream = Some(stream);
                audio.started = true;
                audio.set_levels(levels);
                println!(
                    "[Audio] Sortie ouverte à {rate} Hz — volumes : général {:.0} %, effets {:.0} %, musique {:.0} %.",
                    levels.master * 100.0,
                    levels.effects * 100.0,
                    levels.music * 100.0
                );
            }
            None if open => eprintln!("[Audio] Aucune sortie disponible : le jeu restera muet."),
            None => {}
        }
        audio
    }

    /// Monte la banque de sons. À faire une fois le VFS prêt, avant toute lecture.
    pub fn mount(&mut self, vfs: Arc<VirtualFileSystem>) {
        let t = std::time::Instant::now();
        let bank = SoundBank::new(vfs.clone(), 0x5EED_1E55);
        println!(
            "[Audio] Banque montée en {:.2?} : {} dossier(s) de sons indexé(s).",
            t.elapsed(),
            bank.folder_count()
        );
        self.loader.mount(vfs);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        self.music.shuffle(now.map_or(1, |t| t.as_nanos() as u64 | 1));
        self.bank = Some(bank);
    }

    /// Installe le catalogue sonore du plugin. Dès le démarrage : les menus s'en servent avant
    /// qu'aucune zone n'existe.
    pub fn set_catalogue(&mut self, data: SoundData) {
        self.music.set_catalogue(&data.music);
        self.sounds = data.sounds;
        self.by_name = data.by_name;
    }

    /// Fait taire les émetteurs que `present` dit absents, et rend leur voix aux autres.
    pub fn hush(&mut self, present: impl Fn(u32) -> bool) {
        self.hushed = self.emitters.iter().map(|e| e.form).filter(|&form| !present(form)).collect();
    }

    /// Installe les sons posés par une zone qui vient d'être chargée.
    pub fn set_emitters(&mut self, emitters: Vec<Emitter>) {
        let _ = self.commands.send(Command::Leave);
        self.emitters = emitters;
        self.active.clear();
        self.since_review = EMITTER_REVIEW;

        let looping = self
            .emitters
            .iter()
            .filter(|e| self.sounds.get(&e.sound).is_some_and(|s| s.looping()))
            .count();
        println!(
            "[Audio] Zone sonore : {} son(s) au catalogue, {} émetteur(s) posé(s) dont {} en boucle.",
            self.sounds.len(),
            self.emitters.len(),
            looping
        );
    }

    /// Change ce qu'on entend du décor sans rien couper : les voix que la nouvelle liste garde continuent,
    /// à leur nouvelle place. C'est ainsi qu'on passe une porte ouverte.
    pub fn blend_emitters(&mut self, emitters: Vec<Emitter>) {
        let ranks: HashMap<(u32, u32), usize> = emitters.iter().enumerate().map(|(rank, e)| ((e.form, e.sound), rank)).collect();
        let old = std::mem::replace(&mut self.emitters, emitters);
        self.active.retain_mut(|slot| {
            let was = old[slot.emitter];
            let Some(&rank) = ranks.get(&(was.form, was.sound)) else {
                let _ = self.commands.send(Command::Stop { id: slot.voice, fade: 0.4 });
                return false;
            };
            slot.emitter = rank;
            let _ = self.commands.send(Command::Move { id: slot.voice, position: self.emitters[rank].position });
            true
        });
        self.since_review = EMITTER_REVIEW;
    }

    /// Coupe tout — au retour au menu principal, ou avant de recharger une zone.
    pub fn silence(&mut self) {
        self.radio = None;
        let _ = self.commands.send(Command::Silence);
        self.active.clear();
        self.music.reset();
        self.ambience.reset();
    }

    /// La radio prend la place de la musique d'ambiance, jamais celle des dialogues.
    pub fn tune(&mut self, on: bool) -> bool {
        if let Some(id) = self.radio.take().filter(|&id| id != 0) {
            self.stop_voice(id);
        }
        if on && self.started {
            self.music.interrupt(&self.commands);
            self.radio = Some(0);
        }
        self.radio.is_some()
    }

    pub fn broadcast(&mut self, clip: Arc<Clip>) -> bool {
        self.radio = self.play_clip(clip, Bus::Music);
        self.radio.is_some()
    }

    /// Déclenche un son d'interface : plat, hors du monde.
    pub fn play_interface(&mut self, name: &str) {
        if let Some(&id) = self.by_name.get(&name.to_lowercase()) {
            self.launch(id, [0.0; 3], false, Bus::Interface, 0.0, 1.0);
        }
    }

    /// Déclenche un son du monde, à l'endroit où il se produit.
    ///
    /// Par FormID et non par nom : les sons attachés à un objet — le grincement d'une porte, le
    /// déclic d'un terminal — sont désignés par le record `ACTI`/`DOOR` qui les porte, jamais par
    /// leur identifiant d'éditeur.
    pub fn play_at(&mut self, sound: u32, position: [f32; 3]) {
        if sound != 0 {
            self.launch(sound, position, false, Bus::Effect, 0.0, 1.0);
        }
    }

    /// Le même, désigné par son nom : c'est ainsi que les séquences des modèles appellent leurs
    /// bruits (`Sound: DRSMetalOfficeSingle01Open`).
    pub fn play_named_at(&mut self, name: &str, position: [f32; 3]) {
        let id = self.by_name.get(&name.to_lowercase()).copied().unwrap_or(0);
        self.play_at(id, position);
    }

    /// Un fond qui tourne jusqu'à [`Self::stop_loop`].
    pub fn play_loop(&mut self, name: &str) -> Option<u64> {
        let id = self.by_name.get(&name.to_lowercase()).copied()?;
        self.launch(id, [0.0; 3], true, Bus::Interface, 0.3, 1.0)
    }

    pub fn stop_loop(&mut self, voice: u64) {
        let _ = self.commands.send(Command::Stop { id: voice, fade: 0.3 });
    }

    /// L'heure de jeu : certains sons posés n'ont que la leur.
    pub fn set_hour(&mut self, hour: f32) {
        self.hour = hour;
    }

    /// Une réplique et une vidéo partagent le lecteur, mais pas le curseur des voix.
    pub fn play_clip(&mut self, clip: Arc<Clip>, bus: Bus) -> Option<u64> {
        self.start_clip(clip, bus, [0.0; 3], None)
    }

    /// La voix de quelqu'un qui ne s'adresse pas au joueur : elle vient de lui, et se perd avec la
    /// distance.
    ///
    /// Les deux bornes sont `fDialogMinDistance` et `fDialogMaxDistance` de `Fallout_default.ini`. La
    /// courbe n'y est pas : c'est celle de 2 423 des bruits du plugin, la plus répandue de loin.
    pub fn play_voice_at(&mut self, clip: Arc<Clip>, position: [f32; 3]) -> Option<u64> {
        let falloff = Falloff { min: 600.0, max: 2000.0, curve: [100, 50, 20, 5, 0], fixed: 1.0 };
        self.start_clip(clip, Bus::Speech, position, Some(falloff))
    }

    fn start_clip(&mut self, clip: Arc<Clip>, bus: Bus, position: [f32; 3], falloff: Option<Falloff>) -> Option<u64> {
        let id = self.next_voice;
        self.next_voice += 1;
        let start = Start {
            id,
            clip,
            position,
            falloff,
            gain: 1.0,
            pitch: 1.0,
            looping: false,
            fade_in: 0.0,
            bus,
            follow: 0,
        };
        self.commands.send(Command::Start(Box::new(start))).ok()?;
        Some(id)
    }

    /// Arrête une voix lancée par [`Audio::play_clip`], avec un court fondu pour ne pas claquer.
    pub fn stop_voice(&mut self, id: u64) {
        let _ = self.commands.send(Command::Stop { id, fade: 0.25 });
    }

    /// Lance le thème du menu principal, en boucle.
    pub fn play_title_theme(&mut self) {
        self.music.play_title(MAIN_TITLE);
    }

    /// `PlayMusic` : un script impose un morceau du plugin.
    pub fn play_music(&mut self, form: u32) {
        self.music.play_script(form);
    }

    pub fn play_death(&mut self) {
        self.music.play_once(DEATH);
    }

    /// Un combat s'entend en ce moment.
    pub fn fighting(&self) -> bool {
        self.music.fighting()
    }

    /// Fait vivre la musique et le fond du lieu, une fois par image. `None` hors de toute partie.
    pub fn accompany(&mut self, moment: Option<&Moment>, talking: bool, dt: f32) {
        if !self.started {
            return;
        }
        self.loader.tick(dt);
        // La radio garde son volume : c'est le joueur qui l'a allumée.
        let goal = if talking && self.radio.is_none() { HUSH } else { 1.0 };
        if self.hushing != goal {
            let step = dt * (1.0 - HUSH);
            self.hushing = match goal < self.hushing {
                true => (self.hushing - step / HUSH_TIME.0).max(goal),
                false => (self.hushing + step / HUSH_TIME.1).min(goal),
            };
            self.set_levels(self.levels);
        }
        let mut desk = Desk {
            commands: &self.commands,
            next_voice: &mut self.next_voice,
            loader: &mut self.loader,
            bank: self.bank.as_mut(),
            sounds: &self.sounds,
        };
        if let Some(moment) = moment {
            self.ambience.update(&mut desk, moment, dt);
        }
        if self.radio.is_none() {
            self.music.update(&mut desk, moment, dt);
        }
    }

    /// Ce qui joue et pourquoi, pour la console.
    pub fn report(&self) -> Vec<String> {
        let mut lines = match self.radio {
            Some(_) => vec!["Musique : la radio, qui prend toute la place.".to_string()],
            None => self.music.report(),
        };
        lines.push(self.ambience.report());
        lines
    }

    /// Lance une voix à partir d'un record du plugin.
    fn launch(
        &mut self,
        sound_id: u32,
        position: [f32; 3],
        looping: bool,
        bus: Bus,
        fade_in: f32,
        gain: f32,
    ) -> Option<u64> {
        let sound = self.sounds.get(&sound_id)?.clone();
        let bank = self.bank.as_mut()?;
        let clip = bank.clip(sound_id, &sound)?;

        // Les sons marqués « hauteur variable » sont ceux dont le jeu se sert en rafale — pas,
        // douilles, impacts. Sans ce demi-ton de jeu, huit pas identiques s'entendent comme un
        // échantillon répété plutôt que comme une marche.
        let pitch = if sound.flags & crate::formats::esm::sound_flag::RANDOM_PITCH != 0 {
            1.0 + (bank.random().unit() - 0.5) * 0.12
        } else {
            1.0
        };

        // Un son d'interface n'est nulle part, même quand son record oublie de le dire : placé à
        // l'origine du monde, il ne s'entendrait qu'au menu principal. Reste son atténuation.
        let menu = bus == Bus::Interface;
        let id = self.next_voice;
        self.next_voice += 1;
        let start = Start {
            id,
            clip,
            position,
            falloff: (!sound.flat() && !menu).then(|| Falloff::of(&sound)),
            gain: if menu { gain * sound.fixed_gain() } else { gain },
            pitch,
            looping: looping || sound.looping(),
            fade_in,
            bus,
            follow: 0,
        };
        self.commands.send(Command::Start(Box::new(start))).ok()?;
        Some(id)
    }

    /// Une seule cadence pour le bruit du pas et la trace de la semelle, même sans carte son.
    /// Rend le pied posé (vrai pour le gauche). Une réception n'est pas une foulée.
    pub fn update(&mut self, position: [f32; 3], yaw: f32, units_per_metre: f32, dt: f32, walk: Walk) -> Option<bool> {
        let step = self.footsteps(walk, dt);
        if self.started {
            let listener = Listener { position, yaw, units_per_metre };
            let _ = self.commands.send(Command::Listener(listener));
            if let Some((gait, left)) = step {
                self.footstep(position, walk.material, gait, left);
            }
            self.review_emitters(position, dt);
        }
        step.filter(|(gait, _)| *gait != "Land").map(|(_, left)| left)
    }

    /// Choisit les émetteurs audibles et fait vivre ceux qui sont intermittents.
    fn review_emitters(&mut self, position: [f32; 3], dt: f32) {
        // Les sons qui ne durent pas se redéclenchent tout seuls : c'est le mécanisme des
        // craquements, des cailloux qui roulent, des cris d'oiseau au loin.
        for slot in &mut self.active {
            slot.next -= dt;
        }
        let due: Vec<usize> = self
            .active
            .iter()
            .enumerate()
            .filter(|(_, s)| s.voice == 0 && s.next <= 0.0)
            .map(|(i, _)| i)
            .collect();
        for i in due {
            let emitter = self.emitters[self.active[i].emitter];
            self.launch(emitter.sound, emitter.position, false, Bus::Effect, 0.0, 1.0);
            self.active[i].next = self.random_interval();
        }

        self.since_review -= dt;
        if self.since_review > 0.0 {
            return;
        }
        self.since_review = EMITTER_REVIEW;

        // Les plus proches d'abord, mais seulement ceux dont la portée atteint l'auditeur : un
        // son inaudible ne doit pas prendre la place d'un son qui s'entend.
        let mut audible: Vec<(usize, f32)> = self
            .emitters
            .iter()
            .enumerate()
            .filter(|(_, e)| !self.hushed.contains(&e.form))
            .filter_map(|(i, e)| {
                let sound = self.sounds.get(&e.sound).filter(|sound| sound.heard_at(self.hour))?;
                let d2 = distance_squared(e.position, position);
                (d2 < sound.max_distance * sound.max_distance).then_some((i, d2))
            })
            .collect();
        audible.sort_by(|a, b| a.1.total_cmp(&b.1));
        audible.truncate(MAX_EMITTERS);

        // On coupe ce qui est sorti de portée avant de lancer ce qui y est entré, pour ne pas
        // dépasser le plafond de voix au passage.
        let keep: Vec<usize> = audible.iter().map(|(i, _)| *i).collect();
        self.active.retain(|slot| {
            if keep.contains(&slot.emitter) {
                return true;
            }
            if slot.voice != 0 {
                let _ = self.commands.send(Command::Stop { id: slot.voice, fade: 0.25 });
            }
            false
        });

        for &emitter in &keep {
            if self.active.iter().any(|s| s.emitter == emitter) {
                continue;
            }
            let e = self.emitters[emitter];
            let Some(sound) = self.sounds.get(&e.sound) else { continue };
            // Une boucle occupe une voix en permanence ; un son intermittent n'en prend une que
            // le temps de se faire entendre, et se contente d'un réveille-matin entre-temps.
            let slot = if sound.intermittent() && !sound.looping() {
                Active { emitter, voice: 0, next: self.random_interval() }
            } else {
                match self.launch(e.sound, e.position, true, Bus::Effect, 0.4, 1.0) {
                    Some(voice) => Active { emitter, voice, next: 0.0 },
                    None => continue,
                }
            };
            self.active.push(slot);
        }
    }

    /// Délai avant le prochain déclenchement d'un émetteur intermittent, entre 4 et 20 secondes.
    fn random_interval(&mut self) -> f32 {
        match self.bank.as_mut() {
            Some(bank) => 4.0 + bank.random().unit() * 16.0,
            None => 10.0,
        }
    }

    /// Joue les pas selon la distance parcourue et la matière du sol.
    fn footsteps(&mut self, walk: Walk, dt: f32) -> Option<(&'static str, bool)> {
        /// Longueur d'une foulée, en unités du jeu.
        ///
        /// 1,50 m au pas de course : le personnage court à 7,6 m/s, ce qui met deux pas et demi
        /// par seconde — la cadence d'une course franche.
        const STRIDE: f32 = 1.50 * 69.99;

        /// En deçà, ce n'est pas une chute mais une marche d'escalier.
        const FALL: f32 = 0.35;

        if !walk.on_ground {
            self.stride = STRIDE; // le prochain contact avec le sol sonnera tout de suite
            self.airborne += dt;
            return None;
        }
        if std::mem::take(&mut self.airborne) >= FALL {
            self.stride = 0.0;
            return Some(("Land", self.left_foot));
        }
        self.stride += walk.travelled;
        let length = if walk.sneaking { STRIDE * 0.55 } else { STRIDE };
        if self.stride < length {
            return None;
        }
        self.stride = 0.0;
        self.left_foot = !self.left_foot;

        let gait = if walk.sneaking {
            "Sneak"
        } else if walk.sprinting {
            "Run"
        } else {
            "Walk"
        };
        Some((gait, self.left_foot))
    }

    /// Fait entendre un pas à l'endroit donné : celui du joueur, ou d'un habitant dont la
    /// séquence de marche vient de poser le pied. `gait` vaut `Walk`, `Run`, `Sneak` ou `Land`.
    pub fn footstep(&mut self, position: [f32; 3], material: Option<u8>, gait: &str, left: bool) {
        let id = self.step_sound(havok_material::name(material.unwrap_or(2)), gait, left);
        if let Some(id) = id {
            // Les pas du personnage ont leur propre réglage dans le `.ini` : ce sont les seuls
            // sons qu'on entend à trente centimètres de l'oreille toute la partie durant, et le
            // jeu les baisse pour cette raison.
            self.launch(id, position, false, Bus::Footstep, 0.0, 1.0);
        }
    }

    fn step_sound(&self, material: &str, gait: &str, left: bool) -> Option<u32> {
        let foot = if left { "L" } else { "R" };
        // La tôle creuse se marche et se court, mais n'a pas de pas de loup : celui du métal plein.
        let material = if material == "MetalHollow" && gait == "Sneak" { "MetalSolid" } else { material };

        // `FSTDirtWalkL`, `FSTConcSolidRunR`… Le plugin ne relie nulle part une matière à son
        // bruit : il nomme ses records ainsi, et c'est cette convention qui fait la table.
        let name = format!("fst{material}{gait}{foot}").to_lowercase();
        self.by_name
            .get(&name)
            .or_else(|| self.by_name.get(&format!("fst{material}{gait}").to_lowercase()))
            // La neige n'a pas de course, mais elle a une marche.
            .or_else(|| self.by_name.get(&format!("fst{material}walk").to_lowercase()))
            .or_else(|| self.by_name.get(&format!("fstdirt{gait}{foot}").to_lowercase()))
            .copied()
    }
}

/// Distance au carré entre deux points.
fn distance_squared(a: [f32; 3], b: [f32; 3]) -> f32 {
    (0..3).map(|k| (a[k] - b[k]) * (a[k] - b[k])).sum()
}

/// Ouvre la sortie par défaut du système et y branche le mélangeur.
fn open_device(orders: std::sync::mpsc::Receiver<Command>) -> Option<(cpal::Stream, u32)> {
    let device = cpal::default_host().default_output_device()?;
    let supported = device.default_output_config().ok()?;
    let rate = supported.sample_rate();
    let channels = supported.channels() as usize;
    let config: cpal::StreamConfig = supported.clone().into();

    let mut mixer = Mixer::new(rate);
    // Réservé une fois pour toutes : le fil audio ne doit pas allouer, même la première fois.
    let mut scratch = vec![0.0f32; 8192 * 2];

    let fill = move |out: &mut [f32]| {
        while let Ok(command) = orders.try_recv() {
            mixer.apply(command);
        }
        let frames = out.len() / channels.max(1);
        if scratch.len() < frames * 2 {
            scratch.resize(frames * 2, 0.0);
        }
        let stereo = &mut scratch[..frames * 2];
        mixer.render(stereo);

        // Le mélangeur ne sait produire que deux canaux ; la carte en réclame parfois davantage.
        // Les canaux au-delà du deuxième restent muets : y recopier la stéréo remplirait les
        // enceintes arrière d'un doublon qui brouillerait justement la spatialisation.
        for (frame, pair) in out.chunks_mut(channels.max(1)).zip(stereo.chunks_exact(2)) {
            frame.fill(0.0);
            match channels {
                1 => frame[0] = (pair[0] + pair[1]) * 0.5,
                _ => frame[..2].copy_from_slice(pair),
            }
            // Un limiteur doux : quarante-huit voix peuvent s'additionner au-delà de 1, et la
            // carte son écrête bien plus laidement qu'une tangente hyperbolique.
            for sample in frame.iter_mut() {
                *sample = sample.clamp(-4.0, 4.0).tanh();
            }
        }
    };

    let stream = build_stream(&device, config, supported.sample_format(), fill)?;
    stream.play().ok()?;
    Some((stream, rate))
}

/// Construit le flux quel que soit le format d'échantillon que réclame la carte.
fn build_stream(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    format: cpal::SampleFormat,
    mut fill: impl FnMut(&mut [f32]) + Send + 'static,
) -> Option<cpal::Stream> {
    use cpal::SampleFormat as F;

    let fault = |e| eprintln!("[Audio] Flux interrompu : {e}");
    // Tampon de conversion pour les cartes qui ne parlent pas en flottants.
    let mut staging: Vec<f32> = Vec::new();

    match format {
        F::F32 => device
            .build_output_stream(config, move |out: &mut [f32], _| fill(out), fault, None)
            .ok(),
        F::I16 => device
            .build_output_stream(
                config,
                move |out: &mut [i16], _| {
                    staging.resize(out.len(), 0.0);
                    fill(&mut staging);
                    for (o, s) in out.iter_mut().zip(&staging) {
                        *o = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
                    }
                },
                fault,
                None,
            )
            .ok(),
        F::U16 => device
            .build_output_stream(
                config,
                move |out: &mut [u16], _| {
                    staging.resize(out.len(), 0.0);
                    fill(&mut staging);
                    for (o, s) in out.iter_mut().zip(&staging) {
                        *o = ((s.clamp(-1.0, 1.0) * 32767.0) as i32 + 32768) as u16;
                    }
                },
                fault,
                None,
            )
            .ok(),
        other => {
            eprintln!("[Audio] Format d'échantillon non géré : {other:?}.");
            None
        }
    }
}

#[test]
fn the_same_foot_lands_even_with_sound_disabled() {
    let mut silent = Audio::silent();
    let (mut live, _rx) = Audio::test_output();
    for (distance, expected) in [(0., None), (60., None), (50., Some(false)), (0., None), (110., Some(true))] {
        let walk = Walk { on_ground: true, travelled: distance, ..Default::default() };
        for audio in [&mut silent, &mut live] {
            assert_eq!(audio.update([0.; 3], 0., 70., 0.02, walk), expected);
        }
    }
}
