//! Les écrans du jeu : menu de démarrage, pause, chargement, HUD et Pip-Boy.
//!
//! Ce sont ceux du jeu d'origine, interprétés depuis ses fichiers `menus\*.xml` par
//! [`super::tile`] : `start_menu.xml` pour le menu de démarrage et la pause, `loading_menu.xml`
//! pour le chargement, `hud_main_menu.xml` pour le HUD, et les trois pages du Pip-Boy. Ce module
//! fait la part du code du jeu : il décide **quoi** montrer — les entrées d'un menu, l'affiche
//! d'un chargement, la page du Pip-Boy — et le pose dans les traits que le XML lit.
//!
//! Il ne connaît ni wgpu ni winit, et produit une [`DrawList`]. La navigation (entrées éteintes,
//! sélection qui boucle) se vérifie donc par des tests unitaires, sans GPU ni fichiers du jeu ;
//! sans écrans XML — dans les tests, ou si les archives sont introuvables — rien ne s'affiche,
//! mais tout le reste fonctionne.

mod extras;
pub mod options;
pub use extras::Page;

use crate::formats::esm::EsmContents;
use crate::formats::ini::Ini;
use crate::render::ui::{self, Align, Color, DrawList, FontId, Rect};

use super::character::Character;
use super::hud::{Hud, HudState};
use super::script::gambling::Game;
use super::pipboy::{self, Carried, PipboyScreens};
use super::talk::{DialogScreen, MessageScreen, NameScreen};
use super::tile::draw::HotSpot;
use super::tile::{Placement, ScreenInfo, SystemColors, TileId, Tiles};

/// Les couleurs et marges de l'interface, telles que le jeu les déclare. Les écrans d'origine
/// lisent leurs teintes dans [`SystemColors`] ; la console, qui n'a pas d'équivalent dans le
/// jeu, se sert de celle-ci pour ressembler au reste.
pub struct Palette {
    /// Teinte du Pip-Boy (`iSystemColorPipboy*`), celle de tous les écrans en jeu.
    pub pipboy: Color,
    /// Opacité du voile posé sur la scène derrière un menu (`fMenuBackgroundOpacity`).
    pub background_opacity: f32,
    /// Marges de sécurité (`iSafeZoneX` / `iSafeZoneY`), en unités d'interface : `screen()`
    /// les expose aux écrans sous les noms `cropx` et `cropy`.
    pub safe_zone: [f32; 2],
    wide: [f32; 2],
    opacity: f32,
    crosshair: bool,
    hud_fx: [f32; 3],
}

impl Palette {
    pub fn from_settings(settings: &Ini) -> Self {
        let setting = |section, key, fallback, max| {
            let v = settings.float(section, key, fallback);
            if v.is_finite() { v.clamp(0.0, max) } else { fallback }
        };
        let zone = |key, fallback| setting("Interface", key, fallback, 100.0);
        let safe_zone = [zone("iSafeZoneX", 15.0), zone("iSafeZoneY", 15.0)];
        Self {
            pipboy: SystemColors::from_settings(settings).pipboy,
            safe_zone,
            wide: [zone("iSafeZoneXWide", safe_zone[0]), zone("iSafeZoneYWide", safe_zone[1])],
            opacity: setting("Interface", "fHudOpacity", 1.0, 1.0),
            crosshair: settings.float("GamePlay", "bCrossHair", 1.0) != 0.0,
            hud_fx: [
                setting("InterfaceFX", "fBlurIntensityHUD", 1.2, 4.0),
                setting("InterfaceFX", "fBlurRadiusHUD", 2.0, 6.0),
                setting("InterfaceFX", "fScanlineFrequencyHUD", 0.0, 960.0),
            ],
            background_opacity: settings.float("Interface", "fMenuBackgroundOpacity", 0.76).clamp(0.0, 1.0),
        }
    }
}

impl Default for Palette {
    fn default() -> Self {
        Self::from_settings(&Ini::default())
    }
}

/// L'écran affiché par-dessus le jeu, s'il y en a un.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    /// Menu principal, avant toute partie.
    Main,
    /// Écran de chargement d'une zone.
    Loading,
    /// Le jeu, avec son HUD.
    Playing,
    Pause,
    Pipboy,
    /// Une vidéo du jeu, plein écran : la cinématique d'ouverture.
    Cinematic,
}

impl Screen {
    /// `true` si l'écran attend la souris plutôt que le regard.
    pub fn wants_cursor(self) -> bool {
        !matches!(self, Screen::Playing)
    }

    /// `true` si le temps doit continuer à s'écouler dans le monde.
    pub fn world_runs(self) -> bool {
        matches!(self, Screen::Playing)
    }

    /// La pause laisse voir le monde arrêté. Les autres menus couvrent tout le cadre.
    pub fn world_visible(self) -> bool {
        match self {
            Screen::Playing | Screen::Pause => true,
            Screen::Main | Screen::Loading | Screen::Pipboy | Screen::Cinematic => false,
        }
    }
}

/// Ce qu'une entrée de menu déclenche.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Rien : l'entrée est inerte, ou aucune n'a été activée.
    None,
    /// Charger le monde et entrer en jeu.
    NewGame,
    Continue,
    Load,
    Save,
    Options,
    /// Revenir au jeu.
    Resume,
    Page(Page),
    /// Retourner au menu principal.
    MainMenu,
    Quit,
}

#[derive(Debug, Clone, PartialEq)]
struct Entry {
    label: String,
    action: Action,
    /// Une entrée éteinte reste affichée — elle montre où ira la fonctionnalité — mais ni la
    /// navigation ni la souris ne s'y arrêtent. Le XML l'affiche à demi-transparence.
    enabled: bool,
}

impl Entry {
    fn on(label: impl Into<String>, action: Action) -> Self {
        Self { label: label.into(), action, enabled: true }
    }

    fn off(label: impl Into<String>) -> Self {
        Self { label: label.into(), action: Action::None, enabled: false }
    }
}

/// Les onglets du Pip-Boy : État, Objets, Données.
pub const PIPBOY_TABS: usize = 3;

/// Les écrans XML chargés, et ce que le code y a créé.
pub struct Interface {
    pub tiles: Tiles,
    pub colors: SystemColors,
    start: Option<StartMenu>,
    loading: Option<LoadingMenu>,
    hud: Option<Hud>,
    vats: Option<super::vats::Panel>,
    pipboy: Option<PipboyScreens>,
    dialog: Option<DialogScreen>,
    message: Option<MessageScreen>,
    name: Option<NameScreen>,
    tag_skills: Option<super::chargen::ChoiceScreen>,
    traits: Option<super::chargen::ChoiceScreen>,
    levelup: Option<super::levelup::LevelScreen>,
    reflectron: Option<super::reflectron::ReflectronScreen>,
    terminal: Option<super::terminal::Panel>,
    container: Option<super::container::Panel>,
    barter: Option<super::barter::Panel>,
    bench: Option<super::craft::Panel>,
    mending: Option<super::mend::Panel>,
    wheel: Option<super::wheel::Panel>,
    rest: Option<super::rest::Panel>,
    lockpick: Option<super::lockpick::Panel>,
    /// Le blackjack, les machines à sous, la roulette.
    casino: [Option<super::casino::panel::Panel>; 3],
    hacking: Option<super::hacking::Panel>,
}

