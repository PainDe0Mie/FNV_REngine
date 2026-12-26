//! Conversion des axes et des boutons SDL en commandes du jeu, sans écrire
//! dans l'ensemble des touches physiques que tient winit.

use crate::{KeyCode, game::controls::{Gamepad, Layout}};

#[derive(Clone, Copy, Default)]
pub(super) struct Sample {
    pub buttons: u32,
    pub axes: [i16; 6],
}

// SDL_GameControllerButton, puis deux boutons logiques pour les gâchettes.
const A: u32 = 1;
const B: u32 = 1 << 1;
const X: u32 = 1 << 2;
const Y: u32 = 1 << 3;
const VIEW: u32 = 1 << 4;
const START: u32 = 1 << 6;
const L3: u32 = 1 << 7;
const R3: u32 = 1 << 8;
const LB: u32 = 1 << 9;
const RB: u32 = 1 << 10;
const UP: u32 = 1 << 11;
const DOWN: u32 = 1 << 12;
const LEFT: u32 = 1 << 13;
const RIGHT: u32 = 1 << 14;
const TOUCH: u32 = 1 << 20;
const LT: u32 = 1 << 21;
const RT: u32 = 1 << 22;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Context {
    World,
    Wake,
    Menu,
    Vats,
    Lock,
    Name,
    Creation,
    Trade,
    Casino,
    Pipboy,
    Options,
}

#[derive(Clone, Copy, Default)]
pub(super) struct Frame {
    pub key: Option<KeyCode>,
    pub movement: [f32; 2],
    pub look: [f32; 2],
    pub pan: [f32; 2],
    pub jump: bool,
    pub run: bool,
    pub fire: bool,
    pub aim: bool,
    pub turn_lock: bool,
    pub pin: Option<f32>,
    pub bet: i32,
}

#[derive(Default)]
pub(super) struct Input {
    pub context: Option<Context>,
    last: u32,
    blocked: u32,
    wait: [bool; 2],
    direction: Option<KeyCode>,
    delay: f32,
    pin: bool,
    mapping: (Layout, bool),
    aiming: bool,
    sprinting: bool,
}

// La zone morte est un disque. En sortir lentement doit faire avancer au pas.
// Une diagonale à fond a la même vitesse qu'un axe seul.
fn stick(x: i16, y: i16, dead: f32) -> [f32; 2] {
    let x = x as f32 / i16::MAX as f32;
    let y = y as f32 / i16::MAX as f32;
    let len = (x * x + y * y).sqrt();
    if len <= dead {
        return [0.; 2];
    }
    let gain = (len.min(1.) - dead) / ((1. - dead) * len);
    [x * gain, y * gain]
}

fn arrow(held: u32, [x, y]: [f32; 2]) -> Option<KeyCode> {
    use KeyCode::*;
    for (flag, key) in [(UP, ArrowUp), (DOWN, ArrowDown), (LEFT, ArrowLeft), (RIGHT, ArrowRight)] {
        if held & flag != 0 {
            return Some(key);
        }
    }
    if x.abs().max(y.abs()) < 0.5 {
        None
    } else if x.abs() > y.abs() {
        Some(if x > 0. { ArrowRight } else { ArrowLeft })
    } else {
        Some(if y > 0. { ArrowDown } else { ArrowUp })
    }
}

fn action(context: Context, pressed: u32) -> Option<KeyCode> {
    use Context::*;
    use KeyCode::*;
    let bindings: &[(u32, KeyCode)] = match context {
        World => &[
            (START, Escape),
            (B, Tab),
            (A, KeyE),
            (X, KeyR),
            (RB, KeyV),
            (VIEW | TOUCH, KeyT),
            (L3, ControlLeft),
            (R3, KeyF),
        ],
        Wake => &[(START, Escape), (A, Enter)],
        Vats => &[(START | RB, KeyV), (B, Backspace), (X | Y, KeyE), (A | RT, Enter)],
        Lock => &[(B | START, Escape), (X, KeyF)],
        Name => &[(A | START, Enter), (B, Backspace), (X, Space), (Y, ShiftLeft)],
        Creation => &[(START | RB, Tab), (B, Escape), (A, Enter), (X, KeyR), (LB, Backspace)],
        Trade => &[(B | START, Escape), (A, Enter), (X, KeyA), (LB, PageUp), (RB, PageDown)],
        // Les six boutons que nomment les menus du casino.
        Casino => &[(A, KeyF), (Y, KeyW), (RT, KeyE), (LT, KeyQ), (X, KeyS), (B, KeyR), (START, Escape)],
        Pipboy => &[
            (B | START, Escape),
            (A, Enter),
            (X, KeyR),
            (Y, Delete),
            (LB, KeyA),
            (RB, KeyD),
            (LT, PageUp),
            (RT, PageDown),
            (R3, Home),
        ],
        Options => &[(B | START, Escape), (A, Enter), (X, KeyR)],
        Menu => &[(B | START, Escape), (A, Enter), (X, KeyA), (Y, KeyR), (LB | LT, PageUp), (RB | RT, PageDown)],
    };
    bindings.iter().find_map(|&(mask, key)| (pressed & mask != 0).then_some(key))
}

