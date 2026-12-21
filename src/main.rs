//! Fallout: New Vegas - REngine
//!
//! Réimplémentation du moteur de Fallout New Vegas : lecture directe des archives et des données
//! du jeu d'origine, rendu moderne via wgpu (Vulkan / DX12).
//!
//! La touche `²` ouvre une console de commandes, à tout moment et depuis n'importe quel écran.
//!
//! Le programme démarre sur le menu principal ; le monde n'est lu que lorsqu'une partie est
//! demandée. Seuls les trois groupes de records dont l'interface a besoin — libellés, écrans de
//! chargement, caractéristiques — sont décodés au lancement, ce qui prend deux millisecondes là
//! où le plugin entier en prend trois mille.
//!
//! ```text
//! fnv_rengine [OPTIONS] [COMMANDE]
//!
//! COMMANDES
//!   map                  charge une zone du monde extérieur (par défaut)
//!   demo [chemin.nif]    affiche un seul maillage, cadré automatiquement
//!   plugins <rapport>    examine les maîtres et les remplacements ESM et ESP
//!   find <motif>         liste les fichiers du VFS dont le chemin contient <motif>
//!   blocks <motif>       recense les types de blocs des NIF correspondants
//!   extract <motif> [d]  extrait sur le disque les fichiers correspondants
//!   sons [motif]         recense les sons du plugin et vérifie qu'on sait les jouer
//!   os [chemin|motif]    vérifie qu'un maillage habillé se recolle bien à son squelette
//!
//! OPTIONS
//!   --data <chemin>          dossier Data\ de l'installation
//!   --esm <fichier>          plugin à charger (défaut : FalloutNV.esm)
//!   --worldspace <nom>       identifiant d'éditeur du worldspace (défaut : WastelandNV)
//!   --cell <x> <y>           cellule au centre de la zone (défaut : -13 -1, Goodsprings)
//!   --radius <n|all>         rayon en cellules autour du centre (défaut : tout)
//!   --all                    charge le worldspace entier
//!   --lod <cellules>         distance de bascule vers les niveaux de détail (défaut : 16)
//!   --god                    démarrer en vol libre au lieu de marcher
//!   --hour <h>               heure de jeu au démarrage (0 à 24)
//!   --day <n>                jour de jeu au démarrage (phase de la lune)
//!   --grass <cellules>       rayon du semis d'herbe (0 = aucune)
//!   --play                   entrer directement dans le monde, sans menu principal
//!   --menu <écran>           ouvrir un écran seul (principal, audio, commandes, chargement, pause, pipboy)
//!                            avec --play, l'ouvrir une fois le monde chargé
//!   --commande <ligne>       jouer une ligne de console après le chargement (répétable)
//!   --no-terrain             ne pas générer le relief
//!   --include-disabled       inclure les références désactivées dans le plugin
//!   --screenshot <fic.png>   rend une image hors écran puis quitte
//!   --avance <secondes>      joue n secondes d'animation avant la capture
//!   --ao <force>             occlusion ambiante : 0 l'éteint, 1 la laisse physique (défaut 1)
//!   --ao-debug               affiche l'occlusion seule, en niveaux de gris
//!   --ombres <texels>        finesse des ombres portées (0 les éteint, défaut 2048)
//!   --expo <facteur>         corrige la luminosité, 1 laissant décider l'heure (défaut 1)
//!   --ciel <rendu>           atmosphere (défaut) ou original
//!   --bloom <force>          débordement des sources vives : 0 l'éteint (défaut 1)
//!   --vent <force>           vent, en multiple de celui de la météo : 0 le coupe (défaut 1)
//!   --bench <n>              chronomètre n images hors écran puis quitte
//!   --size <l> <h>           taille de la fenêtre ou de la capture (défaut : 1280 720)
//! ```

mod arms;
mod death;
mod hostiles;
mod impacts;
mod interact;
mod locks;
mod third_person;
mod audio;
mod formats;
mod game;
mod plugins;
mod render;
mod play;
mod options;
mod preferences;
mod saves;
mod vfs;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use winit::application::ApplicationHandler;
use winit::event::{DeviceEvent, DeviceId, ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{CursorGrabMode, Window, WindowId};

use audio::{Audio, Emitter, SoundData};
use formats::esm::{self, CELL_SIZE, EsmContents};
use formats::ini::Ini;
use game::movie::{self, Movie};
use game::activate::{Reachables, Target};
use game::character::Character;
use game::collision::CollisionWorld;
use game::physics::{PhysicsWorld, Walker};
use game::console::{Cmd, Console};
use game::hud::{HudState, Message, Prompt, Reminders};
use game::menu::{Action, Interface, Menu, Palette, Screen};
use game::menu::options::{Input as OptionInput, Section};
use game::tile::{Library, SystemColors, Tiles};
use game::player::{self, Mode, Movement, Player};
use game::script;
use game::sky::{Sky, SkyMode};
use game::terrain::HeightField;
use game::wake::{Staging, Wake};
use render::ui::{self, DrawList};
use render::world::WorldConfig;
use render::Renderer;
use vfs::VirtualFileSystem;

const DEFAULT_ESM: &str = "FalloutNV.esm";

/// La touche qui ouvre la console : le carré d'un clavier AZERTY, à gauche du 1, celle-là même
/// que le jeu d'origine emploie.
///
/// winit nomme les touches par leur **position** et non par le caractère qu'elles produisent :
/// cette position s'appelle `Backquote`, l'accent grave d'un clavier américain. C'est ce qui
/// fait que la console s'ouvre au même endroit du clavier quelle que soit la disposition.
const CONSOLE_KEY: KeyCode = KeyCode::Backquote;

#[derive(Debug)]
enum Command {
    Map,
    Demo(Option<String>),
    Plugins(PathBuf),
    Find(String),
    Blocks(String),
    /// Sort du VFS, sur le disque, les fichiers dont le chemin contient un motif.
    Extract(String, PathBuf),
    /// Recense les sons du plugin et vérifie qu'on sait tous les retrouver et les décoder.
    ///
    /// Le second champ, s'il est donné, demande en plus d'écrire un tour d'horizon spatialisé
    /// dans ce fichier : le premier son correspondant au motif y fait le tour de l'auditeur.
    Sounds(String, Option<PathBuf>),
    /// Vérifie l'attache d'un maillage habillé au squelette du jeu.
    Bones(String),
    /// Décode la cinématique sans l'afficher : une image en PNG, ou toute la piste son en
    /// flottants bruts. Sert à comparer le décodeur à une référence.
    Bink(String, PathBuf),
}

#[derive(Debug)]
struct Options {
    saves: saves::Options,
    show_saves: bool,
    section: Option<Section>,
    data_path: PathBuf,
    esm: String,
    command: Command,
    world: WorldConfig,
    screenshot: Option<PathBuf>,
    /// Nombre d'images à chronométrer hors écran, au lieu d'afficher la fenêtre.
    bench: Option<u32>,
    /// Force de l'occlusion ambiante au démarrage. La console peut la changer ensuite.
    ao: f32,
    /// Afficher l'occlusion seule, en niveaux de gris.
    ao_debug: bool,
    /// Finesse des ombres portées, en texels par cascade. `0` les éteint.
    shadows: u32,
    models: Option<u8>,
    /// Correction de luminosité, en multiple de l'exposition que l'heure commande.
    expo: f32,
    /// Force du bloom. `0` l'éteint.
    bloom: f32,
    sky_mode: SkyMode,
    /// Force du vent, en multiple de celle de la météo. `0` fige la végétation.
    vent: f32,
    size: (u32, u32),
    /// Position imposée à la caméra après chargement, au lieu du cadrage automatique.
    camera_pos: Option<[f32; 3]>,
    /// Orientation imposée, en degrés (lacet, tangage).
    camera_look: Option<(f32, f32)>,
    /// Pour `demo` : les séquences à jouer sur un modèle articulé avant de l'afficher, toutes
    /// jusqu'au bout sauf la dernière, arrêtée à l'instant donné.
    pose: Option<(Vec<String>, f32)>,
    /// Cellule close où entrer sitôt la zone chargée, par son nom d'éditeur.
    ///
    /// Le pendant de `--camera` pour les lieux : c'est ce qui permet de capturer l'intérieur du
    /// Prospector Saloon sans avoir à traverser Goodsprings pour aller pousser sa porte.
    cellule: Option<String>,
    /// Lignes de console à jouer sitôt le monde chargé, dans l'ordre (`--commande`).
    ///
    /// Le pendant de `--cellule` pour tout le reste : remplir le sac, avancer une quête, régler
    /// l'heure — de quoi capturer un Pip-Boy rempli sans avoir à jouer jusque-là.
    commands: Vec<String>,
    /// Démarrer en vol libre plutôt qu'à pied.
    god: bool,
    /// Heure de jeu imposée au démarrage, entre 0 et 24.
    hour: Option<f32>,
    /// Jour de jeu imposé, ce qui revient à choisir la phase de la lune.
    day: Option<u32>,
    /// Entrer directement dans le monde, sans passer par le menu principal.
    skip_menu: bool,
    /// Commencer une nouvelle partie directement au réveil.
    skip_intro: bool,
    /// Ouvrir directement un écran donné, sans charger de zone. Sert à examiner — et à
    /// capturer — un menu sans avoir à traverser le jeu pour l'atteindre.
    screen: Option<Screen>,
    /// Onglet du Pip-Boy à ouvrir avec lui : 0 État, 1 Objets, 2 Données.
    pipboy_tab: i32,
    /// Rubrique de cet onglet : `--menu special` ouvre la deuxième page de « Stats ».
    pipboy_sub: i32,
    /// Secondes d'animation à jouer avant la capture.
    ///
    /// Une capture rend la scène telle qu'elle est au chargement. C'est ce qu'il faut pour
    /// comparer deux géométries, mais pas pour vérifier qu'un effet *bouge* : il faut deux
    /// images prises à des instants différents, et donc pouvoir choisir l'instant.
    advance: f32,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            data_path: PathBuf::new(),
            saves: saves::Options::default(),
            show_saves: false,
            section: None,
            esm: DEFAULT_ESM.to_string(),
            command: Command::Map,
            world: WorldConfig::default(),
            screenshot: None,
            bench: None,
            size: (1280, 720),
            camera_pos: None,
            camera_look: None,
            pose: None,
            cellule: None,
            commands: Vec::new(),
            ao: 1.0,
            ao_debug: false,
            shadows: render::SHADOW_RESOLUTION,
            models: None,
            expo: 1.0,
            sky_mode: SkyMode::default(),
            bloom: 1.0,
            vent: 1.0,
            god: false,
            hour: None,
            day: None,
            skip_menu: false,
            skip_intro: false,
            screen: None,
            pipboy_tab: 0,
            pipboy_sub: 0,
            advance: 0.0,
        }
    }
}

fn parse_args() -> Result<Options, String> {
    let mut opts = Options::default();
    let mut data_path = None;
    let mut args = std::env::args().skip(1).peekable();
    let mut positional: Vec<String> = Vec::new();
    let mut tour: Option<PathBuf> = None;

    // Petit parseur maison : la ligne de commande reste simple, et ça évite d'ajouter `clap`
    // (et ses ~15 dépendances transitives) pour une poignée d'options.
    while let Some(arg) = args.next() {
        let mut next = |name: &str| -> Result<String, String> {
            args.next().ok_or_else(|| format!("l'option {name} attend une valeur"))
        };
        let parse_i32 = |v: String, name: &str| -> Result<i32, String> {
            v.parse().map_err(|_| format!("{name} : '{v}' n'est pas un entier"))
        };
        let parse_f32 = |v: String, name: &str| -> Result<f32, String> {
            v.parse().map_err(|_| format!("{name} : '{v}' n'est pas un nombre"))
        };

        match arg.as_str() {
            "--tour" => tour = Some(PathBuf::from(next("--tour")?)),
            "--data" => data_path = Some(PathBuf::from(next("--data")?)),
            "--save-dir" => opts.saves.dir = Some(next("--save-dir")?.into()),
            "--load" => opts.saves.load = Some(next("--load")?.into()),
            "--save-as" => opts.saves.save = Some(next("--save-as")?.into()),
            "--export-fos" => opts.saves.export = Some(next("--export-fos")?.into()),
            "--fos-template" => opts.saves.template = Some(next("--fos-template")?.into()),
            "--esm" => opts.esm = next("--esm")?,
            "--worldspace" => opts.world.worldspace = next("--worldspace")?,
            "--cell" => {
                let x = parse_i32(next("--cell")?, "--cell")?;
                let y = parse_i32(next("--cell")?, "--cell")?;
                opts.world.center_cell = (x, y);
            }
            "--radius" => {
                let value = next("--radius")?;
                opts.world.radius_cells = match value.as_str() {
                    "all" | "tout" => None,
                    _ => Some(parse_i32(value, "--radius")?),
                };
            }
            "--all" => opts.world.radius_cells = None,
            "--lod" => {
                let cells = parse_f32(next("--lod")?, "--lod")?.max(0.0);
                opts.world.lod_distance = cells * formats::esm::CELL_SIZE;
            }
            "--god" => opts.god = true,
            "--hour" | "--heure" => {
                opts.hour = Some(parse_f32(next("--hour")?, "--hour")?.rem_euclid(24.0));
            }
            "--grass" | "--herbe" => {
                let cells = parse_f32(next("--grass")?, "--grass")?;
                opts.world.grass_cells = cells.clamp(0.0, 64.0) as i32;
            }
            "--day" | "--jour" => {
                opts.day = Some(parse_f32(next("--day")?, "--day")?.clamp(0.0, 1e6) as u32);
            }
            "--play" | "--jouer" => opts.skip_menu = true,
            "--skip-intro" | "--sans-intro" => opts.skip_intro = true,
            "--menu" => {
                let name = next("--menu")?;
                opts.section = None;
                opts.show_saves = false;
                opts.screen = Some(match name.to_lowercase().as_str() {
                    "principal" | "main" => Screen::Main,
                    "audio" => { opts.section = Some(Section::Audio); Screen::Main }
                    "commandes" | "controls" => { opts.section = Some(Section::Controls); Screen::Main }
                    "affichage" | "display" => { opts.section = Some(Section::Display); Screen::Main }
                    "charger" | "load" => { opts.show_saves = true; Screen::Main }
                    "chargement" | "loading" => Screen::Loading,
                    "pause" => Screen::Pause,
                    "cinematique" | "cinématique" | "intro" => Screen::Cinematic,
                    "pipboy" | "pip-boy" | "etat" | "état" => Screen::Pipboy,
                    "special" | "competences" | "compétences" | "general" | "général" => {
                        opts.pipboy_sub = match name.to_lowercase().as_str() {
                            "special" => 1,
                            "general" | "général" => 4,
                            _ => 2,
                        };
                        Screen::Pipboy
                    }
                    "objets" | "items" => {
                        opts.pipboy_tab = 1;
                        Screen::Pipboy
                    }
                    "donnees" | "données" | "data" | "monde" | "locale" | "notes" | "radio" => {
                        opts.pipboy_tab = 2;
                        let index = match name.to_lowercase().as_str() {
                            "locale" => 0,
                            "monde" => 1,
                            "notes" => game::pipboy::NOTES,
                            "radio" => game::pipboy::RADIO,
                            _ => game::pipboy::QUESTS,
                        };
                        opts.pipboy_sub = index as i32 - game::pipboy::QUESTS as i32;
                        Screen::Pipboy
                    }
                    other => return Err(format!("--menu : écran inconnu '{other}'")),
                });
            }
            "--no-terrain" => opts.world.load_terrain = false,
            "--include-disabled" => opts.world.include_disabled = true,
            "--screenshot" => opts.screenshot = Some(PathBuf::from(next("--screenshot")?)),
            "--avance" | "--advance" => {
                opts.advance = parse_f32(next("--avance")?, "--avance")?.clamp(0.0, 3600.0);
            }
            "--ao" => opts.ao = parse_f32(next("--ao")?, "--ao")?.clamp(0.0, 4.0),
            "--ao-debug" => opts.ao_debug = true,
            "--modeles" | "--models" => {
                opts.models = match next("--modeles")?.parse::<u8>() {
                    Ok(n @ 0..=2) => Some(n),
                    _ => return Err("--modeles attend 0, 1 ou 2".into()),
                };
            }
            "--ombres" | "--shadows" => {
                opts.shadows = parse_i32(next("--ombres")?, "--ombres")?.clamp(0, 8192) as u32;
            }
            "--expo" => opts.expo = parse_f32(next("--expo")?, "--expo")?.clamp(0.05, 8.0),
            "--ciel" | "--sky" => opts.sky_mode = next("--ciel")?.parse()?,
            "--bloom" => opts.bloom = parse_f32(next("--bloom")?, "--bloom")?.clamp(0.0, 4.0),
            "--vent" | "--wind" => opts.vent = parse_f32(next("--vent")?, "--vent")?.clamp(0.0, 8.0),
            "--bench" => opts.bench = Some(parse_i32(next("--bench")?, "--bench")?.max(1) as u32),
            "--camera" => {
                let x = parse_f32(next("--camera")?, "--camera")?;
                let y = parse_f32(next("--camera")?, "--camera")?;
                let z = parse_f32(next("--camera")?, "--camera")?;
                opts.camera_pos = Some([x, y, z]);
            }
            "--cellule" => opts.cellule = Some(next("--cellule")?.to_string()),
            "--commande" | "--command" => opts.commands.push(next("--commande")?),
            "--pose" => {
                let names = next("--pose")?.split(',').map(str::to_string).collect();
                let time = parse_f32(next("--pose")?, "--pose")?;
                opts.pose = Some((names, time));
            }
            "--look" => {
                let yaw = parse_f32(next("--look")?, "--look")?;
                let pitch = parse_f32(next("--look")?, "--look")?;
                opts.camera_look = Some((yaw, pitch));
            }
            "--size" => {
                let w = parse_i32(next("--size")?, "--size")?.max(1) as u32;
                let h = parse_i32(next("--size")?, "--size")?.max(1) as u32;
                opts.size = (w, h);
            }
            "--help" | "-h" => {
                println!("{}", HELP);
                std::process::exit(0);
            }
            other if other.starts_with("--") => return Err(format!("option inconnue : {other}")),
            other => positional.push(other.to_string()),
        }
    }

    // Compatibilité avec l'ancienne ligne de commande : `fnv_rengine <Data> map|<mesh.nif>`.
    if positional.first().is_some_and(|p| PathBuf::from(p).is_dir()) {
        data_path = Some(PathBuf::from(positional.remove(0)));
    }
    opts.data_path = data_path.unwrap_or_else(vfs::default_data_path);

    opts.command = match positional.first().map(String::as_str) {
        None => Command::Map,
        Some("map") => Command::Map,
        Some("demo") => Command::Demo(positional.get(1).cloned()),
        Some("plugins") => match &positional[1..] {
            [path] if !path.trim().is_empty() => Command::Plugins(PathBuf::from(path)),
            _ => return Err("usage : plugins <rapport.html ou rapport.json>".into()),
        },
        Some("find") => Command::Find(
            positional.get(1).cloned().ok_or_else(|| "la commande 'find' attend un motif".to_string())?,
        ),
        Some("blocks") => Command::Blocks(
            positional.get(1).cloned().ok_or_else(|| "la commande 'blocks' attend un motif".to_string())?,
        ),
        Some("extract") => Command::Extract(
            positional.get(1).cloned().ok_or_else(|| "la commande 'extract' attend un motif".to_string())?,
            positional.get(2).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("extrait")),
        ),
        Some("sons") => Command::Sounds(positional.get(1).cloned().unwrap_or_default(), tour),
        Some("bink") => Command::Bink(
            positional.get(1).cloned().unwrap_or_else(|| "0".to_string()),
            positional.get(2).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("bink.png")),
        ),
        Some("os") => Command::Bones(
            positional.get(1).cloned().unwrap_or_else(|| SKINNED_SAMPLE.to_string()),
        ),
        // Un argument isolé qui ressemble à un chemin de maillage : mode démo.
        Some(other) if other.to_lowercase().ends_with(".nif") => Command::Demo(Some(other.to_string())),
        Some(other) => return Err(format!("commande inconnue : {other}")),
    };

    if opts.saves.load.is_some() && (opts.skip_intro || opts.screen.is_some() || opts.cellule.is_some()) {
        return Err("--load est incompatible avec --skip-intro, --menu et --cellule".into());
    }
    if opts.saves.save.is_some() || opts.saves.export.is_some() {
        if opts.screen.is_some() || opts.skip_intro || !matches!(opts.command, Command::Map) {
            return Err("une sauvegarde en ligne de commande nécessite une partie jouable".into());
        }
        opts.skip_menu = true;
    }
    Ok(opts)
}

const HELP: &str = r#"Fallout: New Vegas - REngine

USAGE
  fnv_rengine [OPTIONS] [COMMANDE]

COMMANDES
  map                  charge une zone du monde extérieur (par défaut)
  demo [chemin.nif]    affiche un seul maillage, cadré automatiquement
  plugins <rapport>    inventorie les maîtres et les conflits ESM et ESP dans
                       un nouveau fichier .html interactif ou .json hors de Data
  find <motif>         liste les fichiers du VFS dont le chemin contient <motif>
  blocks <motif>       recense les types de blocs des NIF correspondants, et
                       mesure combien de leurs systèmes de particules sont
                       reconstitués par le moteur
  extract <motif> [d]  extrait sur le disque les fichiers du VFS dont le chemin
                       contient <motif> (dossier 'extrait' par défaut)
  sons [motif]         recense les 3 190 sons du plugin, les résout dans les
                       archives et les décode ; <motif> détaille ceux dont
                       l'identifiant d'éditeur le contient
  bink [n|son] [sortie] décode la cinématique d'ouverture sans l'afficher : son
                       image n en PNG, ou toute sa piste son en flottants 32 bits
                       entrelacés ; mesure au passage la vitesse du décodage
  os [chemin|motif]    remet un maillage habillé dans la pose de repos du
                       squelette et mesure ce qui reste d'écart ; avec un motif
                       plutôt qu'un fichier, recense la couverture