impl Interface {
    /// Charge les écrans. Ceux qu'on ne trouve pas sont signalés et simplement absents.
    pub fn new(mut tiles: Tiles, colors: SystemColors, esm: &EsmContents) -> Self {
        let start = StartMenu::build(&mut tiles, esm);
        let loading = LoadingMenu::build(&mut tiles);
        let hud = Hud::build(&mut tiles, esm);
        let vats = super::vats::Panel::build(&mut tiles, esm);
        let pipboy = PipboyScreens::build(&mut tiles);
        let dialog = DialogScreen::build(&mut tiles);
        let message = MessageScreen::build(&mut tiles);
        let name = NameScreen::build(&mut tiles);
        let tag_skills = super::chargen::ChoiceScreen::build(&mut tiles, super::chargen::Chooser::TagSkills);
        let traits = super::chargen::ChoiceScreen::build(&mut tiles, super::chargen::Chooser::Traits);
        let reflectron = super::reflectron::ReflectronScreen::build(&mut tiles);
        let terminal = super::terminal::Panel::build(&mut tiles);
        let container = super::container::Panel::build(&mut tiles);
        let barter = super::barter::Panel::build(&mut tiles);
        let bench = super::craft::Panel::build(&mut tiles);
        let mending = super::mend::Panel::build(&mut tiles);
        let wheel = super::wheel::Panel::build(&mut tiles);
        let rest = super::rest::Panel::build(&mut tiles);
        let lockpick = super::lockpick::Panel::build(&mut tiles);
        let casino = [Game::Blackjack, Game::Slots, Game::Roulette].map(|game| super::casino::panel::Panel::build(&mut tiles, game));
        let levelup = super::levelup::LevelScreen::build(&mut tiles);
        let hacking = super::hacking::Panel::build(&mut tiles);
        println!(
            "[Interface] Écrans d'origine : démarrage {}, chargement {}, HUD {}, Pip-Boy {}, dialogue {}, message {}, nom {}, compétences marquées {}, traits {}, Reflectron {}.",
            yes(start.is_some()),
            yes(loading.is_some()),
            yes(hud.is_some()),
            yes(pipboy.is_some()),
            yes(dialog.is_some()),
            yes(message.is_some()),
            yes(name.is_some()),
            yes(tag_skills.is_some()),
            yes(traits.is_some()),
            yes(reflectron.is_some())
        );
        Self { tiles, colors, start, loading, hud, vats, pipboy, dialog, message, name, tag_skills, traits, levelup, reflectron, terminal, container, barter, bench, mending, wheel, rest, lockpick, casino, hacking }
    }
}

fn yes(b: bool) -> &'static str {
    if b { "oui" } else { "non" }
}

pub struct Menu {
    pub options: options::Options,
    pub has_saves: bool,
    pub screen: Screen,
    pub palette: Palette,
    /// Entrée mise en évidence. Le son du survol ne doit se jouer qu'au moment où elle change,
    /// pas à chaque mouvement de souris.
    selected: usize,
    /// Bouton de validation du nom, distinct des réponses derrière la fenêtre.
    name_ok: Option<Rect>,
    /// Les zones que la souris peut désigner à la dernière image, et l'entrée de chacune.
    hot: Vec<(Rect, usize)>,
    /// Les sujets du dialogue ou les boutons de la boîte de message, sous la souris.
    talk_hot: Vec<(Rect, usize)>,
    pub vats: Option<super::vats::Selection>,
    pub terminal: Option<super::terminal::Reader>,
    /// Le coffre ou le corps qu'on fouille.
    pub exchange: Option<super::container::Exchange>,
    /// L'affaire en cours avec un marchand.
    pub barter: Option<super::barter::Barter>,
    pub bench: Option<super::craft::Bench>,
    pub mending: Option<super::mend::Mending>,
    /// Combien le joueur en jette, quand la question est posée.
    pub dropping: Option<super::container::Dropping>,
    /// La roue des ordres, ouverte sur un compagnon.
    pub wheel: Option<super::wheel::Wheel>,
    /// Attendre ou dormir.
    pub rest: Option<super::rest::Rest>,
    /// La question posée par-dessus la carte, et le lieu où elle mène.
    pub ask: Option<(u32, super::talk::MessageView)>,
    /// Le calendrier de la partie, et les jours écoulés.
    pub moment: ([i32; 3], f32),
    /// Ce que la souris désigne dans le Pip-Boy.
    pipboy_hot: Vec<(Rect, pipboy::Hit)>,
    /// L'encart du crochetage en cours, et le terminal qu'on pirate.
    pub lockpick: Option<super::lockpick::View>,
    pub casino: Option<(Game, super::casino::View)>,
    pub hack: Option<super::hacking::Hack>,
    pub levelup: Option<super::levelup::LevelView>,
    /// Onglet courant du Pip-Boy.
    pipboy_tab: usize,
    /// Sous-onglet choisi dans chaque onglet : on retrouve « Aide » en revenant aux objets.
    pipboy_sub: [usize; PIPBOY_TABS],
    /// Ligne choisie dans la liste du sous-onglet courant.
    pipboy_row: usize,
    /// Longueur de cette liste à la dernière image : de quoi borner la sélection au clavier sans
    /// avoir à reconstruire la liste.
    pipboy_rows: usize,
    /// La page « Général » montre les réputations au lieu du karma.
    reputation: bool,
    /// L'onglet « Divers » montre les défis, et non les notes.
    trials: bool,
    pub chart: Option<pipboy::maps::Chart>,
    pub stations: Vec<u32>,
    pub radio: super::radio::Radio,
    pub tape: pipboy::tape::Player,

    loading_time: f32,
    /// L'écran de chargement tiré au sort : son image et son texte.
    load_screen: Option<(String, String)>,

    interface: Option<Interface>,
    pub can_save: bool,
    focused: bool,
    extras: extras::Extras,
    /// Taille de la vidéo en cours, pour la cadrer sans la déformer.
    pub movie_size: [f32; 2],
}

impl Menu {
    #[cfg(test)]
    fn options_fit(&self) -> bool {
        self.interface.as_ref().is_some_and(|i| {
            i.start.as_ref().and_then(|s| s.panel.as_ref()).is_some_and(|panel| panel.fits(&i.tiles))
        })
    }

    pub fn new(palette: Palette) -> Self {
        let mut menu = Self {
            options: Default::default(),
            has_saves: false,
            screen: Screen::Main,
            movie_size: [1280.0, 720.0],
            palette,
            selected: 0,
            name_ok: None,
            hot: Vec::new(),
            talk_hot: Vec::new(),
            vats: None,
            terminal: None,
            exchange: None,
            barter: None,
            bench: None,
            mending: None,
            dropping: None,
            wheel: None,
            rest: None,
            ask: None,
            moment: ([19, 9, 2281], 9.5 / 24.0),
            pipboy_hot: Vec::new(),
            lockpick: None,
            casino: None,
            hack: None,
            levelup: None,
            pipboy_tab: 0,
            pipboy_sub: [0, 0, pipboy::QUESTS],
            chart: None,
            stations: Vec::new(),
            radio: super::radio::Radio::default(),
            tape: Default::default(),
            pipboy_row: 0,
            pipboy_rows: 0,
            reputation: false,
            trials: false,
            loading_time: 0.,
            load_screen: None,
            interface: None,
            can_save: false,
            focused: false,
            extras: Default::default(),
        };
        menu.go_to(Screen::Main);
        menu
    }

