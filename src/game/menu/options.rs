//! Les listes de réglages de StartMenu restent dans le menu principal ou la pause.
//! Les positions, les jauges, les flèches et les boutons proviennent du même XML.

use super::{EsmContents, HotSpot, Rect, TileId, Tiles};
use crate::audio::settings::{Volume, Volumes};
use crate::game::controls;
use crate::game::display::{Effect as Fx, Preset, TEXTURE_SIZES, Upscaler};
use crate::game::pipboy::{List, Row};
use crate::game::talk::MessageView;
use crate::preferences::Profile;

#[cfg(test)]
mod tests;

const TICKS: usize = 20;
const LAYOUTS: [&str; controls::Layout::ALL.len()] = ["New Vegas", "Fallout 4", "Saut L1/LB", "Gaucher"];
const UNLIMITED: &str = "Libre";
const CUSTOM: &str = "Personnalisé";
const MODEL_QUALITY: [&str; 4] = ["Origine", "Moyenne", "Élevée", "Ultra"];
const MOTION: [&str; 4] = ["Aucun", "Léger", "Normal", "Ample"];
const DISMEMBERMENT: [&str; 3] = ["Jamais", "Par arme", "Toutes armes"];
const GRASS: [&str; 3] = ["Origine", "Fournie", "Dense"];
const RAYS: [&str; 4] = ["Éteint", "Ombres", "Reflets", "Complet"];

use Page::{Categories, Closed, Edit};
use Section::{Audio, Controls, Detail, Display, Distance, Gameplay, Image, Light};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Audio,
    Controls,
    Display,
    Distance,
    Gameplay,
    Screen,
    Detail,
    Light,
    Image,
}

impl Section {
    const CATEGORIES: [Self; 5] = [Audio, Controls, Display, Distance, Gameplay];
    const ALL: [Self; 9] = [Audio, Controls, Display, Distance, Gameplay, Self::Screen, Detail, Light, Image];

    fn heading(self) -> (&'static str, &'static str) {
        match self {
            Audio => ("sAudio", "Audio"),
            Controls => ("sControls", "Commandes"),
            Display => ("sDisplay", "Affichage"),
            Distance => ("sEnvironmentSettings", "Environnement"),
            Gameplay => ("sGameplay", "Jouabil."),
            Self::Screen => ("sScreenSettings", "Écran"),
            Detail => ("sDetailSettings", "Détails"),
            Light => ("sLightingSettings", "Éclairage"),
            Image => ("sImageSettings", "Image"),
        }
    }

    fn rows(self) -> &'static [Field] {
        use Field::*;
        match self {
            Audio => &[
                Level(Volume::Master),
                Level(Volume::Music),
                Level(Volume::Effects),
                Level(Volume::Speech),
                Level(Volume::Footsteps),
            ],
            Controls => &[Sensitivity, InvertY, PadSpeed, DeadZone, Rumble, Adaptive, TestPad, Layout, ToggleAim],
            Display => &[Quality, Link(Self::Screen), Link(Detail), Link(Light), Link(Image), Link(Distance)],
            Self::Screen => &[Vsync, Limit, Scale, Fsr, Smooth],
            Detail => &[Textures, Models, Effect(Fx::Normals), Effect(Fx::Materials), Relief, Effect(Fx::Skin)],
            Light => &[
                Effect(Fx::Shadows), Effect(Fx::Lamps), Effect(Fx::Ao), Effect(Fx::Air),
                Effect(Fx::Bounce), Effect(Fx::Reflections), Rays,
            ],
            Image => &[Tint, Effect(Fx::Exposure), Eye, Effect(Fx::Bloom)],
            Distance => &[Grass, Clouds, Effect(Fx::Sky), Effect(Fx::Wind), Interiors],
            Gameplay => &[Lively, WeaponMotion, BodyMotion, HitMotion, Feet, Hardcore, Dismemberment],
        }
    }
}

/// Le même ordre sert au XML, au clavier et à la souris.
#[derive(Clone, Copy)]
enum Field {
    Level(Volume),
    Sensitivity,
    InvertY,
    PadSpeed,
    DeadZone,
    Rumble,
    Adaptive,
    TestPad,
    Layout,
    ToggleAim,
    Quality,
    Link(Section),
    Effect(Fx),
    Vsync,
    Limit,
    Scale,
    Fsr,
    Textures,
    Models,
    Interiors,
    Smooth,
    Tint,
    /// L'exposition qui suit ce qu'on regarde.
    Eye,
    Grass,
    Rays,
    Clouds,
    Relief,
    Lively,
    WeaponMotion,
    BodyMotion,
    HitMotion,
    Feet,
    /// Le seul réglage qui appartient à la partie et non au joueur.
    Hardcore,
    Dismemberment,
}

impl Field {
    fn gauge(self) -> bool {
        matches!(self, Self::Level(_) | Self::Sensitivity | Self::PadSpeed | Self::DeadZone | Self::Rumble)
    }

    /// Le réglage d'ampleur que cette ligne tient.
    fn motion(self, display: &mut crate::game::display::Display) -> &mut u8 {
        match self {
            Self::WeaponMotion => &mut display.weapon_motion,
            Self::BodyMotion => &mut display.body_motion,
            _ => &mut display.hit_motion,
        }
    }