OPTIONS
  --data <chemin>          dossier Data\ de l'installation
  --esm <fichier>          plugin à charger (défaut : FalloutNV.esm)
  --worldspace <nom>       identifiant d'éditeur du worldspace (défaut : WastelandNV)
  --cell <x> <y>           cellule au centre de la zone (défaut : -13 -1, Goodsprings)
  --radius <n|all>         rayon en cellules autour du centre (défaut : all, soit la
                           Mojave entière ; un petit rayon charge bien plus vite)
  --all                    charge le worldspace entier (équivaut à --radius all)
  --lod <cellules>         distance à laquelle le décor fin cède la place aux
                           niveaux de détail (défaut : 16 cellules)
  --god                    démarrer en vol libre au lieu de marcher au sol
  --hour <h>               heure de jeu au démarrage, de 0 à 24 (le temps avance
                           ensuite trente fois plus vite que le temps réel)
  --day <n>                jour de jeu au démarrage : c'est lui qui règle la phase
                           de la lune, une phase durant trois jours
  --grass <cellules>       rayon en cellules sur lequel semer l'herbe du sol
                           (défaut : 8 ; 0 pour n'en semer aucune)
  --play                   entrer directement dans le monde, sans menu principal
  --skip-intro             nouvelle partie directement chez Doc Mitchell
  --load <fichier>         ouvrir une partie .reng ou .fos (New Vegas v48)
  --save-dir <dossier>     dossier des .fos, les .reng vont dans le sous-dossier REngine
  --save-as <fichier>      écrire une nouvelle partie .reng après les commandes et quitter
  --export-fos <fichier>   écrire une copie FOS à partir d'une partie importée et quitter
  --fos-template <fichier> utiliser ce .fos comme modèle (quêtes et scripts conservés)
  --menu charger           afficher la liste des parties et leurs aperçus
  --menu audio             ouvrir les volumes du menu Options
  --menu commandes         régler la sensibilité et l'inversion verticale de la souris
  --menu affichage         régler la synchronisation, la cadence et la résolution 3D
  --menu monde            avec --play, ouvrir la carte du monde du Pip-Boy
  --menu locale           avec --play, ouvrir la carte des environs et des portes
  --menu notes            avec --play, lire les notes du Pip-Boy (molette ou Page haut/bas)
                           Entrée écoute ou arrête un holodisque, Espace affiche son texte
  --menu radio            avec --play, afficher les stations reçues par le Pip-Boy
  --menu <écran>           ouvrir un écran seul : principal, chargement, pause,
                           pipboy, objets, donnees (aucune zone n'est chargée) ; avec --play,
                           la zone est chargée puis l'écran ouvert
  --no-terrain             ne pas générer le relief
  --include-disabled       inclure les références désactivées dans le plugin
  --ao <force>             occlusion ambiante : 0 l'éteint, 1 laisse le résultat
                           physique, au-delà creuse les recoins (défaut : 1)
  --ao-debug               affiche l'occlusion seule, en niveaux de gris
  --modeles <0|1|2>        lissage des modèles pour cette partie (non, moyen, élevé)
  --ombres <texels>        finesse des ombres portées, par cascade : de 128 à 8192
                           (défaut : 2048 ; 0 les éteint)
  --expo <facteur>         corrige la luminosité, en multiple de l'exposition que
                           l'heure commande (défaut : 1)
  --ciel <rendu>           atmosphere (défaut) ou original, aussi dans la console avec ciel
  --bloom <force>          débordement des sources vives (défaut : 1 ; 0 l'éteint)
  --vent <force>           force du vent qui fait ployer l'herbe et le feuillage, en
                           multiple de celle de la météo (défaut : 1 ; 0 le coupe)
  --screenshot <fic.png>   rend une image hors écran puis quitte
  --avance <secondes>      joue ce nombre de secondes d'animation avant la capture,
                           pour voir bouger ce qui bouge (défaut : 0)
  --size <l> <h>           taille de la fenêtre ou de la capture (défaut : 1280 720)
  --cellule <nom>          entrer dans une cellule close sitôt la zone chargée
  --commande <ligne>       jouer une ligne de console après le chargement, par
                           exemple --commande "additem Stimpak 3" (répétable)
  --camera <x> <y> <z>     position imposée de la caméra (unités du jeu)
  --look <lacet> <tangage> orientation imposée, en degrés
  -h, --help               affiche cette aide

CONTRÔLES
  dans les menus     flèches ou ZS pour se déplacer, Entrée pour valider,
                     souris et clic gauche également
  pendant l'intro    Échap, Espace, Entrée ou clic gauche pour passer
  au réveil          Espace, Entrée, E ou clic gauche pour passer une réplique
                     saisir le nom au clavier, puis valider par Entrée
  Échap              ouvrir le menu pause, ou revenir au jeu
  Tab                ouvrir le Pip-Boy, ou revenir au jeu
  ²                  basculer entre première personne et god mode (vol libre)
  ZQSD / WASD        déplacement
  Clic gauche        capturer la souris
  C                  activer/désactiver le culling
  F2                 capture d'écran (screenshot.png)
  F5 / F9            sauvegarde rapide / chargement rapide REngine

  à pied             Espace saute, Ctrl marche, Maj court vite
  en vol libre       Espace / Ctrl monte et descend, Maj accélère,
                     molette règle la vitesse"#;

/// Cherche un maillage de démonstration quand l'utilisateur n'en précise aucun.
fn pick_demo_mesh(vfs: &VirtualFileSystem) -> Option<String> {
    for needle in ["meshes\\weapons", "meshes\\architecture", "meshes\\clutter"] {
        if let Some(path) = vfs.find(needle).into_iter().find(|p| p.ends_with(".nif")) {
            return Some(path);
        }
    }
    None
}

/// L'écran de chargement, et ce qu'il faut pour le redessiner entre deux étapes.
///
/// Le chargement d'une zone ne rend pas la main à la boucle d'événements : il faut donc pouvoir
/// dessiner depuis l'intérieur du chargeur. Cette structure rassemble les emprunts nécessaires,
/// ce qui permet de les prendre séparément des autres champs de l'application.
struct LoadingScreen<'a> {
    menu: &'a mut Menu,
    list: &'a mut DrawList,
    data: &'a EsmContents,
    character: &'a Character,
    size: (u32, u32),
    /// Faux en mode capture : il n'y a alors pas de fenêtre à rafraîchir.
    visible: bool,
}

impl LoadingScreen<'_> {
    /// Affiche l'étape en cours. Le monde n'est pas dessiné : il est en cours de construction.
    fn step(&mut self, renderer: &mut Renderer, fraction: f32, label: &str) {
        if !self.visible {
            return;
        }
        self.menu.set_progress(fraction, label);
        self.menu.draw(self.list, self.size, self.data, self.character, None, &HudState::default());
        renderer.set_interface(self.list);
        let _ = renderer.render_interface_only();
    }
}

/// La zone chargée, telle que la simulation la voit — par opposition au renderer, qui en garde sa
/// propre copie en triangles.
///
/// Ces quatre pièces naissent du même chargement et meurent au suivant ; les tenir ensemble évite
/// le n-uplet de plus en plus long qu'il fallait sinon promener de fonction en fonction.
#[derive(Default)]
struct Scene {
    /// Le relief, interrogé à chaque pas pour savoir où poser les pieds.
    heights: HeightField,
    /// Les murs, les rochers et les meubles : ce qui arrête le personnage.
    collision: CollisionWorld,
    /// Les objets libres de bouger, et le solveur qui les fait tomber quand on les bouscule.
    physics: PhysicsWorld,
    /// Les portes, les couvercles et les leviers du dehors.
    fixtures: render::fixtures::Fixtures,
    movement: Movement,
    /// L'heure du jeu et la météo : c'est de là que le rendu tire toutes ses couleurs.
    sky: Sky,
    /// Les sons posés sur la carte : leurs positions, le catalogue étant lu au démarrage.
    emitters: Vec<Emitter>,
    /// Les habitants, et de quoi faire respirer ceux qui sont près du joueur.
    cast: Option<render::world::Cast>,
    /// Les scripts du jeu, liés et en train de tourner.
    machine: script::Machine,
    /// Ce que le joueur peut viser et activer, dehors.
    reachables: Reachables,
    /// Les lumières du dehors, pour les remettre en ressortant.
    lights: Vec<render::camera::SceneLight>,
    /// Le plugin lu, gardé entier : c'est de lui qu'une cellule close est montée, au moment où le
    /// joueur en pousse la porte.
    contents: Arc<EsmContents>,
    /// Les cellules closes déjà montées, par FormID de `CELL`.
    ///
    /// On n'en démonte aucune. Une pièce pèse quelques mégaoctets là où reconstruire la Mojave
    /// coûte dix secondes : ressortir du saloon puis y rentrer doit être instantané, et c'est le
    /// seul endroit où ce choix se paie.
    interiors: HashMap<u32, render::interior::Mounted>,
    /// Où se tient le joueur : 0 dehors, le FormID de la cellule sinon.
    here: u32,
    /// Les habitants d'ici n'ont pas encore consulté les conditions de leurs paquets.
    refresh_packages: bool,
    /// Prochain numéro de lieu à attribuer à une cellule montée. Jamais 0, qui est le dehors.
    next_location: u16,
}

impl Scene {
    /// Le décor qui arrête le joueur, là où il se trouve.
    ///
    /// Les deux mondes ne se mêlent jamais : les repères se recouvrant, garder la Mojave solide
    /// pendant qu'on est dans le saloon ferait buter le joueur sur un rocher situé ailleurs.
    pub(crate) fn solid(&self) -> &CollisionWorld {
        match self.interiors.get(&self.here) {
            Some(mounted) => &mounted.collision,
            None => &self.collision,
        }
    }

    /// Les habitants qu'on peut animer là où se trouve le joueur : ceux du dehors, ou ceux de la
    /// pièce. Jamais les deux — les repères se recouvrent, et chaque scène vit dans le sien.
    /// Met les habitants d'ici dans l'état que les scripts leur donnent : là ou absents, vivants
    /// ou morts. À faire avant de les animer.
    fn sync_cast(&mut self, renderer: &mut Renderer, dialogue: Option<&game::dialogue::Dialogue>) {
        let machine = &self.machine;
        let cast = match self.here {
            0 => self.cast.as_mut(),
            cell => self.interiors.get_mut(&cell).and_then(|mounted| mounted.cast.as_mut()),
        };
        if let Some(cast) = cast {
            cast.speaking(dialogue.and_then(game::dialogue::Dialogue::expression));
            cast.sync(
                renderer,
                |reference| machine.is_present(reference),
                |reference| machine.is_dead(reference),
                |reference| machine.health_fraction(reference),
                |reference| machine.furniture_of(reference),
            );
        }
    }

    fn cast_here(&mut self) -> Option<&mut render::world::Cast> {
        match self.here {
            0 => self.cast.as_mut(),
            cell => self.interiors.get_mut(&cell).and_then(|mounted| mounted.cast.as_mut()),
        }
    }

    /// Ce que le joueur peut viser, là où il se trouve.
    fn reachables(&self) -> &Reachables {
        match self.interiors.get(&self.here) {
            Some(mounted) => &mounted.reachables,
            None => &self.reachables,
        }
    }

    /// Comment le sol porte le joueur ici.
    fn ground_under(&self, feet: [f32; 3]) -> player::Ground {
        if self.here != 0 {
            // Une pièce close n'a pas de relief : son plancher est un maillage, et c'est la
            // collision qui rattrape la chute.
            return player::Ground::Solid;
        }
        match self.heights.height_at(feet[0], feet[1]) {
            Some(altitude) => player::Ground::Terrain(altitude),
            None => player::Ground::Void,
        }
    }
}

/// Le seuil qu'une porte du jeu désigne à l'intérieur d'une cellule donnée.
///
/// C'est le seul endroit d'une pièce dont on sache avec certitude qu'il est praticable : le plugin
/// l'a placé là pour y déposer le joueur, et un seuil est par construction dégagé. Tout autre point
/// — l'origine du repère, le barycentre des meubles, la position d'une porte — tombe dans un mur
/// une fois sur deux, et le dégagement du décor solide y jette alors le joueur sur le toit.
fn arrival_inside(contents: &EsmContents, cell: u32) -> Option<[f32; 3]> {
    contents
        .references
        .iter()
        .chain(contents.interiors.values().flat_map(|c| &c.references))
        .filter_map(|reference| reference.teleport)
        .find(|teleport| contents.door_cells.get(&teleport.door) == Some(&cell))
        .map(|teleport| teleport.position)
}

/// Charge ce que la commande demande. Tout est « au mieux » : en cas d'échec on l'affiche et le
/// triangle de debug reste à l'écran, pour pouvoir continuer à travailler sur le reste du moteur.
fn load_scene(
    renderer: &mut Renderer,
    opts: &Options,
    vfs: &VirtualFileSystem,
    screen: &mut LoadingScreen,
) -> Scene {
    // Un relief vide, rien de solide, les constantes de repli et un ciel de secours : c'est ce qui
    // reste si le chargement échoue, et ça suffit à voler librement au-dessus de rien.
    let mut world = Scene::default();

    match &opts.command {
        Command::Plugins(_)
        | Command::Find(_)
        | Command::Blocks(_)
        | Command::Extract(..)
        | Command::Sounds(..)
        | Command::Bones(_)
        | Command::Bink(..) => {
            unreachable!("traités avant l'ouverture de la fenêtre")
        }

        Command::Demo(path) => {
            let Some(path) = path.clone().or_else(|| pick_demo_mesh(vfs)) else {
                eprintln!("[Main] Aucun maillage .nif trouvé dans les archives montées.");
                return world;
            };
            if let Err(e) = render::world::load_single_mesh(renderer, vfs, &path, opts.pose.as_ref()) {
                eprintln!("[Main] {e}");
            }
        }

        Command::Map => {
            let esm_path = opts.data_path.join(&opts.esm);
            let t = Instant::now();
            let mut progress = |renderer: &mut Renderer, fraction: f32, label: &str| {
                screen.step(renderer, fraction, label);
            };
            match render::world::load_world(renderer, vfs, &esm_path, &opts.world, &mut progress) {
                Ok(loaded) => {
                    let stats = &loaded.stats;
                    println!(
                    "[Main] Zone chargée en {:.2?} : {} références placées, {} modèles ({} manquants), \
                     {} sous-maillages, {} textures, {} cellules de terrain, {} couches peintes, \
                     {} nappes d'eau, {} systèmes de particules, {} sous-maillages animés, \
                     {} au vent, LOD {} cellules + {} blocs, {} triangles, {} objets solides.",
                    t.elapsed(),
                    stats.references_placed,
                    stats.models_loaded,
                    stats.models_missing,
                    stats.submeshes,
                    stats.textures_unique - stats.textures_missing,
                    stats.terrain_cells,
                    stats.terrain_layers,
                    stats.water_cells,
                    stats.particle_systems,
                    stats.submeshes_animated,
                    stats.swaying_submeshes,
                    stats.terrain_lod_cells,
                    stats.object_lod_blocks,
                    stats.triangles,
                    stats.solid_bodies,
                    );
                    world = Scene {
                        heights: loaded.heights,
                        collision: loaded.collision,
                        physics: loaded.physics,
                        fixtures: loaded.fixtures,
                        movement: loaded.movement,
                        sky: loaded.sky,
                        emitters: loaded.emitters,
                        cast: loaded.cast,
                        machine: loaded.machine,
                        reachables: loaded.reachables,
                        lights: loaded.lights,
                        contents: loaded.contents,
                        ..Scene::default()
                    };
                    // Les portes que le plugin veut entrebâillées.
                    world.settle_fixtures(0, renderer);
                }
                Err(e) => eprintln!("[Main] Chargement de la carte impossible : {e}"),
            }
        }
    }

    // Point de vue imposé : appliqué après le chargement, qui règle sinon la caméra lui-même.
    if opts.camera_pos.is_some() || opts.camera_look.is_some() {
        let camera = renderer.camera();
        let position = opts.camera_pos.unwrap_or(camera.position);
        let (yaw, pitch) = opts
            .camera_look
            .unwrap_or((camera.yaw.to_degrees(), camera.pitch.to_degrees()));
        renderer.set_camera_pose(position, yaw, pitch);
        println!("[Main] Caméra : position {position:?}, lacet {yaw:.0}°, tangage {pitch:.0}°.");
    }

    world
}

/// Charge la scène, puis y installe le personnage.
///
/// Fonction libre plutôt que méthode : elle a besoin du renderer *et* de l'état de l'application
/// en même temps, ce qu'un `&mut self` interdirait.
fn install_scene(
    opts: &Options,
    renderer: &mut Renderer,
    vfs: &VirtualFileSystem,
    screen: &mut LoadingScreen,
) -> (Player, Scene) {
    let mut scene = load_scene(renderer, opts, vfs, screen);

    // Une heure imposée sert à comparer deux captures au même instant — et à regarder le
    // coucher de soleil sans attendre les quarante-huit minutes que dure une journée de jeu.
    if let Some(hour) = opts.hour {
        scene.sky.set_hour(hour);
    }
    // Le jour imposé sert à la lune : sa phase n'avance que d'un cran tous les trois jours de
    // jeu, soit toutes les deux minutes et demie de temps réel.
    if let Some(day) = opts.day {
        scene.sky.set_day(day);
    }
    if opts.hour.is_some() || opts.day.is_some() {
        let sky = scene.sky.atmosphere();
        println!("[Ciel] Jour {:.2}, phase {}, fraction éclairée {:.3}, visibilité {:.3}",
                 scene.sky.days(), sky.moon_phase, sky.moon_fraction, sky.moon_visibility);
        renderer.set_atmosphere(sky);
    }
    // Une capture doit être reproductible : deux exécutions au même endroit doivent donner la
    // même image, donc le ciel ne bouge pas quand on ne fait que photographier.
    scene.sky.running = opts.screenshot.is_none() && opts.bench.is_none();

    // Le vol libre s'impose quand il n'y a pas de sol à fouler, quand la ligne de commande
    // réclame un point de vue précis — le respecter compte plus que de marcher — ou quand on
    // regarde un modèle isolé.
    let free = opts.god
        || scene.heights.is_empty()
        || opts.camera_pos.is_some()
        || !matches!(opts.command, Command::Map);
    if free {
        println!("[Jeu] Mode : {}. Console : touche ².", Mode::God.label());
        return (Player::new(renderer.camera().position, Mode::God), scene);
    }

    // À pied, on apparaît debout au centre de la cellule demandée, et non au-dessus d'elle.
    let cell = opts.world.center_cell;
    let (x, y) = ((cell.0 as f32 + 0.5) * CELL_SIZE, (cell.1 as f32 + 0.5) * CELL_SIZE);
    let ground = scene.heights.height_at(x, y).unwrap_or(0.0);
    let mut player = Player::new([x, y, ground], Mode::FirstPerson);
    let lift = player.settle(&scene.collision);

    let yaw = renderer.camera().yaw.to_degrees();
    renderer.set_camera_pose(player.eye(&scene.movement), yaw, 0.0);
    println!(
        "[Jeu] Mode : {} — au sol en ({x:.0}, {y:.0}), altitude {ground:.0}{}. Console : touche ².",
        Mode::FirstPerson.label(),
        if lift.abs() < 0.5 {
            String::new()
        } else {
            format!(", décor solide à {:.0}", player.feet[2])
        }
    );
    (player, scene)
}

/// Joue `seconds` secondes d'animation, par pas fixes, avant une capture.
///
/// Le pas est celui du rendu à soixante images par seconde : les simulations de particules sont
/// sensibles à sa taille, et un unique bond de trente secondes ne donnerait pas la même scène
/// qu'une lecture continue.
fn advance_animation(
    renderer: &mut Renderer,
    mut cast: Option<&mut render::world::Cast>,
    hour: f32,
    seconds: f32,
) {
    const STEP: f32 = 1.0 / 60.0;

    let eye = renderer.camera().position;
    // Les habitants se distribuent même sans temps à jouer : sans ce premier pas, leur scène
    // resterait vide et une capture ne montrerait que les statues du chargement.
    if let Some(cast) = cast.as_deref_mut() {
        cast.animate(renderer, eye, hour, 0.0);
    }
    if seconds <= 0.0 {
        return;
    }
    let steps = (seconds / STEP).round() as u32;
    let mut spent = std::time::Duration::ZERO;
    let mut alive = 0;
    // Une capture ne montre qu'un instant : sans cette mesure, rien ne distingue une foule qui
    // vaque d'une foule figée dont on aurait simplement photographié deux fois la même pose.
    let before = cast.as_deref().map(|cast| cast.whereabouts()).unwrap_or_default();
    for _ in 0..steps {
        renderer.advance(STEP);
        if let Some(cast) = cast.as_deref_mut() {
            let t = Instant::now();
            alive = cast.animate(renderer, eye, hour, STEP);
            spent += t.elapsed();
        }
    }
    // Un pas de moins d'une unité est du sur-place : le personnage se recale sur le sol du plan
    // de marche, ou pivote vers son but sans avancer encore.
    let walked: Vec<f32> = cast
        .as_deref()
        .map(|cast| cast.whereabouts())
        .unwrap_or_default()
        .iter()
        .zip(&before)
        .map(|(to, from)| ((to[0] - from[0]).powi(2) + (to[1] - from[1]).powi(2)).sqrt())
        .filter(|&step| step >= 1.0)
        .collect();
    println!(
        "[Main] {seconds:.1} s d'animation jouées avant la capture, dont {:.2} ms par image \
         pour {alive} habitant(s) en scène ; {} habitant(s) ont marché, de {:.0} unités en \
         moyenne et {:.0} au plus.",
        spent.as_secs_f64() * 1000.0 / steps.max(1) as f64,
        walked.len(),
        walked.iter().sum::<f32>() / walked.len().max(1) as f32,
        walked.iter().copied().fold(0.0, f32::max),
    );
}

fn save_screenshot(renderer: &mut Renderer, path: &std::path::Path, size: (u32, u32)) {
    let pixels = renderer.render_to_image(size.0, size.1);
    match image::RgbaImage::from_raw(size.0, size.1, pixels) {
        Some(img) => match img.save(path) {
            Ok(()) => println!(
                "[Main] Capture enregistrée : {} ({} appels de dessin, {}/{} instances, {} k triangles).",
                path.display(),
                renderer.stats.draw_calls,
                renderer.stats.instances_drawn,
                renderer.stats.instances_total,
                renderer.stats.triangles / 1000
            ),
            Err(e) => eprintln!("[Main] Écriture de '{}' impossible : {e}", path.display()),
        },
        None => eprintln!("[Main] Dimensions de capture incohérentes."),
    }
}

fn mount_or_exit(opts: &Options) -> Option<VirtualFileSystem> {
    match VirtualFileSystem::mount(&opts.data_path) {
        Ok(vfs) => Some(vfs),
        Err(e) => {
            eprintln!("[Main] {e}");
            std::process::exit(1);
        }
    }
}

/// Sort du VFS, sur le disque, tous les fichiers dont le chemin contient `needle`.
///
/// Le pendant de `find` : celle-ci dit quels fichiers existent, celle-là permet de les regarder.
/// Indispensable pour travailler sur un format qu'on ne sait pas encore lire — les `.xml`
/// d'interface et les `.fnt` de polices vivent tous dans les archives.
fn extract_files(vfs: &VirtualFileSystem, needle: &str, destination: &std::path::Path) {
    let paths = vfs.find(needle);
    println!("[Extract] {} fichier(s) pour '{needle}' vers {}", paths.len(), destination.display());

    let (mut written, mut failed) = (0usize, 0usize);
    for path in &paths {
        let target = destination.join(path.replace('\\', "/"));
        let write = || -> Result<(), String> {
            let bytes = vfs.read(path).map_err(|e| e.to_string())?;
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            std::fs::write(&target, bytes).map_err(|e| e.to_string())
        };
        match write() {
            Ok(()) => written += 1,
            Err(e) => {
                eprintln!("[Extract] ! {path} : {e}");
                failed += 1;
            }
        }
    }
    println!("[Extract] {written} écrit(s), {failed} en échec.");
}

/// Écrit un tour d'horizon spatialisé : le son fait le tour de l'auditeur, puis s'éloigne.
///
/// Le mélangeur ne s'entend pas dans un test unitaire, et une capture d'écran ne l'aidera pas.
/// Ce fichier est la seule preuve qui se juge d'une oreille : au casque, le son doit passer
/// franchement d'un côté à l'autre, s'assourdir en passant derrière la tête, et s'éloigner en
/// perdant ses aigus avant son volume.
fn write_spatial_tour(clip: Arc<audio::decode::Clip>, falloff: audio::mixer::Falloff, path: &std::path::Path) {
    use audio::mixer::{Bus, Command, Mixer, Start};

    /// Le tour complet, puis l'éloignement.
    const TURN: f32 = 8.0;
    const AWAY: f32 = 4.0;
    const RATE: u32 = 48_000;
    /// Rayon de l'orbite : dans la zone de plein volume du son, pour que seule la direction parle.
    const ORBIT: f32 = 250.0;

    let mut mixer = Mixer::new(RATE);
    mixer.apply(Command::Start(Box::new(Start {
        id: 1,
        clip,
        position: [ORBIT, 0.0, 0.0],
        falloff: Some(falloff),
        gain: 1.0,
        pitch: 1.0,
        looping: true,
        fade_in: 0.0,
        bus: Bus::Effect,
    })));

    // Rendu par tranches d'un centième de seconde : c'est la cadence à laquelle le jeu déplace
    // réellement son auditeur, et rendre le tour d'un seul bloc ne dirait rien du lissage.
    const SLICE: usize = RATE as usize / 100;
    let mut out: Vec<f32> = Vec::new();
    let mut block = vec![0.0f32; SLICE * 2];
    let slices = ((TURN + AWAY) * 100.0) as usize;
    for i in 0..slices {
        let t = i as f32 / 100.0;
        let position = if t < TURN {
            // Un tour complet, en partant de droit devant.
            let angle = t / TURN * std::f32::consts::TAU;
            [ORBIT * angle.cos(), -ORBIT * angle.sin(), 0.0]
        } else {
            // Puis tout droit devant, jusqu'à la limite d'audibilité.
            [ORBIT + (t - TURN) / AWAY * (falloff.max - ORBIT), 0.0, 0.0]
        };
        mixer.apply(Command::Move { id: 1, position });
        mixer.render(&mut block);
        out.extend_from_slice(&block);
    }

    // Un WAV PCM 16 bits, que n'importe quel lecteur ouvre.
    let samples: Vec<u8> = out
        .iter()
        .flat_map(|s| ((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes())
        .collect();
    let mut file = b"RIFF".to_vec();
    file.extend_from_slice(&(36 + samples.len() as u32).to_le_bytes());
    file.extend_from_slice(b"WAVEfmt ");
    file.extend_from_slice(&16u32.to_le_bytes());
    file.extend_from_slice(&1u16.to_le_bytes()); // PCM
    file.extend_from_slice(&2u16.to_le_bytes()); // stéréo
    file.extend_from_slice(&RATE.to_le_bytes());
    file.extend_from_slice(&(RATE * 4).to_le_bytes());
    file.extend_from_slice(&4u16.to_le_bytes());
    file.extend_from_slice(&16u16.to_le_bytes());
    file.extend_from_slice(b"data");
    file.extend_from_slice(&(samples.len() as u32).to_le_bytes());
    file.extend_from_slice(&samples);

    match std::fs::write(path, &file) {
        Ok(()) => println!(
            "[Sons] Tour d'horizon écrit dans {} : {TURN:.0} s de rotation puis {AWAY:.0} s d'éloignement.",
            path.display()
        ),
        Err(e) => eprintln!("[Sons] Écriture de {} impossible : {e}", path.display()),
    }
}

/// Le son d'interface qui accompagne un choix de menu.
///
/// Le jeu distingue les deux : on valide avec un déclic sec, on recule avec un son plus mat.
/// Confondre les deux fait perdre l'information la plus utile que porte un menu sonore — savoir,
/// sans regarder, si on vient d'avancer ou de reculer.
fn sound_of(action: Action) -> &'static str {
    match action {
        Action::None => "uimenufocus",
        Action::MainMenu | Action::Quit => "uimenucancel",
        _ => "uimenuok",
    }
}

/// Recense les 3 190 sons du plugin, les résout dans les archives et les décode réellement.
///
/// C'est la vérification que le reste du moteur ne peut pas faire : jouer une zone n'entend qu'une
/// dizaine de sons, alors que la chaîne complète — un `FNAM` qui désigne un dossier, une extension
/// qui a changé depuis l'écriture du record, un Vorbis ou un MPEG à dérouler — ne se juge que sur
/// l'ensemble du catalogue. `motif` restreint l'affichage détaillé, jamais le recensement.
fn survey_sounds(
    vfs: Arc<VirtualFileSystem>,
    esm_path: &std::path::Path,
    needle: &str,
    tour: Option<&std::path::Path>,
) {
    let t = Instant::now();
    let contents = match esm::load_groups(esm_path, Some(&[b"SOUN"])) {
        Ok(c) => c,
        Err(e) => return eprintln!("[Sons] Plugin illisible : {e}"),
    };
    println!("[Sons] {} record(s) SOUN lus en {:.2?}.", contents.sounds.len(), t.elapsed());

    let needle = needle.to_lowercase();
    let mut bank = audio::bank::SoundBank::new(vfs.clone(), 1);
    let mut by_name: Vec<(&String, &u32)> = contents.sounds_by_name.iter().collect();
    by_name.sort();

    let t = Instant::now();
    let (mut playable, mut mute, mut seconds, mut variants) = (0u32, 0u32, 0.0f32, 0usize);
    let mut shown = 0;
    let mut silent: Vec<String> = Vec::new();
    for &(name, &id) in &by_name {
        let Some(sound) = contents.sounds.get(&id) else { continue };
        let paths = bank.variants_of(id, sound).to_vec();
        variants += paths.len();
        // Une seule variante décodée par record : elles partagent le format, et en dérouler
        // neuf mille prendrait dix minutes pour la même conclusion.
        let clip = paths.first().and_then(|p| bank.load(p));
        match &clip {
            Some(c) => {
                playable += 1;
                seconds += c.seconds();
            }
            None => {
                mute += 1;
                silent.push(sound.file.to_lowercase());
            }
        }

        if !needle.is_empty() && name.contains(&needle) && shown < 40 {
            shown += 1;
            // Le tour d'horizon porte sur le premier son trouvé : c'est le motif qui le choisit.
            if let (Some(path), Some(clip), 1) = (tour, clip.clone(), shown) {
                write_spatial_tour(
                    clip,
                    audio::mixer::Falloff {
                        min: sound.min_distance,
                        max: sound.max_distance,
                        curve: sound.curve,
                        fixed: sound.fixed_gain(),
                    },
                    path,
                );
            }
            let detail = match &clip {
                Some(c) => format!("{:.2} s, {} canal/aux, {} Hz", c.seconds(), c.channels, c.rate),
                None => "INTROUVABLE".to_string(),
            };
            println!(
                "  {name:<28} {:<38} {} variante(s), {:.0}-{:.0} u, -{:.1} dB{}{} — {detail}",
                sound.file,
                paths.len(),
                sound.min_distance,
                sound.max_distance,
                sound.attenuation,
                if sound.looping() { ", boucle" } else { "" },
                if sound.flat() { ", plat" } else { "" },
            );
        }
    }

    let stats = bank.stats;
    println!(
        "[Sons] {playable} jouable(s), {mute} muet(s) sur {} — {variants} variante(s) au total, \
         {:.0} s de son décodé en {:.2?}.",
        by_name.len(),
        seconds,
        t.elapsed()
    );
    println!(
        "[Sons] Résolution : {} fichier(s) trouvé(s) tels quels, {} après changement d'extension, \
         {} dossier(s) de variantes, {} introuvable(s).",
        stats.direct, stats.re_extended, stats.folders, stats.missing
    );
    println!(
        "[Sons] Cache : {} clip(s) gardé(s), {:.1} Mo.",
        stats.cached,
        stats.cached_bytes as f32 / (1024.0 * 1024.0)
    );
    // Les musiques nommées par le plugin. Presque toutes désignent un morceau que le moteur ne
    // sait pas encore déclencher — il faudrait suivre la cellule courante — mais les recenser dit
    // au moins si leurs fichiers sont là.
    let mut tracks: Vec<&esm::MusicTrack> = contents.music.values().collect();
    tracks.sort_by(|a, b| a.file.cmp(&b.file));
    let found = tracks
        .iter()
        .filter(|t| !t.file.is_empty())
        .filter(|t| {
            let path = format!("music\\{}", t.file.replace('/', "\\").to_lowercase());
            path.ends_with('\\') || vfs.exists(&path)
        })
        .count();
    println!("[Sons] Musiques (`MUSC`) : {} record(s), {found} fichier(s) présent(s).", tracks.len());
    for track in tracks.iter().take(6) {
        println!("  {:<52} {:+.2} dB", track.file, track.decibels);
    }

    // Les muets, rangés par dossier. Le regroupement compte plus que la liste : il montre d'un
    // coup d'œil s'il s'agit d'un défaut de lecture — qui frapperait au hasard — ou d'assets
    // réellement absents, qui se regroupent alors par provenance.
    if !silent.is_empty() {
        let mut folders: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        for path in &silent {
            let parts: Vec<&str> = path.split('\\').collect();
            *folders.entry(parts[..parts.len().min(3) - 1].join("\\")).or_default() += 1;
        }
        let mut folders: Vec<_> = folders.into_iter().collect();
        folders.sort_by(|a, b| b.1.cmp(&a.1));
        println!("[Sons] Les {} muets, par dossier :", silent.len());
        for (folder, count) in folders.iter().take(12) {
            println!("  {count:4}  {folder}\\");
        }
    }
}

/// Recense les types de blocs de tous les NIF dont le chemin contient `needle`.
///
/// C'est l'outil qui dit quelles fonctionnalités du format les assets réclament *réellement*,
/// plutôt que celles que la spécification autorise. Il évite d'implémenter à l'aveugle : le
/// premier usage a été de constater que les effets de Fallout NV n'emploient presque jamais de
/// `NiParticleSystem` mais des `NiTriStrips` animés par des contrôleurs.
fn survey_blocks(vfs: &VirtualFileSystem, needle: &str) {
    // Les .kf sont des NIF comme les autres — même en-tête, mêmes blocs — mais ne portent que des
    // animations. Les recenser avec le reste est le seul moyen de voir ce qu'elles contiennent.
    let paths: Vec<String> = vfs
        .find(needle)
        .into_iter()
        .filter(|p| p.ends_with(".nif") || p.ends_with(".kf"))
        .collect();
    println!("[Blocks] Analyse de {} fichier(s) contenant '{needle}'...", paths.len());

    let mut counts: std::collections::HashMap<String, (usize, usize)> = std::collections::HashMap::new();
    let mut parsed = 0usize;
    let mut failed = 0usize;
    // Combien de systèmes de particules le fichier déclare, et combien le moteur sait
    // effectivement reconstituer : l'écart mesure ce qui reste à faire.
    let mut declared_systems = 0usize;
    let mut recognised_systems = 0usize;
    let mut examples: Vec<&str> = Vec::new();

    for path in &paths {
        let Ok(bytes) = vfs.read(path) else {
            failed += 1;
            continue;
        };
        match formats::nif::block_type_summary(&bytes) {
            Ok(summary) => {
                parsed += 1;
                for (block_type, count) in summary {
                    if block_type == "NiParticleSystem" {
                        declared_systems += count;
                    }
                    let entry = counts.entry(block_type).or_insert((0, 0));
                    entry.0 += count; // occurrences totales
                    entry.1 += 1; // fichiers concernés
                }
            }
            Err(_) => {
                failed += 1;
                continue;
            }
        }
        if let Ok(model) = formats::nif::parse(&bytes) {
            recognised_systems += model.particle_systems.len();
            if !model.particle_systems.is_empty() && examples.len() < 5 {
                examples.push(path);
            }
        }
    }

    let mut ranked: Vec<(String, (usize, usize))> = counts.into_iter().collect();
    ranked.sort_by(|a, b| b.1 .1.cmp(&a.1 .1).then_with(|| a.0.cmp(&b.0)));

    println!("[Blocks] {parsed} fichier(s) lu(s), {failed} illisible(s).");
    if declared_systems > 0 {
        println!(
            "[Blocks] Particules : {recognised_systems}/{declared_systems} système(s) reconstitué(s) par le moteur."
        );
        for path in &examples {
            println!("[Blocks]   exemple : {path}");
        }
    }
    println!("[Blocks] {:<38} {:>8} {:>10}", "type de bloc", "total", "fichiers");
    for (block_type, (total, files)) in ranked.iter().take(60) {
        println!("[Blocks] {block_type:<38} {total:>8} {files:>10}");
    }
    if ranked.len() > 60 {
        println!("[Blocks] ... et {} autre(s) type(s).", ranked.len() - 60);
    }
}

/// Maillage habillé pris par défaut par la commande `os` : le torse masculin de base.
const SKINNED_SAMPLE: &str = r"meshes\characters\_male\upperbody.nif";

/// Vérifie qu'un maillage habillé se recolle bien à son squelette.
///
/// L'épreuve est celle-ci : un maillage rangé au repos et remis en pose **de repos** doit revenir
/// exactement sur lui-même. Si l'écart n'est pas nul, c'est que la lecture est fausse quelque part
/// — matrice de repos inverse, ordre des os, ou convention de composition — et l'erreur se lit
/// alors en unités du jeu plutôt qu'en membres tordus à l'écran.
fn survey_bones(vfs: &VirtualFileSystem, path: &str) {
    let bytes = match vfs.read(render::world::SKELETON_MESH) {
        Ok(bytes) => bytes,
        Err(e) => return eprintln!("[Os] Squelette illisible : {e:?}"),
    };
    let skeleton = match formats::nif::parse_skeleton(&bytes) {
        Ok(skeleton) => skeleton,
        Err(e) => return eprintln!("[Os] Squelette illisible : {e:?}"),
    };
    println!("[Os] Squelette : {} os depuis {}.", skeleton.bones.len(), render::world::SKELETON_MESH);
    for bone in skeleton.bones.iter().take(6) {
        let parent = bone.parent.map_or("-", |p| skeleton.bones[p].name.as_str());
        println!("[Os]   {} (parent {parent})", bone.name);
    }

    let rest = skeleton.rest_pose();

    // L'animation de repos, sur laquelle se lisent d'un coup les deux façons dont le jeu range ses
    // pistes : huit os en clés explicites, cinquante-deux en B-splines compressées.
    if let Ok(bytes) = vfs.read(render::world::IDLE_ANIMATION) {
        match formats::nif::parse_animation(&bytes) {
            Err(e) => eprintln!("[Os] Animation illisible : {e:?}"),
            Ok(animation) => {
                let known = animation.tracks.iter().filter(|t| skeleton.find(&t.bone).is_some());
                println!(
                    "[Os] Animation '{}' : {:.2}s, {} piste(s) dont {} sur un os connu.",
                    animation.name,
                    animation.duration(),
                    animation.tracks.len(),
                    known.count(),
                );

                // Un quaternion mal déquantifié ou lu au mauvais rang n'a aucune raison de rester
                // de norme 1 : c'est l'épreuve la plus sévère qu'on puisse faire passer à la
                // lecture des B-splines, et elle ne coûte rien.
                let mut worst = 0.0f32;
                for step in 0..=20 {
                    let time = animation.start + animation.duration() * step as f32 / 20.0;
                    for track in &animation.tracks {
                        let Some(q) = track.rotation.sample(time) else { continue };
                        let norm = q.iter().map(|v| v * v).sum::<f32>().sqrt();
                        worst = worst.max((norm - 1.0).abs());
                    }
                }
                println!("[Os]   écart maximal à la norme des quaternions : {worst:.5}.");

                let local = game::animation::local_pose(&skeleton, &animation, animation.start);
                let posed = skeleton.to_world(&local);
                for name in ["Bip01 Head", "Bip01 L Hand", "Bip01 R Foot"] {
                    let Some(bone) = skeleton.find(name) else { continue };
                    let (at, was) = (posed[bone].translation, rest[bone].translation);
                    println!(
                        "[Os]   {name} : repos ({:.0} {:.0} {:.0}) -> pose ({:.0} {:.0} {:.0})",
                        was[0], was[1], was[2], at[0], at[1], at[2],
                    );
                }
            }
        }
    }

    // Un motif plutôt qu'un fichier : on recense alors combien de formes habillées le moteur sait
    // rattacher au squelette, sans détailler chacune.
    if !path.to_lowercase().ends_with(".nif") {
        let mut dressed = 0usize;
        let mut bare = 0usize;
        let mut unknown: HashSet<String> = HashSet::new();
        let paths: Vec<String> = vfs.find(path).into_iter().filter(|p| p.ends_with(".nif")).collect();
        for file in &paths {
            let Ok(bytes) = vfs.read(file) else { continue };
            let Ok(model) = formats::nif::parse(&bytes) else { continue };
            for sub in &model.submeshes {
                match &sub.skin {
                    None => bare += 1,
                    Some(skin) => {
                        dressed += 1;
                        unknown.extend(
                            skin.bones.iter().filter(|n| skeleton.find(n).is_none()).cloned(),
                        );
                    }
                }
            }
        }
        println!(
            "[Os] '{path}' : {} fichier(s), {dressed} forme(s) habillée(s), {bare} sans habillage.",
            paths.len()
        );
        let mut listed: Vec<String> = unknown.into_iter().collect();
        listed.sort();
        if !listed.is_empty() {
            println!("[Os] {} os inconnus du squelette : {}", listed.len(), listed.join(", "));
        }
        return;
    }

    let bytes = match vfs.read(path) {
        Ok(bytes) => bytes,
        Err(e) => return eprintln!("[Os] '{path}' illisible : {e:?}"),
    };
    let model = match formats::nif::parse(&bytes) {
        Ok(model) => model,
        Err(e) => return eprintln!("[Os] '{path}' illisible : {e:?}"),
    };

    for (number, sub) in model.submeshes.iter().enumerate() {
        let Some(skin) = &sub.skin else {
            println!("[Os] Sous-maillage {number} : sans habillage.");
            continue;
        };
        let missing: Vec<&str> = skin
            .bones
            .iter()
            .filter(|name| skeleton.find(name).is_none())
            .map(String::as_str)
            .collect();

        // Remise en pose de repos, sommet par sommet.
        let mut worst = 0.0f32;
        let mut culprit = (0usize, [0.0f32; 3], [0.0f32; 3]);
        for (vertex, position) in sub.positions.iter().enumerate() {
            let mut moved = [0.0f32; 3];
            for slot in 0..formats::nif::BONES_PER_VERTEX {
                let weight = skin.weight_of[vertex][slot];
                if weight <= 0.0 {
                    continue;
                }
                let bone = skin.bone_of[vertex][slot] as usize;
                let Some(pose) = skeleton.find(&skin.bones[bone]).map(|b| rest[b]) else { continue };
                let local = skin.inverse_bind[bone].apply_point(*position);
                let world = pose.apply_point(local);
                for a in 0..3 {
                    moved[a] += world[a] * weight;
                }
            }
            let gap = (0..3).map(|a| (moved[a] - position[a]).powi(2)).sum::<f32>().sqrt();
            if gap > worst {
                worst = gap;
                culprit = (vertex, *position, moved);
            }
        }
        if worst > 1.0 {
            let (vertex, from, to) = culprit;
            println!(
                "[Os]   sommet {vertex} : ({:.1} {:.1} {:.1}) -> ({:.1} {:.1} {:.1}), os {:?} poids {:?}",
                from[0], from[1], from[2], to[0], to[1], to[2],
                skin.bone_of[vertex].map(|b| skin.bones[b as usize].as_str()),
                skin.weight_of[vertex],
            );
        }

        println!(
            "[Os] Sous-maillage {number} : {} sommets, {} os, écart max au repos {worst:.4} unité(s){}.",
            sub.positions.len(),
            skin.bones.len(),
            match missing.is_empty() {
                true => String::new(),
                false => format!(", {} os absents du squelette : {}", missing.len(), missing.join(", ")),
            }
        );
    }
}

struct App {
    saves: saves::Session,
    opts: Options,
    window: Option<Arc<Window>>,
    renderer: Option<Renderer>,

    pressed: HashSet<KeyCode>,
    mouse_captured: bool,
    last_frame: Instant,
    /// Compteur de FPS lissé, affiché dans le titre.
    fps_accumulator: f32,
    fps_frames: u32,

    /// Le personnage : c'est lui qui décide où la caméra a le droit d'être.
    player: Player,
    /// La zone chargée : le sol, le solide, les vitesses et le ciel.
    scene: Scene,
    /// La carte son : les émetteurs du décor, les pas, la musique.
    audio: Audio,
    /// Position du personnage à l'image précédente, pour mesurer la distance parcourue —
    /// c'est elle, et non le temps, qui cadence les pas.
    last_feet: [f32; 3],

    /// Le VFS monté une seule fois, partagé entre le monde et l'interface — celle-ci y puise
    /// ses polices et ses images à la demande.
    vfs: Option<Arc<VirtualFileSystem>>,
    /// Réglages du moteur d'origine (`Fallout_default.ini`).
    settings: Ini,
    /// Libellés, écrans de chargement et noms de caractéristiques, lus dans le plugin sans
    /// toucher au monde.
    game_data: EsmContents,
    menu: Menu,
    /// La console de commandes, ouverte par `²`. Elle se superpose à tout écran et met le
    /// monde en pause tant qu'elle est là.
    console: Console,
    character: Character,
    /// Reconstruite à chaque image, gardée pour ne pas réallouer.
    interface: DrawList,
    /// Position du curseur dans le cadre virtuel des menus.
    cursor: [f32; 2],
    /// Une zone est chargée : quitter le menu pause ramène dedans.
    world_loaded: bool,
    /// Le chargement est demandé et démarrera à la prochaine image, une fois l'écran d'attente
    /// affiché au moins une fois.
    load_pending: bool,
    /// Seule une nouvelle partie demande le réveil, jamais une visite par console.
    new_game: bool,
    wake: Option<Wake>,
    /// La voix de la phrase dite en ce moment.
    voice: Option<u64>,
    /// Les conversations : qui parle, ce qui se dit, ce que le joueur peut répondre.
    dialogue: Option<game::dialogue::Dialogue>,
    /// Une boîte à boutons ouverte par un script, et la référence qui attend la réponse.
    message_box: Option<(u32, game::talk::MessageView)>,
    /// Le nom en cours de saisie, quand `GetPlayerName` le demande.
    name_entry: Option<String>,
    /// Le testeur de VIGUEUR, quand `ShowLoveTesterMenu` l'ouvre.
    vigor: Option<play::VigorScreen>,
    /// Les compétences marquées ou les traits en cours de choix, quand la quête ouvre leur écran.
    choice: Option<game::chargen::Choice>,
    /// Le Reflectron ouvert, avec la tête qu'il montre.
    mirror: Option<play::Mirror>,
    /// La détente : cadence, rechargement, feu continu.
    trigger: arms::Trigger,
    /// Les habitants qui se battent : leur arme, leur cadence, leur poursuite.
    hostiles: hostiles::Hostiles,
    /// Le joueur est mort : sa chute, la caméra qui tourne, puis le rechargement.
    death: Option<death::Death>,
    /// Vue à la troisième personne (touche F, console `vue`).
    third_person: bool,
    /// Rotation de la caméra autour du joueur dans cette vue, en radians (console `vue <angle>`).
    orbit: f32,
    /// Le corps du joueur pour cette vue, et l'apparence pour laquelle il a été assemblé.
    avatar: render::avatar::Avatar,
    avatar_built: Option<third_person::Look>,
    /// Les bras et l'arme en vue subjective, et l'apparence pour laquelle ils sont habillés.
    viewmodel: render::viewmodel::Viewmodel,
    viewmodel_built: Option<third_person::Look>,
    /// La machine du testeur, gardée après fermeture : elle garde ses emplacements dans la scène.
    vigor_machine: Option<render::machine::Machine>,
    /// Le meuble où le joueur est assis, et sa position.
    seated: Option<(u32, [f32; 3])>,
    /// Où les quêtes ont envoyé chaque personnage, par référence.
    directed: HashMap<u32, play::Directed>,
    /// Par habitant, le paquet de dialogue qui a déjà abordé le joueur.
    greeted: HashMap<u32, u32>,
    /// La cinématique en cours, et la voix qui porte son son.
    movie: Option<Movie>,
    movie_voice: Option<u64>,
    /// Ce que le réticule désigne, recalculé à chaque image.
    aimed: Option<Target>,
    script_notices: game::hud::Notices,
    doormen: interact::Doormen,
    /// La serrure qu'on crochète, et ses modèles gardés pour la suivante.
    picking: Option<locks::Picking>,
    lock_models: Option<locks::LockModels>,
    /// Le dernier message du HUD (« Stimpak ajouté. ») et l'instant où il est apparu.
    notice: Option<(String, Instant)>,
    reminders: Reminders,
    /// Les références qu'un script a éteintes ou effacées : elles ne se visent plus.
    hidden: HashSet<u32>,
    /// Lieux visités ou révélés par les quêtes, propres à cette partie.
    discoveries: game::pipboy::maps::Discoveries,
    /// Un script peut retirer les commandes au joueur, le temps d'une scène.
    controls_allowed: bool,
    /// Les natures d'effet déjà signalées comme non appliquées : une fois suffit.
    unapplied: HashSet<String>,
    /// Dernière position extérieure, pour la carte du monde et le retour par la console.
    ///
    /// Une porte sait où elle ramène ; la console, non — elle dépose dans la pièce sans y avoir
    /// laissé de chemin de retour. Sans cette mémoire, en ressortir mettrait le joueur aux
    /// coordonnées de l'intérieur, quelque part sous le désert.
    outdoor_feet: [f32; 3],
}

impl App {
    fn new(opts: Options) -> Self {
        Self {
            new_game: opts.skip_intro && matches!(opts.command, Command::Map),
            saves: saves::Session::default(),
            wake: None,
            voice: None,
            dialogue: None,
            message_box: None,
            name_entry: None,
            vigor: None,
            choice: None,
            mirror: None,
            trigger: arms::Trigger::default(),
            hostiles: hostiles::Hostiles::default(),
            death: None,
            third_person: false,
            orbit: 0.0,
            avatar: render::avatar::Avatar::new(),
            avatar_built: None,
            viewmodel: render::viewmodel::Viewmodel::new(),
            viewmodel_built: None,
            vigor_machine: None,
            seated: None,
            directed: HashMap::new(),
            greeted: HashMap::new(),
            opts,
            window: None,
            renderer: None,
            pressed: HashSet::new(),
            mouse_captured: false,
            last_frame: Instant::now(),
            fps_accumulator: 0.0,
            fps_frames: 0,
            player: Player::new([0.0; 3], Mode::God),
            scene: Scene::default(),
            // Ouverte plus tard, dans `boot` : elle a besoin des réglages du `.ini`, que le VFS
            // seul sait retrouver.
            audio: Audio::silent(),
            last_feet: [0.0; 3],
            vfs: None,
            settings: Ini::default(),
            game_data: EsmContents::default(),
            menu: Menu::new(Palette::default()),
            console: Console::default(),
            character: Character::new(&EsmContents::default()),
            interface: DrawList::default(),
            cursor: [0.0, 0.0],
            world_loaded: false,
            load_pending: false,
            movie: None,
            movie_voice: None,
            aimed: None,
            script_notices: game::hud::Notices::default(),
            doormen: Default::default(),
            picking: None,
            lock_models: None,
            notice: None,
            reminders: Reminders::default(),
            hidden: HashSet::new(),
            discoveries: Default::default(),
            controls_allowed: true,
            unapplied: HashSet::new(),
            outdoor_feet: [0.0; 3],
        }
    }

    /// Monte le VFS, charge les polices et lit les textes du plugin.
    ///
    /// Seuls trois groupes de records sont décodés : le menu principal doit s'afficher tout de
    /// suite, et le monde n'a aucune raison d'être lu tant que le joueur n'a pas demandé à y
    /// entrer.
    fn boot(&mut self, renderer: &mut Renderer) {
        let vfs = match VirtualFileSystem::mount(&self.opts.data_path) {
            Ok(v) => Arc::new(v),
            Err(e) => {
                eprintln!("[Main] {e}");
                eprintln!("[Main] Indiquez le bon dossier avec --data \"<chemin vers Data>\".");
                return;
            }
        };

        self.settings = render::world::game_settings(&vfs);
        renderer.load_interface(vfs.clone(), &self.settings);
        self.menu = Menu::new(Palette::from_settings(&self.settings));

        // La carte son s'ouvre ici : les volumes viennent du `.ini` du jeu, et la banque a besoin
        // des archives montées pour indexer ses dossiers de variantes.
        self.menu.options.volumes = audio::settings::Volumes::load(&self.settings);
        self.menu.options.controls = preferences::Profile::load(&self.settings);
        self.menu.options.display = preferences::Profile::load(&self.settings);
        renderer.set_display(self.menu.options.display.current);
        self.audio = Audio::new(self.menu.options.volumes.current);
        self.audio.mount(vfs.clone());

        let t = Instant::now();
        let esm_path = self.opts.data_path.join(&self.opts.esm);
        self.game_data = esm::load_groups(&esm_path, Some(esm::INTERFACE_GROUPS)).unwrap_or_else(|e| {
            eprintln!("[Main] Textes du plugin illisibles ({e}) : l'interface emploiera ses libellés de repli.");
            EsmContents::default()
        });
        println!(
            "[Jeu] Textes lus en {:.2?} : {} libellés, {} écran(s) de chargement, {} caractéristique(s).",
            t.elapsed(),
            self.game_data.texts.len(),
            self.game_data.load_screens.len(),
            self.game_data.actor_values.len()
        );

        self.audio.set_catalogue(SoundData::from_esm(&self.game_data));
        self.character = Character::new(&self.game_data);

        // Les écrans du jeu : ses fichiers `menus\*.xml`, ses textures et ses polices, avec les
        // libellés du plugin pour les `&-sNom;` qu'ils contiennent.
        let t = Instant::now();
        let library = Library::load(vfs.clone(), &self.settings, self.game_data.texts.clone());
        let tiles = Tiles::new(library);
        let colors = SystemColors::from_settings(&self.settings);
        self.menu.attach(Interface::new(tiles, colors, &self.game_data));
        println!("[Interface] Écrans du jeu prêts en {:.2?}.", t.elapsed());
        self.vfs = Some(vfs);
    }

    /// Ce que le HUD montre à cette image.
    fn hud_state(&self) -> HudState {
        // Le cap de la boussole compte depuis le nord, dans le sens des aiguilles d'une montre ;
        // le lacet de la caméra, depuis l'est (+X) vers le nord (+Y).
        let yaw = self.renderer.as_ref().map_or(0.0, |r| r.camera().yaw.to_degrees());
        // En vol, se repérer depuis la caméra. À la troisième personne, garder
        // les pieds du joueur, même si un mur rapproche la caméra de son dos.
        let landmarks = if self.scene.here == 0 && self.world_loaded && self.menu.screen.world_runs() {
            let at = match (self.player.mode, &self.renderer) {
                (Mode::God, Some(r)) => r.camera().position,
                _ => self.player.feet,
            };
            game::hud::Landmarks::nearby(
                &self.scene.contents, &self.opts.world.worldspace, at, &self.hidden, &self.discoveries.known,
            )
        } else {
            Default::default()
        };
        let prompt = self.aimed.as_ref().map(|target| Prompt {
            verb: target.verb.clone(),
            name: target.name.clone(),
            count: target.count,
            stats: self.scene.contents.items.get(&target.item).map(|item| (item.weight, item.value)),
        });
        // Un message reste trois secondes, puis s'efface en une.
        let message = self.notice.as_ref().and_then(|(text, since)| {
            let age = since.elapsed().as_secs_f32();
            (age < 4.0).then(|| Message { text: text.clone(), alpha: (4.0 - age).min(1.0) })
        });
        let message = match message {
            None if !self.talk_menu_open() && !self.console.open => self.script_notices.current(),
            _ => message,
        };
        let (subtitle, dialog, message_box, name_entry) = self.talk_views();
        let radio = &self.menu.radio;
        let subtitle = subtitle.or_else(|| {
            (radio.tuned.is_some() && !radio.caption.is_empty() && dialog.is_none())
                .then(|| radio.caption.clone())
        });
        HudState {
            landmarks,
            prompt,
            health: [self.character.health, self.character.max_health],
            action_points: [self.character.action_points, self.character.action_points],
            heading: (90.0 - yaw).rem_euclid(360.0),
            message,
            reminder: self.reminders.current(),
            subtitle,
            dialog,
            message_box,
            name_entry,
            machine: self.vigor.is_some() || self.mirror.is_some(),
            choice: self.choice_view(),
            reflectron: self.reflectron_view(),
            ammo: self.ammo_readout(),
        }
    }

    /// La liste et le récepteur suivent exactement la même portée, même si
    /// une quête éteint l'antenne pendant que le Pip-Boy est fermé.
    fn scan_stations(&mut self) {
        self.menu.stations.clear();
        let at = match (self.player.mode, &self.renderer) {
            (Mode::God, Some(renderer)) => renderer.camera().position,
            _ => self.player.feet,
        };
        let esm = &self.scene.contents;
        let world = esm.worldspace_by_editor_id(&self.opts.world.worldspace).map_or(0, |w| w.form_id);
        for s in &esm.stations {
            if !self.hidden.contains(&s.form) && s.reaches(world, self.scene.here, at) {
                self.menu.stations.push(s.form);
            } else if self.menu.radio.tuned == Some(s.form) {
                self.menu.radio.tune(&mut self.audio, None);
                let lost = esm.text("sRadioSignalLost", "%s - signal perdu.").replace("%s", &s.name);
                self.notice = Some((lost, Instant::now()));
            }
        }
    }

    /// Redessine l'écran courant dans la liste de commandes de l'interface.
    fn refresh_interface(&mut self) {
        // Le HUD — jauges, boussole, réticule et ce qu'il désigne — n'est dessiné qu'en jeu.
        let hud = self.hud_state();
        if self.world_loaded && self.menu.screen == Screen::Pipboy && self.menu.pipboy_view().radio() {
            self.scan_stations();
        }
        let Some(renderer) = self.renderer.as_mut() else { return };
        // La partie reste en pause pendant la consultation. On ne reprojette les lieux
        // qu'à la prochaine ouverture de la carte, même si le joueur parcourt la liste.
        let view = self.menu.pipboy_view();
        if self.world_loaded && self.menu.screen == Screen::Pipboy && view.map() {
            let feet = match self.player.mode {
                Mode::God => renderer.camera().position,
                Mode::FirstPerson => self.player.feet,
            };
            if self.menu.chart.is_none() && view.sub == 0 {
                use game::pipboy::maps::local;
                let (chart, rgba) = local::survey(
                    &self.scene.contents, &self.opts.world.worldspace, &self.scene.heights,
                    self.scene.here, &self.hidden, feet,
                );
                renderer.set_streamed_image(local::KEY, &rgba, local::SIDE, local::SIDE);
                self.menu.chart = Some(chart);
            } else if self.menu.chart.is_none() {
                let feet = if self.scene.here == 0 { feet } else { self.outdoor_feet };
                self.menu.chart = self.discoveries.world_map(
                    &self.scene.contents, &self.opts.world.worldspace, &self.hidden, feet,
                );
            }
            if let Some(chart) = self.menu.chart.as_mut() {
                chart.face(renderer.camera().yaw);
            }
        } else {
            self.menu.chart = None;
        }
        let size = (renderer.size.width, renderer.size.height);
        // Le sac et le journal ne se lisent qu'une partie lancée : avant, la machine à scripts et
        // le plugin entier n'existent pas encore.
        let carried = self.world_loaded.then(|| game::pipboy::Carried {
            contents: &self.scene.contents,
            player: self.scene.machine.player(),
            quests: self.scene.machine.quests(),
        });
        // Une boîte de dialogue arrête le redressement. Le fondu ne doit
        // donc jamais masquer la question qui attend la réponse du joueur.
        if let Some(wake) = &self.wake {
            wake.draw_fade(&mut self.interface, size);
        }
        self.menu.draw(&mut self.interface, size, &self.game_data, &self.character, carried.as_ref(), &hud);
        // Après le menu, et donc par-dessus lui : la console est le dernier recours, elle ne
        // se laisse cacher par rien.
        self.saves.overlay(renderer, &mut self.interface, self.menu.palette.pipboy);
        self.console.draw(&mut self.interface, size, &self.menu.palette);
        renderer.set_interface(&self.interface);
    }

    /// Applique le choix d'une entrée de menu.
    fn apply(&mut self, action: Action, event_loop: &ActiveEventLoop) {
        match action {
            Action::None => {}
            Action::Options => self.option_input(OptionInput::Open),
            // Comme le jeu : `VCG00` ouvre la partie sur `PlayBink "FNVIntro.bik"`.
            Action::NewGame if self.opts.skip_intro => self.start_loading(),
            Action::NewGame => match Movie::open(&self.opts.data_path, movie::INTRO) {
                Ok(m) => {
                    self.audio.silence();
                    self.menu.movie_size = [m.width as f32, m.height as f32];
                    self.movie = Some(m);
                    self.menu.go_to(Screen::Cinematic);
                }
                Err(e) => {
                    eprintln!("[Vidéo] Cinématique ignorée : {e}");
                    self.start_loading();
                }
            },
            Action::Resume => self.enter_game(),
            Action::Continue => self.continue_game(),
            Action::Load => self.browse(),
            Action::Save => self.manual_save(),
            Action::OpenPipboy => self.menu.go_to(Screen::Pipboy),
            Action::MainMenu => self.main_menu(),
            Action::Quit => event_loop.exit(),
        }
    }

    /// Retour au menu principal, la radio coupée et le thème du titre lancé.
    pub(crate) fn main_menu(&mut self) {
        self.menu.radio.tune(&mut self.audio, None);
        self.set_mouse_capture(false);
        self.check_saves();
        self.menu.go_to(Screen::Main);
        self.audio.silence();
        self.audio.play_title_theme();
    }

    /// Lance le chargement de la zone, écran d'attente à l'appui.
    fn start_loading(&mut self) {
        self.menu.radio.tune(&mut self.audio, None);
        self.new_game = true;
        self.pressed.clear();
        self.audio.silence();
        self.menu.pick_load_screen(&self.game_data);
        self.menu.go_to(Screen::Loading);
        self.load_pending = true;
    }

    /// Fait avancer la cinématique : le son part dès qu'il est décodé, et l'horloge avec lui.
    fn tick_movie(&mut self) {
        let Some(movie) = self.movie.as_mut() else { return };
        if !movie.started() {
            match movie.audio_ready() {
                None => return,
                Some(clip) => {
                    self.movie_voice = match clip {
                        Some(clip) => self.audio.play_clip(clip, audio::mixer::Bus::Interface),
                        None => None,
                    };
                    movie.start();
                }
            }
        }
        if let Some(rgba) = movie.frame_due() {
            let (w, h) = (movie.width, movie.height);
            if let Some(renderer) = self.renderer.as_mut() {
                renderer.set_streamed_image(movie::IMAGE_KEY, &rgba, w, h);
            }
        }
        if movie.finished() {
            self.end_movie();
        }
    }

    /// Fin de la cinématique, regardée ou passée : on enchaîne sur le chargement.
    fn end_movie(&mut self) {
        if let Some(id) = self.movie_voice.take() {
            self.audio.stop_voice(id);
        }
        self.movie = None;
        if let Some(renderer) = self.renderer.as_mut() {
            renderer.drop_streamed_image(movie::IMAGE_KEY);
        }
        self.start_loading();
    }

    /// Revient au jeu : plus de menu, et la souris repart à la visée.
    fn enter_game(&mut self) {
        self.menu.go_to(Screen::Playing);
        self.set_mouse_capture(true);
    }

    /// Charge la zone, écran d'attente à l'appui, puis entre en jeu.
    ///
    /// Le renderer est sorti de son `Option` le temps du chargement : l'écran de chargement a
    /// besoin du menu et des textes en même temps que du renderer, et les emprunter tous depuis
    /// `&mut self` d'un seul tenant serait refusé.
    fn load_world_now(&mut self, visible: bool) {
        self.begin_restore();
        let level = self.opts.models.unwrap_or(self.menu.options.display.current.models);
        render::face::set_detail(level);
        println!("[Modèles] Niveau de lissage : {level}.");
        let Some(vfs) = self.vfs.clone() else {
            eprintln!("[Main] Rien à charger : aucune archive montée.");
            return;
        };
        let Some(mut renderer) = self.renderer.take() else { return };

        let size = (renderer.size.width, renderer.size.height);
        let loaded = {
            let mut screen = LoadingScreen {
                menu: &mut self.menu,
                list: &mut self.interface,
                data: &self.game_data,
                character: &self.character,
                size,
                visible,
            };
            install_scene(&self.opts, &mut renderer, &vfs, &mut screen)
        };

        (self.player, self.scene) = loaded;
        self.script_notices = game::hud::Notices::default();
        self.renderer = Some(renderer);
        self.world_loaded = true;

        // Le son suit la zone : catalogue, émetteurs posés, et l'heure qu'il est — c'est elle qui
        // départage la musique de jour de celle de nuit. Les émetteurs sont copiés et non pris :
        // ressortir d'une cellule close doit pouvoir les remettre.
        self.audio.set_emitters(self.scene.emitters.clone());
        self.audio.set_hour(self.scene.sky.hour());
        self.last_feet = self.player.feet;

        self.menu.go_to(Screen::Playing);
        if visible {
            self.set_mouse_capture(true);
        }

        // Une partie neuve ou chargée repart sans conversation ni personnage en route.
        self.dialogue = Some(game::dialogue::Dialogue::new(&self.scene.contents));
        self.message_box = None;
        self.menu.terminal = None;
        self.menu.exchange = None;
        self.menu.hack = None;
        self.close_picking();
        self.doormen = Default::default();
        self.name_entry = None;
        self.seated = None;
        self.directed.clear();
        self.greeted.clear();
        if let Some(id) = self.voice.take() {
            self.audio.stop_voice(id);
        }
        self.reminders = Reminders::default();
        if self.restore_save() {
            self.reminders.restore(self.scene.machine.quests());
            return;
        }
        let new_game = std::mem::take(&mut self.new_game);
        if new_game {
            self.saves = saves::Session::default();
            self.character = Character::new(&self.game_data);
            self.controls_allowed = true;
            self.hidden.clear();
            self.aimed = None;
            self.notice = None;
            self.pressed.clear();
            self.console.open = false;
        }
        self.discoveries.start(&self.scene.contents, &mut self.hidden);
        self.hidden.extend(self.scene.contents.stations.iter().filter(|s| s.disabled).map(|s| s.form));
        // Les cadrages explicites et les visites par console restent libres.
        self.scene.machine.sync_health(self.character.level, self.character.health, self.character.max_health);
        if let Some(name) = self.opts.cellule.clone() {
            self.enter_command(Some(&name));
        } else if new_game && self.opts.camera_pos.is_none() && self.opts.camera_look.is_none() {
            self.begin_wake();
        }
    }

    /// Le début de la partie : le joueur s'éveille dans le lit de Doc Mitchell, et la quête
    /// `VCG01` prend la main. C'est elle qui retire les commandes, fait parler Doc, demande le
    /// nom et ne rend les jambes qu'une fois le joueur examiné.
    fn begin_wake(&mut self) {
        let Some(staging) = Staging::find(&self.scene.contents) else {
            eprintln!("[VCG01] Maison, marqueurs ou acteur absents, départ en extérieur.");
            return;
        };
        self.outdoor_feet = self.player.feet;
        if !self.go_to(staging.cell) {
            return;
        }
        self.place_player_at(staging.bedside);
        self.sync_player_values();
        let quest = staging.quest;
        self.wake = Some(Wake::new(staging));
        self.update_wake_camera();
        // `VCG01` ne démarre pas d'elle-même : dans le jeu, c'est la fin de `VCG00`, la
        // cinématique, qui l'amène à l'étape 0.
        let started = self.scene.machine.quests().get(&quest).is_some_and(|q| q.stages_done.contains(&0));
        if !started {
            self.scene.machine.set_stage(quest, 0);
        }
        self.apply_script_effects();
        self.reconsider_all();
        self.last_frame = Instant::now();
    }

    /// L'œil au lit : sa hauteur suit le redressement, et son orientation tant qu'il n'est pas
    /// fini — ensuite, le regard est au joueur.
    fn update_wake_camera(&mut self) {
        let Some(wake) = &self.wake else { return };
        let head = self.scene.interiors.get(&wake.staging.cell)
            .and_then(|room| room.cast.as_ref())
            .and_then(|cast| cast.head_position(wake.staging.doc));
        let (eye, gaze) = wake.camera(self.scene.movement.eye_height, head);
        let Some(renderer) = self.renderer.as_mut() else { return };
        let (yaw, pitch) = gaze.unwrap_or_else(|| {
            let camera = renderer.camera();
            (camera.yaw.to_degrees(), camera.pitch.to_degrees())
        });
        renderer.set_camera_pose(eye, yaw, pitch);
    }

    /// Le joueur quitte le lit : ses commandes lui sont rendues, il se tient au pied du lit.
    fn end_wake(&mut self) {
        let Some(wake) = self.wake.take() else { return };
        println!("[VCG01] Le joueur quitte le lit.");
        self.pressed.clear();
        self.player.feet = wake.staging.bedside;
        self.last_feet = wake.staging.bedside;
        if let Some(renderer) = self.renderer.as_mut() {
            let yaw = renderer.camera().yaw.to_degrees();
            renderer.set_camera_pose(self.player.eye(&self.scene.movement), yaw, 0.0);
        }
        if !self.talk_menu_open() {
            self.set_mouse_capture(true);
        }
    }

    /// Ce que la ligne de commande demande une fois le monde en place : ses lignes de console,
    /// puis l'écran à ouvrir. Séparé de `load_world_now`, qui n'a pas la boucle d'événements que
    /// les commandes réclament.
    fn after_load(&mut self, event_loop: &ActiveEventLoop) {
        for line in std::mem::take(&mut self.opts.commands) {
            let before = self.console.line_count();
            self.run_command(&line, event_loop);
            // Recopié sur la sortie standard : une capture n'a pas de console à l'écran, et c'est
            // pourtant là que la commande dit ce qu'elle a fait.
            for answer in self.console.lines_since(before) {
                println!("[Console] {line} : {answer}");
            }
        }
        // Une capture par commande précède la première image de jeu.
        self.reminders.update(&self.scene.contents, self.scene.machine.quests(), 0.0);
        if let Err(e) = self.cli_save() {
            eprintln!("[Sauvegarde] {e}");
            std::process::exit(1);
        }
        if let (true, Some(screen)) = (self.opts.skip_menu, self.opts.screen.take())
            && screen != Screen::Cinematic
        {
            if self.wake.is_some() {
                self.end_wake();
            }
            self.set_mouse_capture(false);
            self.open_requested_screen(screen);
            self.menu.next_pipboy_tab(self.opts.pipboy_tab);
            self.menu.next_pipboy_sub_tab(self.opts.pipboy_sub);
        }
    }

    /// Ouvre ou ferme la console.
    fn toggle_console(&mut self) {
        if self.console.toggle() {
            // Les touches encore enfoncées appartiennent au jeu, pas à la console : sans ce
            // nettoyage, le personnage continuerait d'avancer pendant qu'on tape.
            self.pressed.clear();
            self.set_mouse_capture(false);
        } else if self.menu.screen == Screen::Playing {
            self.set_mouse_capture(true);
        }
    }

    /// Une touche pendant que la console est ouverte : elle lui appartient entièrement, jeu et
    /// menus compris. Les répétitions y sont les bienvenues — on efface en maintenant la touche.
    fn console_key(&mut self, code: KeyCode, text: Option<&str>, event_loop: &ActiveEventLoop) {
        match code {
            KeyCode::Backquote | KeyCode::Escape => self.toggle_console(),
            KeyCode::Enter | KeyCode::NumpadEnter => {
                if let Some(line) = self.console.submit() {
                    self.run_command(&line, event_loop);
                }
            }
            KeyCode::Backspace => self.console.backspace(),
            KeyCode::ArrowUp => self.console.recall(-1),
            KeyCode::ArrowDown => self.console.recall(1),
            KeyCode::PageUp => self.console.scroll_by(8),
            KeyCode::PageDown => self.console.scroll_by(-8),
            // La capture reste accessible : c'est souvent la console elle-même qu'on veut
            // montrer, ou l'effet qu'on vient d'y régler.
            KeyCode::F2 => self.screenshot(),
            // Tout le reste est de la frappe, et vient du *texte* produit par la touche : lui
            // seul connaît la disposition du clavier. La touche d'ouverture n'arrive jamais
            // ici, elle est prise au-dessus.
            _ => {
                if let Some(text) = text {
                    self.console.type_text(text);
                }
            }
        }
    }

    /// Exécute une ligne de console.
    fn run_command(&mut self, line: &str, event_loop: &ActiveEventLoop) {
        let command = match game::console::parse(line) {
            Ok(command) => command,
            Err(message) => return self.console.print(message),
        };

        match command {
            Cmd::Aide => {
                for (name, what) in game::console::HELP {
                    self.console.print(format!("  {name:<18} {what}"));
                }
            }

            Cmd::GameMode(mode) => {
                let Some(renderer) = self.renderer.as_ref() else { return };
                let eye = renderer.camera().position;
                let changed = self.player.set_mode(mode, eye, &self.scene.movement);
                if changed {
                    self.stand_up();
                }
                self.console.print(match changed {
                    true => format!("Mode : {}.", mode.label()),
                    false => format!("Déjà en {}.", mode.label()),
                });
            }

            Cmd::Teleport(position) => {
                self.relocate(position);
                let eye = match self.player.mode {
                    Mode::God => position,
                    Mode::FirstPerson => self.player.eye(&self.scene.movement),
                };
                if let Some(renderer) = self.renderer.as_mut() {
                    renderer.set_camera_position(eye);
                }
                self.console.print(format!("Arrivé en ({:.0}, {:.0}, {:.0}).", eye[0], eye[1], eye[2]));
            }

            Cmd::Regard(yaw, pitch) => {
                if let Some(renderer) = self.renderer.as_mut() {
                    let position = renderer.camera().position;
                    renderer.set_camera_pose(position, yaw, pitch);
                }
                self.aim_now();
            }

            Cmd::Devant(form) => self.stand_before(form),
            Cmd::Tuer(form) => {
                self.scene.machine.slay(form);
                self.apply_script_effects();
            }
            Cmd::Competence(rank, value) => {
                self.character.skills[rank] = value;
                self.console.print(format!("{} : {value}.", game::character::SKILLS[rank].editor_id));
            }
            Cmd::Touche(code, seconds) => {
                self.pressed.insert(code);
                self.key_pressed(code, event_loop);
                self.play_for(seconds);
                self.pressed.remove(&code);
            }
            Cmd::Souris(x, y) => {
                let Some(renderer) = self.renderer.as_ref() else { return };
                let canvas = render::ui::canvas_size(renderer.size.width, renderer.size.height);
                self.cursor = [canvas[0] * x, canvas[1] * y];
                self.talk_hover();
            }

            Cmd::Activer => {
                self.aim_now();
                match self.aimed.as_ref() {
                    Some(target) => self.console.print(format!("Activé : {}.", target.prompt)),
                    None => self.console.print("Rien sous le réticule."),
                }
                self.use_what_is_aimed_at();
            }

            Cmd::Ou => {
                let Some(renderer) = self.renderer.as_ref() else { return };
                let p = renderer.camera().position;
                let cell = |v: f32| (v / CELL_SIZE).floor() as i32;
                let report = format!(
                    "({:.0}, {:.0}, {:.0}) — cellule {} {} — {} — {}",
                    p[0], p[1], p[2],
                    cell(p[0]), cell(p[1]),
                    self.scene.sky.clock(),
                    self.player.mode.label(),
                );
                self.console.print(report);
            }

            Cmd::Heure(hour) => {
                self.scene.sky.set_hour(hour);
                self.audio.set_hour(hour);
                if let Some(renderer) = self.renderer.as_mut() {
                    renderer.set_atmosphere(self.scene.sky.atmosphere());
                }
                self.console.print(format!("Il est {}.", self.scene.sky.clock()));
            }

            Cmd::Occlusion(strength) => {
                let Some(renderer) = self.renderer.as_mut() else { return };
                let (_, debug) = renderer.ambient_occlusion();
                renderer.set_ambient_occlusion(strength, debug);
                self.console.print(match strength > 0.0 {
                    true => format!("Occlusion ambiante : force {strength}."),
                    false => "Occlusion ambiante éteinte.".to_string(),
                });
            }

            Cmd::OcclusionVue(debug) => {
                let Some(renderer) = self.renderer.as_mut() else { return };
                let (strength, _) = renderer.ambient_occlusion();
                renderer.set_ambient_occlusion(strength, debug);
                self.console.print(match debug {
                    true => "Occlusion seule : blanc = plein ciel, noir = recoin fermé.",
                    false => "Retour à l'image.",
                });
            }

            Cmd::Effet(kind, ms) => {
                let Some(renderer) = self.renderer.as_mut() else { return };
                renderer.preview_effect(kind, f32::from(ms) / 1000.);
            }

            Cmd::Ciel(mode) => {
                let Some(renderer) = self.renderer.as_mut() else { return };
                renderer.sky_mode = mode;
                self.console.print(match mode {
                    SkyMode::Original => "Ciel extérieur d’origine.",
                    SkyMode::Atmosphere => "Ciel extérieur avec diffusion atmosphérique.",
                });
            }

            Cmd::Yeux(enabled) => {
                let Some(renderer) = self.renderer.as_mut() else { return };
                renderer.eyes.enabled = enabled;
                self.console.print(if enabled { "Yeux réactifs." } else { "Yeux d’origine." });
            }

            Cmd::Pupilles(value) => {
                let Some(renderer) = self.renderer.as_mut() else { return };
                renderer.eyes.preview = value;
                self.console.print(match value {
                    Some(p) => format!("Ouverture des pupilles à {p} %. Retour avec pupilles auto."),
                    None => "Adaptation à la lumière rétablie.".to_string(),
                });
            }

            Cmd::Peau(quality) => {
                let Some(renderer) = self.renderer.as_mut() else { return };
                renderer.skin_quality = quality;
                let label = ["désactivée", "faible", "élevée", "ultra"][quality as usize];
                self.console.print(format!("Peau, qualité {label}."));
            }

            Cmd::Sang(value) => {
                let Some(renderer) = self.renderer.as_mut() else { return };
                renderer.preview_blood = value;
                self.console.print(match value {
                    Some(p) => format!("Aperçu de la circulation à {p} % pour tous. Retour avec peau sang auto."),
                    None => "Circulation individuelle rétablie.".to_string(),
                });
            }

            Cmd::Models(level) => {
                let display = &mut self.menu.options.display;
                if let Some(next) = level {
                    self.opts.models = None;
                    display.current.models = next;
                    if let Err(e) = display.save() {
                        self.console.print(format!("Réglage non enregistré : {e}"));
                    }
                }
                let next = self.opts.models.unwrap_or(display.current.models);
                self.console.print(format!("Modèles : niveau {}, prochaine partie : {next}.", render::face::detail()));
            }
            Cmd::Reflets(enabled) => {
                let Some(renderer) = self.renderer.as_mut() else { return };
                renderer.reflections = enabled;
                self.console.print(if enabled { "Reflets actifs." } else { "Reflets désactivés." });
            }

            Cmd::Normales(enabled) => {
                let Some(renderer) = self.renderer.as_mut() else { return };
                renderer.normal_maps = enabled;
                self.console.print(if enabled { "Cartes de normales actives." } else { "Cartes de normales désactivées." });
            }

            Cmd::Ombres(side) => {
                let Some(renderer) = self.renderer.as_mut() else { return };
                renderer.set_shadows(side);
                self.console.print(match renderer.shadows() {
                    0 => "Ombres portées éteintes.".to_string(),
                    side => format!("Ombres portées : {side} texels par cascade."),
                });
            }

            Cmd::Expo(bias) => {
                let Some(renderer) = self.renderer.as_mut() else { return };
                let (_, bloom) = renderer.tonemap();
                renderer.set_tonemap(bias, bloom);
                self.console.print(format!("Luminosité : {bias} fois celle de l'heure."));
            }

            Cmd::Bloom(force) => {
                let Some(renderer) = self.renderer.as_mut() else { return };
                let (bias, _) = renderer.tonemap();
                renderer.set_tonemap(bias, force);
                self.console.print(match force > 0.0 {
                    true => format!("Bloom : force {force}."),
                    false => "Bloom éteint.".to_string(),
                });
            }

            Cmd::Vent(force) => {
                let Some(renderer) = self.renderer.as_mut() else { return };
                renderer.set_wind(force);
                self.console.print(match force > 0.0 {
                    true => format!("Vent : {force} fois celui de la météo."),
                    false => "Vent coupé : la végétation ne bouge plus.".to_string(),
                });
            }

            Cmd::Culling(state) => {
                let Some(renderer) = self.renderer.as_mut() else { return };
                renderer.culling_enabled = state.unwrap_or(!renderer.culling_enabled);
                self.console.print(match renderer.culling_enabled {
                    true => "Élimination hors champ activée.",
                    false => "Élimination hors champ désactivée : tout est soumis au GPU.",
                });
            }

            Cmd::Capture => {
                self.screenshot();
                self.console.print("Capture enregistrée dans screenshot.png.");
            }

            Cmd::Quete(name, stage) => self.quest_command(&name, stage),

            Cmd::Parler(name, topic) => {
                let Some(&form) = self.scene.contents.forms_by_name.get(&name.to_lowercase()) else {
                    self.console.print(format!("Aucune référence ne s'appelle '{name}'."));
                    return;
                };
                let topic = match topic {
                    None => 0,
                    Some(t) => match self.scene.contents.forms_by_name.get(&t.to_lowercase()) {
                        Some(&topic) => topic,
                        None => {
                            self.console.print(format!("Aucun sujet ne s'appelle '{t}'."));
                            return;
                        }
                    },
                };
                let player = self.scene.machine.player_form();
                self.apply_talk_effect(&game::script::Effect::Converse { speaker: form, target: player, topic });
                self.apply_script_effects();
                let opened = self.dialogue.as_ref().is_some_and(|d| d.menu_open());
                self.console.print(match opened {
                    true => format!("Conversation ouverte avec {name}."),
                    false => format!("{name} n'a rien à dire."),
                });
            }

            Cmd::Cellule(name) => self.enter_command(name.as_deref()),

            Cmd::AjouterObjet(name, count) => self.add_item_command(&name, count),
            Cmd::Equiper(name) => {
                let message = self.equip_command(name.as_deref());
                self.console.print(message);
            }
            Cmd::Tirer => {
                self.trigger(true);
                self.trigger(false);
            }
            Cmd::Attendre(seconds) => {
                self.play_for(seconds);
                self.console.print(format!("{seconds} s de jeu écoulées."));
            }
            Cmd::Pv(health) => {
                let character = &mut self.character;
                character.health = health.min(character.max_health);
                let (level, health, max) = (character.level, character.health, character.max_health);
                self.scene.machine.sync_health(level, health, max);
                self.console.print(format!("PV : {health}/{max}."));
            }
            Cmd::Vue(None) => {
                let message = match self.toggle_view() {
                    true => "Vue à la troisième personne.",
                    false => "Vue subjective.",
                };
                self.console.print(message.to_string());
            }
            Cmd::Vue(Some(angle)) => {
                self.third_person = true;
                self.orbit = angle.to_radians();
                self.console.print(format!("Vue à la troisième personne, caméra tournée de {angle}°."));
            }
            Cmd::JouerGroupe(name) => {
                let group = name.as_deref().map(|n| (n, game::animator::Group::parse(n)));
                let message = match (group, self.scene.cast_here()) {
                    (Some((name, None)), _) => format!("Groupe inconnu : {name}."),
                    (_, None) => "Personne à animer ici.".to_string(),
                    (Some((_, Some(group))), Some(cast)) => {
                        self.avatar.force(Some(group));
                        format!("{group:?} joué par {} habitant(s) et le joueur.", cast.force(Some(group)))
                    }
                    (None, Some(cast)) => {
                        self.avatar.force(None);
                        format!("{} habitant(s) rendus à leur allure.", cast.force(None))
                    }
                };
                self.console.print(message);
            }

            Cmd::Scripts => {
                let machine = &self.scene.machine;
                let report = &machine.report;
                self.console.print(format!(
                    "{} script(s) liés, {} instance(s) posée(s), {} objet(s) visable(s). \
                     {:.1} % des appels du jeu tombent sur une fonction tenue.",
                    machine.routine_count(),
                    machine.instance_count(),
                    self.scene.reachables().len(),
                    report.coverage() * 100.0,
                ));
                // Ce qui a réellement manqué depuis le chargement, et non ce qui pourrait
                // manquer : la liste se remplit à l'usage, ce qui la rend beaucoup plus courte
                // et beaucoup plus utile que le catalogue des fonctions non tenues.
                let unmet = machine.unmet_functions().to_vec();
                match unmet.is_empty() {
                    true => self.console.print("Aucune fonction manquante rencontrée jusqu'ici."),
                    false => {
                        self.console.print(format!("{} manque(s) rencontré(s) :", unmet.len()));
                        for line in unmet.iter().take(12) {
                            self.console.print(format!("  {line}"));
                        }
                    }
                }
            }

            Cmd::Competences => self.open_choice(game::chargen::Chooser::TagSkills, false),
            Cmd::Traits => self.open_choice(game::chargen::Chooser::Traits, false),
            Cmd::Reflectron(rows) => {
                if self.open_reflectron(false) {
                    for row in rows {
                        self.reflectron_press(row);
                    }
                }
            }

            Cmd::Vigueur(page) => match self.open_vigor(false, page) {
                true => self.console.print("Testeur de VIGUEUR ouvert. Échap le referme."),
                false => self.console.print("Le testeur de VIGUEUR est introuvable dans les archives."),
            },

            Cmd::Effacer => self.console.clear_log(),
            Cmd::Quitter => event_loop.exit(),
        }
    }

    /// Le joueur appuie sur E : ce qu'il vise reçoit son activation.
    ///
    /// L'ordre suit celui du moteur d'origine, et il compte : le script parle **avant** le moteur,
    /// et peut lui interdire de parler. Un `begin OnActivate` qui ne rappelle pas `Activate` est
    /// la façon dont le jeu verrouille une porte, refuse un terminal, ou remplace l'ouverture d'un
    /// coffre par une réplique.
    fn use_what_is_aimed_at(&mut self) {
        let Some(target) = self.aimed.clone() else {
            println!("[Jeu] E : rien sous le réticule.");
            return;
        };
        println!("[Jeu] E : « {} » (0x{:08X}).", target.prompt, target.form);
        let player = 0x14;

        let outcome = self.scene.machine.activate(target.form, player);
        self.apply_script_effects();
        if outcome == game::script::Activation::Handled {
            return;
        }
        self.use_default(target.form);
    }

    /// Franchit une porte qui mène ailleurs.
    fn cross(&mut self, teleport: esm::Teleport) {
        // Où mène cette porte : la cellule qui contient la porte d'en face. Le plugin ne le dit
        // pas autrement — une porte nomme sa jumelle, jamais un lieu.
        //
        // Une cellule **extérieure** compte pour le dehors, c'est-à-dire pour le lieu 0. Les 30 096
        // cellules du désert ne sont pas des lieux distincts : elles forment un seul monde, déjà
        // chargé. Les confondre avec des pièces closes faisait échouer tout chemin retour — le
        // moteur essayait de monter Goodsprings comme on monte un saloon.
        let destination = self
            .scene
            .contents
            .door_cells
            .get(&teleport.door)
            .copied()
            .filter(|cell| self.scene.contents.interiors.contains_key(cell))
            .unwrap_or(0);
        let from_outside = self.scene.here == 0;
        if !self.go_to(destination) {
            return;
        }
        // Deux pièces reliées par une porte n'ont pas le même repère que le monde extérieur.
        if from_outside && destination != 0 {
            self.outdoor_feet = self.player.feet;
        }

        self.relocate(teleport.position);
        // Le `XTEL` donne la position des **pieds**. En vol libre, la prendre telle quelle collait
        // la caméra au plancher, et l'on ressortait de chaque porte le nez dans le parquet.
        let eye = self.player.eye(&self.scene.movement);
        if let Some(renderer) = self.renderer.as_mut() {
            // Le `XTEL` porte l'orientation d'arrivée : on ressort face à ce que la porte
            // regarde, et non dans la direction où l'on marchait.
            let (yaw, pitch) = game::activate::arrival_angles(teleport.rotation);
            renderer.set_camera_pose(eye, yaw, pitch);
        }
        self.auto_save();
    }

    /// Ramasse une référence posée : elle entre dans le sac, et quitte la scène.
    ///
    /// Quitter la scène, c'est trois choses distinctes, parce que trois systèmes la gardaient : le
    /// réticule ne doit plus la viser, le renderer ne doit plus la dessiner, et la physique ne doit
    /// plus la faire rouler si c'est un objet libre du dehors.
    fn pick_up(&mut self, form: u32, item: u32, count: i32, position: [f32; 3]) {
        let kind = self.scene.contents.items.get(&item).map(|i| i.kind);
        let note = kind == Some(esm::ItemKind::Note);
        self.scene.machine.pick_up(form, item, count, note);
        self.hidden.insert(form);

        let location = self.scene.interiors.get(&self.scene.here).map_or(0, |m| m.location);
        if let Some(renderer) = self.renderer.as_mut() {
            let mut erased = renderer.hide_at(position, location);
            if self.scene.here == 0 {
                if let Some(body) = self.scene.physics.retire_at(position) {
                    renderer.hide_body(body);
                    erased += 1;
                }
            }
            if erased == 0 {
                println!("[Jeu] 0x{form:08X} ramassé, mais aucune instance à cette position.");
            }
        }

        self.item_sound(item);
        let name = self.scene.contents.names.get(&item).cloned().unwrap_or_else(|| format!("{item:08X}"));
        let added = self.scene.contents.texts.get("saddeditem").cloned().unwrap_or_else(|| "ajouté".into());
        let message = match count > 1 {
            true => format!("{name} ({count}) {added}."),
            false => format!("{name} {added}."),
        };
        self.console.print(message.clone());
        self.notice = Some((message, Instant::now()));
    }

    /// `additem <objet> [n]` : par nom d'éditeur, ou par FormID en hexadécimal comme dans la
    /// console du jeu (`additem f 100` pour cent capsules).
    fn add_item_command(&mut self, name: &str, count: i32) {
        if !self.world_loaded {
            self.console.print("Aucune partie en cours : lancez-en une avant de remplir le sac.");
            return;
        }
        let contents = &self.scene.contents;
        let form = contents
            .forms_by_name
            .get(&name.to_lowercase())
            .copied()
            .or_else(|| u32::from_str_radix(name.trim_start_matches("0x"), 16).ok())
            .filter(|form| contents.items.contains_key(form));
        let Some(form) = form else {
            self.console.print(format!("'{name}' n'est pas un objet qu'on peut porter."));
            return;
        };
        let label = contents.names.get(&form).cloned().unwrap_or_else(|| format!("{form:08X}"));
        if contents.items[&form].kind == esm::ItemKind::Note {
            self.scene.machine.pick_up(0, form, 1, true);
            self.console.print(format!("{label} figure dans les notes du Pip-Boy."));
            return;
        }
        self.scene.machine.give(form, count);
        let held = self.scene.machine.player().inventory.get(&form).copied().unwrap_or(0);
        self.console.print(format!("{label} : {held} dans le sac."));
    }

    /// `cellule <nom>` entre dans une cellule close, `cellule` seul en ressort.
    ///
    /// Sans argument on revient dehors, à la position qu'on y avait laissée : c'est le seul moyen
    /// de ressortir d'une pièce où l'on est entré par la console, faute d'y être arrivé par une
    /// porte qui en connaîtrait le chemin retour.
    fn enter_command(&mut self, name: Option<&str>) {
        let Some(name) = name else {
            let outside = self.outdoor_feet;
            if self.go_to(0) {
                self.place_player_at(outside);
            }
            return;
        };

        let Some(&cell) = self.scene.contents.forms_by_name.get(&name.to_lowercase()) else {
            self.console.print(format!("Aucun lieu ne s'appelle '{name}'."));
            return;
        };
        let Some(interior) = self.scene.contents.interiors.get(&cell) else {
            self.console.print(format!("'{name}' existe, mais n'est pas une cellule close."));
            return;
        };

        // Où atterrir : le seuil que le jeu lui-même désigne. Une porte qui mène ici porte dans son
        // `XTEL` l'endroit exact où le joueur doit se retrouver debout — c'est la seule position
        // dont on sache qu'elle est dans la pièce et pas dans un mur. La position de la porte
        // elle-même ne conviendrait pas : elle est *dans* la cloison, et le dégagement du décor
        // solide poussait alors le joueur sur le toit.
        let landing = arrival_inside(&self.scene.contents, cell)
            .or_else(|| interior.references.first().map(|r| r.position));
        let Some(landing) = landing else {
            self.console.print(format!("'{name}' n'a aucun seuil connu où déposer le joueur."));
            return;
        };

        if self.scene.here == 0 {
            self.outdoor_feet = self.player.feet;
        }
        if self.go_to(cell) {
            self.place_player_at(landing);
        }
    }

    /// Fait passer du temps de jeu, image par image.
    fn play_for(&mut self, seconds: f32) {
        const STEP: f32 = 1.0 / 30.0;
        for _ in 0..(seconds / STEP).round() as usize {
            self.frame(STEP);
        }
    }

    /// Pose le joueur devant une référence, les yeux dessus, dans le lieu où elle se trouve.
    ///
    /// Le point choisi est le premier, en tournant autour, d'où l'on voit l'objet et sous lequel il
    /// y a un sol.
    fn stand_before(&mut self, form: u32) {
        let inside = self.scene.contents.interiors.iter().find(|(_, c)| c.references.iter().chain(&c.actors).any(|r| r.form_id == form));
        let cell = inside.map_or(0, |(&cell, _)| cell);
        if !self.go_to(cell) {
            self.console.print("Ce lieu ne s'ouvre pas.".to_string());
            return;
        }
        let someone = || self.residents().into_iter().find(|&(r, _)| r == form).map(|(_, at)| at);
        let Some(position) = self.scene.reachables().get(form).map(|item| item.centre.unwrap_or(item.position)).or_else(someone) else {
            self.console.print(format!("0x{form:08X} n'est pas un objet qu'on active ici."));
            return;
        };
        let solid = self.scene.solid();
        let ground = (cell == 0).then_some(&self.scene.heights);
        let eyes = self.player.eye(&self.scene.movement)[2] - self.player.feet[2];
        let around = (0..48).find_map(|i| {
            let (s, c) = (i as f32 * std::f32::consts::FRAC_PI_8).sin_cos();
            let away = [80.0, 100.0, 60.0][i / 16];
            let above = [position[0] + c * away, position[1] + s * away, position[2] + 40.0];
            let (fall, ..) = solid.ray_surface(above, [0.0, 0.0, -1.0], 220.0, ground)?;
            let eye = [above[0], above[1], above[2] - fall + eyes];
            let aim = [position[0], position[1], position[2] + 24.0];
            let to: [f32; 3] = std::array::from_fn(|k| aim[k] - eye[k]);
            let far = to.iter().map(|x| x * x).sum::<f32>().sqrt();
            let clear = solid.ray(eye, to.map(|x| x / far), far - 30.0).is_none();
            clear.then(|| ([eye[0], eye[1], eye[2] - eyes], to[1].atan2(to[0]).to_degrees(), (to[2] / far).asin().to_degrees()))
        });
        let Some((feet, yaw, pitch)) = around else {
            self.console.print("Aucun endroit dégagé devant cet objet.".to_string());
            return;
        };
        self.place_player_at(feet);
        if let Some(renderer) = self.renderer.as_mut() {
            let eye = renderer.camera().position;
            renderer.set_camera_pose(eye, yaw, pitch);
        }
        self.aim_now();
    }

    /// Une porte ou une téléportation réussie quitte le siège, comme un pas.
    /// C'est le décor du lieu d'arrivée qui porte désormais le joueur.
    fn relocate(&mut self, feet: [f32; 3]) {
        self.stand_up();
        self.player.feet = feet;
        self.player.vertical_speed = 0.0;
        self.player.on_ground = false;
        if self.player.mode == Mode::FirstPerson {
            self.player.settle(self.scene.solid());
        }
        self.last_feet = self.player.feet;
    }

    /// Pose le joueur à un endroit, le dégage du décor, et y amène la caméra.
    ///
    /// Un point de vue imposé en ligne de commande l'emporte : `--camera` sert justement à cadrer
    /// une capture, et se laisser recentrer sur un seuil la rendrait inutilisable.
    fn place_player_at(&mut self, feet: [f32; 3]) {
        if self.opts.camera_pos.is_some() {
            self.stand_up();
            return;
        }
        self.relocate(feet);
        let eye = self.player.eye(&self.scene.movement);
        if let Some(renderer) = self.renderer.as_mut() {
            let camera = renderer.camera();
            let (yaw, pitch) = (camera.yaw.to_degrees(), camera.pitch.to_degrees());
            renderer.set_camera_pose(eye, yaw, pitch);
        }
    }

    /// Emmène le joueur dans un lieu : le dehors (`0`) ou une cellule close, montée au besoin.
    ///
    /// Renvoie `false` si le lieu n'a pas pu être ouvert — la porte reste alors close et le joueur
    /// où il est, ce qui vaut mieux que de le déposer dans le vide.
    fn go_to(&mut self, cell: u32) -> bool {
        if cell == self.scene.here {
            return true;
        }
        if self.wake.is_some() {
            self.end_wake();
        }
        // Monter la cellule si c'est la première fois qu'on y entre. Les suivantes sont gratuites :
        // sa géométrie n'a jamais quitté la mémoire vidéo.
        if cell != 0 && !self.scene.interiors.contains_key(&cell) {
            let Some(renderer) = self.renderer.as_mut() else { return false };
            let location = self.scene.next_location.max(1);
            let rig = self.scene.cast.as_ref().map(|cast| cast.rig());
            let Some(vfs) = self.vfs.clone() else { return false };
            let contents = self.scene.contents.clone();
            let mounted = render::interior::mount(
                renderer,
                &vfs,
                &contents,
                &mut self.scene.machine,
                rig,
                cell,
                location,
            );
            match mounted {
                Ok(mounted) => {
                    self.scene.next_location = location + 1;
                    self.scene.interiors.insert(cell, mounted);
                    self.scene.settle_fixtures(cell, renderer);
                }
                Err(reason) => {
                    self.console.print(format!("Cette porte ne mène nulle part : {reason}."));
                    eprintln!("[Main] Cellule 0x{cell:08X} non montée : {reason}");
                    return false;
                }
            }
        }

        self.scene.here = cell;
        self.scene.refresh_packages = true;
        self.menu.chart = None;
        self.hide_collected();
        let (location, lights, emitters, name, air) = match self.scene.interiors.get(&cell) {
            Some(mounted) => (
                mounted.location,
                mounted.lights.clone(),
                mounted.emitters.clone(),
                mounted.name.clone(),
                mounted.atmosphere,
            ),
            None => (
                0,
                self.scene.lights.clone(),
                self.scene.emitters.clone(),
                String::new(),
                self.scene.sky.atmosphere(),
            ),
        };
        let shadows = self.opts.shadows;
        if let Some(renderer) = self.renderer.as_mut() {
            renderer.enter(location);
            renderer.set_lights(lights);
            // Tout de suite, et pas à l'image suivante : une capture d'écran ne passe pas par la
            // boucle de jeu, et montrerait sinon le ciel de la Mojave au plafond du saloon.
            renderer.set_atmosphere(air);
            // Aucune ombre portée sous un toit. Ce que le plugin appelle la directionnelle d'une
            // cellule close n'est pas un astre : c'est une lampe fictive, sans position ni
            // trajectoire, que le moteur d'origine emploie pour que les murs ne soient pas
            // parfaitement plats. Lui faire projeter des ombres dessinerait dans le saloon
            // l'ombre franche d'un soleil qui n'existe pas — et paierait trois cascades pour ça.
            renderer.set_shadows(match cell {
                0 => shadows,
                _ => 0,
            });
        }
        // Le décor sonore change de lieu avec le reste : le vent du désert n'a rien à faire dans
        // une cave, et le générateur de la cave rien à faire dehors.
        self.audio.set_emitters(emitters);
        let where_to = match name.is_empty() {
            true => "Retour à l'extérieur.".to_string(),
            false => format!("Vous entrez : {name}."),
        };
        println!("[Jeu] {where_to}");
        self.console.print(where_to);
        true
    }

    /// Recalcule ce que le réticule désigne.
    ///
    /// Un seul endroit pour deux appelants — la boucle de jeu et la capture d'écran — parce qu'une
    /// capture qui viserait autrement que le jeu ne vérifierait rien.
    fn aim_now(&mut self) {
        let Some(renderer) = self.renderer.as_ref() else { return };
        let camera = renderer.camera();
        let (eye, forward) = (camera.position, camera.forward());
        let hidden = &self.hidden;
        let found = self.scene.reach_for(eye, forward, &|form| hidden.contains(&form));
        self.aimed = found;
        self.aim_resident(eye, forward);
        // Cloué au lit ou privé de ses commandes, le joueur ne peut rien activer : le jeu
        // n'affiche alors aucune invite.
        if !self.in_control() {
            self.aimed = None;
        }
        self.qualify_target();
    }

    /// Montre l'état d'une quête, ou l'amène à une étape.
    ///
    /// Amener une quête à une étape n'est pas de la triche mais la seule voie de vérification :
    /// atteindre la même étape en jouant demanderait le dialogue, le combat et l'inventaire, dont
    /// aucun n'existe. Le franchissement passe par la machine et non par un raccourci, si bien
    /// que ce qui se produit est exactement ce qui se produirait en jeu.
    fn quest_command(&mut self, name: &str, stage: Option<u16>) {
        // Le plugin entier, et non `game_data` : celui-là ne contient que les libellés de
        // l'interface, et aucune quête n'y figure.
        let Some(&form) = self.scene.contents.forms_by_name.get(&name.to_lowercase()) else {
            self.console.print(format!("Aucune quête ne s'appelle '{name}'."));
            return;
        };
        let Some(quest) = self.scene.contents.quests.get(&form).cloned() else {
            self.console.print(format!("'{name}' existe, mais n'est pas une quête."));
            return;
        };

        if let Some(stage) = stage {
            if !quest.stages.iter().any(|s| s.index == stage) {
                let known: Vec<String> = quest.stages.iter().map(|s| s.index.to_string()).collect();
                self.console.print(format!(
                    "L'étape {stage} n'existe pas. Étapes connues : {}.",
                    known.join(", ")
                ));
                return;
            }
            self.scene.machine.set_stage(form, stage);
            self.apply_script_effects();
        }

        let Some(state) = self.scene.machine.quests().get(&form).cloned() else { return };
        let title = match quest.name.is_empty() {
            true => quest.editor_id.clone(),
            false => quest.name.clone(),
        };
        self.console.print(format!(
            "« {title} » — {}, étape {} sur {} connue(s){}.",
            if state.completed {
                "terminée"
            } else if state.running {
                "en cours"
            } else {
                "pas commencée"
            },
            state.stage,
            quest.stages.len(),
            match state.objectives_displayed.len() {
                0 => String::new(),
                n => format!(", {n} objectif(s) affiché(s)"),
            }
        ));

        // Le texte du journal de l'étape atteinte : c'est ce que le Pip-Boy affichera.
        if let Some(entry) = quest
            .stages
            .iter()
            .find(|s| s.index == state.stage)
            .and_then(|s| s.entries.iter().find(|e| !e.text.is_empty()))
        {
            self.console.print(format!("  {}", entry.text));
        }
        let player = self.scene.machine.player();
        self.console.print(format!("  Joueur : {} XP, karma {}.", player.xp, player.karma));
    }

    /// Applique ce que les scripts ont demandé pendant l'image.
    fn apply_script_effects(&mut self) {
        // Un effet peut en produire d'autres — une réplique dite lance son code, qui avance une
        // quête, dont l'étape fait parler quelqu'un. On vide la file jusqu'au calme, avec une
        // borne contre un script qui se relancerait sans fin.
        for _ in 0..32 {
            let effects = self.scene.machine.drain_effects();
            if effects.is_empty() {
                return;
            }
            self.apply_effects(effects);
        }
    }

    fn apply_effects(&mut self, effects: Vec<game::script::Effect>) {
        // Un script peut réactiver plusieurs habitants d'un coup. Les remettre
        // en scène avant la prochaine interaction, même sans image entre les deux.
        if effects.iter().any(|effect| matches!(effect,
            game::script::Effect::Shown { form, .. } if self.scene.machine.facts_of(*form).is_some()
        )) && let Some(renderer) = self.renderer.as_mut() {
            self.scene.sync_cast(renderer, self.dialogue.as_ref());
        }
        for effect in effects {
            if self.apply_talk_effect(&effect) || self.apply_interaction(&effect) {
                continue;
            }
            match effect {
                game::script::Effect::Message(text) => {
                    let line = game::talk::control_labels(&self.scene.contents, &text);
                    self.console.print(&line);
                    // combat_log emprunte le même effet pour sa trace technique.
                    if !line.starts_with("[Combat] ") {
                        self.script_notices.push(line);
                    }
                }
                // La référence cesse d'être visable et de penser — la machine s'en charge — mais
                // son maillage reste dessiné : le renderer groupe ses instances par modèle et ne
                // sait pas encore en retrouver une par son FormID.
                game::script::Effect::Shown { form, visible } => {
                    match visible {
                        true => self.hidden.remove(&form),
                        false => self.hidden.insert(form),
                    };
                }
                game::script::Effect::Removed(form) => {
                    self.hidden.insert(form);
                }
                game::script::Effect::MapMarker(form) => {
                    self.discoveries.reveal(&self.scene.contents, form);
                }
                game::script::Effect::PlayerControls(allowed) => {
                    self.controls_allowed = allowed;
                    // `EnablePlayerControls` de l'étape 55 : le joueur sort du lit.
                    if allowed && self.wake.is_some() {
                        self.end_wake();
                    }
                }
                game::script::Effect::StageReached { quest, stage } => {
                    let name = self
                        .scene
                        .contents
                        .quests
                        .get(&quest)
                        .map(|q| q.name.clone())
                        .filter(|n| !n.is_empty())
                        .unwrap_or_else(|| format!("{quest:08X}"));
                    self.console.print(format!("Quête « {name} » : étape {stage}."));
                    println!("[Quête] {name} : étape {stage}.");
                    // Les conditions des paquets d'IA lisent les étapes : Doc va à son fauteuil
                    // quand `VCG01` passe à 80, à la porte quand elle passe à 110.
                    self.reconsider_all();
                }
                // Reconnu, pas appliqué. On ne le dit qu'une fois par nature d'effet, sans quoi
                // un script bavard remplirait la console.
                other => {
                    let label = match other {
                        game::script::Effect::Moved { .. } => "déplacer un objet",
                        _ => "un effet",
                    };
                    if self.unapplied.insert(label.to_string()) {
                        self.console.print(format!("Les scripts demandent : {label} — pas encore fait."));
                    }
                }
            }
        }
    }

    fn screenshot(&mut self) {
        let Some(renderer) = self.renderer.as_mut() else { return };
        let size = (renderer.size.width, renderer.size.height);
        save_screenshot(renderer, std::path::Path::new("screenshot.png"), size);
    }

    /// Une touche vient d'être enfoncée. Tant qu'un écran est ouvert, elle lui appartient.
    fn key_pressed(&mut self, code: KeyCode, event_loop: &ActiveEventLoop) {
        if self.saves.browsing() {
            self.browser_key(code);
            return;
        }
        if matches!(self.menu.screen, Screen::Playing | Screen::Pause) && self.world_loaded {
            match code {
                KeyCode::F5 => return self.quick_save(),
                KeyCode::F9 => return self.quick_load(),
                _ => {}
            }
        }
        // Pendant la cinématique, les touches de validation la passent, comme dans le jeu.
        if self.menu.screen == Screen::Cinematic {
            if matches!(code, KeyCode::Escape | KeyCode::Space | KeyCode::Enter | KeyCode::NumpadEnter) {
                self.end_movie();
            }
            return;
        }
        if self.menu.screen == Screen::Playing && self.reflectron_key(code) {
            return;
        }
        if self.menu.screen == Screen::Playing && self.choice_key(code) {
            return;
        }
        if self.menu.screen == Screen::Playing && self.vigor_key(code) {
            return;
        }
        if self.menu.screen == Screen::Playing && self.talk_key(code) {
            return;
        }
        if self.menu.screen.wants_cursor() {
            match code {
                KeyCode::Home if self.menu.chart.is_some() => {
                    self.menu.move_selection(-(self.menu.selection() as i32), &self.game_data);
                }
                KeyCode::PageUp | KeyCode::PageDown => {
                    let up = code == KeyCode::PageUp;
                    if let Some(chart) = &mut self.menu.chart {
                        chart.zoom(if up { 1.0 } else { -1.0 });
                    } else {
                        self.menu.scroll_note(if up { -1. } else { 1. }, true);
                    }
                }
                KeyCode::ArrowUp | KeyCode::KeyW | KeyCode::ArrowDown | KeyCode::KeyS => {
                    let delta = if matches!(code, KeyCode::ArrowUp | KeyCode::KeyW) { -1 } else { 1 };
                    let before = self.menu.selection();
                    self.menu.move_selection(delta, &self.game_data);
                    if self.menu.selection() != before {
                        self.audio.play_interface(match self.menu.screen {
                            Screen::Pipboy => "uipipboyscroll",
                            _ => "uimenufocus",
                        });
                    }
                }
                KeyCode::Enter | KeyCode::NumpadEnter | KeyCode::Space
                    if self.menu.screen == Screen::Pipboy && self.menu.pipboy_view().notes() =>
                {
                    if let Some(id) = self.selected_note() {
                        self.menu.tape.toggle(&mut self.audio, id, code == KeyCode::Space);
                    }
                }
                KeyCode::Enter | KeyCode::NumpadEnter | KeyCode::Space
                    if self.menu.screen == Screen::Pipboy && self.menu.pipboy_view().radio() =>
                {
                    let selected = self.menu.stations.get(self.menu.pipboy_view().row).copied();
                    let station = selected.filter(|id| Some(*id) != self.menu.radio.tuned);
                    self.menu.radio.tune(&mut self.audio, station);
                    self.audio.play_interface("uimenuprevnext");
                }
                KeyCode::Enter | KeyCode::NumpadEnter | KeyCode::Space
                    if self.menu.screen == Screen::Pipboy && self.pipboy_use() => {}
                KeyCode::Enter | KeyCode::NumpadEnter | KeyCode::Space => {
                    let action = self.menu.activate(&self.game_data);
                    self.audio.play_interface(sound_of(action));
                    self.apply(action, event_loop);
                }
                KeyCode::ArrowLeft | KeyCode::ArrowRight if self.menu.screen == Screen::Pipboy => {
                    self.menu.next_pipboy_tab(if code == KeyCode::ArrowLeft { -1 } else { 1 });
                    self.audio.play_interface("uipipboymode");
                }
                // Les rubriques d'un onglet, sous la main gauche : Q et D sur un clavier AZERTY,
                // là où A et D tombent sur un clavier américain — winit nomme les touches par leur
                // position.
                KeyCode::KeyA | KeyCode::KeyD if self.menu.screen == Screen::Pipboy => {
                    if self.menu.next_pipboy_sub_tab(if code == KeyCode::KeyA { -1 } else { 1 }) {
                        self.audio.play_interface("uipipboytab");
                    }
                }
                // Depuis un écran de jeu, on revient au monde ; depuis le menu principal, il n'y
                // a nulle part où revenir.
                KeyCode::Escape | KeyCode::Tab
                    if self.world_loaded && matches!(self.menu.screen, Screen::Pause | Screen::Pipboy) =>
                {
                    self.enter_game()
                }
                KeyCode::F2 => self.screenshot(),
                _ => {}
            }
            return;
        }

        match code {
            KeyCode::Escape => {
                self.set_mouse_capture(false);
                self.menu.go_to(Screen::Pause);
            }
            KeyCode::Tab => {
                self.set_mouse_capture(false);
                self.menu.go_to(Screen::Pipboy);
            }
            KeyCode::KeyC => {
                let Some(renderer) = self.renderer.as_mut() else { return };
                renderer.culling_enabled = !renderer.culling_enabled;
                println!(
                    "[Rendu] Culling frustum {}.",
                    if renderer.culling_enabled { "activé" } else { "désactivé" }
                );
            }
            // La touche du jeu d'origine, et celle qu'on cherche instinctivement.
            KeyCode::KeyE => self.use_what_is_aimed_at(),
            // R comme dans le jeu : sortir l'arme, ou recharger.
            KeyCode::KeyR if self.in_control() => self.ready_or_reload(),
            // F comme dans le jeu : changer de point de vue.
            KeyCode::KeyF if self.in_control() => {
                self.toggle_view();
            }
            KeyCode::F2 => self.screenshot(),
            _ => {}
        }
    }

    fn redraw(&mut self, event_loop: &ActiveEventLoop) {
        // Une demande de dessin peut rester en file après la dernière capture
        // hors écran. Ne pas recréer les cibles 3D de la fenêtre en quittant.
        if event_loop.exiting() {
            return;
        }
        // Le chargement n'est lancé qu'à l'image suivant sa demande : l'écran d'attente est
        // ainsi déjà affiché quand la boucle d'événements cesse de répondre.
        if self.load_pending {
            self.load_pending = false;
            self.load_world_now(true);
            self.after_load(event_loop);

            if let Some(path) = self.opts.screenshot.clone() {
                // Une partie neuve se joue pour de bon, quête comprise : la capture montre où
                // en est la scène de Doc après `--avance` secondes. Ailleurs, seuls les gens
                // bougent.
                if self.wake.is_some() {
                    const STEP: f32 = 1.0 / 30.0;
                    for _ in 0..(self.opts.advance / STEP).round() as usize {
                        self.frame(STEP);
                    }
                } else if let Some(renderer) = self.renderer.as_mut() {
                    let hour = self.scene.sky.hour();
                    self.scene.sync_cast(renderer, self.dialogue.as_ref());
                    advance_animation(renderer, self.scene.cast_here(), hour, self.opts.advance);
                }
                // La capture sort avant la première image de jeu : sans ces deux appels, elle
                // montrerait le monde sans rien de ce qui se dessine par-dessus, et ne pourrait
                // donc rien vérifier du réticule ni de ce qu'il désigne.
                self.advance_third_person();
                self.aim_now();
                self.tick_vigor(0.0);
                self.tick_reflectron();
                self.refresh_interface();
                if let Some(renderer) = self.renderer.as_mut() {
                    save_screenshot(renderer, &path, self.opts.size);
                }
                event_loop.exit();
                return;
            }
        }

        self.tick_movie();
        self.refresh_interface();

        let Some(renderer) = self.renderer.as_mut() else { return };
        // Sans monde chargé, il n'y a que le menu : inutile de parcourir une scène vide, et le
        // fond noir vaut mieux que la couleur de ciel.
        let outcome = if self.world_loaded { renderer.render() } else { renderer.render_interface_only() };

        match outcome {
            Ok(()) => {}
            // Surface périmée (redimensionnement pendant le rendu) : on la reconfigure.
            Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                let size = renderer.size;
                renderer.resize(size);
            }
            Err(wgpu::SurfaceError::OutOfMemory) => {
                eprintln!("[GPU] Mémoire GPU épuisée, arrêt.");
                event_loop.exit();
            }
            Err(e) => eprintln!("[GPU] Erreur de rendu : {e:?}"),
        }
    }

    /// -1 / 0 / +1 selon l'état des deux touches d'un axe.
    fn axis(&self, positive: KeyCode, negative: KeyCode) -> f32 {
        f32::from(self.pressed.contains(&positive)) - f32::from(self.pressed.contains(&negative))
    }

    fn selected_note(&self) -> Option<u32> {
        let view = self.menu.pipboy_view();
        if !self.world_loaded || self.menu.screen != Screen::Pipboy || !view.notes() {
            return None;
        }
        let id = *self.scene.machine.player().notes.get(view.row)?;
        matches!(self.scene.contents.notes.get(&id), Some(esm::Note::Recording { .. })).then_some(id)
    }

    /// Une image de jeu : entrées, déplacement, scripts, parole, son.
    fn frame(&mut self, dt: f32) {
        // On lit les entrées avant d'emprunter le renderer en mutable.
        let forward = self.axis(KeyCode::KeyW, KeyCode::KeyS);
        let right = self.axis(KeyCode::KeyD, KeyCode::KeyA);
        let up = self.axis(KeyCode::Space, KeyCode::ControlLeft);
        let sprint = self.pressed.contains(&KeyCode::ShiftLeft);
        let jump = self.pressed.contains(&KeyCode::Space);
        let walk = self.pressed.contains(&KeyCode::ControlLeft);

        // On normalise le plan horizontal pour ne pas aller plus vite en diagonale.
        let (mut f, mut r) = (forward, right);
        let len = (f * f + r * r).sqrt();
        if len > 1.0 {
            f /= len;
            r /= len;
        }

        // Un menu ouvert met le monde en pause : ni déplacement, ni particules qui avancent.
        // La console fait de même — on ne tape pas une téléportation en tombant d'une falaise.
        //
        // Trois régimes, emboîtés. Le **monde** tourne hors des menus et de la console. Le **jeu**
        // tourne quand, en plus, aucun menu de la parole n'est ouvert : c'est le `GameMode` des
        // scripts, et les minuteries des quêtes n'avancent qu'alors. Le **joueur** bouge quand, en
        // plus, les scripts lui en laissent le droit et qu'il n'est plus au lit.
        let world = self.menu.screen.world_runs() && !self.console.open && self.world_loaded;
        let running = world && !self.talk_menu_open();
        if running && self.notice.as_ref().is_none_or(|(_, since)| since.elapsed().as_secs() >= 4) {
            self.script_notices.advance(dt);
        }
        let moves = running && self.in_control();
        if moves {
            self.saves.tick(dt);
        }
        if let Some(wake) = self.wake.as_mut().filter(|_| running) {
            wake.advance(dt);
        }
        // Assis : un pas suffit à se relever.
        let (mut f, mut r) = (f, r);
        if self.seated.is_some() && moves && (f != 0.0 || r != 0.0 || jump) {
            self.stand_up();
        }
        if self.seated.is_some() || !moves {
            (f, r) = (0.0, 0.0);
        }
        let jump = jump && moves && self.seated.is_none();
        let up = if moves { up } else { 0.0 };
        // En conversation, le monde se fige mais les gens respirent : Doc continue de cligner
        // des yeux pendant qu'on choisit sa réponse.
        if world && !running {
            if let Some(renderer) = self.renderer.as_mut() {
                let hour = self.scene.sky.hour();
                self.scene.sync_cast(renderer, self.dialogue.as_ref());
                if let Some(cast) = self.scene.cast_here() {
                    cast.animate(renderer, renderer.camera().position, hour, dt);
                }
                renderer.advance(dt);
            }
        }
        self.console.tick(dt);
        // Remplis pendant que le renderer est emprunté, consommés après : la machine à scripts a
        // besoin de `&mut self`, que l'emprunt interdit.
        let mut script_frame = None;
        if let Some(renderer) = self.renderer.as_mut().filter(|_| running) {
            match self.player.mode {
                // Vol libre : la caméra se déplace elle-même, dans l'axe du regard, et la
                // montée reste indépendante — comme sur toute caméra spectateur.
                Mode::God => renderer.move_camera(f, r, up, dt, sprint),
                // À pied : c'est le personnage qui se déplace, et la caméra le suit.
                // Au lit, la caméra est au réveil ; assis, au-dessus du siège.
                Mode::FirstPerson if self.wake.is_some() => {}
                Mode::FirstPerson if self.seated.is_some() => {
                    renderer.set_camera_position(self.player.seated_eye(&self.scene.movement));
                }
                Mode::FirstPerson => {
                    let yaw = renderer.camera().yaw;
                    let feet = self.player.feet;
                    let ground = self.scene.ground_under(feet);
                    let input = player::Input { forward: f, right: r, jump, sprint, walk };
                    let eye = self.player.step(
                        ground,
                        self.scene.solid(),
                        yaw,
                        input,
                        &self.scene.movement,
                        dt,
                    );
                    renderer.set_camera_position(eye);
                }
            }
            // Les objets libres. Ils dorment tous tant qu'on ne les touche pas, si bien que cet
            // appel ne coûte, l'immense majorité du temps, qu'un test de distance par corps.
            //
            // En vol libre la caméra tient lieu de présence : ce qu'on a bousculé finit de tomber
            // sous les yeux, mais on ne renverse rien en traversant les murs.
            let flying = matches!(self.player.mode, Mode::God);
            let feet = match flying {
                true => renderer.camera().position,
                false => self.player.feet,
            };
            let walker = Walker {
                feet,
                radius: player::BODY_RADIUS,
                height: player::BODY_HEIGHT,
                // La vitesse se mesure au chemin parcouru, pas aux touches enfoncées : marcher
                // contre un mur ne pousse rien, et c'est bien ce qu'on veut.
                velocity: match flying {
                    true => [0.0; 3],
                    false => std::array::from_fn(|a| (feet[a] - self.last_feet[a]) / dt),
                },
            };
            // Les corps libres et les habitants animés sont ceux du dehors. Sous un toit, les
            // laisser tourner les ferait vivre à des coordonnées qui ne sont plus les leurs : les
            // repères des cellules closes recouvrent celui de la Mojave, et le tonneau qu'on
            // pousserait alors est à trois kilomètres de là.
            if self.scene.here == 0 {
                self.scene.physics.step(dt, walker, &self.scene.collision, &self.scene.heights);
                for &body in self.scene.physics.moved() {
                    let pose = self.scene.physics.model_matrix(body);
                    let bounds = self.scene.physics.bounding_sphere(body);
                    self.scene.reachables.move_body(body, bounds.0);
                    renderer.move_body(body, pose, bounds);
                }

                // Les habitants proches respirent et vaquent, comme la physique ne réveille que
                // les corps proches : c'est la même borne, et pour la même raison. L'heure de jeu
                // décide de qui est de service — les paquets d'IA du plugin ont des horaires.
                let hour = self.scene.sky.hour();
                self.scene.sync_cast(renderer, self.dialogue.as_ref());
                if let Some(cast) = self.scene.cast.as_mut() {
                    cast.animate(renderer, renderer.camera().position, hour, dt);
                }
            } else {
                // Sous un toit, ce sont les habitants de la pièce qui respirent, et eux seuls.
                let hour = self.scene.sky.hour();
                self.scene.sync_cast(renderer, self.dialogue.as_ref());
                if let Some(cast) = self.scene.cast_here() {
                    cast.animate(renderer, renderer.camera().position, hour, dt);
                }
            }

            // Les scripts du jeu. Ils tournent après le déplacement, pour que ce qu'ils lisent de
            // la position du joueur soit celle de l'image en cours et non de la précédente.
            let camera = renderer.camera();
            script_frame = Some(script::Frame {
                delta: dt,
                hour: self.scene.sky.hour(),
                days: self.scene.sky.days(),
                player: match flying {
                    true => camera.position,
                    false => self.player.feet,
                },
                here: self.scene.here,
            });
            // Les particules avancent avec le temps réel, indépendamment du rendu.
            renderer.advance(dt);
            // Puis l'heure. Le ciel change lentement — trois minutes de jeu par seconde réelle —
            // mais il faut le réécrire à chaque image : c'est lui qui porte la couleur du
            // brouillard et la direction de la lumière, et un décalage d'une image se verrait
            // sur la ligne d'horizon.
            // L'heure avance sous un toit comme dehors — on ressort d'une cave au crépuscule —
            // mais elle n'y change rien de ce qu'on voit : une pièce close a son éclairage à elle,
            // fixe, que le plugin range dans son `XCLL`.
            self.scene.sky.advance(dt);
            renderer.set_atmosphere(match self.scene.interiors.get(&self.scene.here) {
                Some(mounted) => mounted.atmosphere,
                None => self.scene.sky.atmosphere(),
            });
        }

        // Les scripts, hors de l'emprunt du renderer. Ce qu'ils demandent ne s'applique pas
        // ici mais dans `apply_script_effects` : la machine ne connaît ni fenêtre ni console.
        // Ce que le réticule désigne, recalculé à chaque image : l'invite suit le regard sans
        // que rien n'ait à la déclencher.
        // La vue à la troisième personne replace la caméra derrière le joueur, après son pas et
        // avant ce qui vise depuis la caméra.
        if running {
            self.tick_death(dt);
            self.tick_third_person(dt);
        }
        self.aim_now();
        if let Some(frame) = script_frame {
            if frame.here == 0 && !matches!(self.player.mode, Mode::God)
                && let Some(form) = self.discoveries.visit(
                    &self.scene.contents, &self.opts.world.worldspace, &self.hidden, frame.player,
                )
                && let Some(name) = self.scene.contents.names.get(&form)
            {
                self.notice = Some((name.clone(), Instant::now()));
            }
            if self.wake.is_some() {
                self.update_wake_camera();
            }
            self.scene.machine.tick(frame);
            self.apply_script_effects();
            // À la reprise, les quêtes retrouvent leurs étapes sans les rejouer.
            // Attendre que la machine connaisse le lieu et l'heure de la partie.
            if self.scene.refresh_packages {
                self.reconsider_all();
            }
            self.test_triggers(frame.player);
            self.arrivals(frame.player);
            self.apply_script_effects();
        }
        // La parole avance aussi menu ouvert : c'est là que Doc dit ses répliques.
        if world {
            self.tick_fixtures(dt);
            self.tick_picking(dt);
            self.tick_dialogue(dt);
            self.tick_vigor(dt);
            self.tick_reflectron();
        }
        if moves {
            self.tick_weapon(dt);
            self.tick_hostiles(dt);
            self.tick_doormen(dt);
        }
        // Le temps d'une conversation, le HUD disparaît. Garder le rappel pour la reprise.
        if running && !self.talk_menu_open() {
            self.reminders.update(&self.scene.contents, self.scene.machine.quests(), dt);
        }

        // Le son avance même quand le monde est en pause : un menu ouvert arrête le personnage,
        // pas la musique. Seuls les pas et les émetteurs du décor se taisent, ce qui découle de
        // soi-même puisque plus rien ne bouge.
        if let Some(renderer) = self.renderer.as_ref() {
            // L'oreille est à la caméra, et regarde là où elle regarde. Les pas, eux, se comptent
            // à la distance parcourue au sol : une cadence tirée du temps donnerait des pas qui
            // continuent quand le personnage bute contre un mur.
            let feet = self.player.feet;
            let travelled = ((feet[0] - self.last_feet[0]).powi(2)
                + (feet[1] - self.last_feet[1]).powi(2))
            .sqrt();
            self.last_feet = feet;
            let walking = moves && matches!(self.player.mode, Mode::FirstPerson);
            let gait = audio::Walk {
                travelled: if walking { travelled } else { 0.0 },
                on_ground: self.player.on_ground,
                sprinting: sprint,
                sneaking: walk,
                material: self.scene.heights.material_at(feet[0], feet[1]),
            };
            // Les pas des habitants, posés par leurs séquences de marche pendant l'image.
            let footfalls = self.scene.cast_here().map(|cast| cast.take_footfalls()).unwrap_or_default();
            for (position, footfall) in footfalls {
                // Sous un toit, le relief du dehors ne dit rien du plancher.
                let material = match self.scene.here {
                    0 => self.scene.heights.material_at(position[0], position[1]),
                    _ => None,
                };
                let gait = if footfall.running { "Run" } else { "Walk" };
                self.audio.footstep(position, material, gait, footfall.left);
            }
            let camera = renderer.camera();
            self.audio.set_hour(self.scene.sky.hour());
            self.audio.update(camera.position, camera.yaw, player::UNITS_PER_METRE, dt, gait);
        }
        let note = self.selected_note();
        self.menu.tape.update(note, &mut self.audio, &self.scene.contents, self.vfs.as_ref());
        if self.world_loaded && matches!(self.menu.screen, Screen::Playing | Screen::Pipboy)
            && !self.menu.tape.playing()
        {
            if self.menu.radio.tuned.is_some() {
                self.scan_stations();
            }
            if let Some(vfs) = &self.vfs {
                self.menu.radio.update(dt, &mut self.audio, &self.scene.contents, &mut self.scene.machine, vfs);
            }
        }
    }

    fn set_mouse_capture(&mut self, capture: bool) {
        let Some(window) = &self.window else { return };
        if capture {
            // `Locked` (souris figée, deltas bruts) n'est pas supporté partout ; `Confined`
            // est le repli habituel sur Windows.
            let grabbed = window
                .set_cursor_grab(CursorGrabMode::Locked)
                .or_else(|_| window.set_cursor_grab(CursorGrabMode::Confined));
            if grabbed.is_err() {
                return;
            }
        } else if window.set_cursor_grab(CursorGrabMode::None).is_err() {
            return;
        }
        window.set_cursor_visible(!capture);
        self.mouse_captured = capture;
    }
}

impl ApplicationHandler for App {
    fn exiting(&mut self, _: &ActiveEventLoop) {
        self.save_options();
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return; // `resumed` peut être appelé plusieurs fois (retour au premier plan)
        }

        let headless = self.opts.screenshot.is_some() || self.opts.bench.is_some()
            || self.opts.saves.save.is_some() || self.opts.saves.export.is_some();
        let attrs = Window::default_attributes()
            .with_title("Fallout: New Vegas - REngine")
            .with_inner_size(winit::dpi::PhysicalSize::new(self.opts.size.0, self.opts.size.1))
            .with_visible(!headless);

        let window = Arc::new(event_loop.create_window(attrs).expect("création de la fenêtre impossible"));
        let mut renderer = pollster::block_on(Renderer::new(window.clone()));
        renderer.sky_mode = self.opts.sky_mode;
        renderer.set_ambient_occlusion(self.opts.ao, self.opts.ao_debug);
        renderer.set_shadows(self.opts.shadows);
        renderer.set_tonemap(self.opts.expo, self.opts.bloom);
        renderer.set_wind(self.opts.vent);

        // Une image vide avant tout le reste : la fenêtre apparaît immédiatement, au lieu de
        // rester un rectangle blanc « ne répond pas » pendant le montage des archives.
        if !headless {
            let _ = renderer.render_interface_only();
        }
        self.boot(&mut renderer);

        self.window = Some(window.clone());
        self.renderer = Some(renderer);
        self.check_saves();
        self.menu.go_to(Screen::Main);
        if self.opts.show_saves {
            self.browse();
        }
        if let Err(e) = self.startup_load() {
            eprintln!("[Sauvegarde] Chargement impossible : {e}");
            std::process::exit(1);
        }

        // Mode capture : tout se fait ici. Une fenêtre invisible ne reçoit jamais
        // `RedrawRequested`, donc attendre cet événement pour charger la scène bloquerait
        // indéfiniment.
        if headless {
            match self.opts.screen {
                // Un écran seul : rien à charger, on le pose et on le capture tel quel.
                Some(screen) if !self.opts.skip_menu || screen == Screen::Cinematic => {
                    self.menu.pick_load_screen(&self.game_data);
                    self.open_requested_screen(screen);
                    // La cinématique à l'instant demandé par `--avance`.
                    if screen == Screen::Cinematic {
                        match Movie::frame_at(&self.opts.data_path, movie::INTRO, self.opts.advance as f64) {
                            Ok((rgba, w, h)) => {
                                self.menu.movie_size = [w as f32, h as f32];
                                if let Some(renderer) = self.renderer.as_mut() {
                                    renderer.set_streamed_image(movie::IMAGE_KEY, &rgba, w, h);
                                }
                            }
                            Err(e) => eprintln!("[Vidéo] {e}"),
                        }
                    }
                    self.menu.next_pipboy_tab(self.opts.pipboy_tab);
                    self.menu.next_pipboy_sub_tab(self.opts.pipboy_sub);
                    if screen == Screen::Loading {
                        self.menu.set_progress(0.42, "Lecture des maillages");
                    }
                    self.refresh_interface();
                }
                _ => {
                    self.load_world_now(false);
                    self.after_load(event_loop);
                    // Une capture doit montrer ce que le joueur verrait, interface comprise. Sans
                    // ces deux appels elle rend le monde nu : ni réticule, ni nom de ce qu'on
                    // vise, et rien de ce qui s'affiche par-dessus ne peut donc être vérifié.
                    self.aim_now();
                    // Le Reflectron refait la tête à l'image suivante ; ses commandes de
                    // console ont pu la changer depuis qu'il l'a montrée.
                    self.tick_reflectron();
                    self.refresh_interface();
                }
            }
            // Une partie neuve se joue pour de bon avant la capture, quête comprise : elle montre
            // où en est la scène de Doc après `--avance` secondes.
            let talking = self.dialogue.as_ref().is_some_and(|d| d.current.is_some());
            if self.opts.screenshot.is_some() && (self.wake.is_some() || talking) {
                const STEP: f32 = 1.0 / 30.0;
                for _ in 0..(self.opts.advance / STEP).round() as usize {
                    self.frame(STEP);
                }
                self.aim_now();
                self.refresh_interface();
            }
            if self.opts.screenshot.is_some() && self.wake.is_none() && !talking {
                self.advance_third_person();
            }
            let Some(renderer) = self.renderer.as_mut() else {
                event_loop.exit();
                return;
            };
            // Après le chargement seulement, hors chronométrage. En jeu,
            // y compris pour F2, attendre ici figerait la fenêtre.
            renderer.settle_textures();
            if let Some(path) = self.opts.screenshot.clone() {
                if self.wake.is_none() && !talking {
                    let hour = self.scene.sky.hour();
                    self.scene.sync_cast(renderer, self.dialogue.as_ref());
                    advance_animation(renderer, self.scene.cast_here(), hour, self.opts.advance);
                }
                save_screenshot(renderer, &path, self.opts.size);
            }
            if let Some(frames) = self.opts.bench {
                let average = renderer.frame_time(frames, self.opts.size.0, self.opts.size.1);
                println!(
                    "[Main] {:.2} ms par image sur {frames} ({:.0} img/s), {} appels de dessin, {}/{} instances.",
                    average.as_secs_f64() * 1000.0,
                    1.0 / average.as_secs_f64(),
                    renderer.stats.draw_calls,
                    renderer.stats.instances_drawn,
                    renderer.stats.instances_total
                );
            }
            event_loop.exit();
            return;
        }

        // Le menu principal n'a de sens que pour une partie. Le mode démo montre un modèle, et
        // `--play` sert à retomber sur l'ancien comportement pour travailler sur le rendu.
        match self.opts.screen {
            Some(Screen::Cinematic) => self.apply(Action::NewGame, event_loop),
            Some(screen) if !self.opts.skip_menu => {
                self.menu.pick_load_screen(&self.game_data);
                self.open_requested_screen(screen);
                if screen == Screen::Loading {
                    self.menu.set_progress(0.42, "Lecture des maillages");
                }
            }
            _ if self.opts.skip_menu || self.new_game || !matches!(self.opts.command, Command::Map) => {
                self.menu.pick_load_screen(&self.game_data);
                self.menu.go_to(Screen::Loading);
                self.load_pending = true;
            }
            _ => {}
        }
        // Le thème du menu principal, quelle que soit la façon dont on y a atterri.
        if self.menu.screen == Screen::Main {
            self.audio.play_title_theme();
        }

        self.refresh_interface();
        window.request_redraw();
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Focused(false) | WindowEvent::CursorLeft { .. } => {
                self.menu.options.release();
                if let Some(chart) = &mut self.menu.chart {
                    chart.dragging = false;
                }
            }

            WindowEvent::Resized(size) => {
                if let Some(renderer) = self.renderer.as_mut() {
                    renderer.resize(size);
                }
            }

            WindowEvent::RedrawRequested => self.redraw(event_loop),

            WindowEvent::CursorMoved { position, .. } => {
                let Some(renderer) = self.renderer.as_ref() else { return };
                let before = self.cursor;
                self.cursor = ui::to_canvas((position.x, position.y), renderer.size.width, renderer.size.height);
                let row = self.menu.selection();
                if !self.console.open && let Some(chart) = &mut self.menu.chart {
                    let [w, h] = ui::canvas_size(renderer.size.width, renderer.size.height);
                    let scale = game::pipboy::placement(w, h).scale;
                    chart.drag(row, std::array::from_fn(|i| (self.cursor[i] - before[i]) / scale));
                    return;
                }
                if self.menu.options.active() {
                    if !self.console.open && let Some(input) = self.menu.options.hover(self.cursor) {
                        self.option_input(input);
                    }
                    return;
                }
                if self.saves.browsing() {
                    self.saves.hover(self.cursor);
                    return;
                }
                if self.menu.screen == Screen::Playing && self.talk_menu_open() {
                    self.talk_hover();
                    return;
                }
                if self.menu.screen.wants_cursor() {
                    let before = self.menu.selection();
                    self.menu.hover(self.cursor);
                    // Au changement d'entrée seulement : le survol se déclenche à chaque pixel
                    // parcouru, et un clic par pixel serait un grésillement continu.
                    if self.menu.selection() != before {
                        self.audio.play_interface("uimenufocus");
                    }
                }
            }

            WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => {
                if let Some(chart) = &mut self.menu.chart {
                    chart.dragging = state == ElementState::Pressed && !self.console.open;
                    if chart.dragging {
                        return;
                    }
                }
                if state != ElementState::Pressed {
                    self.menu.options.release();
                    self.trigger(false);
                    return;
                }
                if self.console.open {
                    return;
                }
                if self.menu.options.active() {
                    if let Some(input) = self.menu.options.click(self.cursor) {
                        self.option_input(input);
                    }
                } else if self.saves.browsing() {
                    if self.saves.hover(self.cursor) {
                        self.browser_key(KeyCode::Enter);
                    }
                } else if self.menu.screen == Screen::Cinematic {
                    self.end_movie();
                } else if self.menu.screen == Screen::Playing && self.talk_click() {
                } else if self.menu.screen.wants_cursor() {
                    let action = self.menu.click(self.cursor, &self.game_data);
                    self.audio.play_interface(sound_of(action));
                    self.apply(action, event_loop);
                } else if !self.mouse_captured && !self.console.open {
                    self.set_mouse_capture(true);
                } else if self.menu.screen == Screen::Playing
                    && self.in_control()
                    && !self.talk_menu_open()
                {
                    self.trigger(true);
                }
            }

            WindowEvent::MouseWheel { delta, .. } => {
                if self.saves.browsing() || self.menu.options.active() {
                    let y = match delta {
                        MouseScrollDelta::LineDelta(_, y) => y,
                        MouseScrollDelta::PixelDelta(p) => p.y as f32,
                    };
                    if self.menu.options.active() {
                        if !self.console.open && y != 0.0 {
                            let step = y.signum() as i32;
                            self.option_input(if self.menu.options.editing() {
                                OptionInput::Adjust(step)
                            } else {
                                OptionInput::Move(-step)
                            });
                        }
                    } else {
                        self.saves.navigate(-y.signum() as i32);
                    }
                    return;
                }
                let amount = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y,
                    MouseScrollDelta::PixelDelta(p) => p.y as f32 * 0.05,
                };
                if !self.console.open && (self.message_box.is_some() || self.menu.terminal.is_some() || self.menu.exchange.is_some()) && amount != 0.0 {
                    self.talk_key(if amount > 0.0 { KeyCode::PageUp } else { KeyCode::PageDown });
                    return;
                }
                if !self.console.open && let Some(chart) = &mut self.menu.chart {
                    chart.zoom(amount);
                    return;
                }
                if !self.console.open {
                    self.menu.scroll_note(-amount, false);
                }
                if self.menu.screen.wants_cursor() || self.wake.is_some() || self.talk_menu_open() {
                    return;
                }
                let Some(renderer) = self.renderer.as_mut() else { return };
                renderer.adjust_move_speed(amount);
            }

            WindowEvent::KeyboardInput { event, .. } => {
                let PhysicalKey::Code(code) = event.physical_key else { return };
                match event.state {
                    ElementState::Pressed => {
                        // La saisie du nom possède le clavier, caractères compris. Ailleurs, la
                        // console a priorité sur les menus et le déplacement.
                        if self.name_entry.is_some() && !self.console.open {
                            self.name_key(code, event.text.as_deref(), event.repeat);
                        } else if self.console.open {
                            self.console_key(code, event.text.as_deref(), event_loop);
                        } else if code == CONSOLE_KEY {
                            self.toggle_console();
                        } else if self.menu.options.active() {
                            self.option_key(code, event.repeat);
                        } else if !event.repeat {
                            self.pressed.insert(code);
                            self.key_pressed(code, event_loop);
                        }
                    }
                    ElementState::Released => {
                        self.pressed.remove(&code);
                    }
                }
            }

            _ => {}
        }
    }

    /// Mouvement souris brut : indépendant de la position du curseur, donc utilisable quand il
    /// est verrouillé au centre. C'est ce qui permet une visée continue façon FPS, là où
    /// `CursorMoved` s'arrêtait au bord de la fenêtre.
    fn device_event(&mut self, _event_loop: &ActiveEventLoop, _id: DeviceId, event: DeviceEvent) {
        if !self.mouse_captured || self.wake.as_ref().is_some_and(|w| !w.risen()) {
            return;
        }
        if let DeviceEvent::MouseMotion { delta: (dx, dy) } = event {
            if let Some(renderer) = self.renderer.as_mut() {
                let (dx, dy) = self.menu.options.controls.current.motion(dx as f32, dy as f32);
                renderer.rotate_camera(dx, dy);
            }
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if event_loop.exiting() {
            return;
        }
        let now = Instant::now();
        if let Some(period) = self.menu.options.display.current.interval() {
            // Une entrée peut interrompre l'attente. La traiter sans produire une
            // image de plus à chaque mouvement de souris ni bloquer les messages.
            let due = self.last_frame + period;
            if now < due {
                event_loop.set_control_flow(ControlFlow::WaitUntil(due));
                return;
            }
            event_loop.set_control_flow(ControlFlow::WaitUntil(now + period));
        } else {
            event_loop.set_control_flow(ControlFlow::Poll);
        }
        let dt = (now - self.last_frame).as_secs_f32().min(0.1); // borne les à-coups (debug, pause)
        self.last_frame = now;
        self.frame(dt);

        self.fps_accumulator += dt;
        self.fps_frames += 1;
        if self.fps_accumulator >= 0.5 {
            if let (Some(window), Some(renderer)) = (&self.window, &self.renderer) {
                let fps = self.fps_frames as f32 / self.fps_accumulator;
                let s = renderer.stats;
                let state = match self.menu.screen {
                    Screen::Playing => self.player.mode.label(),
                    Screen::Main => "menu principal",
                    Screen::Loading => "chargement",
                    Screen::Pause => "pause",
                    Screen::Pipboy => "Pip-Boy",
                    Screen::Cinematic => "cinématique",
                };
                // Le nombre de corps réveillés dit d'un coup d'œil si la physique tient sa
                // promesse : il doit retomber à zéro dès qu'on s'éloigne de ce qu'on a bousculé.
                let awake = self.scene.physics.awake_count();
                // Même promesse pour les habitants : le compte doit rester petit et borné, quel
                // que soit le nombre de gens que compte la Mojave.
                let alive = self.scene.cast_here().map_or(0, |cast| cast.on_stage());
                window.set_title(&format!(
                    "FNV REngine | {fps:.0} FPS - {state} - {} - {} lots, {}/{} instances,                      {} k triangles, {awake} corps éveillés, {alive} habitant(s) animé(s) - {}",
                    self.scene.sky.clock(),
                    s.draw_calls,
                    s.instances_drawn,
                    s.instances_total,
                    s.triangles / 1000,
                    renderer.adapter_name,
                ));
            }
            self.fps_accumulator = 0.0;
            self.fps_frames = 0;
        }

        // Rendu continu façon jeu : on redemande une frame dès que la boucle va se mettre en
        // attente.
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }
}