    /// Branche les écrans du jeu. Sans eux, les menus fonctionnent mais ne s'affichent pas.
    pub fn attach(&mut self, interface: Interface) {
        self.options.has_choices = interface.start.as_ref()
            .and_then(|s| s.panel.as_ref())
            .is_some_and(options::Panel::has_choices);
        if let Some(panel) = interface.start.as_ref().and_then(|start| start.panel.as_ref()) {
            self.options.answers = panel.answers();
        }
        self.interface = Some(interface);
    }

    // --- État -------------------------------------------------------------------------------

    pub fn vats_color(&self) -> Color {
        self.interface.as_ref().map_or(self.palette.pipboy, |ui| ui.colors.hud_main)
    }

    pub fn has_vats(&self) -> bool {
        self.interface.as_ref().is_some_and(|ui| ui.vats.is_some())
    }

    pub fn go_to(&mut self, screen: Screen) {
        self.vats = None;
        self.ask = None;
        self.options.close();
        self.open_page(Page::Root);
        self.extras.elapsed = 0.;
        if self.chart.is_some() {
            self.pipboy_row = 0;
        }
        self.chart = None;
        self.loading_time = 0.;
        self.screen = screen;
        // La sélection part de la première entrée active.
        let entries = self.entries(&EsmContents::default());
        self.selected = entries.iter().position(|e| e.enabled).unwrap_or(0);
    }

    /// Aperçu reproductible de la roulette avec un conseil dans la langue installée.
    /// En partie, le tirage normal conserve les couples image/texte du plugin.
    pub fn preview_loading(&mut self, esm: &EsmContents) {
        let tip = esm.load_screens.iter().find(|s| s.editor_id.eq_ignore_ascii_case("UnarmedLoadScreen09"));
        if let Some(tip) = tip.filter(|t| !t.text.trim().is_empty()) {
            self.load_screen = Some((r"interface\loading\loading_magazines01.dds".into(), tip.text.clone()));
        } else {
            self.pick_load_screen(esm);
        }
    }

