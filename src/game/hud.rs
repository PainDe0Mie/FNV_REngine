//! Le HUD d'origine, celui de `menus\main\hud_main_menu.xml`.
//!
//! Le fichier ne décrit presque rien par lui-même : il déclare des cadres vides (`HitPoints`,
//! `ActionPoints`, `ReticleCenter`, `Info`, `Messages`...) et, dans `hudtemplates.xml`, les
//! modèles de ce qu'on y met — les crochets lumineux, la jauge à graduations, la fenêtre de la
//! boussole, le réticule. C'est le code du jeu qui place les cadres et y crée les modèles ; ce
//! module fait ce travail-là, et laisse tout le dessin au XML.
//!
//! Les positions des cadres sont donc la seule chose écrite ici. Elles suivent les images
//! elles-mêmes : le crochet gauche (`glow_hud_left_seperatorglow.dds`, 512 x 256) trace sa ligne
//! horizontale à 68 pixels de son bord haut, et le modèle de la boussole se pose à `y = 65` —
//! la jauge des points de vie va donc au-dessus de la ligne, la boussole en dessous, exactement
//! comme dans le jeu.

mod combat;
mod compass;
use combat::{Panels, WeaponPanel};
pub use combat::{Enemy, Events, Experience, Hit};
use super::tile::draw::{HUD_ALT, HUD_MAIN};
use compass::Compass;
pub use compass::Landmarks;

use crate::formats::esm::EsmContents;

use super::talk::{DialogView, MessageView};
use super::tile::{TileId, Tiles};

mod reminder;
mod survival;
pub use reminder::Reminders;
use reminder::{Panel, Reminder};

/// Ce que l'invite d'activation affiche sous le réticule.
#[derive(Debug, Clone, PartialEq)]
pub struct Prompt {
    /// Le verbe : « Prendre », « Ouvrir ».
    pub verb: String,
    pub name: String,
    pub count: i32,
    /// Poids et valeur, pour un objet qu'on peut emporter.
    pub stats: Option<(f32, i32)>,
    /// S'en servir serait un crime : l'invite est rouge.
    pub crime: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum Mood {
    Happy,
    #[default]
    Neutral,
    Sad,
    Pain,
    /// Le karma monte ou baisse, de peu ou de beaucoup : les images de `sKarma…Image`.
    KarmaUp,
    KarmaHigh,
    KarmaDown,
    KarmaLow,
}

impl Mood {
    fn image(self) -> &'static str {
        match self {
            Self::Happy => r"Interface\Icons\Mood\glow_messages_happy.dds",
            Self::Neutral => r"Interface\Icons\Mood\glow_messages_neutral.dds",
            Self::Sad => r"Interface\Icons\Mood\glow_messages_sad.dds",
            Self::Pain => r"Interface\Icons\Mood\glow_messages_pain.dds",
            Self::KarmaUp => r"Interface\Icons\PipboyImages_small\Karma icons\glow_karma_good.dds",
            Self::KarmaHigh => r"Interface\Icons\PipboyImages_small\Karma icons\glow_karma_saintly.dds",
            Self::KarmaDown => r"Interface\Icons\PipboyImages_small\Karma icons\glow_karma_bad.dds",
            Self::KarmaLow => r"Interface\Icons\PipboyImages_small\Karma icons\glow_karma_evil.dds",
        }
    }
}

/// Un message en haut à gauche : quête mise à jour, objet ramassé.
#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub text: String,
    /// Le fondu, de 0 à 1.
    pub alpha: f32,
}

/// Les conseils d'un script attendent leur tour derrière les messages immédiats.
/// Le compteur ne tourne que pendant les images où le conseil peut se lire.
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct Notices(
    std::collections::VecDeque<(String, f32)>,
    /// L'image de ceux qui n'ont pas le visage neutre. Une sauvegarde s'en passe.
    #[serde(skip)] std::collections::HashMap<String, Mood>,
);

impl Notices {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Une sauvegarde modifiée ne doit pas pouvoir bloquer la file.
    pub fn restored(mut self) -> Self {
        self.0.retain(|(line, left)| !line.trim().is_empty() && *left > 0.0 && *left <= 14.0);
        self.0.truncate(8);
        self
    }

    pub fn push_with(&mut self, text: String, mood: Mood) {
        self.1.insert(text.clone(), mood);
        self.push(text);
    }