/// Modifier la dernière lettre directement dans le champ du jeu. Le clavier
/// garde la main pour les caractères qui ne figurent pas sur la molette.
pub(super) fn edit_name(name: &mut String, key: KeyCode) {
    use KeyCode::*;
    const LETTERS: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZÀÂÇÉÈÊËÎÏÔÙÛÜŸ0123456789-' ";
    let last = name.chars().next_back();
    let next = match key {
        Backspace | ArrowLeft => {
            name.pop();
            return;
        }
        ShiftLeft => {
            if let Some(c) = name.pop() {
                name.push(if c.is_uppercase() {
                    c.to_lowercase().next().unwrap_or(c)
                } else {
                    c.to_uppercase().next().unwrap_or(c)
                });
            }
            return;
        }
        Space => ' ',
        ArrowRight => {
            if last.is_none_or(char::is_whitespace) {
                'A'
            } else {
                'a'
            }
        }
        ArrowUp | ArrowDown => {
            let Some(c) = name.pop() else {
                name.push('A');
                return;
            };
            let upper = c.to_uppercase().next().unwrap_or(c);
            let n = LETTERS.chars().count();
            let i = LETTERS.chars().position(|x| x == upper).unwrap_or(0);
            let step = if key == ArrowUp { 1 } else { n - 1 };
            let x = LETTERS.chars().nth((i + step) % n).unwrap_or('A');
            if c.is_lowercase() { x.to_lowercase().next().unwrap_or(x) } else { x }
        }
        _ => return,
    };
    let mut buf = [0; 4];
    name.extend(crate::play::name_chars(next.encode_utf8(&mut buf), name.chars().count()));
}

// Après le filtrage des appuis, traduire les boutons en ceux de la disposition
// d'origine. Toujours lire le masque initial, même pour deux boutons tenus ensemble.
fn in_world(layout: Layout, buttons: u32) -> u32 {
    let swaps: &[(u32, u32)] = match layout {
        Layout::Vegas => return buttons,
        Layout::Fallout4 => &[(L3, LB), (LB, RB), (RB, VIEW), (VIEW | TOUCH, R3), (R3, L3)],
        Layout::Jumper => &[(LB, Y), (Y, LB)],
        Layout::Southpaw => &[(L3, R3), (R3, L3)],
    };
    let mut out = buttons;
    for &(from, _) in swaps {
        out &= !from;
    }
    for &(from, to) in swaps {
        if buttons & from != 0 {
            out |= to;
        }
    }
    out
}