    /// Tire au sort l'écran de chargement à afficher, parmi ceux que le plugin déclare.
    ///
    /// Sans générateur aléatoire : l'horloge suffit à ne pas revoir la même affiche deux fois de
    /// suite, et ça évite une dépendance pour un tirage par chargement.
    pub fn pick_load_screen(&mut self, esm: &EsmContents) {
        let usable: Vec<&crate::formats::esm::LoadScreen> =
            esm.load_screens.iter().filter(|s| !s.text.is_empty()).collect();
        if usable.is_empty() {
            self.load_screen = None;
            return;
        }
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos() as usize)
            .unwrap_or(0);
        let chosen = usable[nanos % usable.len()];
        self.load_screen = Some((chosen.texture.clone(), chosen.text.clone()));
    }

    // --- Entrées ----------------------------------------------------------------------------

    pub fn has_options(&self) -> bool {
        self.interface.as_ref().and_then(|i| i.start.as_ref()).is_some_and(|s| s.panel.is_some())
    }

    /// Les entrées de l'écran courant, dans l'ordre du jeu.
    fn entries(&self, esm: &EsmContents) -> Vec<Entry> {
        let text = |name: &str, fallback: &str| esm.text(name, fallback).to_string();
        let settings = || {
            let label = text("sSettings", "Options");
            if self.has_options() {
                Entry::on(label, Action::Options)
            } else {
                Entry::off(label)
            }
        };

        let available = |label: String, action| {
            if self.has_saves { Entry::on(label, action) } else { Entry::off(label) }
        };
        let back = || Entry::on(text("sBack", "Retour"), Action::Page(Page::Root));
        match self.extras.page {
            Page::Root => {}
            Page::Leave => return vec![
                Entry::on(text("sMainMenu", "Menu"), Action::MainMenu),
                Entry::on(text("sQuit", "Quitter"), Action::Quit),
                back(),
            ],
            _ => return vec![back()],
        }
        match self.screen {
            Screen::Main => vec![
                available(text("sContinue", "Continuer"), Action::Continue),
                Entry::on(text("sNew", "Nouvelle"), Action::NewGame),
                available(text("sLoad", "Charger"), Action::Load),
                settings(),
                self.extras.entry(text("sCrew", "Crédits"), Page::Credits),
                self.extras.entry(text("sDownloads", "Contenu téléchargeable"), Page::Downloads),
                Entry::on(text("sQuit", "Quitter"), Action::Quit),
            ],
            Screen::Pause => vec![
                Entry::on(text("sContinue", "Continuer"), Action::Resume),
                if self.can_save { Entry::on(text("sSave", "Sauveg"), Action::Save) }
                else { Entry::off(text("sSave", "Sauveg")) },
                available(text("sLoad", "Charger"), Action::Load),
                settings(),
                Entry::on(text("sHelp", "Aide"), Action::Page(Page::Help)),
                Entry::on(text("sQuit", "Quitter"), Action::Page(Page::Leave)),
            ],
            // Les écrans sans entrée : le jeu, le chargement, et le Pip-Boy qui a ses onglets.
            Screen::Loading | Screen::Playing | Screen::Pipboy | Screen::Cinematic => Vec::new(),
        }
    }

    /// Rang de l'entrée mise en évidence.
    pub fn selection(&self) -> usize {
        match self.screen {
            Screen::Pipboy => self.pipboy_row,
            _ => self.selected,
        }
    }

    /// Déplace la sélection, en sautant les entrées éteintes.
    pub fn move_selection(&mut self, delta: i32, esm: &EsmContents) {
        // Le Pip-Boy n'a pas d'entrées mais des listes, et elles ne bouclent pas : arrivé en bas
        // de quarante objets, on ne veut pas se retrouver en haut d'un coup.
        if self.screen == Screen::Pipboy {
            if let Some(chart) = self.chart.as_mut() {
                chart.follow();
            }
            let last = self.pipboy_rows.saturating_sub(1) as i32;
            self.pipboy_row = (self.pipboy_row as i32 + delta).clamp(0, last.max(0)) as usize;
            return;
        }
        if self.scroll_page(delta as f32 * 48.) { return; }
        let entries = self.entries(esm);
        if entries.is_empty() || !entries.iter().any(|e| e.enabled) {
            return;
        }
        let count = entries.len() as i32;
        let mut index = self.selected as i32;
        // Au plus un tour complet : une liste sans aucune entrée active a déjà été écartée.
        for _ in 0..count {
            index = (index + delta).rem_euclid(count);
            if entries[index as usize].enabled {
                self.focused = true;
                self.selected = index as usize;
                return;
            }
        }
    }

    /// Déplace la sélection sur l'entrée sous le curseur, s'il y en a une.
    pub fn hover(&mut self, position: [f32; 2]) {
        if !matches!(self.screen, Screen::Main | Screen::Pause) { return; }
        self.focused = false;
        if let Some(&(_, index)) = self.hot.iter().find(|(rect, _)| rect.contains(position)) {
            self.focused = true;
            self.selected = index;
        }
    }

    /// Active l'entrée sélectionnée.
    pub fn activate(&mut self, esm: &EsmContents) -> Action {
        let entries = self.entries(esm);
        match entries.get(self.selected) {
            Some(entry) if entry.enabled => entry.action,
            _ => Action::None,
        }
    }

    /// Active l'entrée sous le curseur — un clic n'agit que s'il tombe sur une entrée.
    pub fn click(&mut self, position: [f32; 2], esm: &EsmContents) -> Action {
        let Some(&(_, index)) = self.hot.iter().find(|(rect, _)| rect.contains(position)) else {
            return Action::None;
        };
        self.focused = true;
        self.selected = index;
        self.activate(esm)
    }

    /// La ligne du dialogue ou le bouton de message sous la souris.
    pub fn talk_at(&self, position: [f32; 2]) -> Option<usize> {
        self.talk_hot.iter().find(|(rect, _)| rect.contains(position)).map(|&(_, i)| i)
    }

    pub fn name_ok_at(&self, position: [f32; 2]) -> bool {
        self.name_ok.is_some_and(|rect| rect.contains(position))
    }

    pub fn message_pages(&self) -> usize {
        self.interface.as_ref().and_then(|ui| ui.message.as_ref()).map_or(1, |m| m.pages)
    }

    pub fn open_terminal(&mut self, esm: &EsmContents, machine: &mut super::script::Machine, form: u32) -> bool {
        if self.interface.as_ref().is_none_or(|ui| ui.terminal.is_none()) {
            return false;
        }
        self.talk_hot.clear();
        self.terminal = super::terminal::Reader::open(esm, machine, form);
        self.terminal.is_some()
    }

    /// L'écran d'échange a-t-il pu être chargé ?
    pub fn has_containers(&self) -> bool {
        self.interface.as_ref().is_some_and(|ui| ui.container.is_some())
    }

    pub fn has_wheel(&self) -> bool {
        self.interface.as_ref().is_some_and(|ui| ui.wheel.is_some())
    }

    pub fn has_rest(&self) -> bool {
        self.interface.as_ref().is_some_and(|ui| ui.rest.is_some())
    }

    /// Ce que le Pip-Boy a sous ce point.
    pub fn pipboy_at(&self, position: [f32; 2]) -> Option<pipboy::Hit> {
        let mut under = self.pipboy_hot.iter().rev().filter(|(rect, _)| rect.contains(position));
        under.next().map(|&(_, hit)| hit)
    }

    /// La souris choisit une ligne. Rend `true` si ce n'était pas déjà elle.
    pub fn point_row(&mut self, row: usize) -> bool {
        std::mem::replace(&mut self.pipboy_row, row) != row
    }

    pub fn open_sub_tab(&mut self, sub: usize) {
        if sub < pipboy::sub_tab_count(self.pipboy_tab) {
            self.chart = None;
            self.pipboy_sub[self.pipboy_tab] = sub;
            self.pipboy_row = 0;
        }
    }

    pub fn has_quantity(&self) -> bool {
        self.interface.as_ref().and_then(|ui| ui.container.as_ref()).is_some_and(|panel| panel.has_quantity())
    }

    pub fn has_mending(&self) -> bool {
        self.interface.as_ref().is_some_and(|ui| ui.mending.is_some())
    }

    pub fn has_bench(&self) -> bool {
        self.interface.as_ref().is_some_and(|ui| ui.bench.is_some())
    }

    pub fn has_barter(&self) -> bool {
        self.interface.as_ref().is_some_and(|ui| ui.barter.is_some())
    }

    pub fn has_hacking(&self) -> bool {
        self.interface.as_ref().is_some_and(|ui| ui.hacking.is_some())
    }

    /// Ne pas appliquer un second clic aux lignes de l'écran précédent.
    pub fn clear_talk_hits(&mut self) {
        self.talk_hot.clear();
    }

    /// L'onglet, le sous-onglet et la ligne choisis dans le Pip-Boy.
    pub fn pipboy_view(&self) -> pipboy::View {
        pipboy::View { tab: self.pipboy_tab, sub: self.pipboy_sub[self.pipboy_tab], row: self.pipboy_row }
    }

    pub fn scroll_note(&mut self, delta: f32, page: bool) {
        if self.screen == Screen::Pipboy && self.pipboy_view().notes()
            && let Some(ui) = self.interface.as_mut()
            && let Some(pipboy) = &mut ui.pipboy
        {
            pipboy.scroll_note(&mut ui.tiles, delta, page);
        }
    }

    /// Le bouton de la page « Général » : du karma aux réputations, et retour.
    /// Des notes aux défis, et retour. Rend `true` si l'onglet « Divers » est ouvert.
    pub fn toggle_trials(&mut self) -> bool {
        let here = self.pipboy_view().notes();
        if here {
            self.trials = !self.trials;
            self.pipboy_row = 0;
        }
        here
    }

    pub fn shows_trials(&self) -> bool {
        self.trials
    }

    pub fn toggle_reputation(&mut self) -> bool {
        let here = self.pipboy_tab == 0 && self.pipboy_sub[0] == pipboy::GENERAL;
        if here {
            self.reputation = !self.reputation;
            self.pipboy_row = 0;
        }
        here
    }

    pub fn next_pipboy_tab(&mut self, delta: i32) {
        self.chart = None;
        self.pipboy_tab = (self.pipboy_tab as i32 + delta).rem_euclid(PIPBOY_TABS as i32) as usize;
        self.pipboy_row = 0;
    }

    /// Passe au sous-onglet voisin. Rend `false` si l'onglet courant n'en a pas.
    pub fn next_pipboy_sub_tab(&mut self, delta: i32) -> bool {
        let count = pipboy::sub_tab_count(self.pipboy_tab) as i32;
        if count == 0 {
            return false;
        }
        let sub = &mut self.pipboy_sub[self.pipboy_tab];
        self.chart = None;
        *sub = (*sub as i32 + delta).rem_euclid(count) as usize;
        self.pipboy_row = 0;
        true
    }

    // --- Dessin -----------------------------------------------------------------------------

    /// Construit la liste de commandes de l'écran courant.
    pub fn draw(
        &mut self,
        list: &mut DrawList,
        screen_size: (u32, u32),
        esm: &EsmContents,
        character: &Character,
        carried: Option<&Carried>,
        hud_state: &HudState,
    ) {
        list.clear();
        self.hot.clear();
        self.name_ok = None;

        let [width, height] = ui::canvas_size(screen_size.0, screen_size.1);
        let canvas = Rect::new(0.0, 0.0, width, height);
        let entries = self.entries(esm);
        let opacity = self.palette.background_opacity;
        let crop = if width > height * (4.0 / 3.0) { self.palette.wide } else { self.palette.safe_zone };
        let screen = self.screen;
        let movie_size = self.movie_size;
        let selected = self.selected;
        let load_screen = self.load_screen.as_ref();
        let pipboy_view = self.pipboy_view();

        let Some(interface) = self.interface.as_mut() else { return };
        interface.tiles.set_screen(ScreenInfo { width, height, crop });
        let tiles = &mut interface.tiles;
        let colors = interface.colors;

        match screen {
            Screen::Playing => {
                self.talk_hot.clear();
                if let (Some(view), Some(panel)) = (&mut self.vats, &mut interface.vats) {
                    list.with_hud(self.palette.hud_fx, |list| panel.draw(tiles, list, &colors, hud_state, view));
                    return;
                }
                if let (Some(reader), Some(panel), Some(data)) = (&mut self.terminal, &mut interface.terminal, carried) {
                    self.talk_hot = panel.draw(tiles, list, &colors, data.contents, reader);
                    return;
                }
                if let (Some(exchange), Some(panel), Some(data)) = (&self.exchange, &mut interface.container, carried) {
                    self.talk_hot = panel.draw(tiles, list, &colors, data.contents, exchange, data.caps());
                    return;
                }
                if let (Some(barter), Some(panel), Some(data)) = (&self.barter, &mut interface.barter, carried) {
                    self.talk_hot = panel.draw(tiles, list, &colors, data.contents, barter);
                    if let (Some(view), Some(message)) = (barter.question(), interface.message.as_mut()) {
                        message.update(tiles, view);
                        let hot = tiles.draw(message.root, list, &colors, Placement::default());
                        self.talk_hot = message.hot(&hot);
                    }
                    return;
                }
                if let (Some(mending), Some(panel), Some(data)) = (&self.mending, &mut interface.mending, carried) {
                    self.talk_hot = panel.draw(tiles, list, &colors, data.contents, mending, Placement::default());
                    return;
                }
                if let (Some(bench), Some(panel), Some(data)) = (&self.bench, &mut interface.bench, carried) {
                    self.talk_hot = panel.draw(tiles, list, &colors, data.contents, bench);
                    return;
                }
                if let (Some(wheel), Some(panel)) = (&mut self.wheel, &mut interface.wheel) {
                    self.talk_hot = panel.draw(tiles, list, &colors, esm, wheel);
                    return;
                }
                if let (Some(rest), Some(panel)) = (&mut self.rest, &interface.rest) {
                    self.talk_hot = panel.draw(tiles, list, &colors, esm, rest, self.moment.1);
                    return;
                }
                if let (Some(hack), Some(panel), Some(data)) = (&self.hack, &interface.hacking, carried) {
                    self.talk_hot = panel.draw(tiles, list, &colors, data.contents, hack);
                    return;
                }
                if let (Some(view), Some(screen)) = (&self.levelup, interface.levelup.as_mut()) {
                    screen.update(tiles, view);
                    let hot = tiles.draw(screen.root(), list, &colors, Placement::default());
                    self.talk_hot = screen.hot(tiles, &hot);
                    return;
                }
                if let (Some(view), Some(panel), Some(data)) = (&self.lockpick, &interface.lockpick, carried) {
                    self.talk_hot = panel.draw(tiles, list, &colors, data.contents, view);
                    return;
                }
                if let (Some((game, view)), Some(data)) = (&self.casino, carried)
                    && let Some(panel) = &interface.casino[*game as usize]
                {
                    self.talk_hot = panel.draw(tiles, list, &colors, data.contents, view);
                    return;
                }
                if let Some(scope) = &hud_state.scope {
                    scope.draw(list, canvas);
                }
                // En conversation, le jeu retire le HUD : la liste des sujets occupe le bas de
                // l'écran, là où sont les jauges.
                if let Some(hud) = interface.hud.as_ref().filter(|_| hud_state.dialog.is_none() && !hud_state.machine && hud_state.choice.is_none()) {
                    hud.update(tiles, hud_state);
                    if let Some(rect) = hud.reticle_rect {
                        tiles.set(rect, "visible", self.palette.crosshair && !hud_state.hide_reticle);
                    }
                    let placement = Placement { alpha: self.palette.opacity, ..Placement::default() };
                    list.with_hud(self.palette.hud_fx, |list| {
                        tiles.draw(hud.root, list, &colors, placement);
                        if let Some(air) = hud_state.air {
                            let tint = Color { a: colors.hud_main.a * placement.alpha, ..colors.hud_main };
                            crate::swim::dial(list, [canvas.width * 0.5, canvas.height - 110.0], air, tint);
                        }
                    });
                }
                if let (Some(view), Some(dialog)) = (&hud_state.dialog, interface.dialog.as_mut()) {
                    dialog.update(tiles, view);
                    let hot = tiles.draw(dialog.root, list, &colors, Placement::default());
                    self.talk_hot = dialog.hot(&hot);
                }
                if let (Some(view), Some(message)) = (&hud_state.message_box, interface.message.as_mut()) {
                    message.update(tiles, view);
                    let hot = tiles.draw(message.root, list, &colors, Placement::default());
                    self.talk_hot = message.hot(&hot);
                }
                let choice = hud_state.choice.as_ref().and_then(|(chooser, view)| {
                    let screen = match chooser {
                        super::chargen::Chooser::TagSkills => interface.tag_skills.as_mut(),
                        super::chargen::Chooser::Traits => interface.traits.as_mut(),
                    };
                    Some((view, screen?))
                });
                if let Some((view, screen)) = choice {
                    screen.update(tiles, view);
                    let hot = tiles.draw(screen.root, list, &colors, Placement::default());
                    self.talk_hot = screen.hot(&hot);
                }
                if let (Some(view), Some(screen)) = (&hud_state.reflectron, interface.reflectron.as_mut()) {
                    screen.update(tiles, view);
                    // Plaqué sur l'écran de l'appareil, que le monde dessine : voir `Frame`.
                    let frame = super::reflectron::Frame::new(width, height);
                    let (origin, scale) = frame.panel();
                    // Le fichier demande la teinte des terminaux, mais le jeu y met celle du HUD.
                    let colors = super::tile::draw::SystemColors { terminal: colors.hud_main, ..colors };
                    let hot = list.stretched(frame.top(), super::reflectron::Frame::TALL, |list| {
                        tiles.draw(screen.root, list, &colors, Placement { origin, scale, alpha: 1.0 })
                    });
                    self.talk_hot = screen.hot(&hot, &frame);
                }
                if let (Some(entry), Some(screen)) = (&hud_state.name_entry, interface.name.as_mut()) {
                    screen.update(tiles, entry);
                    let hot = tiles.draw(screen.root, list, &colors, Placement::default());
                    self.talk_hot.clear();
                    self.name_ok = screen.ok_rect(&hot);
                }
            }
            Screen::Main | Screen::Pause => {
                self.extras.background(list, canvas, screen, opacity);
                if let Some(start) = interface.start.as_mut() {
                    let settings = self.options.active();
                    let main = screen == Screen::Main && self.extras.page == Page::Root;
                    let focus = self.focused && !settings;
                    start.update(tiles, &entries, focus.then_some(selected), main, width / height);
                    if let Some(version) = start.version {
                        tiles.set(version, "visible", settings);
                    }
                    if let Some(panel) = &mut start.panel {
                        panel.update(tiles, start.root, &self.options);
                        if settings && let Some(container) = start.container {
                            tiles.set(container, "_enabled", false);
                            tiles.set(container, "_alpha", 255.0);
                            if let Some(&row) = start.rows.get(3) {
                                tiles.set(row, "_selected", true);
                            }
                        }
                    }
                    // Même halo que le VTH, indépendant de son opacité et de ses lignes de balayage.
                    let hot = list.with_hud([1.2, 2., 0.], |list| {
                        self.extras.content(list, canvas, colors.main_menu, esm);
                        tiles.draw(start.root, list, &colors, Placement::default())
                    });
                    if self.options.active() {
                        if let Some(panel) = &start.panel {
                            panel.targets(&hot, &mut self.options);
                        }
                        if let (Some(view), Some(message)) = (self.options.question(), interface.message.as_mut()) {
                            message.update(tiles, view);
                            let hot = tiles.draw(message.root, list, &colors, Placement::default());
                            self.options.answer_boxes = message.hot(&hot);
                        }
                    } else {
                        self.hot = start.entry_boxes(&hot);
                    }
                }
            }
            Screen::Cinematic => {
                // Bandes noires plutôt que déformation, quel que soit le format de l'écran.
                list.rect(canvas, Color::BLACK);
                let [mw, mh] = movie_size;
                let scale = (width / mw.max(1.0)).min(height / mh.max(1.0));
                let (w, h) = (mw * scale, mh * scale);
                let frame = Rect::new((width - w) / 2.0, (height - h) / 2.0, w, h);
                list.image(frame, super::movie::IMAGE_KEY, Color::WHITE);
                let hint = Rect::new(width - crop[0] - 394.0, height - crop[1] - 59.0, 386.0, 48.0);
                list.rect(hint, Color::BLACK.alpha(0.65));
                list.text(
                    Rect::new(hint.x, hint.y + 5.0, hint.width, hint.height),
                    "[Espace / clic]  Passer l'intro",
                    FontId(2), Color::WHITE, Align::Center,
                );
            }
            Screen::Loading => {
                list.rect(canvas, Color::BLACK);
                if let Some(loading) = &interface.loading {
                    let (file, tip) = load_screen.map(|(f, t)| (f.as_str(), t.as_str()))
                        .unwrap_or(("", esm.text("sLoading", "Chargement en cours.")));
                    loading.update(tiles, file, tip);
                    list.with_hud([1.2, 2., 0.], |list| {
                        tiles.draw(loading.root, list, &colors, Placement::default());
                    });
                    loading.roulette(list, canvas, colors.main_menu, self.loading_time);
                }
            }
            Screen::Pipboy => {
                list.rect(canvas, Color::BLACK);
                if let (Some(mending), Some(panel), Some(data)) = (&self.mending, &mut interface.mending, carried) {
                    let placement = pipboy::placement(width, height);
                    self.talk_hot = panel.draw(tiles, list, &colors, data.contents, mending, placement);
                    return;
                }
                if let (Some(dropping), Some(panel)) = (&self.dropping, &interface.container) {
                    self.talk_hot = panel.ask(tiles, list, &colors, dropping);
                    return;
                }
                if let Some(pipboy) = interface.pipboy.as_mut() {
                    let data = pipboy::DataView {
                        chart: self.chart.as_ref(), stations: &self.stations,
                        tuned: self.radio.tuned, caption: &self.radio.caption,
                        tape: Some(&self.tape),
                        reputation: self.reputation,
                        trials: self.trials,
                        moment: (self.moment.0, self.moment.1.fract() * 24.0),
                    };
                    let shown = pipboy.update(tiles, pipboy_view, esm, character, carried, data);
                    let placement = pipboy::placement(width, height);
                    let hot = tiles.draw(shown.root, list, &colors, placement);
                    self.pipboy_hot = pipboy.hits(tiles, pipboy_view, &hot);
                    // La liste a pu rétrécir depuis l'image précédente — un objet consommé, une
                    // quête achevée.
                    self.pipboy_row = shown.row;
                    self.pipboy_rows = shown.rows;
                }
                if let (Some((_, view)), Some(message)) = (&self.ask, interface.message.as_mut()) {
                    message.update(tiles, view);
                    let hot = tiles.draw(message.root, list, &colors, Placement::default());
                    self.talk_hot = message.hot(&hot);
                }
            }
        }
    }
}