/// La commande `bink` : décode la cinématique et écrit une image ou tout le son.
fn decode_intro(data: &std::path::Path, what: &str, out: &std::path::Path) -> Result<(), String> {
    use fnv_bink::{AudioDecoder, VideoDecoder};
    use formats::bink as fnv_bink;

    let map = movie::map_video(data, movie::INTRO)?;
    let header = fnv_bink::parse_header(&map)?;
    println!(
        "[Bink] {}x{}, {} images à {:.2} im/s ({:.0} s), {} piste(s) audio {:?}",
        header.width,
        header.height,
        header.frames.len(),
        1.0 / header.frame_duration(),
        header.duration(),
        header.audio.len(),
        header.audio
    );
    let started = std::time::Instant::now();

    if what == "son" {
        let track = header.audio.first().ok_or("pas de piste audio")?;
        let mut decoder = AudioDecoder::new(track)?;
        let mut samples = Vec::new();
        for i in 0..header.frames.len() {
            let packet = fnv_bink::packet(&map, &header, i).ok_or("image illisible")?;
            decoder.decode(packet.audio[0], &mut samples).map_err(|e| format!("image {i} : {e}"))?;
        }
        let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        std::fs::write(out, bytes).map_err(|e| e.to_string())?;
        println!(
            "[Bink] {} échantillons ({:.1} s) décodés en {:.2?} -> {}",
            samples.len(),
            samples.len() as f64 / decoder.channels() as f64 / decoder.rate() as f64,
            started.elapsed(),
            out.display()
        );
        return Ok(());
    }

    let target: usize = what.parse().map_err(|_| format!("« {what} » n'est ni un numéro d'image ni « son »"))?;
    let mut decoder = VideoDecoder::new(&header);
    let full_range = decoder.full_range();
    let mut rgba = Vec::new();
    for i in 0..=target.min(header.frames.len() - 1) {
        let packet = fnv_bink::packet(&map, &header, i).ok_or("image illisible")?;
        let frame = decoder.decode(packet.video).map_err(|e| format!("image {i} : {e}"))?;
        if i == target {
            frame.to_rgba(full_range, &mut rgba);
        }
    }
    let elapsed = started.elapsed();
    image::save_buffer(out, &rgba, header.width, header.height, image::ColorType::Rgba8)
        .map_err(|e| e.to_string())?;
    println!(
        "[Bink] {} image(s) décodée(s) en {:.2?} ({:.0} im/s) -> {}",
        target + 1,
        elapsed,
        (target + 1) as f64 / elapsed.as_secs_f64(),
        out.display()
    );
    Ok(())
}