    fn row(self, esm: &EsmContents) -> Row {
        let (key, fallback) = match self {
            Self::Level(Volume::Master) => ("sMasterVolume", "Général"),
            Self::Level(Volume::Music) => ("sMusicVolume", "Musique"),
            Self::Level(Volume::Effects) => ("sEffectsVolume", "Effets"),
            Self::Level(Volume::Speech) => ("sVoiceVolume", "Voix"),
            Self::Level(Volume::Footsteps) => ("sFootstepsVolume", "Pas"),
            Self::Sensitivity => ("sMouseSensitivity", "Sensibilité"),
            Self::InvertY => ("sInvertY", "Inverser Y"),
            Self::PadSpeed => ("sPadSpeed", "Vue manette"),
            Self::DeadZone => ("sPadDeadZone", "Zone morte"),
            Self::Rumble => ("sPadRumble", "Vibrations"),
            Self::Adaptive => ("sPadAdaptiveTriggers", "Gâch. adapt."),
            Self::Layout => ("sPadLayout", "Profil manette"),
            Self::ToggleAim => ("sPadToggleAim", "Visée au clic"),
            Self::TestPad => ("sTestPad", "Test manette"),
            Self::Quality => ("sGraphicsPreset", "Profil"),
            Self::Link(section) => {
                let (key, label) = section.heading();
                return Row::new(esm.text(key, label))
                    .with_template("lb_item_template")
                    .with("user0", 1)
                    .with("user1", "Ouvrir");
            }
            Self::Effect(effect) => return Row::new(effect.label()).with_template("lb_toggle_template"),
            Self::Vsync => ("sVSync", "Synchro V"),
            Self::Limit => ("sFPSLimit", "Images/s"),
            Self::Scale => ("sRenderScale", "Échelle 3D"),
            Self::Fsr => ("sUpscaler", "Agrandissement"),
            Self::Textures => ("sTextureSize", "Textures"),
            Self::Models => ("sModelDetail", "Qualité des modèles"),
            Self::Interiors => ("sLoadInteriors", "Charger les intérieurs"),
            Self::Smooth => ("sTemporalAA", "Anticrénelage"),
            Self::Tint => ("sOriginalTint", "Teinte d'origine"),
            Self::Eye => ("sEyeAdaptation", "Exposition auto"),
            Self::Grass => ("sGrassDetail", "Herbe"),
            Self::Rays => ("sRayTracing", "Lancer de rayons"),
            Self::Clouds => ("sVolumetricClouds", "Nuages en volume"),
            Self::Relief => ("sSurfaceRelief", "Relief des surfaces"),
            Self::Lively => ("sSmartAnimations", "Animations améliorées"),
            Self::WeaponMotion => ("sWeaponMotion", "Mouvement de l'arme"),
            Self::BodyMotion => ("sBodyMotion", "Élan des corps"),
            Self::HitMotion => ("sHitReaction", "Réaction aux coups"),
            Self::Feet => ("sFootPlacement", "Appui des pieds"),
            Self::Hardcore => ("sHardcore", "Mode Hardcore"),
            Self::Dismemberment => ("sDismembermentMode", "Démembrement"),
        };
        let row = Row::new(esm.text(key, fallback));
        if self.gauge() { row.with("user3", TICKS) } else { row.with_template("lb_toggle_template") }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Page {
    #[default]
    Closed,
    Categories,
    Edit(Section),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Input {
    Open,
    Back,
    Select,
    Move(i32),
    Adjust(i32),
    Set(usize, usize),
    Defaults,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hit {
    Category(usize),
    Row(usize),
    Arrow(usize, i32),
    Gauge(usize),
    Back,
    Defaults,
}

/// Où en sont les textures haute résolution. Voir `crate::hires`.
#[derive(Clone, Copy, Default, PartialEq)]
pub struct HighRes {
    /// Le plus haut choix de textures déjà servi.
    pub installed: u32,
    /// L'avancement d'une installation, en centièmes.
    pub progress: Option<u32>,
}

/// Ce que le joueur a répondu à une question sur ces textures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    Install(u32),
    Stop,
}

#[derive(Default)]
pub struct Options {
    pub volumes: Volumes,
    pub controls: Profile<controls::Controls>,
    pub pad_name: Option<&'static str>,
    pub display: Profile<crate::game::display::Display>,
    pub no_rays: bool,
    pub no_fsr3: bool,
    /// Le mode Hardcore de la partie en cours, s'il y en a une.
    pub hardcore: Option<bool>,
    pub(super) has_choices: bool,
    page: Page,
    /// La même page Environnement s'ouvre depuis le sommaire ou depuis la liste principale.
    from_display: Option<usize>,
    selected: usize,
    hot: Vec<(Rect, Hit)>,
    hovered: Option<Hit>,
    drag: Option<(usize, Rect)>,
    pub high_res: HighRes,
    question: Option<(Order, MessageView)>,
    /// Les réponses de la boîte de message, et leur place à l'écran.
    pub(super) answers: [String; 2],
    pub(super) answer_boxes: Vec<(Rect, usize)>,
    order: Option<Order>,
    /// Le joueur a dit non : on ne redemande pas tant qu'il reste dans cette page.
    declined: bool,
}

impl Options {
    pub(crate) fn question(&self) -> Option<&MessageView> {
        self.question.as_ref().map(|(_, view)| view)
    }

    /// La réponse du joueur, une seule fois.
    pub fn take_order(&mut self) -> Option<Order> {
        self.order.take()
    }

    /// Le choix de textures vient de passer de `before` à sa valeur : faut-il proposer de les installer,
    /// ou d'arrêter de le faire ?
    fn ask_textures(&mut self, before: u32) {
        let level = self.display.current.texture_level();
        let (order, text) = match self.high_res.progress {
            Some(_) if level < 2 && before >= 2 => {
                (Order::Stop, "Arrêter l'installation des textures haute résolution ?\nCe qui est déjà téléchargé sera effacé.".to_owned())
            }
            None if level > before && level > self.high_res.installed && !self.declined => {
                let Some(pack) = crate::hires::Pack::of(level) else { return };
                let [download, disk] = pack.weight().map(|n| format!("{n:.1}").replace('.', ","));
                let name = TEXTURE_SIZES[level as usize];
                (Order::Install(level), format!(
                    "Installer des textures haute résolution ?\n\n{name} : {download} Go à télécharger, {disk} Go une fois installées.\nVous pouvez continuer à jouer pendant ce temps."
                ))
            }
            _ => return,
        };
        self.question = Some((order, MessageView { text, buttons: self.answers.to_vec(), ..Default::default() }));
        self.hot.clear();
        self.release();
    }

    /// Dit pourquoi l'installation s'est arrêtée, si le joueur est dans les options.
    pub fn report(&mut self, error: &str) {
        if self.active() {
            let text = format!("Les textures haute résolution n'ont pas pu être installées : {error}.");
            self.question = Some((Order::Stop, MessageView { text, buttons: vec!["OK".into()], ..Default::default() }));
            self.hot.clear();
            self.release();
        }
    }

    /// « Oui » est le premier bouton.
    fn answer(&mut self, input: Input) {
        let Some((order, view)) = &mut self.question else { return };
        match input {
            Input::Move(_) | Input::Adjust(_) => {
                view.selected = (view.selected + 1) % view.buttons.len().max(1);
                return;
            }
            Input::Select if view.selected == 0 => self.order = Some(*order),
            Input::Select | Input::Back => self.declined |= matches!(order, Order::Install(_)),
            _ => return,
        }
        self.question = None;
        self.answer_boxes.clear();
    }

    pub fn active(&self) -> bool {
        self.page != Closed
    }

    pub fn testing_pad(&self) -> bool {
        self.question.is_none() && matches!(self.field(self.selected), Some(Field::TestPad))
    }

    pub fn editing(&self) -> bool {
        matches!(self.page, Edit(_))
    }

    /// La molette parcourt le sommaire sans appliquer un profil au passage.
    pub fn adjustable(&self) -> bool {
        self.page != Edit(Display) && self.field(self.selected).is_some_and(|field| !self.locked(field))
    }

    pub fn choosing_preset(&self) -> bool {
        self.question.is_none() && matches!(self.field(self.selected), Some(Field::Quality))
    }

    /// Une remise à zéro vaut aussi pour les réglages temporaires de la console.
    pub fn graphics_defaults(&self, input: Input) -> Option<Section> {
        match (input, self.page) {
            (Input::Defaults, Edit(page @ (Display | Light | Detail | Image | Distance))) if self.question.is_none() => Some(page),
            _ => None,
        }
    }

    fn locked(&self, field: Field) -> bool {
        match field {
            Field::Rays => self.no_rays,
            Field::Hardcore => self.hardcore.is_none(),
            Field::Smooth => !self.no_fsr3 && self.display.current.scale.upscaler() == Upscaler::Fsr3,
            _ => false,
        }
    }

    fn preset(&self) -> Option<Preset> {
        let mut display = self.display.current;
        if self.no_rays {
            display.rays = 0;
        }
        display.preset()
    }

    pub fn close(&mut self) {
        self.go(Closed);
    }

    pub fn open(&mut self, section: Section) -> bool {
        if section != Audio && !self.has_choices {
            return false;
        }
        self.go(Edit(section));
        if !Section::CATEGORIES.contains(&section) {
            self.from_display = Display.rows().iter().position(|f| matches!(f, Field::Link(s) if *s == section));
        }
        true
    }

    fn go(&mut self, page: Page) {
        self.page = page;
        self.from_display = None;
        self.selected = 0;
        self.question = None;
        self.answer_boxes.clear();
        self.declined = false;
        self.hot.clear();
        self.release();
    }

    fn field(&self, i: usize) -> Option<Field> {
        let Edit(section) = self.page else { return None };
        section.rows().get(i).copied()
    }

    fn ticks(&self, i: usize) -> usize {
        let value = match self.field(i) {
            Some(Field::Level(volume)) => volume.value(self.volumes.current),
            Some(Field::Sensitivity) => self.controls.current.position(),
            Some(Field::PadSpeed) => self.controls.current.pad.speed,
            Some(Field::DeadZone) => self.controls.current.pad.dead_zone * 2.0,
            Some(Field::Rumble) => self.controls.current.pad.rumble,
            _ => return 0,
        };
        (value * TICKS as f32).round() as usize
    }

    // Le clic ou Entrée parcourt les choix en boucle. Les flèches s'arrêtent
    // aux bornes, celles que l'écran d'origine matérialise en cachant une flèche.
    fn adjust(&mut self, step: Option<i32>) {
        let toggle = |value: bool| step.map_or(!value, |n| n > 0);
        match self.field(self.selected) {
            Some(field) if self.locked(field) => {}
            Some(Field::Link(section)) => {
                if step.is_none() {
                    let link = self.selected;
                    self.go(Edit(section));
                    self.from_display = Some(link);
                }
            }
            Some(Field::Quality) => {
                let display = &mut self.display.current;
                let rays = display.rays;
                if self.no_rays {
                    display.rays = 0;
                }
                display.adjust_preset(step);
                if self.no_rays {
                    display.rays = rays;
                }
            }
            Some(Field::Effect(effect)) => effect.adjust(&mut self.display.current.effects, step),
            Some(Field::InvertY) => self.controls.current.invert_y = toggle(self.controls.current.invert_y),
            Some(Field::TestPad) => {}
            Some(Field::Layout) => self.controls.current.pad.layout.adjust(step),
            Some(Field::ToggleAim) => self.controls.current.pad.toggle_aim = toggle(self.controls.current.pad.toggle_aim),
            Some(Field::Adaptive) => self.controls.current.pad.adaptive = toggle(self.controls.current.pad.adaptive),
            Some(Field::Vsync) => self.display.current.vsync = toggle(self.display.current.vsync),
            Some(Field::Interiors) => self.display.current.interiors = toggle(self.display.current.interiors),
            Some(Field::Smooth) => self.display.current.smooth = toggle(self.display.current.smooth),
            Some(Field::Tint) => self.display.current.tint = toggle(self.display.current.tint),
            Some(Field::Eye) => self.display.current.adaptive = toggle(self.display.current.adaptive),
            Some(Field::Lively) => self.display.current.lively = toggle(self.display.current.lively),
            Some(Field::Feet) => self.display.current.feet = toggle(self.display.current.feet),
            Some(Field::Hardcore) => self.hardcore = self.hardcore.map(toggle),
            Some(Field::Dismemberment) => self.display.current.dismemberment.adjust(step),
            Some(field @ (Field::WeaponMotion | Field::BodyMotion | Field::HitMotion)) => {
                crate::game::display::Display::adjust_motion(field.motion(&mut self.display.current), step);
            }
            Some(Field::Clouds) => self.display.current.clouds = toggle(self.display.current.clouds),
            Some(Field::Relief) => self.display.current.relief = toggle(self.display.current.relief),
            Some(Field::Limit) => self.display.current.adjust_limit(step),
            Some(Field::Scale) => self.display.current.scale.adjust(step),
            Some(Field::Textures) => {
                let before = self.display.current.texture_level();
                self.display.current.adjust_textures(step);
                self.ask_textures(before);
            }
            Some(Field::Models) => self.display.current.adjust_models(step),
            Some(Field::Grass) => self.display.current.adjust_grass(step),
            Some(Field::Rays) => self.display.current.adjust_rays(step),
            Some(Field::Fsr) if self.no_fsr3 => {
                // Tant qu'on ne change rien, conserver le choix de la machine d'origine.
                let mut visible = self.display.current.scale.without_memory();
                let on = visible.upscaler() == Upscaler::Fsr1;
                if toggle(on) != on {
                    visible.set_upscaler(if on { Upscaler::Plain } else { Upscaler::Fsr1 });
                    self.display.current.scale = visible;
                }
            }
            Some(Field::Fsr) => self.display.current.scale.adjust_upscaler(step),
            Some(_) => {
                if let Some(n) = step {
                    let tick = (self.ticks(self.selected) as i32).saturating_add(n).clamp(0, TICKS as i32);
                    self.input(Input::Set(self.selected, tick as usize));
                }
            }
            None => {}
        }
    }

    /// Depuis le sommaire, rétablir l'ensemble des graphismes. Ailleurs, ne reprendre
    /// que les lignes visibles, jamais la limite de mémoire renseignée dans l'INI.
    fn restore(&mut self, section: Section) {
        let defaults = self.display.defaults;
        let d = &mut self.display.current;
        let old = *d;
        let fx = defaults.effects;
        match section {
            Audio => self.volumes.current = self.volumes.defaults,
            Controls => self.controls.current = self.controls.defaults,
            Gameplay => d.take_gameplay(defaults),
            Distance => d.take_distance(defaults),
            Display => {
                *d = defaults;
                d.take_gameplay(old);
                d.texture_memory = old.texture_memory;
            }
            Section::Screen => {
                d.vsync = defaults.vsync;
                d.limit = defaults.limit;
                d.scale = defaults.scale;
                d.smooth = defaults.smooth;
            }
            Detail => {
                d.set_textures(defaults.texture_level());
                d.models = defaults.models;
                d.relief = defaults.relief;
                d.effects.normals = fx.normals;
                d.effects.materials = fx.materials;
                d.effects.skin = fx.skin;
            }
            Light => {
                d.rays = defaults.rays;
                d.effects.shadows = fx.shadows;
                d.effects.lamps = fx.lamps;
                d.effects.ao = fx.ao;
                d.effects.air = fx.air;
                d.effects.bounce = fx.bounce;
                d.effects.reflections = fx.reflections;
            }
            Image => {
                d.tint = defaults.tint;
                d.adaptive = defaults.adaptive;
                d.effects.exposure = fx.exposure;
                d.effects.bloom = fx.bloom;
            }
        }
        if self.no_rays {
            d.rays = old.rays;
        }
    }

    pub fn input(&mut self, input: Input) {
        if self.question.is_some() {
            return self.answer(input);
        }
        match (self.page, input) {
            (Closed, Input::Open) => self.go(Categories),
            (Categories, Input::Select) => {
                self.open(Section::CATEGORIES[self.selected]);
            }
            (Categories, Input::Back) => self.close(),
            (Edit(section), Input::Back) => {
                if let Some(link) = self.from_display {
                    self.go(Edit(Display));
                    self.selected = link;
                } else {
                    self.go(Categories);
                    self.selected = section as usize;
                }
            }
            (page, Input::Move(n)) => {
                let count = match page {
                    Closed => return,
                    Categories if self.has_choices => Section::CATEGORIES.len(),
                    Categories => 1,
                    Edit(section) => section.rows().len(),
                };
                self.selected = (self.selected + n.rem_euclid(count as i32) as usize) % count;
            }
            (Edit(_), Input::Select) => self.adjust(None),
            (Edit(_), Input::Adjust(n)) if n != 0 => self.adjust(Some(n)),
            (Edit(_), Input::Set(i, tick)) => {
                let value = tick.min(TICKS) as f32 / TICKS as f32;
                match self.field(i) {
                    Some(Field::Level(volume)) => volume.set(&mut self.volumes.current, value),
                    Some(Field::Sensitivity) => self.controls.current.set_position(value),
                    Some(Field::PadSpeed) => self.controls.current.pad.speed = value,
                    Some(Field::DeadZone) => self.controls.current.pad.dead_zone = value * 0.5,
                    Some(Field::Rumble) => self.controls.current.pad.rumble = value,
                    _ => return,
                }
                self.selected = i;
            }
            (Edit(section), Input::Defaults) => self.restore(section),
            _ => {}
        }
    }

    fn hit(&self, pos: [f32; 2]) -> Option<(Rect, Hit)> {
        self.hot.iter().copied().find(|(rect, _)| rect.contains(pos))
    }

    fn at(i: usize, rect: Rect, x: f32) -> Input {
        let fraction = ((x - rect.x) / rect.width.max(1.0)).clamp(0.0, 1.0);
        Input::Set(i, (fraction * TICKS as f32).round() as usize)
    }

    pub fn hover(&mut self, pos: [f32; 2]) -> Option<Input> {
        if let Some((_, view)) = &mut self.question {
            if let Some(&(_, i)) = self.answer_boxes.iter().find(|(rect, _)| rect.contains(pos)) {
                view.selected = i;
            }
            return None;
        }
        if let Some((i, rect)) = self.drag {
            return Some(Self::at(i, rect, pos[0]));
        }
        self.hovered = self.hit(pos).map(|(_, hit)| hit);
        if let Some(Hit::Category(i) | Hit::Row(i) | Hit::Gauge(i) | Hit::Arrow(i, _)) = self.hovered {
            self.selected = i;
        }
        None
    }

    pub fn click(&mut self, pos: [f32; 2]) -> Option<Input> {
        if self.question.is_some() {
            self.hover(pos);
            return self.answer_boxes.iter().any(|(rect, _)| rect.contains(pos)).then_some(Input::Select);
        }
        let (rect, hit) = self.hit(pos)?;
        match hit {
            Hit::Category(i) => {
                self.selected = i;
                Some(Input::Select)
            }
            Hit::Back => Some(Input::Back),
            Hit::Defaults => Some(Input::Defaults),
            Hit::Row(i) => {
                self.selected = i;
                self.field(i).filter(|field| !field.gauge() && !self.locked(*field)).map(|_| Input::Select)
            }
            Hit::Arrow(i, delta) => {
                self.selected = i;
                Some(Input::Adjust(delta))
            }
            Hit::Gauge(i) => {
                self.drag = Some((i, rect));
                Some(Self::at(i, rect, pos[0]))
            }
        }
    }

    pub fn release(&mut self) {
        self.drag = None;
        self.hovered = None;
    }
}

pub(super) struct Panel {
    categories: TileId,
    container: TileId,
    header: Option<TileId>,
    headings: [String; Section::ALL.len()],
    labels: Vec<TileId>,
    list: List,
    pages: [Vec<Row>; Section::ALL.len()],
    shown: Option<Section>,
    values: [String; 2],
    /// Le libellé de la ligne des textures, que suit l'avancement d'une installation.
    textures: String,
    back: TileId,
    defaults: TileId,
    targets: std::collections::HashMap<TileId, Hit>,
}

impl Panel {
    /// Le texte de la dernière ligne tient-il dans le cadre de la liste ?
    #[cfg(test)]
    pub(super) fn fits(&self, tiles: &Tiles) -> bool {
        let Some(&last) = self.list.items.last() else { return false };
        let Some(text) = tiles.find(last, "listitemtext") else { return false };
        tiles.num(last, "_y") + tiles.num(text, "y") + tiles.num(text, "height") <= tiles.num(self.container, "height")
    }

    pub(super) fn build(tiles: &mut Tiles, root: TileId, esm: &EsmContents) -> Option<Self> {
        let categories = tiles.find(root, "settings_container")?;
        let container = tiles.find(root, "options_container")?;
        let header = tiles.find(root, "controls_header");
        let headings = Section::ALL.map(|s| {
            let (key, label) = s.heading();
            esm.text(key, label).to_owned()
        });
        let back = tiles.find(root, "main_back_button")?;
        let defaults = tiles.find(root, "main_defaults_button")?;
        tiles.set(back, "string", esm.text("sBack", "Retour"));
        tiles.set(defaults, "string", esm.text("sDefaults", "Par défaut"));
        // Les deux boutons partagent une largeur fixe. Une traduction sur deux
        // lignes empiéterait sur le bouton suivant. Laisser le XML mesurer son texte.
        let width = tiles.num(defaults, "_fixedwidth");
        if width > 0.0 {
            tiles.set(defaults, "_fixedwidth", 0.0);
            let needed = tiles.num(defaults, "width").max(tiles.num(back, "width"));
            tiles.set(defaults, "_fixedwidth", width.max(needed.ceil()));
        }
        // Si la police est plus haute, les marges des deux cibles se recouvrent.
        let spacing = tiles.num(back, "_y") - tiles.num(defaults, "_y");
        let overlap = tiles.num(defaults, "height") - spacing;
        if spacing > 0.0 && overlap > 0.0 {
            let margin = (tiles.num(defaults, "_verbuf") - overlap).max(0.0);
            tiles.set(defaults, "_verbuf", margin);
        }
        let mut list = List::new(tiles, container, "lb_meter_template");
        let pages =
            Section::ALL.map(|section| section.rows().iter().map(|field| field.row(esm)).collect::<Vec<_>>());
        list.fill(tiles, &pages[Audio as usize], 0);
        if list.items.len() != Audio.rows().len() {
            return None;
        }
        // Un menu simplifié sans sélecteur garde le son accessible.
        let has_choices = if let Some(test) = tiles.instantiate(container, "lb_toggle_template") {
            tiles.remove(test);
            true
        } else {
            false
        };
        let mut labels = Vec::new();
        for section in Section::CATEGORIES {
            if section != Audio && !has_choices {
                break;
            }
            let id = tiles.instantiate(categories, "lb_item_template")?;
            tiles.set(id, "string", headings[section as usize].as_str());
            if let Some(text) = tiles.find(id, "listitemtext") {
                tiles.set(text, "y", 5.);
            }
            tiles.set(id, "listindex", labels.len());
            tiles.set(id, "_enabled", true);
            labels.push(id);
        }
        // La liste est alignée à droite. Garder ses marges même si la traduction
        // de « Commandes » dépasse la largeur prévue par le XML.
        let mut width = tiles.num(categories, "width");
        for &id in &labels {
            if let Some(text) = tiles.find(id, "listitemtext") {
                let x = tiles.num(text, "x");
                let margin = x.min(tiles.num(id, "width") - x).max(0.0);
                width = width.max(tiles.num(text, "width") + 2.0 * margin);
            }
        }
        tiles.set(categories, "width", width.ceil());
        let values = [esm.text("sNo", "Non").to_owned(), esm.text("sYes", "Oui").to_owned()];
        Some(Self {
            categories,
            container,
            header,
            headings,
            labels,
            list,
            pages,
            textures: esm.text("sTextureSize", "Textures").to_owned(),
            values,
            back,
            defaults,
            shown: None,
            targets: Default::default(),
        })
    }

    /// « Oui » puis « Non ».
    pub(super) fn answers(&self) -> [String; 2] {
        let [no, yes] = self.values.clone();
        [yes, no]
    }

    pub(super) fn has_choices(&self) -> bool {
        self.labels.len() > 1
    }

    fn show(&mut self, tiles: &mut Tiles, section: Section, selected: usize) {
        let rows = &self.pages[section as usize];
        self.list.fill(tiles, rows, selected);
        if self.shown == Some(section) {
            return;
        }
        // Changer de rubrique libère puis réutilise les identifiants de tuiles.
        self.shown = Some(section);
        self.targets.clear();
        let mut wrapped = false;
        for (i, &row) in self.list.items.iter().enumerate() {
            self.targets.insert(row, Hit::Row(i));
            let field = section.rows()[i];
            let toggle = (!field.gauge()).then(|| tiles.find(row, "lb_toggle_value")).flatten();
            if let Some(value) = toggle {
                // Garder les flèches au même endroit quand la valeur change.
                let samples: &[&str] = match field {
                    Field::Layout => &LAYOUTS,
                    Field::TestPad => &["DualSense", "DualShock"],
                    Field::Quality => &[CUSTOM, "Original"],
                    Field::Effect(Fx::Sky) => &["Atmosphère", "Original"],
                    Field::Effect(Fx::Skin) => &["Éteinte", "Faible", "Élevée", "Ultra"],
                    Field::Effect(Fx::Shadows) => &["4096", "Éteintes"],
                    Field::Effect(Fx::Ao | Fx::Bloom | Fx::Exposure | Fx::Wind) => &["200 %"],
                    Field::Fsr => &["FSR 1 (repli)", "Natif (repli)"],
                    Field::Smooth => &["Avec FSR 3"],
                    Field::Limit => &[UNLIMITED, "360"],
                    Field::Scale => &["100 %", "85 %"],
                    Field::Textures => &["512 max."],
                    Field::Models => &MODEL_QUALITY,
                    Field::Dismemberment => &DISMEMBERMENT,
                    Field::Grass => &GRASS,
                    Field::Rays => &["Indisponible", "Complet"],
                    Field::WeaponMotion | Field::BodyMotion | Field::HitMotion => &MOTION,
                    _ => &[self.values[0].as_str(), self.values[1].as_str()],
                };
                let mut space = tiles.num(row, "user4");
                for &sample in samples {
                    tiles.set(row, "user0", sample);
                    space = space.max(tiles.num(value, "width") / 2.0);
                }
                tiles.set(row, "user4", space.ceil());
                // Avec une police large, l'espacement requis par « Normale »
                // peut repousser la flèche droite hors du cadre de sélection.
                if let Some(right) = tiles.find(row, "lb_toggle_right") {
                    let width = tiles.num(row, "width");
                    let arrow = tiles.num(right, "width");
                    let over = tiles.num(right, "x") + 2.0 * arrow - width;
                    if width > 0.0 && over > 0.0 {
                        tiles.set(value, "_x", tiles.num(value, "_x") - over);
                    }
                }
            }
            let (area, left, right) = if !field.gauge() {
                (("lb_toggle_value", Hit::Row(i)), "lb_toggle_left", "lb_toggle_right")
            } else {
                (("lb_meter_hotrect", Hit::Gauge(i)), "lb_meter_left", "lb_meter_right")
            };
            // Faire passer un long libellé sur deux lignes avant la première flèche.
            if let Some(text) = tiles.find(row, "listitemtext")
                && let Some(left) = tiles.find(row, left)
            {
                let room = tiles.num(left, "x") - 2.0 * tiles.num(text, "x");
                if room > 0.0 && tiles.num(text, "width") > room {
                    let height = tiles.num(text, "height");
                    tiles.set(text, "wrapwidth", room);
                    if let Some(value) = toggle {
                        let extra = (tiles.num(text, "height") - height).max(0.0);
                        tiles.set(value, "_y", tiles.num(value, "_y") + extra / 2.0);
                    }
                    wrapped = true;
                }
            }
            for (name, hit) in [area, (left, Hit::Arrow(i, -1)), (right, Hit::Arrow(i, 1))] {
                if let Some(id) = tiles.find(row, name) {
                    if matches!(field, Field::TestPad) && matches!(hit, Hit::Arrow(..)) {
                        tiles.set(id, "visible", false);
                        continue;
                    }
                    self.targets.insert(id, hit);
                }
            }
        }
        if wrapped {
            self.list.fill(tiles, rows, selected);
        }
    }

    pub(super) fn update(&mut self, tiles: &mut Tiles, root: TileId, state: &Options) {
        let categories = state.page == Categories && state.question.is_none();
        // La boîte de message n'a pas de fond : la liste se lirait au travers.
        let listed = state.editing() && state.question.is_none();
        for (id, active) in [(self.categories, categories), (self.container, listed)] {
            tiles.set(id, "_alpha", if active { 255.0 } else { 0.0 });
            tiles.set(id, "_enabled", active);
        }
        tiles.set(self.back, "_alpha", if state.active() { 255.0 } else { 0.0 });
        tiles.set(self.back, "target", state.active());
        tiles.set(self.back, "mouseover", state.hovered == Some(Hit::Back));
        tiles.set(self.defaults, "mouseover", state.hovered == Some(Hit::Defaults));
        // Sur un écran étroit, le sommaire de droite empiéterait sur les flèches.
        if listed && tiles.num(self.container, "x") + tiles.num(self.container, "width") <= tiles.num(self.categories, "x") {
            tiles.set(self.categories, "_alpha", 255.);
        }
        if let Some(header) = self.header {
            let visible = listed && !matches!(state.page, Edit(Audio | Controls | Gameplay));
            tiles.set(header, "visible", visible);
            if visible && let Edit(section) = state.page {
                let name = &self.headings[section as usize];
                let fx = state.display.current.effects;
                let title = match state.field(state.selected) {
                    Some(Field::Relief) if !fx.normals => "Relief du terrain seul".to_owned(),
                    Some(Field::Clouds) if fx.sky == crate::game::sky::SkyMode::Original => {
                        "Ciel Atmosphère requis".to_owned()
                    }
                    _ if section == Display => name.clone(),
                    _ => format!("{name}  /  {}", state.preset().map_or(CUSTOM, Preset::label)),
                };
                tiles.set(header, "font", 7);
                tiles.set(header, "string", title);
            }
        }
        if state.active() {
            let height = tiles.num(root, "_item_height").max(1.0);
            tiles.set(self.categories, "height", height * self.labels.len() as f32);
            tiles.set(self.categories, "_selected_height", height);
            tiles.set(self.categories, "_highlight_y", state.selected as f32 * height);
            for (i, &id) in self.labels.iter().enumerate() {
                tiles.set(id, "_y", i as f32 * height);
                let parent = if state.from_display.is_some() { Edit(Display) } else { state.page };
                tiles.set(id, "_selected", (categories && i == state.selected)
                    || matches!(parent, Edit(section) if section as usize == i));
                tiles.set(id, "mouseover", categories && i == state.selected);
            }
        }
        if let Edit(section) = state.page {
            let axis = match section {
                Audio => "user3",
                Controls => "user4",
                Display | Distance | Section::Screen | Detail | Light | Image => "user2",
                Gameplay => "user1",
            };
            tiles.set(root, "_center_x", tiles.num(root, axis));
            self.show(tiles, section, state.selected);
            for (i, &row) in self.list.items.iter().enumerate() {
                let field = section.rows()[i];
                let arrows = match field {
                    Field::Link(_) => 1,
                    Field::Quality => {
                        let profile = state.preset();
                        tiles.set(row, "user0", profile.map_or(CUSTOM, Preset::label));
                        match profile {
                            Some(Preset::Original) => 2,
                            Some(Preset::Ultra) => 0,
                            _ => 1,
                        }
                    }
                    Field::Effect(effect) => {
                        let (value, arrows) = effect.value(state.display.current.effects);
                        tiles.set(row, "user0", value);
                        i32::from(arrows)
                    }
                    Field::Rays if state.no_rays => {
                        tiles.set(row, "user0", "Indisponible");
                        1
                    }
                    Field::Smooth if state.locked(field) => {
                        tiles.set(row, "user0", "Avec FSR 3");
                        1
                    }
                    Field::Models => {
                        let level = state.display.current.models;
                        tiles.set(row, "user0", MODEL_QUALITY[level as usize]);
                        match level {
                            0 => 2,
                            3 => 0,
                            _ => 1,
                        }
                    }
                    Field::Dismemberment => {
                        let mode = state.display.current.dismemberment;
                        tiles.set(row, "user0", DISMEMBERMENT[mode as usize]);
                        2 - mode as i32
                    }
                    Field::Grass => {
                        let level = state.display.current.grass;
                        tiles.set(row, "user0", GRASS[level as usize]);
                        2 - i32::from(level)
                    }
                    field @ (Field::WeaponMotion | Field::BodyMotion | Field::HitMotion) => {
                        let level = *field.motion(&mut { state.display.current });
                        tiles.set(row, "user0", MOTION[usize::from(level)]);
                        match level {
                            0 => 2,
                            3 => 0,
                            _ => 1,
                        }
                    }
                    Field::Rays => {
                        let level = state.display.current.rays;
                        tiles.set(row, "user0", RAYS[level as usize]);
                        match level {
                            0 => 2,
                            3 => 0,
                            _ => 1,
                        }
                    }
                    Field::Textures => {
                        let level = state.display.current.texture_level();
                        tiles.set(row, "user0", format!("{} max.", TEXTURE_SIZES[level as usize]));
                        if let Some(text) = tiles.find(row, "listitemtext") {
                            let label = match state.high_res.progress {
                                Some(percent) => format!("Textures ({percent} %)"),
                                None => self.textures.clone(),
                            };
                            tiles.set(text, "string", label);
                        }
                        match level {
                            0 => 2,
                            3 => 0,
                            _ => 1,
                        }
                    }
                    Field::Scale => {
                        let percent = state.display.current.scale.percent();
                        tiles.set(row, "user0", format!("{percent} %"));
                        match percent {
                            50 => 2,
                            100 => 0,
                            _ => 1,
                        }
                    }
                    Field::Fsr => {
                        let scale = state.display.current.scale;
                        let (text, arrows) = match scale.upscaler() {
                            Upscaler::Plain => (self.values[0].as_str(), 2),
                            Upscaler::Fsr1 if state.no_fsr3 => ("FSR 1", 0),
                            Upscaler::Fsr1 => ("FSR 1", 1),
                            Upscaler::Fsr3 if state.no_fsr3 && scale.percent() == 100 => ("Natif (repli)", 2),
                            Upscaler::Fsr3 if state.no_fsr3 => ("FSR 1 (repli)", 0),
                            Upscaler::Fsr3 => ("FSR 3", 0),
                        };
                        tiles.set(row, "user0", text);
                        arrows
                    }
                    Field::Limit => {
                        let display = state.display.current;
                        let limit = display.limit;
                        tiles.set(
                            row,
                            "user0",
                            if limit == 0 { UNLIMITED.to_string() } else { limit.to_string() },
                        );
                        if limit == 0 {
                            2
                        } else if display.at_max() {
                            0
                        } else {
                            1
                        }
                    }
                    Field::Layout => {
                        let i = state.controls.current.pad.layout as usize;
                        tiles.set(row, "user0", LAYOUTS[i]);
                        if i == 0 { 2 } else if i + 1 == LAYOUTS.len() { 0 } else { 1 }
                    }
                    Field::TestPad => {
                        tiles.set(row, "user0", state.pad_name.unwrap_or("Aucune"));
                        1
                    }
                    item @ (Field::InvertY | Field::ToggleAim | Field::Adaptive | Field::Vsync | Field::Interiors | Field::Smooth | Field::Tint | Field::Eye | Field::Lively | Field::Feet | Field::Clouds | Field::Relief | Field::Hardcore) => {
                        let on = match item {
                            Field::InvertY => state.controls.current.invert_y,
                            Field::Adaptive => state.controls.current.pad.adaptive,
                            Field::ToggleAim => state.controls.current.pad.toggle_aim,
                            Field::Interiors => state.display.current.interiors,
                            Field::Smooth => state.display.current.smooth,
                            Field::Tint => state.display.current.tint,
                            Field::Eye => state.display.current.adaptive,
                            Field::Lively => state.display.current.lively,
                            Field::Feet => state.display.current.feet,
                            Field::Hardcore => state.hardcore.unwrap_or(false),
                            Field::Clouds => state.display.current.clouds,
                            Field::Relief => state.display.current.relief,
                            _ => state.display.current.vsync,
                        };
                        tiles.set(row, "user0", self.values[usize::from(on)].as_str());
                        if on { 0 } else { 2 }
                    }
                    _ => {
                        let n = state.ticks(i);
                        tiles.set(row, "user0", n);
                        if n == 0 {
                            2
                        } else if n == TICKS {
                            0
                        } else {
                            1
                        }
                    }
                };
                tiles.set(row, "user2", arrows);
                tiles.set(row, "_selected", i == state.selected);
                tiles.set(row, "mouseover", i == state.selected && !state.locked(field));
            }
        }
    }

    pub(super) fn targets(&self, hot: &[HotSpot], state: &mut Options) {
        state.hot.clear();
        if state.question.is_some() {
            return;
        }
        let editing = state.editing();
        state.hot.extend(hot.iter().filter_map(|s| {
            let hit = if s.tile == self.back {
                Hit::Back
            } else if !editing {
                Hit::Category(self.labels.iter().position(|&id| s.tile == id)?)
            } else if s.tile == self.defaults {
                Hit::Defaults
            } else {
                *self.targets.get(&s.tile)?
            };
            Some((s.rect, hit))
        }));
    }
}