impl Input {
    pub fn step(&mut self, sample: Sample, context: Context, pad: Gamepad, dt: f32) -> Frame {
        let mut held = sample.buttons;
        for (flag, value) in [(LT, sample.axes[4]), (RT, sample.axes[5])] {
            // Hystérésis : franchir à nouveau le seuil de tir exige de relâcher.
            if value > if self.last & flag == 0 { 11500 } else { 6500 } {
                held |= flag;
            }
        }
        let mut axes = [
            stick(sample.axes[0], sample.axes[1], pad.dead_zone),
            stick(sample.axes[2], sample.axes[3], pad.dead_zone),
        ];
        let mapping = (pad.layout, pad.toggle_aim);
        if self.context != Some(context) || (context == Context::World && self.mapping != mapping) {
            // Un changement de menu, de fenêtre ou de manette n'est jamais un appui.
            self.context = Some(context);
            self.mapping = mapping;
            self.sprinting = false;
            self.aiming = false;
            self.blocked = held;
            self.wait = [true; 2];
            self.direction = None;
            self.pin = false;
        }
        self.blocked &= held;
        let pressed = held & !self.last & !self.blocked;
        self.last = held;
        held &= !self.blocked;
        for (wait, axis) in self.wait.iter_mut().zip(&mut axes) {
            *wait &= axis[0].abs().max(axis[1].abs()) > 0.15;
            if *wait {
                *axis = [0.; 2];
            }
        }
        let pressed = if context == Context::World {
            held = in_world(pad.layout, held);
            in_world(pad.layout, pressed)
        } else {
            pressed
        };
        if matches!(context, Context::World | Context::Wake) && pad.layout == Layout::Southpaw {
            axes.swap(0, 1);
        }
        let [left, right] = axes;
        let mut frame = Frame { key: action(context, pressed), ..Frame::default() };
        match context {
            Context::World | Context::Wake => {
                // Vitesse angulaire en radians par seconde, plus fine près du centre.
                let len = (right[0] * right[0] + right[1] * right[1]).sqrt();
                let speed = (1.0 + 4.0 * pad.speed) * len * dt;
                frame.look = [right[0] * speed, right[1] * speed * 0.8];
                if context == Context::World {
                    frame.movement = [left[0], -left[1]];
                    frame.jump = held & Y != 0;
                    frame.fire = held & RT != 0;
                    if pad.toggle_aim {
                        self.aiming ^= pressed & LT != 0;
                        frame.aim = self.aiming;
                    } else {
                        frame.aim = held & LT != 0;
                    }
                    if pad.layout == Layout::Fallout4 {
                        // Un clic lance la course. Lâcher le stick ou viser l'arrête.
                        self.sprinting ^= pressed & LB != 0;
                        self.sprinting &= !frame.aim && left != [0.; 2];
                        frame.run = self.sprinting;
                    } else {
                        frame.run = held & LB != 0;
                    }
                }
            }
            Context::Lock => {
                // À l'arrêt, laisser la souris placer l'épingle.
                if self.pin || left[0] != 0. {
                    frame.pin = Some(left[0]);
                }
                self.pin = left[0] != 0.;
                frame.turn_lock = held & (A | RT) != 0;
            }
            _ => {
                if context == Context::Casino {
                    frame.bet = i32::from(held & RT != 0) - i32::from(held & LT != 0);
                }
                if context == Context::Pipboy {
                    frame.pan = right.map(|v| -v * 450. * dt);
                }
                let dir = arrow(held, left);
                self.delay -= dt;
                if dir != self.direction || self.delay <= 0. {
                    frame.key = frame.key.or(dir);
                    self.delay = if dir == self.direction { 0.095 } else { 0.36 };
                    self.direction = dir;
                }
            }
        }
        frame
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Context::*;
    use KeyCode::*;

    fn step(input: &mut Input, context: Context, buttons: u32, rt: i16) -> Frame {
        input.step(Sample { buttons, axes: [0, 0, 0, 0, 0, rt] }, context, Gamepad::default(), 0.05)
    }

    #[test]
    fn only_world_bindings_change_and_action_buttons_do_not_repeat() {
        for (layout, button, key) in [
            (Layout::Vegas, LB, None), (Layout::Vegas, RB, Some(KeyV)),
            (Layout::Fallout4, LB, Some(KeyV)), (Layout::Fallout4, RB, Some(KeyT)),
            (Layout::Fallout4, VIEW, Some(KeyF)), (Layout::Fallout4, TOUCH, Some(KeyF)),
            (Layout::Fallout4, R3, Some(ControlLeft)), (Layout::Fallout4, L3, None),
            (Layout::Southpaw, L3, Some(KeyF)), (Layout::Southpaw, R3, Some(ControlLeft)),
        ] {
            let pad = Gamepad { layout, ..Default::default() };
            let mut input = Input::default();
            let mut press = |context, buttons| input.step(Sample { buttons, ..Default::default() }, context, pad, 0.02);
            press(World, 0);
            assert_eq!(press(World, button).key, key);
            assert_eq!(press(World, button).key, None);
            assert_eq!(press(World, START | A).key, Some(Escape));
            assert_eq!(press(Menu, A).key, None);
            press(Menu, 0);
            assert_eq!(press(Menu, A).key, Some(Enter));
            assert_eq!(press(Menu, B).key, Some(Escape));
            press(Pipboy, 0);
            assert_eq!(press(Pipboy, R3).key, Some(Home));
        }
    }

    #[test]
    fn sprint_click_ends_on_another_click_a_stop_aiming_or_a_menu() {
        let pad = Gamepad { layout: Layout::Fallout4, ..Default::default() };
        let mut input = Input::default();
        let mut press = |context, buttons, y, aim| {
            input.step(Sample { buttons, axes: [0, y, 0, 0, aim, 0] }, context, pad, 0.02)
        };
        let forward = i16::MIN;
        press(World, 0, 0, 0);
        assert!(press(World, L3, forward, 0).run);
        assert!(press(World, 0, forward, 0).run);
        assert!(!press(World, L3, forward, 0).run);
        press(World, 0, forward, 0);
        assert!(press(World, L3, forward, 0).run);
        assert!(!press(World, 0, 0, 0).run);
        assert!(!press(World, 0, forward, 0).run);
        assert!(press(World, L3, forward, 0).run);
        assert!(!press(World, 0, forward, i16::MAX).run);
        assert!(!press(World, 0, forward, 0).run);
        assert!(press(World, L3, forward, 0).run);
        press(Menu, 0, 0, 0);
        press(World, 0, 0, 0);
        assert!(!press(World, 0, forward, 0).run);
    }

    #[test]
    fn toggle_aim_uses_trigger_edges_and_clears_on_context_or_profile_change() {
        let mut input = Input::default();
        let mut press = |context, layout, lt| {
            let pad = Gamepad { layout, toggle_aim: true, ..Default::default() };
            input.step(Sample { axes: [0, 0, 0, 0, lt, 0], ..Default::default() }, context, pad, 0.02)
        };
        assert!(!press(World, Layout::Vegas, i16::MAX).aim);
        press(World, Layout::Vegas, 0);
        for lt in [12000, 10000, 12000, 0] {
            assert!(press(World, Layout::Vegas, lt).aim);
        }
        assert!(!press(World, Layout::Vegas, 12000).aim);
        press(World, Layout::Vegas, 0);
        assert!(press(World, Layout::Vegas, 12000).aim);
        assert!(!press(World, Layout::Fallout4, 12000).aim);
        press(World, Layout::Fallout4, 0);
        assert!(press(World, Layout::Fallout4, 12000).aim);
        press(Options, Layout::Fallout4, 0);
        assert!(!press(World, Layout::Fallout4, 0).aim);
    }

    #[test]
    fn jumping_and_looking_can_share_a_frame_and_southpaw_swaps_only_world_sticks() {
        let mut input = Input::default();
        let mut pad = Gamepad { layout: Layout::Jumper, ..Default::default() };
        input.step(Sample::default(), World, pad, 0.02);
        let sample = Sample { buttons: LB | Y, axes: [0, 0, i16::MAX, 0, 0, 0] };
        let both = input.step(sample, World, pad, 0.02);
        assert!(both.jump && both.run && both.look[0] > 0.);
        let jump = input.step(Sample { buttons: LB, ..sample }, World, pad, 0.02);
        assert!(jump.jump && !jump.run);
        pad.layout = Layout::Southpaw;
        assert!(!input.step(sample, World, pad, 0.02).jump);
        input.step(Sample::default(), World, pad, 0.02);
        let swapped = input.step(sample, World, pad, 0.02);
        assert!(swapped.movement[0] > 0.9 && swapped.look == [0.; 2]);
        input.step(Sample::default(), Options, pad, 0.02);
        let menu = Sample { buttons: 0, axes: [0, i16::MIN, 0, 0, 0, 0] };
        assert_eq!(input.step(menu, Options, pad, 0.02).key, Some(ArrowUp));
    }

    #[test]
    fn dead_zone_is_radial_and_diagonals_are_bounded() {
        assert_eq!(stick(3000, -3000, 0.15), [0.; 2]);
        assert_eq!(stick(0, 0, 0.), [0.; 2]);
        for x in [i16::MIN, -5000, 0, 5000, i16::MAX] {
            for y in [i16::MIN, -2500, 0, 2500, i16::MAX] {
                let [h, v] = stick(x, y, 0.15);
                assert!(h.hypot(v) <= 1.000001);
            }
        }
        assert!(stick(5000, 0, 0.15)[0] < 0.005);
        let [x, y] = stick(32767, -32767, 0.15);
        assert!((x - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-6 && x == -y);
    }

    #[test]
    fn the_right_stick_turns_at_the_same_speed_at_30_and_144_fps() {
        let turn = |fps| {
            let mut input = Input::default();
            step(&mut input, World, 0, 0);
            let sample = Sample { buttons: Y | LB, axes: [0, -20000, 32767, 0, 23000, 0] };
            let frame = input.step(sample, World, Gamepad::default(), 1. / fps as f32);
            assert!(frame.movement[1] > 0. && frame.movement[1] < 1.);
            assert!(frame.jump && frame.run && frame.aim && !frame.fire);
            frame.look[0] * fps as f32
        };
        assert!((turn(30) - turn(144)).abs() < 1e-5);
        assert!((turn(60) - 3.0).abs() < 1e-5);
    }

    #[test]
    fn a_held_trigger_cannot_fire_on_connection_or_when_leaving_a_menu() {
        let mut input = Input::default();
        assert!(!step(&mut input, World, A, 32767).fire);
        assert_eq!(step(&mut input, World, A, 32767).key, None);
        for (value, expected) in [(0, false), (11000, false), (12000, true), (9000, true), (6000, false)] {
            assert_eq!(step(&mut input, World, 0, value).fire, expected);
        }
        assert!(step(&mut input, World, 0, 32767).fire);
        assert_eq!(step(&mut input, Vats, 0, 32767).key, None);
        assert!(!step(&mut input, World, 0, 32767).fire);
        step(&mut input, World, 0, 0);
        assert!(step(&mut input, World, 0, 32767).fire);
    }

    #[test]
    fn only_directions_repeat_and_menu_entries_do_not_leak() {
        let mut input = Input::default();
        step(&mut input, Menu, 0, 0);
        assert_eq!(step(&mut input, Menu, A, 0).key, Some(Enter));
        for _ in 0..20 {
            assert_eq!(step(&mut input, Menu, A, 0).key, None);
        }
        assert_eq!(step(&mut input, Menu, DOWN, 0).key, Some(ArrowDown));
        for _ in 0..7 {
            assert_eq!(step(&mut input, Menu, DOWN, 0).key, None);
        }
        assert_eq!(step(&mut input, Menu, DOWN, 0).key, Some(ArrowDown));
        assert_eq!(step(&mut input, Menu, RIGHT, 0).key, Some(ArrowRight));
        assert_eq!(step(&mut input, World, RIGHT | A, 0).key, None);
        assert_eq!(step(&mut input, World, B, 0).key, Some(Tab));
        assert_eq!(step(&mut input, Pipboy, B, 0).key, None);
    }

    #[test]
    fn letters_use_the_games_name_limit_and_can_be_erased_with_the_pad() {
        let mut name = String::new();
        for key in [ArrowRight, ArrowUp, ArrowRight, ArrowUp, ShiftLeft, Space, ArrowDown] {
            edit_name(&mut name, key);
        }
        assert_eq!(name, "BB'");
        name = "É".repeat(24);
        edit_name(&mut name, ArrowRight);
        assert_eq!(name, "É".repeat(24));
        edit_name(&mut name, ArrowUp);
        assert!(name.ends_with('È'));
        edit_name(&mut name, Backspace);
        assert_eq!(name.chars().count(), 23);
    }

    #[test]
    fn the_map_uses_the_other_stick_without_moving_the_player() {
        let mut input = Input::default();
        step(&mut input, Pipboy, 0, 0);
        let sample = Sample { axes: [0, 0, i16::MAX, 0, 0, 0], buttons: 0 };
        let frame = input.step(sample, Pipboy, Gamepad::default(), 0.1);
        assert_eq!(frame.pan, [-45., 0.]);
        assert_eq!(frame.movement, [0.; 2]);
        assert_eq!(action(Pipboy, R3), Some(Home));
        let world = input.step(sample, World, Gamepad::default(), 0.1);
        assert_eq!(world.look, [0.; 2]);
    }

    #[test]
    fn the_same_buttons_reach_existing_actions_in_each_menu() {
        for (context, button, key) in [
            (World, A, KeyE),
            (World, RB, KeyV),
            (World, START, Escape),
            (World, R3, KeyF),
            (Wake, A, Enter),
            (Vats, A, Enter),
            (Vats, X, KeyE),
            (Vats, B, Backspace),
            (Trade, X, KeyA),
            (Creation, RB, Tab),
            (Options, X, KeyR),
            (Lock, X, KeyF),
            (Pipboy, RB, KeyD),
            (Pipboy, X, KeyR),
            (Pipboy, Y, Delete),
            (Name, A, Enter),
        ] {
            assert_eq!(action(context, button), Some(key));
        }
        assert_eq!(action(World, START | A), Some(Escape));
        assert_eq!(action(World, 1 << 5), None);
    }
}
