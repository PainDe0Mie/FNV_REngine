//! Une manette locale, branchée avant ou pendant la partie. Les commandes
//! discrètes empruntent les mêmes chemins que le clavier dans chaque menu.

mod input;
mod sdl;

use crate::game::{controls::Gamepad, lockpick::Event as Pick};
use crate::{ActiveEventLoop, App, KeyCode, Screen, game::vats::in_hand, render::camera::MOUSE_SENSITIVITY};
use input::{Context, Frame, Input, Sample};
use std::cell::OnceCell;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum TriggerMode {
    #[default]
    Off,
    Ready,
    Aiming,
    Jammed,
}

impl TriggerMode {
    fn packet(self) -> [u8; 47] {
        // DS5EffectsState_t de SDL2. Seuls les champs de R2 (10) et L2 (21)
        // sont autorisés, sans toucher aux diodes, au micro ni au haut-parleur.
        let mut packet = [0; 47];
        packet[0] = 0x04 | 0x08;
        let (right, left) = match self {
            Self::Off => ([5, 0, 0], [5, 0, 0]),
            Self::Jammed => ([1, 90, 64], [5, 0, 0]),
            Self::Ready => ([1, 48, 72], [1, 28, 36]),
            Self::Aiming => ([1, 48, 96], [1, 28, 36]),
        };
        packet[10..13].copy_from_slice(&right);
        packet[21..24].copy_from_slice(&left);
        packet
    }
}

#[derive(Default)]
pub(super) struct Pad {
    driver: OnceCell<Option<sdl::Driver>>,
    input: Input,
    frame: Frame,
    test_until: Option<Instant>,
}

impl Pad {
    fn read(&mut self) -> Option<(Sample, &'static str)> {
        self.driver.get_or_init(|| {
            let driver = sdl::Driver::load();
            if driver.is_none() {
                eprintln!("[Manette] SDL2 indisponible. Le clavier et la souris restent disponibles.");
            }
            driver
        });
        let driver = self.driver.get_mut()?.as_mut()?;
        Some((driver.read()?, driver.name))
    }

    pub fn test(&mut self, settings: Gamepad) {
        let Some(Some(driver)) = self.driver.get_mut() else { return };
        if settings.rumble > 0. {
            let level = (36000. * settings.rumble) as u16;
            driver.pulse(level, level / 2, 300);
        }
        if settings.adaptive {
            driver.triggers(TriggerMode::Ready);
        }
        self.test_until = Some(Instant::now() + Duration::from_millis(850));
    }

    pub(super) fn stop(&mut self) {
        self.test_until = None;
        if let Some(Some(driver)) = self.driver.get_mut() {
            driver.stop();
        }
    }

    pub fn pulse(&mut self, strength: f32, low: u16, high: u16, ms: u32) {
        if strength > 0.
            && self.input.context == Some(Context::World)
            && let Some(Some(driver)) = self.driver.get_mut()
        {
            driver.pulse((low as f32 * strength) as u16, (high as f32 * strength) as u16, ms);
        }
    }

    // Suivre les trois événements déjà entendus. Déplacer l'épingle ne révèle rien.
    fn pick_pulse(&self, event: Pick, level: f32) -> Option<(u16, u16, u32)> {
        if self.input.context != Some(Context::Lock) || !self.frame.turn_lock || !level.is_finite() || level <= 0. {
            return None;
        }
        let (low, high, ms) = match event {
            Pick::Stopped => (16000., 0., 55),
            Pick::PinBroke => (18000., 42000., 90),
            Pick::Unlocked => (30000., 11000., 75),
            _ => return None,
        };
        let level = level.min(1.);
        Some(((low * level) as u16, (high * level) as u16, ms))
    }

    pub(super) fn pick_event(&mut self, event: Pick, level: f32) {
        if let Some((low, high, ms)) = self.pick_pulse(event, level)
            && let Some(Some(driver)) = self.driver.get_mut()
        {
            driver.pulse(low, high, ms);
        }
    }

