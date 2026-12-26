//! Une manette locale, branchée avant ou pendant la partie. Les commandes
//! discrètes empruntent les mêmes chemins que le clavier dans chaque menu.

mod input;
mod sdl;

use crate::game::controls::Gamepad;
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
}

impl TriggerMode {
    fn packet(self) -> [u8; 47] {
        // DS5EffectsState_t de SDL2. Seuls les champs de R2 (10) et L2 (21)
        // sont autorisés, sans toucher aux diodes, au micro ni au haut-parleur.
        let mut packet = [0; 47];
        packet[0] = 0x04 | 0x08;
        let (right, left) = match self {
            Self::Off => ([5, 0, 0], [5, 0, 0]),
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

    fn stop(&mut self) {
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

    pub fn motion(&self) -> ([f32; 2], bool, bool) {
        (self.frame.movement, self.frame.jump, self.frame.run)
    }

    pub fn lock(&self) -> (Option<f32>, bool) {
        (self.frame.pin, self.frame.turn_lock)
    }

    /// Une gâchette tenue à une table de casino : `1` monte la mise, `-1` la baisse.
    pub fn bet(&self) -> i32 {
        self.frame.bet
    }

    pub fn firing(&self) -> bool {
        self.frame.fire
    }

    pub fn aiming(&self) -> bool {
        self.frame.aim
    }
}

impl App {
    fn pad_context(&self) -> Context {
        if self.menu.options.active() {
            Context::Options
        } else if self.menu.vats.is_some() {
            Context::Vats
        } else if self.saves.browsing() {
            Context::Menu
        } else if self.menu.screen == Screen::Pipboy {
            Context::Pipboy
        } else if self.name_entry.is_some() {
            Context::Name
        } else if self.picking.is_some() {
            Context::Lock
        } else if self.gambling.is_some() && self.message_box.is_none() {
            Context::Casino
        } else if self.choice.is_some() || self.levelup.is_some() || self.mirror.is_some() || self.vigor.is_some() {
            Context::Creation
        } else if self.menu.barter.is_some() || self.menu.exchange.is_some() {
            Context::Trade
        } else if self.menu.screen != Screen::Playing || self.talk_menu_open() || !self.world_loaded {
            Context::Menu
        } else if self.in_control() {
            Context::World
        } else {
            Context::Wake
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
            self.menu.options.pad_name = match self.pad.driver.get() {
                Some(None) => Some("Sans SDL2"),
                _ => None,
            };
            self.suspend_pad();
            return;
        };
        self.menu.options.pad_name = Some(name);
        let context = self.pad_context();
        let settings = self.menu.options.controls.current;
        let frame = self.pad.input.step(sample, context, settings.pad, dt);
        let was_firing = self.pad.firing();
        self.pad.frame = frame;
        if context != Context::World {
            if !self.menu.options.testing_pad() || self.pad.test_until.is_none_or(|end| Instant::now() >= end) {
                self.pad.stop();
            }
            if was_firing && !self.mouse_fire {
                self.let_go();
            }
        }
        if let Some(key) = frame.key {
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
                Context::Pipboy
                    if self.menu.ask.is_none()
                        && self.menu.mending.is_none()
                        && self.menu.dropping.is_none()
                        && self.menu.pipboy_view().tab == 0
                        && self.menu.pipboy_view().sub == 0 =>
                {
                    self.key_pressed(
                        match key {
                            KeyCode::KeyR => KeyCode::KeyS,
                            KeyCode::Delete => KeyCode::KeyE,
                            _ => key,
                        },
                        event_loop,
                    );
                }
                Context::Options => self.option_key(key, false),
                Context::Casino => {
                    let key = self.table_button(key);
                    self.key_pressed(key, event_loop);
                }
                _ => self.key_pressed(key, event_loop),
            }
            if self.loading.is_some() || event_loop.exiting() || self.pad_context() != context {
                if was_firing && !self.mouse_fire {
                    self.let_go();
                }
                return self.suspend_pad();
            }
        }
        if frame.pan != [0.; 2] && self.menu.ask.is_none() {
            let row = self.menu.selection();
            if let Some(chart) = self.menu.chart.as_mut().filter(|c| !c.dragging) {
                chart.pan(row, frame.pan);
            }
        }
        if frame.look != [0.; 2] && (context == Context::World || self.wake.is_some()) {
            let gain = self.aiming_gain();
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
        if self.pad.input.context != Some(Context::World) {
            return;
        }
        if self.pad_context() != Context::World || self.loading.is_some() || self.console.open {
            return self.suspend_pad();
        }
        let settings = self.menu.options.controls.current.pad;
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
    fn trigger_packets_change_only_the_two_trigger_blocks() {
        for (mode, right, left) in [
            (TriggerMode::Off, [5, 0, 0], [5, 0, 0]),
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

    #[test]
    fn a_lost_pad_cancels_a_charged_punch_without_releasing_a_keyboard_key() {
        use crate::formats::esm::{EsmContents, Weapon};
        let mut app = App::new(crate::Options::default());
        let mut data = EsmContents::default();
        data.weapons.insert(1, Weapon { anim_type: 1, ..Default::default() });
        app.scene.machine = crate::game::script::Machine::load(&data);
        app.scene.contents = std::sync::Arc::new(data);
        app.scene.machine.equip_weapon(1);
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