fn main() {
    let opts = match parse_args() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("[Main] {e}\n\n{HELP}");
            std::process::exit(2);
        }
    };

    // `find` et `blocks` n'ont besoin ni de fenêtre ni de GPU : on les traite avant tout le reste.
    match &opts.command {
        Command::Plugins(destination) => {
            if let Err(err) = plugins::audit(&opts.data_path, destination) {
                eprintln!("[Plugins] {err}");
                std::process::exit(1);
            }
            return;
        }
        Command::Bink(what, out) => {
            if let Err(e) = decode_intro(&opts.data_path, what, out) {
                eprintln!("[Bink] {e}");
                std::process::exit(1);
            }
            return;
        }
        Command::Find(needle) => {
            let Some(vfs) = mount_or_exit(&opts) else { return };
            let hits = vfs.find(needle);
            println!("[Find] {} résultat(s) pour '{needle}' :", hits.len());
            for path in hits.iter().take(200) {
                println!("  {path}");
            }
            if hits.len() > 200 {
                println!("  ... et {} de plus", hits.len() - 200);
            }
            return;
        }
        Command::Blocks(needle) => {
            let Some(vfs) = mount_or_exit(&opts) else { return };
            survey_blocks(&vfs, needle);
            return;
        }
        Command::Extract(needle, destination) => {
            let Some(vfs) = mount_or_exit(&opts) else { return };
            extract_files(&vfs, needle, destination);
            return;
        }
        Command::Sounds(needle, tour) => {
            let Some(vfs) = mount_or_exit(&opts) else { return };
            survey_sounds(Arc::new(vfs), &opts.data_path.join(&opts.esm), needle, tour.as_deref());
            return;
        }
        Command::Bones(path) => {
            let Some(vfs) = mount_or_exit(&opts) else { return };
            survey_bones(&vfs, path);
            return;
        }
        _ => {}
    }

    let event_loop = EventLoop::new().expect("création de la boucle d'événements impossible");
    event_loop.set_control_flow(ControlFlow::Poll);

    let mut app = App::new(opts);
    event_loop.run_app(&mut app).expect("erreur dans la boucle d'événements");
}