    fn pick_trigger(&self, adaptive: bool, strain: f32) -> TriggerMode {
        if adaptive && self.input.turning_with_trigger() && strain > 0. {
            TriggerMode::Jammed
        } else {
            TriggerMode::Off
        }
    }

    /// Le clic droit arrête la course au clic comme L2. Un bouton tenu reste tenu.
    pub(super) fn cancel_sprint_click(&mut self) {
        if std::mem::take(&mut self.input.sprinting) {
            self.frame.run = false;
        }
    }

    pub fn motion(&self) -> ([f32; 2], bool, bool) {
        (self.frame.movement, self.frame.jump, self.frame.run)
    }

    /// Nage et vol libre. Ctrl et le clic maintenu ne comptent que pour une descente.
    pub fn rise(&self, space: bool, ctrl: bool) -> f32 {
        let down = ctrl || self.frame.descend;
        (f32::from(space) - f32::from(down) + f32::from(self.frame.jump)).min(1.)
    }

    pub fn lock(&self) -> (Option<f32>, bool) {
        (self.frame.pin, self.frame.turn_lock)
    }

    /// Une gâchette tenue à une table de casino : `1` monte la mise, `-1` la baisse.
    pub fn bet(&self) -> i32 {
        self.frame.bet
    }

    pub fn binding_hotkey(&self) -> bool {
        self.frame.binding
    }

    pub fn pointed_hotkey(&self) -> Option<KeyCode> {
        self.frame.pointed
    }

    pub fn firing(&self) -> bool {
        self.frame.fire
    }

    pub fn aiming(&self) -> bool {
        self.frame.aim
    }
}

impl App {
    pub(super) fn keyboard_hints(&mut self) {
        if !self.console.open && self.window.as_ref().is_some_and(|w| w.has_focus()) {
            self.menu.button_hints(None);
        }
    }

    fn pad_note_key(&self, key: KeyCode) -> KeyCode {
        // Y ou triangle affiche la transcription. Ne jamais valider une boîte par Espace.
        if key == KeyCode::Delete && self.menu.ask.is_none() && self.menu.mending.is_none()
            && self.menu.dropping.is_none() && self.selected_note().is_some()
        {
            return KeyCode::Space;
        }
        key
    }

    // Un pilote peut transmettre un chiffre au clavier et la même croix à SDL.
    // L'appui a déjà servi, son relâchement ne doit pas servir une seconde fois.
    pub(crate) fn guard_pad_hotkey(&mut self) {
        if self.pressed.iter().any(|&k| crate::quick::slot(k).is_some() || matches!(k, KeyCode::KeyR | KeyCode::Digit2)) {
            self.pad.input.cancel_hotkey();
            self.pad.frame.pointed = None;
            self.pad.frame.binding = false;
        }
    }

    // À la liaison, ne pas utiliser l'objet sous le curseur. Se fier aux
    // touches tenues : la roue peut rester dessinée après le relâchement.
    pub(crate) fn interrupt_binding(&mut self) -> bool {
        let view = self.menu.pipboy_view();
        let binding = self.menu.quick.seen.is_some_and(|(v, _)| (v.tab, v.sub) == (view.tab, view.sub))
            && (self.pad.binding_hotkey() || self.pressed.iter().any(|&k| crate::quick::slot(k).is_some()));
        if binding {
            self.pad.input.cancel_hotkey();
        }
        binding
    }

    pub(crate) fn can_use_quick_item(&self) -> bool {
        self.menu.screen == Screen::Playing && self.pad_context() == Context::World
    }