    pub fn mood(&self) -> Mood {
        self.0.front().and_then(|(text, _)| self.1.get(text)).copied().unwrap_or_default()
    }

    pub fn push(&mut self, text: String) {
        if text.trim().is_empty() || self.0.iter().any(|(line, _)| *line == text) {
            return;
        }
        // Un script peut écrire à chaque image. Garder le conseil en cours et
        // les sept plus récents, le journal de la console garde le reste.
        if self.0.len() == 8 {
            self.0.remove(1);
        }
        let seconds = (text.chars().count() as f32 / 18.0 + 1.0).clamp(4.0, 14.0);
        self.0.push_back((text, seconds));
    }

    pub fn advance(&mut self, dt: f32) {
        if let Some((_, left)) = self.0.front_mut() {
            *left -= dt;
            if *left <= 0.0
                && let Some((text, _)) = self.0.pop_front()
            {
                self.1.remove(&text);
            }
        }
    }

    pub fn current(&self) -> Option<Message> {
        let (text, left) = self.0.front()?;
        Some(Message { text: text.clone(), alpha: left.min(1.0) })
    }
}

/// L'état du jeu que le HUD montre.
#[derive(Debug, Clone, Default)]
pub struct HudState {
    pub landmarks: Landmarks,
    pub prompt: Option<Prompt>,
    /// Valeur courante et maximale.
    pub health: [f32; 2],
    pub action_points: [f32; 2],
    /// Cap du regard, en degrés dans le sens des aiguilles d'une montre depuis le nord.
    pub heading: f32,
    pub message: Option<Message>,
    pub reminder: Option<Reminder>,
    /// La phrase d'un `SayTo`, en sous-titre.
    pub subtitle: Option<String>,
    /// Le menu de dialogue, quand une conversation est ouverte.
    pub dialog: Option<DialogView>,
    /// Une boîte à boutons ouverte par un script.
    pub message_box: Option<MessageView>,
    /// Le nom en cours de saisie, quand le jeu le demande.
    pub name_entry: Option<String>,
    /// Une machine occupe l'écran — le testeur de VIGUEUR. Le jeu retire alors tout le HUD :
    /// c'est elle, le menu.
    pub machine: bool,
    /// Une scène se joue : ni jauges, ni boussole, ni rappel. Voir `PlayerState::staged`.
    pub staged: bool,
    /// L'écran des compétences marquées ou celui des traits, quand la quête l'ouvre.
    pub choice: Option<(super::chargen::Chooser, super::chargen::ChoiceView)>,
    /// Le Reflectron, quand la quête l'ouvre.
    pub reflectron: Option<super::reflectron::ReflectronView>,
    /// Les munitions de l'arme en main, « chargeur/réserve ».
    pub ammo: Option<String>,
    /// Fraction restante, ou rien si l'arme est rangée.
    pub weapon_condition: Option<f32>,
    pub mood: Mood,
    pub hide_reticle: bool,
    pub enemy: Option<Enemy>,
    pub hits: Vec<Hit>,
    pub location: Option<Message>,
    pub xp: Option<Experience>,
    /// Accroupi : « [CACHÉ] », « [DÉTECTÉ] »…
    pub stealth: Option<String>,
    /// Le souffle qui reste sous l'eau, de 0 à 1.
    pub air: Option<f32>,
    /// Le compteur de radiations.
    pub geiger: super::script::Geiger,
    /// Les maux du mode Hardcore ; voir `Machine::hardships`.
    pub hardships: [bool; 5],
    /// La lunette devant l'œil.
    pub scope: Option<std::sync::Arc<crate::sights::Scope>>,
}

/// Une jauge : son libellé et sa rangée de graduations.
struct Gauge {
    rect: TileId,
    meter: Option<TileId>,
    right: bool,
}

pub struct Hud {
    pub root: TileId,
    health: Option<Gauge>,
    action_points: Option<Gauge>,
    /// Le compteur de munitions, sous la ligne du crochet des points d'action.
    ammo: Option<TileId>,
    compass: Option<Compass>,
    pub(super) reticle_rect: Option<TileId>,
    weapon: Option<WeaponPanel>,
    panels: Panels,
    reticle: Option<TileId>,
    info: Option<Info>,
    messages: Option<Messages>,
    radiation: Option<survival::Meter>,
    hardships: Option<survival::Hardships>,
    reminder: Option<Panel>,
    subtitles: Option<(TileId, Option<TileId>)>,
    /// Le cadre de la discrétion et son texte.
    sneak: Option<(TileId, TileId)>,
}