#[cfg(test)]
mod opening_tests {
    use super::*;

    #[test]
    fn changing_places_leaves_the_seat_only_on_success() {
        let mut app = App::new(Options::default());
        let player = app.scene.machine.player_form();
        app.sit_on(42, [1., 2., 3.]);
        app.enter_command(Some("lieu_absent"));
        assert_eq!(app.scene.machine.furniture_of(player), 42);
        app.player.vertical_speed = -12.;
        app.relocate([4., 5., 6.]);
        assert_eq!(app.scene.machine.furniture_of(player), 0);
        assert!(app.seated.is_none());
        assert_eq!(app.player.vertical_speed, 0.);
        assert_eq!(app.last_feet, [4., 5., 6.]);
    }

    #[test]
    fn a_script_can_stop_the_station_and_restore_its_signal() {
        let mut app = App::new(Options::default());
        let mut data = esm::EsmContents::default();
        data.stations.push(esm::radio::Station::default());
        data.stations[0].form = 42;
        data.stations[0].name = "Phare".into();
        data.forms_by_name.insert("phareref".into(), 42);
        data.infos.insert(9, esm::Info {
            begin: "PhareREF.Disable".into(), end: "PhareREF.Enable".into(), ..Default::default()
        });
        app.scene.machine = game::script::Machine::load(&data);
        app.scene.contents = Arc::new(data);
        let (audio, _rx) = Audio::test_output();
        app.audio = audio;
        app.menu.radio.tune(&mut app.audio, Some(42));
        app.scan_stations();
        assert_eq!(app.menu.radio.tuned, Some(42));
        app.scene.machine.run_info(9, false, 0);
        app.apply_script_effects();
        app.scan_stations();
        assert!(app.menu.stations.is_empty() && app.menu.radio.tuned.is_none());
        assert!(app.notice.as_ref().unwrap().0.contains("Phare"));
        app.scene.machine.run_info(9, true, 0);
        app.apply_script_effects();
        app.scan_stations();
        assert_eq!(app.menu.stations, [42]);
        assert!(app.menu.radio.tuned.is_none(), "ne pas rallumer le poste à la place du joueur");
    }