    fn pad_context(&self) -> Context {
        let panel = if self.menu.options.active() {
            Context::Options
        } else if self.menu.screen == Screen::Pipboy && self.menu.ask.is_some() {
            // Le défilement de la carte ne doit pas changer la réponse au voyage, ni l'inverse.
            Context::Menu
        } else if self.menu.vats.is_some() {
            Context::Vats
        } else if self.saves.browsing() {
            Context::Menu
        } else if let Some(repair) = &self.menu.mending {
            Context::Repair { merchant: repair.merchant != 0 }
        } else if self.menu.screen == Screen::Pipboy {
            // Le déplacement dans le sac ne doit pas se répéter sur la quantité à jeter.
            if self.menu.dropping.is_some() { Context::DropAmount } else { Context::Pipboy }
        } else if self.name_entry.is_some() {
            Context::Name
        } else if self.picking.is_some() {
            Context::Lock
        } else if self.menu.start_menu_root() {
            // Une direction maintenue ne passe pas des menus à leurs sous-pages, ni l'inverse.
            Context::StartMenu
        } else if self.gambling.is_some() && self.message_box.is_none() {
            Context::Casino
        } else if self.choice.is_some() || self.levelup.is_some() || self.mirror.is_some() || self.vigor.is_some() {
            Context::Creation
        } else if self.menu.barter.as_ref().is_some_and(|b| b.choosing_quantity())
            || self.menu.exchange.as_ref().is_some_and(|e| e.choosing_quantity())
        {
            Context::TradeAmount
        } else if self.menu.barter.is_some() || self.menu.exchange.is_some() {
            Context::Trade
        } else if self.menu.screen == Screen::Playing && self.menu.wheel.is_some() {
            Context::Companion
        } else if self.menu.screen == Screen::Playing && self.menu.bench.as_ref().is_some_and(|b| b.choosing_quantity()) {
            Context::RecipeAmount
        } else if self.menu.screen != Screen::Playing || self.talk_menu_open() || !self.world_loaded {
            Context::Menu
        } else if self.in_control() {
            Context::World
        } else {
            Context::Wake
        };
        // Une direction tenue sur la carte ou dans une liste ne répond pas à la question.
        match panel {
            Context::Options if self.menu.options.question().is_some() => Context::TextureQuestion,
            Context::Menu | Context::Pipboy if self.menu.ask.is_some() => Context::TravelQuestion,
            Context::Trade if self.menu.barter.as_ref().is_some_and(|b| b.question().is_some()) => Context::TradeQuestion,
            _ => panel,
        }
    }

    pub(super) fn suspend_pad(&mut self) {
        if self.pad.firing() && !self.mouse_fire {
            self.let_go();
        }
        self.pad.input = Input::default();
        self.pad.frame = Frame::default();
        self.pad.stop();
    }

    fn pipboy_pad_key(&mut self, key: KeyCode) -> Option<KeyCode> {
        use crate::game::pipboy::status;
        let view = self.menu.pipboy_view();
        if (view.tab, view.sub) != (0, 0) || self.menu.ask.is_some() || self.menu.mending.is_some() || self.menu.dropping.is_some() {
            return Some(key);
        }
        // Sur Radiations, A au clavier prend un RadAway. LB/L1 reste la rubrique
        // précédente, même ici. Les deux remèdes de chaque ligne sont sur X et Y.
        match (view.row, key) {
            (status::RADIATION, KeyCode::KeyA) => {
                if self.menu.next_pipboy_sub_tab(-1) {
                    self.audio.play_interface("uipipboytab");
                }
                None
            }
            (status::RADIATION, KeyCode::KeyR) => Some(KeyCode::KeyA),
            (status::RADIATION, KeyCode::Delete) => Some(KeyCode::KeyX),
            (status::CONDITION, KeyCode::KeyR) => Some(KeyCode::KeyS),
            (status::CONDITION, KeyCode::Delete) => Some(KeyCode::KeyE),
            _ => Some(key),
        }
    }