struct Info {
    rect: TileId,
    name: Option<TileId>,
    separator: Option<TileId>,
    weight: Option<TileId>,
    value: Option<TileId>,
    button: Option<TileId>,
    key: String,
    weight_label: String,
    value_label: String,
}

struct Messages {
    rect: TileId,
    bracket: Option<TileId>,
    icon: Option<TileId>,
    text: Option<TileId>,
}

/// Largeur des cadres de jauge, déclarée par `hud_main_menu.xml`.
const HIT_POINTS_WIDTH: f32 = 369.0;
const ACTION_POINTS_WIDTH: f32 = 386.0;
/// Hauteur du compteur de munitions dans le cadre des points d'action : sous la ligne du
/// crochet, qu'il trace à 68 pixels de son bord haut, là où la boussole se pose de l'autre côté.
const AMMO_Y: f32 = 76.0;
/// Hauteur commune des deux cadres du bas.
const GAUGE_HEIGHT: f32 = 127.0;
/// La place du réticule dans le cadre `ReticleCenter` (`template_reticle_center`).
const RETICLE_IMAGE: [f32; 4] = [2.0, 9.0, 64.0, 64.0];
const INFO_WIDTH: f32 = 320.0;
/// Largeur du cadre des sous-titres, déclarée par `hud_main_menu.xml`.
const SUBTITLE_WIDTH: f32 = 800.0;
// Mesures des captures 1280 × 800 ramenées à 960 unités.
// La ligne des crochets est à y=869, l'invite commence à y=784.
const LABEL_Y: f32 = 4.0;
const METER_Y: f32 = 44.0;
const METER_WIDTH: f32 = 296.0;
/// Les graduations font 8 pixels : une jauge n'en montre que des entières.
const TICK_WIDTH: f32 = 8.0;

/// La largeur du cadre de la discrétion, dans le fichier du jeu.
const SNEAK_WIDTH: f32 = 356.0;

/// Les blocs du HUD que le moteur laisse cachés : voir [`Hud::build`].
const HIDDEN: [&str; 9] = [
    "BreathMeter",
    "Hokeys",
    "Explosive_positioning_rect",
    "crippled_limb_indicator",
    "DDTIcon",
    "DDTIconAP",
    "DDTIconEnemy",
    "DDTIconEnemyAP",
    "AmmoTypeLabel",
];

impl Hud {
    /// Charge l'écran et crée, à partir de ses modèles, tout ce que le code du jeu y crée.
    pub fn build(tiles: &mut Tiles, esm: &EsmContents) -> Option<Hud> {
        let root = tiles.load_menu("hud_main_menu.xml")?;
        Some(Self::on_menu(tiles, esm, root, true))
    }