    #[test]
    fn script_advice_waits_for_the_player_and_leaves_combat_logs_in_the_console() {
        use game::script::Effect;
        let mut app = App::new(Options::default());
        app.world_loaded = true;
        app.menu.go_to(Screen::Playing);
        app.name_entry = Some(String::new());
        app.apply_effects(vec![Effect::Message("[Combat] test".into()), Effect::Message("Lire &sKBE;".into())]);
        app.frame(5.0);
        assert_eq!(app.hud_state().message, None);
        app.name_entry = None;
        app.notice = Some(("Ramassé".into(), Instant::now()));
        app.frame(5.0);
        assert_eq!(app.hud_state().message.unwrap().text, "Ramassé");
        app.notice = None;
        assert_eq!(app.hud_state().message.unwrap().text, "Lire [E]");
        app.frame(4.0);
        assert_eq!(app.hud_state().message, None);
    }

    #[test]
    fn movie_exit_requests_a_new_game_and_consumes_the_skip_key() {
        let mut app = App::new(Options::default());
        app.menu.go_to(Screen::Cinematic);
        app.pressed.insert(KeyCode::Space);
        app.end_movie();
        assert_eq!(app.menu.screen, Screen::Loading);
        assert!(app.new_game && app.load_pending && app.pressed.is_empty());
    }