/// Le menu de démarrage (`start_menu.xml`), qui sert aussi d'écran de pause.
struct StartMenu {
    root: TileId,
    panel: Option<options::Panel>,
    container: Option<TileId>,
    scrollbar: Option<TileId>,
    title: Option<TileId>,
    version: Option<TileId>,
    /// Les lignes créées dans la liste, et les entrées qu'elles montrent.
    rows: Vec<TileId>,
    shown: Vec<Entry>,
}

impl StartMenu {
    fn build(tiles: &mut Tiles, esm: &EsmContents) -> Option<Self> {
        let root = tiles.load_menu("start_menu.xml")?;
        let container = tiles.find(root, "main_container");
        let scrollbar = container.and_then(|c| tiles.find(c, "lb_scrollbar"));
        Some(Self {
            root,
            panel: options::Panel::build(tiles, root, esm),
            container,
            scrollbar,
            title: tiles.find(root, "main_title"),
            version: tiles.find(root, "main_version"),
            rows: Vec::new(),
            shown: Vec::new(),
        })
    }

    fn update(&mut self, tiles: &mut Tiles, entries: &[Entry], selected: Option<usize>, main: bool, aspect: f32) {
        // `user0` : vrai à partir du 16:9 ; le titre grandit alors d'un tiers.
        tiles.set(self.root, "user0", aspect >= 16.0 / 9.0 - 0.01);
        if let Some(title) = self.title {
            tiles.set(title, "visible", main);
            tiles.set(title, "alpha", 255.0);
        }
        if let Some(version) = self.version {
            tiles.set(version, "string", format!("REngine {}", env!("CARGO_PKG_VERSION")));
        }

        let Some(container) = self.container else { return };
        if self.shown != entries {
            for row in self.rows.drain(..) {
                tiles.remove(row);
            }
            for (index, entry) in entries.iter().enumerate() {
                let Some(row) = tiles.instantiate(container, "lb_item_template") else { break };
                tiles.set(row, "string", entry.label.clone());
                if let Some(label) = tiles.find(row, "ListItemText") {
                    tiles.set(label, "y", 5.);
                }
                tiles.set(row, "listindex", index);
                tiles.set(row, "_enabled", entry.enabled);
                self.rows.push(row);
            }
            self.shown = entries.to_vec();
        }

        let item_height = tiles.num(self.root, "_item_height").max(1.0);
        for (index, &row) in self.rows.iter().enumerate() {
            tiles.set(row, "_y", index as f32 * item_height);
            tiles.set(row, "_selected", Some(index) == selected);
            tiles.set(row, "mouseover", if Some(index) == selected { 1.0 } else { 0.0 });
        }
        let count = self.rows.len();
        tiles.set(container, "_alpha", 255.0);
        tiles.set(container, "_enabled", true);
        tiles.set(container, "_number_of_visible_items", count);
        tiles.set(container, "width", 399.);
        if let Some(frame) = tiles.find(container, "lb_highlight_box") {
            tiles.set(frame, "visible", selected.is_some());
        }
        tiles.set(container, "_highlight_y", selected.unwrap_or(0) as f32 * item_height);
        tiles.set(container, "_selected_height", item_height);
        if let Some(scrollbar) = self.scrollbar {
            tiles.set(scrollbar, "_number_of_items", count);
            tiles.set(scrollbar, "_number_of_visible_items", count);
        }
    }