    /// Les deux écrans incluent HUDTemplates.xml. Le V.A.T.S. reprend les
    /// jauges et la cible, sans la boussole ni les munitions du jeu libre.
    pub(super) fn on_menu(tiles: &mut Tiles, esm: &EsmContents, root: TileId, full: bool) -> Self {
        // Les cadres que le code place sur l'écran. Le fichier ne leur donne que leur taille :
        // sans `locus`, ce qu'on y crée se positionnerait depuis le coin du menu, et tout le HUD
        // s'empilerait en haut à gauche.
        for name in ["HitPoints", "ActionPoints", "ReticleCenter", "Info", "Messages"] {
            if let Some(rect) = tiles.find(root, name) {
                tiles.set(rect, "locus", true);
            }
        }
        // Les systèmes que le moteur ne simule pas encore.
        for name in HIDDEN {
            if let Some(tile) = tiles.find(root, name) {
                tiles.set(tile, "visible", false);
            }
        }

        let health = tiles.find(root, "HitPoints").map(|rect| {
            Self::gauge(tiles, rect, "template_left_bracket", esm.text("sStatsHP", "PV"), false)
        });
        let action_points = tiles.find(root, "ActionPoints").map(|rect| {
            Self::gauge(tiles, rect, "template_right_bracket", esm.text("sStatsAP", "PA"), true)
        });

        // Les munitions sous la ligne du crochet des points d'action, en miroir de la boussole
        // sous celle des points de vie : un texte du jeu, aligné à droite sur le libellé « PA ».
        let ammo = action_points.as_ref().filter(|_| full).and_then(|g| tiles.instantiate(g.rect, "template_justify_right_text"));
        if let Some(ammo) = ammo {
            tiles.set(ammo, "x", ACTION_POINTS_WIDTH - 34.0);
            tiles.set(ammo, "y", AMMO_Y);
            tiles.set(ammo, "alpha", 255.0);
        }

        let weapon = action_points.as_ref().filter(|_| full).and_then(|g| WeaponPanel::build(tiles, root, g.rect, esm));
        let panels = Panels::build(tiles, root, esm);

        // La boussole se loge sous la ligne du crochet des points de vie. La bande fait le tour
        // complet de l'horizon : elle doit boucler, d'où la répétition.
        let compass = health.as_ref().filter(|_| full).and_then(|g| Compass::build(tiles, g.rect));

        let reticle_rect = tiles.find(root, "ReticleCenter");
        let reticle = reticle_rect.and_then(|r| tiles.instantiate(r, "template_reticle_center"));

        let info = tiles.find(root, "Info").map(|rect| {
            let text = |tiles: &mut Tiles, template: &str| {
                let id = tiles.instantiate(rect, template)?;
                tiles.set(id, "alpha", 255.0);
                Some(id)
            };
            let name = text(tiles, "template_justify_center_text");
            let separator = tiles.instantiate(rect, "template_info_seperator");
            let weight = text(tiles, "template_justify_right_text");
            let value = text(tiles, "template_justify_left_text");
            // Le bouton PC reste un texte de la police 7. Le hotrect de
            // text_box ajoute une seconde lueur et un décalage de menu.
            let button = text(tiles, "template_justify_center_text");
            Info {
                rect,
                name,
                separator,
                weight,
                value,
                button,
                key: esm.text("sPCMenuHintE", "E)").to_owned(),
                weight_label: esm.text("sInventoryWeight", "PDS").to_string(),
                value_label: esm.text("sInventoryValue", "VAL").to_string(),
            }
        });

        let messages = tiles.find(root, "Messages").map(|rect| {
            let bracket = tiles.instantiate(rect, "template_message_bracket");
            let icon = tiles.instantiate(rect, "template_message_icon");
            if let Some(b) = bracket {
                tiles.set(b, "x", -14.);
                tiles.set(b, "y", -1.);
                tiles.set(b, "height", 174.);
                tiles.set(b, "width", 448.);
            }
            if let Some(i) = icon {
                tiles.set(i, "x", -1.);
                tiles.set(i, "y", 6.);
                tiles.set(i, "width", 134.);
                tiles.set(i, "height", 136.);
            }
            let text = tiles.instantiate(rect, "template_justify_left_text");
            if let Some(text) = text {
                tiles.set(text, "x", 116.);
                tiles.set(text, "y", 17.);
                tiles.set(text, "wrapwidth", 292.);
                tiles.set(text, "wraplines", 5.);
            }
            Messages { rect, bracket, icon, text }
        });

        // Les sous-titres : un cadre de 800 sur 110 que le fichier laisse vide, où le code pose un
        // texte centré. Le jeu les place au-dessus des jauges, au milieu.
        let subtitles = tiles.find(root, "Subtitles").map(|rect| {
            tiles.set(rect, "locus", true);
            let text = tiles.instantiate(rect, "template_justify_center_text");
            if let Some(text) = text {
                tiles.set(text, "x", SUBTITLE_WIDTH * 0.5);
                tiles.set(text, "wrapwidth", SUBTITLE_WIDTH - 40.0);
                tiles.set(text, "alpha", 255.0);
            }
            (rect, text)
        });

        // La discrétion : un cadre de 356 sur 34 que le fichier laisse vide, en haut au milieu.
        let sneak = tiles.find(root, "SneakMeter").and_then(|rect| {
            tiles.set(rect, "locus", true);
            let text = tiles.instantiate(rect, "template_justify_center_text")?;
            tiles.set(text, "x", SNEAK_WIDTH * 0.5);
            tiles.set(text, "alpha", 255.0);
            Some((rect, text))
        });

        let reminder = Panel::build(tiles, root);
        let radiation = survival::Meter::build(tiles, root, esm);
        let hardships = survival::Hardships::build(tiles, root);
        Self {
            root, panels, weapon, health, action_points, ammo, compass, reticle_rect, reticle, info, messages, radiation, hardships,
            reminder, subtitles, sneak,
        }
    }