    pub(super) fn poll_pad(&mut self, event_loop: &ActiveEventLoop, dt: f32) {
        if self.opts.headless()
            || self.console.open
            || self.menu.screen == Screen::Loading
            || !self.window.as_ref().is_some_and(|w| w.has_focus())
        {
            self.suspend_pad();
            return;
        }
        let Some((sample, name)) = self.pad.read() else {
            self.menu.button_hints(None);
            self.menu.options.pad_name = match self.pad.driver.get() {
                Some(None) => Some("Sans SDL2"),
                _ => None,
            };
            self.suspend_pad();
            return;
        };
        self.menu.options.pad_name = Some(name);
        self.guard_pad_hotkey();
        let context = self.pad_context();
        let view = self.menu.pipboy_view();
        self.pad.input.item = (context == Context::Pipboy && self.world_loaded && view.tab == 1
            && self.menu.ask.is_none() && self.menu.mending.is_none() && self.menu.dropping.is_none())
            .then(|| (view.sub, view.row, self.menu.quick.visible_form(view)));
        let settings = self.menu.options.controls.current;
        let mut frame = if context == Context::Pipboy && self.menu.chart.is_some() && self.menu.ask.is_none() {
            self.pad.input.step_on_map(sample, settings.pad, dt)
        } else {
            self.pad.input.step(sample, context, settings.pad, dt)
        };
        let vigor = context == Context::Creation && self.menu.screen == Screen::Playing
            && self.vigor.is_some() && self.mirror.is_none() && self.levelup.is_none() && self.choice.is_none();
        frame.key = frame.key.or(self.pad.input.vigor_page(vigor, sample));
        // Désigner avant de valider, y compris si les deux gestes arrivent ensemble.
        if context == Context::Companion && let Some(wheel) = &mut self.menu.wheel
            && wheel.point_stick(&mut frame.wheel, self.pad.frame.wheel)
        {
            self.audio.play_interface("uimenufocus");
        }
        let was_firing = self.pad.firing();
        self.pad.frame = frame;
        if context != Context::World {
            // Laisser finir la brève impulsion du barillet tant que le joueur force.
            if !frame.turn_lock
                && (!self.menu.options.testing_pad() || self.pad.test_until.is_none_or(|end| Instant::now() >= end))
            {
                self.pad.stop();
            }
            if was_firing && !self.mouse_fire {
                self.let_go();
            }
        }
        if let Some(key) = frame.key {
            let closing = match self.menu.screen {
                Screen::Pause => matches!(key, KeyCode::Escape | KeyCode::Enter) && !self.saves.browsing(),
                Screen::Pipboy => key == KeyCode::Escape, // Valider peut lancer un voyage.
                _ => false,
            };
            let key = self.pad_note_key(key);
            match context {
                Context::Name if key == KeyCode::Enter => self.name_key(key, None, false),
                Context::Name => {
                    if let Some(name) = &mut self.name_entry {
                        input::edit_name(name, key);
                    }
                }
                Context::Creation if self.levelup.is_some() && key == KeyCode::Backspace => {
                    self.key_pressed(KeyCode::KeyE, event_loop);
                }
                Context::Pipboy => {
                    if let Some(key) = self.pipboy_pad_key(key) {
                        self.key_pressed(key, event_loop);
                    }
                }
                Context::Options | Context::TextureQuestion => self.option_key(key, false),
                Context::Casino => {
                    let key = self.table_button(key);
                    self.key_pressed(key, event_loop);
                }
                _ => self.key_pressed(key, event_loop),
            }
            // Un appui réel, y compris celui qui vient d'ouvrir le menu.
            self.menu.button_hints(Some(name));
            if self.loading.is_some() || event_loop.exiting() || self.pad_context() != context {
                if was_firing && !self.mouse_fire {
                    self.let_go();
                }
                self.suspend_pad();
                if closing && self.menu.screen == Screen::Playing && self.loading.is_none() && !event_loop.exiting() {
                    self.pad.input.resume_sticks(sample, settings.pad);
                }
                return;
            }
        }
        if frame.pan != [0.; 2] && self.menu.ask.is_none() {
            let row = self.menu.selection();
            if let Some(chart) = self.menu.chart.as_mut().filter(|c| !c.dragging) {
                chart.pan(row, frame.pan);
                self.menu.button_hints(Some(name));
            }
        }
        if frame.look != [0.; 2] && (context == Context::World || self.wake.is_some()) {
            let gain = if context == Context::World { self.stick_aiming_gain(dt) } else { self.aiming_gain() };
            let dx = frame.look[0] * gain;
            let dy = frame.look[1] * gain * if settings.invert_y { -1. } else { 1. };
            if let Some(wake) = &mut self.wake {
                wake.look(-dx, -dy);
            } else if let Some(renderer) = self.renderer.as_mut() {
                renderer.rotate_camera(dx / MOUSE_SENSITIVITY, dy / MOUSE_SENSITIVITY);
            }
        }
        if context == Context::World && frame.fire != was_firing && !self.mouse_fire {
            self.trigger(frame.fire);
        }
    }