    /// Les cadres des lignes actives, avec leur rang.
    fn entry_boxes(&self, hot: &[HotSpot]) -> Vec<(Rect, usize)> {
        hot.iter()
            .filter_map(|spot| {
                let index = self.rows.iter().position(|&r| r == spot.tile)?;
                self.shown.get(index).filter(|e| e.enabled).map(|_| (spot.rect, index))
            })
            .collect()
    }
}

/// Le XML fournit l'affiche, le bandeau et la police du conseil. Le NIF de
/// loading_pinwheel superpose deux ailes fixes, la roue et la bille.
struct LoadingMenu {
    root: TileId,
    world_image: Option<TileId>,
    tip_text: Option<TileId>,
    tip_matte: Option<TileId>,
    wheel: bool,
}

impl LoadingMenu {
    const BARS: &str = r"textures\interface\loading\load_roulette_bars.dds";
    const WHEEL: &str = r"textures\interface\loading\load_roulette_wheel.dds";
    const BALL: &str = r"textures\interface\loading\load_roulette_ball.dds";
    // Séquence Idle de Circular Loading\loading01.nif, un tour de roue et deux
    // de bille en sens inverse sur 5 1/3 secondes.
    const PERIOD: f32 = 16. / 3.;

    fn build(tiles: &mut Tiles) -> Option<Self> {
        let root = tiles.load_menu("loading_menu.xml")?;
        tiles.set(root, "alpha", 255.);
        for name in ["loading_info_rect", "loading_currobj_rect", "loading_levelprog_rect",
                     "loading_plateno_rect", "loading_stat_rect"] {
            if let Some(tile) = tiles.find(root, name) {
                tiles.set(tile, "visible", false);
            }
        }
        let wheel = [Self::WHEEL, Self::BARS, Self::BALL].iter().all(|f| tiles.library.image_size(f).is_some());
        Some(Self {
            root,
            world_image: tiles.find(root, "loading_world_image"),
            tip_text: tiles.find(root, "tip_text_01"),
            tip_matte: tiles.find(root, "tip_matte_01"),
            wheel,
        })
    }