    fn gauge(tiles: &mut Tiles, rect: TileId, bracket: &str, label: &str, right: bool) -> Gauge {
        tiles.instantiate(rect, bracket);
        let width = if right { ACTION_POINTS_WIDTH } else { HIT_POINTS_WIDTH };
        // Libellé sur la ligne au-dessus des graduations.
        let template = if right { "template_justify_right_text" } else { "template_justify_left_text" };
        if let Some(text) = tiles.instantiate(rect, template) {
            tiles.set(text, "string", label);
            tiles.set(text, "visible", true);
            tiles.set(text, "alpha", 255.0);
            tiles.set(text, "x", if right { width - 34.0 } else { 23.0 });
            tiles.set(text, "y", LABEL_Y);
        }
        let meter = tiles.instantiate(rect, "template_meter");
        if let Some(meter) = meter {
            tiles.set(meter, "y", METER_Y);
        }
        Gauge { rect, meter, right }
    }

    /// Recopie l'état du jeu dans les tuiles, et place les cadres sur l'écran.
    pub fn update(&self, tiles: &mut Tiles, state: &HudState) {
        // Le menu naît caché (`<visible>&false;</visible>`) : c'est le code qui le montre, quand
        // le jeu reprend la main.
        tiles.set(self.root, "visible", true);
        let screen = tiles.screen();
        // La marge du jeu : deux fois la zone de sécurité, comme `_x_buffer` dans les menus.
        let margin = [screen.crop[0] * 2.0 + 10., screen.crop[1] * 2.0 + 1.];
        let bottom = screen.height - margin[1] - GAUGE_HEIGHT;

        if let Some(gauge) = &self.health {
            tiles.set(gauge.rect, "x", margin[0]);
            tiles.set(gauge.rect, "y", bottom);
            tiles.set(gauge.rect, "visible", !state.staged);
            Self::fill(tiles, gauge, state.health);
        }
        if let Some(gauge) = &self.action_points {
            let x = screen.width - margin[0] - ACTION_POINTS_WIDTH + 4.;
            tiles.set(gauge.rect, "visible", !state.staged);
            tiles.set(gauge.rect, "x", x);
            tiles.set(gauge.rect, "y", bottom);
            Self::fill(tiles, gauge, state.action_points);
            if let Some(panel) = &self.weapon {
                panel.update(tiles, state.weapon_condition, x, bottom);
            }
            if let Some(codes) = &self.hardships {
                codes.update(tiles, state, x, bottom);
            }
        }
        self.panels.update(tiles, state, margin, bottom);
        if let Some(meter) = &self.radiation {
            meter.update(tiles, state, margin);
        }

        if let Some(ammo) = self.ammo {
            tiles.set(ammo, "visible", state.ammo.is_some());
            tiles.set(ammo, "string", state.ammo.clone().unwrap_or_default());
        }

        if let Some(compass) = &self.compass {
            compass.update(tiles, state.heading, &state.landmarks);
        }

        if let Some(rect) = self.reticle_rect {
            let image_centre = [RETICLE_IMAGE[0] + RETICLE_IMAGE[2] * 0.5, RETICLE_IMAGE[1] + RETICLE_IMAGE[3] * 0.5];
            tiles.set(rect, "x", screen.width * 0.5 - image_centre[0]);
            tiles.set(rect, "y", screen.height * 0.5 - image_centre[1] + 1.);
        }
        if let Some(reticle) = self.reticle {
            // Le réticule se remplit quand il désigne quelque chose : ses deux images sont
            // rangées par le modèle dans `user0` et `user1`.
            let hostile = state.enemy.as_ref().is_some_and(|e| e.aimed);
            let crime = state.prompt.as_ref().is_some_and(|p| p.crime);
            tiles.set(reticle, "systemcolor", if hostile || crime { HUD_ALT } else { HUD_MAIN });
            let which = if state.prompt.is_some() && !hostile { "user1" } else { "user0" };
            let file = tiles.get(reticle, which);
            tiles.set(reticle, "filename", file);
        }

        if let Some(info) = &self.info {
            let hostile = state.enemy.as_ref().is_some_and(|e| e.aimed);
            let crime = state.prompt.as_ref().is_some_and(|p| p.crime);
            tiles.set(info.rect, "systemcolor", if hostile || crime { HUD_ALT } else { HUD_MAIN });
            self.update_info(tiles, info, state.prompt.as_ref(), screen.width, bottom);
        }
        if let Some(messages) = &self.messages {
            Self::update_messages(tiles, messages, state.message.as_ref(), margin, state.mood);
        }
        if let Some(panel) = &self.reminder {
            let lines = self.messages.as_ref().and_then(|m| m.text)
                .filter(|_| state.message.is_some()).map_or(0., |t| tiles.num(t, "height"));
            panel.update(tiles, state.reminder.as_ref(), [margin[0], margin[1] + (lines - 164.).max(0.)]);
        }
        if let Some((rect, text)) = self.sneak {
            tiles.set(rect, "x", (screen.width - SNEAK_WIDTH) * 0.5);
            tiles.set(rect, "y", margin[1] + 6.);
            for tile in [rect, text] {
                tiles.set(tile, "visible", state.stealth.is_some());
            }
            tiles.set(text, "string", state.stealth.as_deref().unwrap_or_default());
        }
        if let Some((rect, text)) = self.subtitles {
            tiles.set(rect, "x", (screen.width - SUBTITLE_WIDTH) * 0.5);
            tiles.set(rect, "visible", state.subtitle.is_some());
            if let Some(text) = text {
                tiles.set(text, "visible", state.subtitle.is_some());
                tiles.set(text, "string", state.subtitle.as_deref().unwrap_or_default());
                tiles.set(text, "wraplines", 5.);
                let edge = if state.prompt.is_some() {
                    self.info.as_ref().map_or(bottom - 40., |info| tiles.num(info.rect, "y") - 8.)
                } else { bottom - 4. };
                tiles.set(rect, "y", edge - tiles.num(text, "height"));
            }
        }
    }