    #[test]
    fn packages_are_reconsidered_once_after_entering_a_place() {
        let mut app = App::new(Options::default());
        assert!(!app.go_to(42));
        assert!(!app.scene.refresh_packages);

        app.scene.here = 42;
        assert!(app.go_to(0));
        assert!(app.scene.refresh_packages);
        // Une étape dans la première image a déjà fait réagir les habitants.
        app.apply_effects(vec![script::Effect::StageReached { quest: 1, stage: 2 }]);
        assert!(!app.scene.refresh_packages);
        assert!(app.go_to(0));
        assert!(!app.scene.refresh_packages);
    }

    #[test]
    fn direct_play_does_not_start_the_story() {
        let play = App::new(Options { skip_menu: true, ..Options::default() });
        assert!(!play.new_game);
        let skip = App::new(Options { skip_intro: true, ..Options::default() });
        assert!(skip.new_game);
    }

    #[test]
    #[ignore = "nécessite les données Steam de Fallout New Vegas"]
    fn installed_intro_and_wake() {
        let mut app = App::new(Options { data_path: vfs::installed_data(), ..Options::default() });
        app.movie = Some(Movie::open(&app.opts.data_path, movie::INTRO).unwrap());
        app.end_movie();
        assert!(app.movie.is_none() && app.load_pending);
        let contents = esm::load(&app.opts.data_path.join(&app.opts.esm)).unwrap();
        let staging = Staging::find(&contents).expect("la maison de Doc et ses marqueurs");
        assert!(contents.quests.contains_key(&staging.quest));
    }
}