    fn update(&self, tiles: &mut Tiles, file: &str, text: &str) {
        let screen = tiles.screen();
        if let Some(image) = self.world_image {
            let path = if tiles.library.image_size(file).is_some() {
                file
            } else {
                r"interface\main\main_background.dds"
            };
            tiles.set(image, "filename", path);
            tiles.set(image, "systemcolor", -1.);
            tiles.set(image, "depth", -10.);
            // Au-delà du 16:9, recadrer le haut et le bas sans étirer la photo.
            let height = screen.height.max(screen.width * 9. / 16.);
            tiles.set(image, "height", height);
            tiles.set(image, "y", (screen.height - height) * 0.5);
        }
        let Some(tip) = self.tip_text else { return };
        let width = screen.width.min(960. * 16. / 9.);
        let y = 94_f32.max(screen.crop[1] * 2.);
        tiles.set(tip, "visible", !text.is_empty());
        tiles.set(tip, "string", text);
        tiles.set(tip, "justify", super::tile::CENTER);
        tiles.set(tip, "wrapwidth", width * 0.67);
        tiles.set(tip, "x", screen.width / 2.);
        tiles.set(tip, "y", y);
        if let Some(matte) = self.tip_matte {
            let height = tiles.num(tip, "height");
            tiles.set(matte, "visible", !text.is_empty());
            tiles.set(matte, "alpha", 255.);
            tiles.set(matte, "width", width);
            tiles.set(matte, "x", (screen.width - width) / 2.);
            tiles.set(matte, "y", y - 12.);
            tiles.set(matte, "height", height + 32.);
        }
    }