    fn fill(tiles: &mut Tiles, gauge: &Gauge, [current, maximum]: [f32; 2]) {
        let Some(meter) = gauge.meter else { return };
        let fraction = if maximum > 0.0 { (current / maximum).clamp(0.0, 1.0) } else { 0.0 };
        let width = (fraction * METER_WIDTH / TICK_WIDTH).round() * TICK_WIDTH;
        // À droite, la jauge se vide vers son libellé : son bord droit reste fixe.
        let x = if gauge.right { ACTION_POINTS_WIDTH - 21. - width } else { 21. };
        tiles.set(meter, "x", x);
        tiles.set(meter, "width", width);
        tiles.set(meter, "visible", width > 0.0);
    }

    fn update_info(&self, tiles: &mut Tiles, info: &Info, prompt: Option<&Prompt>, width: f32, bottom: f32) {
        tiles.set(info.rect, "x", (width - INFO_WIDTH) * 0.5);
        tiles.set(info.rect, "visible", prompt.is_some());
        let visible = prompt.is_some();
        for tile in [info.name, info.separator, info.weight, info.value, info.button].into_iter().flatten() {
            tiles.set(tile, "visible", visible);
        }
        let Some(prompt) = prompt else { return };

        let centre = INFO_WIDTH * 0.5;
        let mut y = 40.;
        if let Some(button) = info.button {
            tiles.set(button, "string", format!("{} {}", info.key, prompt.verb));
            tiles.set(button, "x", centre - 20.);
            tiles.set(button, "y", 0.);
            tiles.set(button, "wrapwidth", 480.);
            tiles.set(button, "wraplines", 2.);
            y = tiles.num(button, "height").max(40.);
        }
        if let Some(name) = info.name {
            let label = match prompt.count > 1 {
                true => format!("{} ({})", prompt.name, prompt.count),
                false => prompt.name.clone(),
            };
            tiles.set(name, "wrapwidth", 440.);
            tiles.set(name, "wraplines", 2.);
            tiles.set(name, "string", label);
            tiles.set(name, "x", centre);
            tiles.set(name, "y", y);
            tiles.set(name, "visible", !prompt.name.is_empty());
            if !prompt.name.is_empty() {
                y += tiles.num(name, "height");
            }
        }

        // Le poids et la valeur de part et d'autre de la barre du séparateur.
        let stats = prompt.stats;
        if let Some(separator) = info.separator {
            tiles.set(separator, "visible", stats.is_some());
            tiles.set(separator, "y", y - 9.0);
        }
        if let Some((weight, value)) = stats {
            if let Some(tile) = info.weight {
                tiles.set(tile, "string", format!("{} {}", info.weight_label, format_weight(weight)));
                tiles.set(tile, "x", centre - 14.0);
                tiles.set(tile, "y", y + 10.0);
            }
            if let Some(tile) = info.value {
                tiles.set(tile, "string", format!("{} {}", info.value_label, value));
                tiles.set(tile, "x", centre + 10.0);
                tiles.set(tile, "y", y + 10.0);
            }
            y += 56.0;
        } else {
            for tile in [info.weight, info.value].into_iter().flatten() {
                tiles.set(tile, "visible", false);
            }
        }

        // Remonter le groupe si le nom ou les stats débordent. Sur un
        // écran étroit, le texte doit rester au-dessus des crochets.
        let room = (width - 2. * ACTION_POINTS_WIDTH) * 0.5 - 40.;
        let limit = if room < 230. { bottom - 4. } else { bottom + 63. };
        tiles.set(info.rect, "y", (bottom - 25.).min(limit - y));
    }