    pub(super) fn pad_feedback(&mut self, before: f32) {
        if self.pad.test_until.is_some() && !self.menu.options.testing_pad() {
            self.pad.stop();
        }
        let Some(context @ (Context::World | Context::Lock)) = self.pad.input.context else { return };
        if self.pad_context() != context || self.loading.is_some() || self.console.open {
            return self.suspend_pad();
        }
        let settings = self.menu.options.controls.current.pad;
        if context == Context::Lock {
            let strain = self.picking.as_ref().map_or(0., |p| p.state.strain());
            let mode = self.pad.pick_trigger(settings.adaptive, strain);
            if let Some(Some(driver)) = self.pad.driver.get_mut() {
                driver.triggers(mode);
            }
            return;
        }
        if self.character.health < before {
            self.pad.pulse(settings.rumble, 52000, 18000, 155);
        }
        let machine = &self.scene.machine;
        let gun = settings.adaptive
            && machine.player().weapon_out
            && !self.player.swimming
            && !self.reloading()
            && self.scene.contents.weapons.get(&in_hand(machine)).is_some_and(|w| (3..=9).contains(&w.anim_type));
        let Some(Some(driver)) = self.pad.driver.get_mut() else { return };
        driver.triggers(if !gun {
            TriggerMode::Off
        } else if self.sights.held || self.pad.frame.aim {
            TriggerMode::Aiming
        } else {
            TriggerMode::Ready
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_turning_pad_feels_the_cylinder_stop_break_or_open() {
        let mut pad = Pad::default();
        let press = |pad: &mut Pad, buttons| {
            pad.frame = pad.input.step(Sample { buttons, ..Sample::default() }, Context::Lock, Gamepad::default(), 0.05);
        };
        press(&mut pad, 0);
        assert!(pad.pick_pulse(Pick::Stopped, 1.).is_none());
        press(&mut pad, 1); // A ou Croix
        assert!(pad.pick_trigger(true, 1.) == TriggerMode::Off);
        assert!(pad.pick_pulse(Pick::PinMoved, 1.).is_none());
        assert!(pad.pick_pulse(Pick::Turning, 1.).is_none());
        assert!(pad.pick_pulse(Pick::Stopped, 0.).is_none());
        assert_eq!(pad.pick_pulse(Pick::Stopped, 0.5), Some((8000, 0, 55)));
        assert_eq!(pad.pick_pulse(Pick::PinBroke, 0.5), Some((9000, 21000, 90)));
        assert_eq!(pad.pick_pulse(Pick::Unlocked, 0.5), Some((15000, 5500, 75)));
        press(&mut pad, 0);
        assert!(pad.pick_pulse(Pick::Unlocked, 1.).is_none());
    }

    #[test]
    fn the_right_trigger_only_resists_after_the_pin_starts_to_shake() {
        use crate::{formats::esm::Lock, game::lockpick::{ENTER, Lockpick}};
        let mut pick = Lockpick::new(1, Lock { level: 50, key: 0 }, 50, 0.5);
        pick.advance(ENTER, false);
        pick.lean(-80.);
        let mut app = App::new(crate::Options::default());
        let press = |app: &mut App, rt| {
            let mut s = Sample::default();
            s.axes[5] = rt;
            app.pad.frame = app.pad.input.step(s, Context::Lock, Gamepad::default(), 0.05);
        };
        press(&mut app, 32767); // R2 tenue à l'arrivée
        assert!(app.pad.pick_trigger(true, 0.5) == TriggerMode::Off);
        press(&mut app, 0);
        press(&mut app, 32767);
        assert!(app.pad.pick_trigger(true, pick.strain()) == TriggerMode::Off);
        assert_eq!(pick.advance(0.1, true), Some(Pick::Stopped));
        assert!(app.pad.pick_trigger(false, pick.strain()) == TriggerMode::Off);
        assert!(app.pad.pick_trigger(true, pick.strain()) == TriggerMode::Jammed);
        press(&mut app, 0);
        assert!(app.pad.pick_trigger(true, pick.strain()) == TriggerMode::Off);
        press(&mut app, 32767);
        app.suspend_pad();
        assert!(app.pad.pick_trigger(true, pick.strain()) == TriggerMode::Off);
    }

    #[test]
    fn opening_the_workbench_cancels_a_wound_up_blow() {
        use crate::formats::esm::{EsmContents, Weapon};
        use crate::game::{menu::Interface, tile::{Library, Tiles}};
        let mut files = Library::default();
        files.add_file("recipe_menu.xml", br#"<menu name="RecipeMenu">
            <rect name="rm_containerrect"><rect name="needs"><id>6</id></rect></rect>
            <rect name="rm_items_inventorylist"/><rect name="rm_itemstitle"/>
            <rect name="rm_madeatvariable"/><rect name="rm_skillrequirement"/>
            <rect name="rm_items_leftfilterarrow"/><rect name="rm_items_rightfilterarrow"/>
            <rect name="rm_buttonx"/><rect name="rm_buttonb"/>
        </menu>"#);
        let mut app = App::new(crate::Options::default());
        let mut data = EsmContents::default();
        data.weapons.insert(1, Weapon { anim_type: 1, ..Default::default() });
        app.menu.attach(Interface::new(Tiles::new(files), Default::default(), &data));
        app.scene.machine = crate::game::script::Machine::load(&data);
        app.scene.contents = std::sync::Arc::new(data);
        app.scene.machine.equip_weapon(1);
        app.pad.frame.fire = true;
        app.trigger(true);
        assert!(app.brawling() && !app.striking());
        app.open_bench(0);
        assert!(app.menu.bench.is_some());
        assert!(!app.striking(), "l'établi ne doit pas déclencher le coup");
        assert!(!app.unwind());
    }

    #[test]
    fn restoring_feedback_defaults_cancels_the_pad_test_on_its_own_row() {
        use crate::game::{menu::{Interface, options}, tile::{Library, Tiles}};
        let mut files = Library::default();
        files.add_file("start_menu.xml", br#"<menu name="StartMenu">
            <rect name="settings_container"/><rect name="options_container"/>
            <rect name="main_back_button"/><rect name="main_defaults_button"/>
            <template name="lb_item_template"><hotrect name="item"/></template>
            <template name="lb_meter_template"><hotrect name="meter"/></template>
            <template name="lb_toggle_template"><hotrect name="toggle"/></template>
        </menu>"#);
        let mut app = App::new(crate::Options::default());
        app.menu.attach(Interface::new(Tiles::new(files), Default::default(), &Default::default()));
        assert!(app.menu.options.open(options::Section::Controls));
        app.menu.options.input(options::Input::Move(6));
        assert!(app.menu.options.testing_pad());

        for (rumble, adaptive) in [(0., true), (1., false)] {
            let profile = &mut app.menu.options.controls;
            profile.current.pad.rumble = 1.;
            profile.current.pad.adaptive = true;
            profile.defaults = profile.current;
            profile.defaults.pad.rumble = rumble;
            profile.defaults.pad.adaptive = adaptive;
            // Une échéance suffit à représenter l'essai, sans charger SDL.
            app.pad.test_until = Some(Instant::now() + Duration::from_secs(1));
            app.option_key(KeyCode::KeyR, false);
            assert!(app.menu.options.testing_pad());
            assert_eq!(app.menu.options.controls.current, app.menu.options.controls.defaults);
            assert!(app.pad.test_until.is_none());
        }
    }

    #[test]
    fn trigger_packets_change_only_the_two_trigger_blocks() {
        for (mode, right, left) in [
            (TriggerMode::Off, [5, 0, 0], [5, 0, 0]),
            (TriggerMode::Jammed, [1, 90, 64], [5, 0, 0]),
            (TriggerMode::Ready, [1, 48, 72], [1, 28, 36]),
            (TriggerMode::Aiming, [1, 48, 96], [1, 28, 36]),
        ] {
            let mut packet = mode.packet();
            assert_eq!(packet[0], 12);
            assert_eq!(packet[10..13], right);
            assert_eq!(packet[21..24], left);
            packet[0] = 0;
            packet[10..13].fill(0);
            packet[21..24].fill(0);
            assert_eq!(packet, [0; 47]);
        }
    }

    #[test]
    fn loading_drops_the_previous_triggers_and_stick_position() {
        let mut app = App::new(crate::Options::default());
        app.pad.frame.fire = true;
        app.pad.frame.aim = true;
        app.pad.frame.movement = [0., 1.];
        app.pad.frame.jump = true;
        app.begin_restore();
        assert!(!app.pad.firing() && !app.pad.aiming());
        assert_eq!(app.pad.motion(), ([0., 0.], false, false));
    }

    fn melee_player() -> App {
        use crate::formats::esm::{EsmContents, Weapon};
        let mut app = App::new(crate::Options::default());
        let mut data = EsmContents::default();
        data.weapons.insert(1, Weapon { anim_type: 1, ..Default::default() });
        app.scene.machine = crate::game::script::Machine::load(&data);
        app.scene.contents = std::sync::Arc::new(data);
        app.scene.machine.equip_weapon(1);
        app
    }

    #[test]
    fn opening_pause_or_the_pipboy_cancels_the_blow_before_mouse_release() {
        for screen in [Screen::Pause, Screen::Pipboy] {
            let mut app = melee_player();
            app.menu.go_to(Screen::Playing);
            app.mouse_fire = true;
            app.trigger(true);
            app.open_player_menu(screen);
            app.trigger(false);
            assert!(!app.striking() && !app.mouse_fire, "{screen:?}");

            app.enter_game();
            app.trigger(true);
            app.trigger(false);
            assert!(app.striking());
        }
    }

    #[test]
    fn charged_blows_follow_the_same_stick_and_keys_as_walking() {
        for (movement, key, damage) in [
            ([0.0, 0.6], None, 2.0),
            ([1.0, 0.0], Some(KeyCode::KeyA), 3.0),
            ([0.0, 0.0], Some(KeyCode::KeyW), 2.0),
            ([0.0, 0.0], None, 3.0),
        ] {
            let mut app = melee_player();
            app.world_loaded = true;
            app.menu.go_to(Screen::Playing);
            app.pressed.extend(key);
            app.pad.frame.movement = movement;
            app.pad.frame.fire = true;
            app.trigger(true);
            for _ in 0..4 {
                app.frame(0.08);
            }
            assert!(app.striking());
            assert_eq!(app.spent_force(), damage, "{movement:?} {key:?}");
        }
    }

    #[test]
    fn a_lost_pad_cancels_a_charged_punch_without_releasing_a_keyboard_key() {
        let mut app = melee_player();
        app.pressed.insert(KeyCode::KeyW);
        app.pad.frame.fire = true;
        app.trigger(true);
        app.suspend_pad();
        assert!(!app.pad.firing() && !app.unwind() && !app.striking());
        assert!(app.pressed.contains(&KeyCode::KeyW));

        app.mouse_fire = true;
        app.pad.frame.fire = true;
        app.trigger(true);
        app.suspend_pad();
        assert!(app.unwind(), "le clic physique maintient le coup");
        assert!(app.pad.driver.get().is_none());
    }
}