    fn roulette(&self, list: &mut DrawList, canvas: Rect, tint: Color, time: f32) {
        if !self.wheel { return; }
        let (x, y) = (canvas.width * 0.5, canvas.height * 0.73);
        // Les deux ailes partagent la même texture. Celle de gauche est réfléchie.
        for side in [-1., 1.] {
            let wing = Rect::new(x + side * 146. - 84., y - 84., 168., 168.);
            let u = if side < 0. { 1. } else { 0. };
            list.image_part(wing, Self::BARS, tint, [u, 0., 1. - u, 1.]);
        }
        let speed = std::f32::consts::TAU / Self::PERIOD;
        let wheel = Rect::new(x - 84., y - 84., 168., 168.);
        list.orbit([x, y], speed, time, wheel, Self::WHEEL, tint);
        // La bille n'occupe que le haut de sa bande de 16 × 128 texels.
        let ball = Rect::new(x - 5., y - 82., 10., 82.);
        list.orbit([x, y], -2. * speed, time, ball, Self::BALL, tint);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn menu(screen: Screen) -> Menu {
        let mut m = Menu::new(Palette::default());
        m.go_to(screen);
        m
    }

    #[test]
    fn a_name_is_confirmed_only_by_its_own_button() {
        let mut app = crate::App::new(crate::Options::default());
        app.name_entry = Some(" Éloïse ".into());
        app.cursor = [10.0, 10.0];
        app.menu.talk_hot.push((Rect::new(0.0, 0.0, 20.0, 20.0), 0));
        assert!(app.talk_click());
        app.menu.name_ok = Some(Rect::new(80.0, 60.0, 40.0, 30.0));
        assert!(app.talk_click());
        assert_eq!(app.name_entry.as_deref(), Some(" Éloïse "));
        app.cursor = [95.0, 72.0];
        assert!(app.talk_click());
        assert!(app.name_entry.is_none());
        assert_eq!(app.character.name, "Éloïse");
    }

    /// Les couleurs viennent de la configuration du jeu, avec celles de New Vegas en repli.
    #[test]
    fn the_palette_comes_from_the_configuration() {
        let palette = Palette::from_settings(&Ini::parse(
            "[Interface]\niSystemColorPipboyRed=10\niSystemColorPipboyGreen=20\niSystemColorPipboyBlue=30\n",
        ));
        assert_eq!(palette.pipboy, Color::rgb8(10, 20, 30));
        // Non déclarée : l'opacité du voile reste celle du jeu.
        assert_eq!(palette.background_opacity, 0.76);
    }

    #[test]
    fn hud_preferences_are_packed_rgba_and_keep_independent_fallbacks() {
        let mut ini = Ini::parse("[Interface]\niSystemColorHUDMainRed=38\niSystemColorPipboyBlue=7");
        let base = SystemColors::from_settings(&ini);
        assert_eq!(base.hud_main, Color::rgb8(38, 255, 128));
        assert_eq!(Palette::from_settings(&ini).pipboy, Color::rgb8(26, 255, 7));
        ini.overlay_hud(Ini::parse("[Interface]\nuHUDColor=4290134783\nuPipboyColor=16909311\niSystemColorHUDAltRed=1\niSafeZoneXWide=42"));
        let colors = SystemColors::from_settings(&ini);
        assert_eq!(colors.hud_main, Color::rgb8(255, 182, 66));
        assert_eq!(colors.main_menu, colors.hud_main);
        assert_eq!(colors.pipboy, Color::rgb8(1, 2, 3));
        assert_eq!(colors.hud_alt, base.hud_alt);
        let p = Palette::from_settings(&ini);
        assert_eq!(p.pipboy, colors.pipboy);
        assert_eq!(p.wide, [42., 15.]);
        assert_eq!(p.safe_zone, [15., 15.]);
    }

    /// La navigation saute les entrées éteintes, dans les deux sens, et boucle.
    #[test]
    fn navigation_skips_disabled_entries() {
        let esm = EsmContents::default();
        let mut m = menu(Screen::Main);
        // Menu principal : « Nouvelle partie » (1) et « Quitter » (6) sont seules actives, et la
        // sélection part de la première des deux.
        assert_eq!(m.selected, 1);
        m.move_selection(1, &esm);
        assert_eq!(m.selected, 6, "les entrées éteintes sont franchies");
        m.move_selection(1, &esm);
        assert_eq!(m.selected, 1, "la liste boucle, en sautant « Continuer »");
        m.move_selection(-1, &esm);
        assert_eq!(m.selected, 6);
    }

    #[test]
    fn existing_slots_enable_continue_and_load() {
        let esm = EsmContents::default();
        let mut m = menu(Screen::Main);
        m.has_saves = true;
        m.go_to(Screen::Main);
        assert_eq!(m.activate(&esm), Action::Continue);
        m.move_selection(1, &esm);
        m.move_selection(1, &esm);
        assert_eq!(m.activate(&esm), Action::Load);
    }

    #[test]
    fn activating_returns_the_action_of_the_entry() {
        let esm = EsmContents::default();
        let mut m = menu(Screen::Main);
        assert_eq!(m.activate(&esm), Action::NewGame);
        m.move_selection(1, &esm);
        assert_eq!(m.activate(&esm), Action::Quit);
    }

    /// Une entrée éteinte reste inerte même si la sélection y est posée de force.
    #[test]
    fn a_disabled_entry_does_nothing() {
        let esm = EsmContents::default();
        let mut m = menu(Screen::Main);
        m.selected = 2; // « Charger »
        assert_eq!(m.activate(&esm), Action::None);
    }

    /// Sans image dessinée, aucun cadre n'est connu : un clic ne peut rien atteindre.
    #[test]
    fn clicking_needs_a_drawn_frame() {
        let esm = EsmContents::default();
        let mut m = menu(Screen::Main);
        assert_eq!(m.click([500.0, 500.0], &esm), Action::None);
        assert_eq!(m.selected, 1);
    }

    /// Le jeu ne tourne que sans menu, et la souris n'est libérée que quand il y en a un.
    #[test]
    fn the_screen_says_what_the_game_should_do() {
        assert!(Screen::Playing.world_runs());
        assert!(Screen::Playing.world_visible());
        assert!(!Screen::Playing.wants_cursor());
        for screen in [Screen::Main, Screen::Loading, Screen::Pause, Screen::Pipboy, Screen::Cinematic] {
            assert!(!screen.world_runs(), "{screen:?}");
            assert_eq!(screen.world_visible(), screen == Screen::Pause, "{screen:?}");
            assert!(screen.wants_cursor(), "{screen:?}");
        }
    }

    /// Même sans XML ni affiches, un écran qui dispense du monde doit en cacher chaque bord.
    #[test]
    fn screens_that_skip_the_world_cover_the_whole_canvas() {
        let esm = EsmContents::default();
        let character = Character::new(&esm);
        let mut menu = menu(Screen::Main);
        menu.attach(Interface::new(Tiles::new(Default::default()), SystemColors::default(), &esm));
        let mut list = DrawList::default();
        for size in [(641, 479), (359, 727), (2711, 791)] {
            let [w, h] = ui::canvas_size(size.0, size.1);
            for screen in [Screen::Main, Screen::Pause, Screen::Loading, Screen::Playing, Screen::Pipboy, Screen::Cinematic] {
                menu.go_to(screen);
                menu.draw(&mut list, size, &esm, &character, None, &HudState::default());
                let opaque = matches!(list.commands().next(), Some(ui::Command::Rect { rect, color })
                    if *rect == Rect::new(0., 0., w, h) && color.a == 1.);
                assert_eq!(opaque, !screen.world_visible(), "{screen:?} {size:?}");
            }
        }
    }

    #[test]
    fn the_pipboy_tabs_wrap_around() {
        let mut m = menu(Screen::Pipboy);
        m.next_pipboy_tab(-1);
        assert_eq!(m.pipboy_tab, PIPBOY_TABS - 1);
        m.next_pipboy_tab(1);
        assert_eq!(m.pipboy_tab, 0);
    }

    /// Chaque onglet garde sa rubrique, et la sélection ne dépasse jamais la liste qu'on vient
    /// de dessiner.
    #[test]
    fn the_pipboy_remembers_its_sections_and_bounds_its_list() {
        let mut m = menu(Screen::Pipboy);
        let items = pipboy::sub_tab_count(1);
        m.next_pipboy_tab(1);
        assert!(m.next_pipboy_sub_tab(-1));
        assert_eq!(m.pipboy_sub[1], items - 1);
        m.next_pipboy_tab(1);
        m.next_pipboy_sub_tab(1);
        m.next_pipboy_tab(-1);
        assert_eq!(m.pipboy_sub[1], items - 1, "inchangé");

        m.pipboy_rows = 3;
        let esm = EsmContents::default();
        for _ in 0..10 {
            m.move_selection(1, &esm);
        }
        assert_eq!(m.selection(), 2);
        m.move_selection(-5, &esm);
        assert_eq!(m.selection(), 0);
    }

    /// L'écran de chargement est tiré parmi ceux qui ont un texte ; sans plugin, il n'y en a pas
    /// et l'écran doit rester affichable.
    #[test]
    fn the_load_screen_is_drawn_from_the_plugin() {
        let mut esm = EsmContents::default();
        let mut m = menu(Screen::Loading);
        m.pick_load_screen(&esm);
        assert!(m.load_screen.is_none());

        esm.load_screens.push(crate::formats::esm::LoadScreen {
            editor_id: String::new(),
            texture: "interface\\loading\\affiche.dds".to_string(),
            text: "Un conseil.".to_string(),
        });
        // Un écran sans texte n'est pas un candidat : il n'aurait rien à dire.
        esm.load_screens.push(crate::formats::esm::LoadScreen {
            editor_id: String::new(),
            texture: "vide.dds".to_string(),
            text: String::new(),
        });
        m.pick_load_screen(&esm);
        assert_eq!(m.load_screen.as_ref().map(|(_, t)| t.as_str()), Some("Un conseil."));
    }

    #[test]
    fn loading_clock_wraps_and_resets() {
        let mut m = menu(Screen::Loading);
        m.advance(LoadingMenu::PERIOD + 0.5);
        assert!((m.loading_time - 0.5).abs() < 0.0001);
        m.go_to(Screen::Playing);
        assert_eq!(m.loading_time, 0.);
    }

    /// Sans écrans XML, rien ne s'affiche, mais rien ne casse.
    #[test]
    fn without_the_game_files_nothing_is_drawn() {
        let esm = EsmContents::default();
        let character = Character::new(&esm);
        for screen in [Screen::Main, Screen::Loading, Screen::Pause, Screen::Pipboy, Screen::Playing] {
            let mut m = menu(screen);
            let mut list = DrawList::default();
            m.draw(&mut list, (1280, 720), &esm, &character, None, &HudState::default());
            assert!(list.is_empty(), "{screen:?}");
        }
    }
}