    fn update_messages(tiles: &mut Tiles, messages: &Messages, message: Option<&Message>, margin: [f32; 2], mood: Mood) {
        tiles.set(messages.rect, "x", margin[0]);
        tiles.set(messages.rect, "y", margin[1] + 6.);
        if let Some(icon) = messages.icon.filter(|_| message.is_some()) {
            tiles.set(icon, "filename", mood.image());
        }
        let alpha = message.map_or(0.0, |m| m.alpha.clamp(0.0, 1.0) * 255.0);
        for tile in [messages.bracket, messages.icon, messages.text].into_iter().flatten() {
            tiles.set(tile, "alpha", alpha);
            tiles.set(tile, "visible", message.is_some());
        }
        if let (Some(text), Some(message)) = (messages.text, message) {
            tiles.set(text, "string", message.text.as_str());
        }
    }
}

/// Un poids comme le jeu l'affiche en français : une décimale au plus, et une virgule.
fn format_weight(weight: f32) -> String {
    let rounded = (weight * 10.0).round() / 10.0;
    if rounded.fract() == 0.0 {
        format!("{}", rounded as i64)
    } else {
        format!("{rounded:.1}").replace('.', ",")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weapon_readout_distinguishes_fists_blades_and_holstered_guns() {
        use crate::{App, Options, formats::esm::Weapon};
        let mut app = App::new(Options::default());
        let mut data = EsmContents::default();
        data.weapons.insert(1, Weapon { anim_type: 1, ..Default::default() });
        data.weapons.insert(2, Weapon { anim_type: 4, ammo: 3, ..Default::default() });
        app.scene.contents = std::sync::Arc::new(data);
        let read = |app: &App| {
            let hud = app.hud_state();
            (hud.weapon_condition, hud.ammo)
        };
        assert_eq!(read(&app), (None, None));
        app.scene.machine.equip_weapon(1);
        assert_eq!(read(&app), (Some(1.), None));
        app.scene.machine.equip_weapon(2);
        assert_eq!(read(&app), (Some(1.), Some("0/0".into())));
        app.scene.machine.set_weapon_out(false);
        assert_eq!(read(&app), (None, None));
    }

    #[test]
    #[ignore = "nécessite les polices et modèles XML installés"]
    fn installed_gauges_and_transient_panels() {
        use crate::{game::tile::{Library, ScreenInfo}, render::ui, vfs};
        let vfs = std::sync::Arc::new(vfs::VirtualFileSystem::mount(vfs::installed_data()).unwrap());
        let settings = crate::render::world::game_settings(&vfs);
        for hp in ["PV", "HP"] {
            let mut esm = EsmContents::default();
            esm.texts.insert("sstatshp".into(), hp.into());
            esm.texts.insert("sstatsap".into(), "PA".into());
            let mut t = Tiles::new(Library::load(vfs.clone(), &settings, esm.texts.clone()));
            let hud = Hud::build(&mut t, &esm).unwrap();
            let gain = Experience { before: 150, after: 180, start: 100, next: 200, level: 2, age: 1. };
            let state = HudState {
                health: [100., 100.], action_points: [50., 100.],
                xp: Some(gain), weapon_condition: Some(0.5), ammo: Some("1/41".into()),
                geiger: super::super::script::Geiger { level: 500., rate: 0.4, alpha: 1., fading: false },
                hardships: [true, false, true, false, false],
                prompt: Some(Prompt { name: "Porte".into(), verb: "Fermer".into(), count: 1, stats: None, crime: false }),
                enemy: Some(Enemy { name: "Poudrier".into(), aimed: true, health: 0.25, alpha: 1. }),
                ..Default::default()
            };
            for (w, h) in [(1024, 768), (1280, 800), (1920, 1080), (3440, 1440)] {
                let [width, height] = ui::canvas_size(w, h);
                t.set_screen(ScreenInfo { width, height, crop: [15., 15.] });
                hud.update(&mut t, &state);
                for (gauge, label, name) in [
                    (hud.health.as_ref().unwrap(), hp, "justify_left_text"),
                    (hud.action_points.as_ref().unwrap(), "PA", "justify_right_text"),
                ] {
                    let text = t.find(gauge.rect, name).unwrap();
                    let meter = gauge.meter.unwrap();
                    assert_eq!(t.get(text, "string").text(), label);
                    assert!(t.num(text, "height") > 0.);
                    assert!(t.num(text, "y") + t.num(text, "height") <= t.num(meter, "y"), "{label}");
                    assert_eq!(t.num(meter, "width") % TICK_WIDTH, 0.);
                }
                let tile = |name| t.find(hud.root, name).unwrap();
                assert_eq!(t.num(tile("XPPointer"), "x"), 227.);
                assert_eq!(t.get(tile("XPAmount"), "string").text(), "+30");
                assert_eq!(t.get(tile("radiation_text_value"), "string").text(), "+1");
                assert_eq!(t.get(tile("radiation_text"), "string").text(), "RAD");
                assert!(t.get(tile("Dehydration"), "visible").truthy() && !t.get(tile("Hunger"), "visible").truthy());
                let codes = tile("HardcoreMode");
                assert!(t.get(codes, "locus").truthy() && t.num(codes, "x") > width / 2., "du côté des PA");
                let (left, right) = (tile("Dehydration"), tile("Sleep"));
                assert!(t.num(left, "x") < t.num(right, "x") - t.num(right, "width"), "sans se toucher");
                assert!((t.num(tile("radiation_pointer"), "x") - 199.85).abs() < 0.1, "au milieu de l'échelle");
                let info = hud.info.as_ref().unwrap();
                assert!(t.num(info.button.unwrap(), "y") < t.num(info.name.unwrap(), "y"));
                assert_eq!(t.num(hud.reticle.unwrap(), "systemcolor"), HUD_ALT);
                hud.update(&mut t, &HudState::default());
                for name in ["EnemyHealth", "XPMeter", "Region_Location", "CNDArrows", "Info", "RadiationMeter", "HardcoreMode"] {
                    assert!(!t.get(t.find(hud.root, name).unwrap(), "visible").truthy(), "{name}");
                }
            }
        }
    }

    #[test]
    fn weights_use_a_french_comma() {
        assert_eq!(format_weight(1.0), "1");
        assert_eq!(format_weight(1.5), "1,5");
        assert_eq!(format_weight(0.25), "0,3");
    }

    #[test]
    fn notices_keep_the_visible_line_and_fade_one_at_a_time() {
        let mut hints = Notices::default();
        hints.push("   ".into());
        hints.push("Premier".into());
        hints.advance(3.5);
        hints.push("Premier".into());
        for n in 1..=8 {
            hints.push(n.to_string());
        }
        assert_eq!(hints.current().unwrap(), Message { text: "Premier".into(), alpha: 0.5 });
        hints.advance(0.5);
        assert_eq!(hints.current().unwrap().text, "2");
        hints.advance(4.0);
        assert_eq!(hints.current().unwrap().text, "3");
    }

    #[test]
    fn longer_notices_have_time_to_be_read() {
        let mut hints = Notices::default();
        hints.push("é".repeat(90));
        hints.advance(4.0);
        assert_eq!(hints.current().unwrap().alpha, 1.0);
        hints.advance(2.0);
        assert!(hints.current().is_none());
    }

    #[test]
    fn a_stale_notice_cannot_hold_up_the_next_one_on_load() {
        let data = r#"[["bloqué",36000],["fini",0],[" ",2],["suite",0.25]]"#;
        let mut hints = serde_json::from_str::<Notices>(data).unwrap().restored();
        assert_eq!(hints.current().unwrap(), Message { text: "suite".into(), alpha: 0.25 });
        hints.advance(0.25);
        assert!(hints.is_empty());
    }
}
