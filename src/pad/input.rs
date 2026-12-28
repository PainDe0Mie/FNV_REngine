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
    Repair { merchant: bool },
    World,
    Wake,
    Menu,
    StartMenu,
    Vats,
    Lock,
    Name,
    TextureQuestion,
    TravelQuestion,
    TradeQuestion,
    Creation,
    Trade,
    // La répétition d'une direction dans la liste ne doit pas modifier la quantité.
    TradeAmount,
    RecipeAmount,
    Companion,
    Casino,
    Pipboy,
    Options,
    DropAmount,
}

#[derive(Clone, Copy, Default)]
pub(super) struct Frame {
    pub key: Option<KeyCode>,
    pub binding: bool,
    pub pointed: Option<KeyCode>,
    pub movement: [f32; 2],
    pub look: [f32; 2],
    pub pan: [f32; 2],
    pub wheel: [f32; 2],
    pub jump: bool,
    pub descend: bool,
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
    pub(super) item: Option<(usize, usize, u32)>,
    shortcut: Shortcut,
    vigor_ready: bool,
    wait: [bool; 2],
    resume: Option<[bool; 2]>,
    direction: Option<KeyCode>,
    delay: f32,
    walk_hold: f32,
    pin: bool,
    wait_pin: bool,
    mapping: (Layout, bool),
    aiming: bool,
    pub(super) sprinting: bool,
}

#[derive(Default)]
enum Shortcut {
    #[default]
    Ready,
    // Après une annulation ou une affectation, exiger un retour au repos.
    Wait,
    Closing,
    Held { chord: u32, item: Option<(usize, usize, u32)> },
}

// Ordre des hk_item_N de hotkeys.xml. Haut (2) est réservé aux munitions.
fn hotkey(chord: u32) -> Option<KeyCode> {
    use KeyCode::*;
    [
        (UP | LEFT, Digit1), (UP | RIGHT, Digit3), (LEFT, Digit4), (RIGHT, Digit5),
        (DOWN | LEFT, Digit6), (DOWN, Digit7), (DOWN | RIGHT, Digit8),
    ].into_iter().find(|&(d, _)| d == chord).map(|(_, key)| key)
}

impl Input {
    pub(super) fn cancel_hotkey(&mut self) {
        use Shortcut::*;
        self.shortcut = match self.shortcut {
            Closing | Held { item: Some(_), .. } => Closing,
            _ => Wait,
        };
    }

    fn shortcut(&mut self, frame: &mut Frame, left: [f32; 2]) {
        use Shortcut::*;
        let held = self.last;
        let d = held & (UP | DOWN | LEFT | RIGHT);
        let moving = self.item.is_some() && (self.wait[0] || arrow(0, left).is_some());
        let old = std::mem::replace(&mut self.shortcut, if held == 0 && !moving { Ready } else { Wait });
        let item = if self.context == Some(Context::World) {
            // Une autre commande, dont la marche lente après un Bas long, a priorité.
            if held != d || frame.key.is_some() || frame.run || frame.aim || self.blocked != 0 {
                return;
            }
            None
        } else if self.context == Some(Context::Pipboy) && self.item.is_some() {
            if held & R3 == 0 && !matches!(old, Closing | Held { item: Some(_), .. }) {
                return;
            }
            // Ne pas faire défiler la liste, prendre l'objet, ni recommencer
            // si R3 est relâché avant la dernière branche d'une diagonale.
            frame.key = frame.key.filter(|&k| k == KeyCode::Escape);
            self.blocked |= d;
            self.direction = None;
            if held != 0 { self.shortcut = Closing; }
            if held != (R3 | d) || self.blocked & R3 != 0 || moving {
                return;
            }
            self.item
        } else {
            return;
        };

        // La croix ne revient pas forcément au centre en une seule image.
        // Garder les deux branches observées ensemble jusqu'au relâchement.
        let chord = match old {
            Ready if item.is_some() && d == 0 => 0,
            Ready if item.is_none() && d != 0 => d,
            Held { chord, item: before } if before == item => {
                if chord != 0 && d == 0 {
                    frame.key = if item.is_none() && chord == UP {
                        Some(KeyCode::Digit2)
                    } else {
                        hotkey(chord)
                    };
                    return;
                }
                if chord != 0 && chord & d == 0 {
                    return;
                }
                chord | d
            }
            _ => return,
        };
        let key = hotkey(chord);
        if chord != 0 && chord != UP && key.is_none() {
            return;
        }
        frame.binding = item.is_some();
        frame.pointed = key;
        self.shortcut = Held { chord, item };
    }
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

impl Sample {
    fn sticks(self, dead: f32) -> [[f32; 2]; 2] {
        [stick(self.axes[0], self.axes[1], dead), stick(self.axes[2], self.axes[3], dead)]
    }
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
        TextureQuestion => &[(B | START, Escape), (A, Enter)],
        TravelQuestion => return action(Menu, pressed),
        // Les épaules changent aussi de réponse, X valide comme A.
        TradeQuestion => &[(B | START, Escape), (LB, PageUp), (RB, PageDown), (A, Enter), (X, KeyA)],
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
        Context::StartMenu => return action(Menu, pressed),
        Vats => &[(START | RB, KeyV), (B, Backspace), (X | Y, KeyE), (A | RT, Enter)],
        Lock => &[(B | START, Escape), (X, KeyF)],
        Repair { merchant } => return action(if merchant { Menu } else { Pipboy }, pressed),
        Name => &[(A | START, Enter), (B, Backspace), (X, Space), (Y, ShiftLeft)],
        Creation => &[(START | RB, Tab), (B, Escape), (A, Enter), (X, KeyR), (LB, Backspace)],
        Trade | TradeAmount => &[(B | START, Escape), (A, Enter), (X, KeyA), (LB, PageUp), (RB, PageDown)],
        // Les six boutons que nomment les menus du casino.
        Casino => &[(A, KeyF), (Y, KeyW), (RT, KeyE), (LT, KeyQ), (X, KeyS), (B, KeyR), (START, Escape)],
        Pipboy | DropAmount => &[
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
        Menu | RecipeAmount | Companion => &[(B | START, Escape), (A, Enter), (X, KeyA), (Y, KeyR), (LB | LT, PageUp), (RB | RT, PageDown)],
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
    // A peut aussi tourner la serrure. Seul un appui réarmé sur R2 lui donne du poids.
    pub(super) fn turning_with_trigger(&self) -> bool {
        self.context == Some(Context::Lock) && self.last & !self.blocked & RT != 0
    }

    pub fn step(&mut self, sample: Sample, context: Context, pad: Gamepad, dt: f32) -> Frame {
        let mapping = (pad.layout, pad.toggle_aim);
        let changed = self.context != Some(context) || (matches!(context, Context::World | Context::Pipboy) && self.mapping != mapping);
        let mut held = sample.buttons;
        for (flag, value) in [(LT, sample.axes[4]), (RT, sample.axes[5])] {
            // À la reprise, une gâchette entre les deux seuils peut être encore tenue.
            // Comme après un tir, attendre le seuil de relâchement avant de la réarmer.
            let threshold = if changed || self.last & flag != 0 { 6500 } else { 11500 };
            if value > threshold {
                held |= flag;
            }
        }
        let mut axes = sample.sticks(pad.dead_zone);
        if changed {
            // Un changement de menu, de fenêtre ou de manette n'est jamais un appui.
            self.context = Some(context);
            self.mapping = mapping;
            self.shortcut = Shortcut::Ready;
            self.sprinting = false;
            self.aiming = false;
            self.blocked = held;
            self.wait = self.resume.take().filter(|_| context == Context::World).unwrap_or([true; 2]);
            self.direction = None;
            self.pin = false;
            self.wait_pin = axes[0][0] != 0.;
        }
        self.blocked &= held;
        let pressed = held & !self.last & !self.blocked;
        // R3 recentre la carte. Neutraliser aussi le léger décalage
        // au relâchement du bouton, puis attendre le retour du stick.
        if context == Context::Pipboy && (held | self.last) & R3 != 0 {
            self.wait[1] = true;
        }
        let pan = context == Context::Pipboy && !self.wait[1];
        self.last = held;
        held &= !self.blocked;
        for (wait, axis) in self.wait.iter_mut().zip(&mut axes) {
            // Même rayon de reprise en diagonale que sur un axe, comme pour la zone morte.
            *wait = *wait && axis[0].hypot(axis[1]) > 0.15;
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
        // Une nouvelle direction et un tir ensemble : désigner d'abord,
        // sans ajouter à la file un tir sur la cible ou le membre précédent.
        if context == Context::Vats && frame.key == Some(KeyCode::Enter)
            && arrow(held, left).is_some_and(|d| Some(d) != self.direction)
        {
            frame.key = None;
        }
        match context {
            Context::World | Context::Wake => {
                // Vitesse angulaire en radians par seconde, plus fine près du centre.
                let len = (right[0] * right[0] + right[1] * right[1]).sqrt();
                let speed = (1.0 + 4.0 * pad.speed) * len * dt;
                frame.look = [right[0] * speed, right[1] * speed * 0.8];
                if context == Context::World {
                    frame.movement = [left[0], -left[1]];
                    frame.jump = held & Y != 0;
                    frame.descend = held & L3 != 0;
                    frame.fire = held & RT != 0;
                    if pad.toggle_aim {
                        self.aiming ^= pressed & LT != 0;
                        frame.aim = self.aiming;
                    } else {
                        frame.aim = held & LT != 0;
                    }
                    // Bas seul pendant une demi-seconde. Une diagonale annule
                    // le geste jusqu'au prochain appui, comme un changement de menu.
                    if held != DOWN || self.blocked != 0 {
                        // Si le relâchement tombe sur le seuil de marche lente,
                        // le joueur peut avoir tenu Bas une demi-seconde entière.
                        if held == 0 && self.walk_hold > 0. && self.walk_hold <= dt + 1e-5 {
                            self.shortcut = Shortcut::Wait;
                        }
                        self.walk_hold = 0.;
                    } else if pressed == DOWN {
                        self.walk_hold = 0.5;
                    } else if self.walk_hold > 0. {
                        self.walk_hold -= dt;
                        if self.walk_hold <= 0. {
                            frame.key = Some(KeyCode::CapsLock);
                        }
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
                let notch = match held & (LEFT | RIGHT) {
                    LEFT => Some(KeyCode::PageUp),
                    RIGHT => Some(KeyCode::PageDown),
                    _ => None,
                };
                if notch.is_some() {
                    self.delay -= dt;
                    if notch != self.direction || self.delay <= 0. {
                        frame.key = frame.key.or(notch);
                        self.delay = if notch == self.direction { (self.delay + 0.095).max(0.) } else { 0.36 };
                    }
                }
                self.direction = notch;
                // Après un cran, attendre le retour du stick puis un nouveau geste.
                // Comme à l'ouverture, le repos du stick n'exige pas un zéro exact.
                let tilted = left[0].abs() > 0.15;
                if notch.is_some() {
                    self.wait[0] |= tilted;
                    self.wait_pin = true;
                    self.pin = false;
                } else if !self.wait_pin || tilted {
                    self.wait_pin = false;
                    if self.pin || left[0] != 0. {
                        frame.pin = Some(left[0]);
                    }
                    self.pin = left[0] != 0.;
                }
                frame.turn_lock = held & (A | RT) != 0;
            }
            Context::TextureQuestion | Context::TravelQuestion | Context::TradeQuestion => {
                // Une réponse par appui ou par mouvement du stick depuis le centre.
                let dir = arrow(pressed, left);
                self.wait[0] |= dir.is_some();
                // Si le choix et la validation arrivent ensemble, ne pas valider l'ancienne réponse.
                if frame.key != Some(KeyCode::Escape) {
                    frame.key = dir.or(frame.key);
                }
            }
            _ => {
                // Choisir avant de sacrifier une pièce ou de payer le marchand.
                if let Context::Repair { merchant } = context
                    && (frame.key == Some(KeyCode::Enter) || merchant && frame.key == Some(KeyCode::KeyA))
                {
                    let pages = if merchant { LB | RB | LT | RT } else { LT | RT };
                    let row = arrow(held, left).filter(|&key| {
                        matches!(key, KeyCode::ArrowUp | KeyCode::ArrowDown) && Some(key) != self.direction
                    });
                    frame.key = action(context, pressed & pages).or(row).or(frame.key);
                }
                if context == Context::Casino {
                    frame.bet = i32::from(held & RT != 0) - i32::from(held & LT != 0);
                }
                if pan {
                    frame.pan = right.map(|v| -v * 450. * dt);
                }
                let dir = arrow(held, left);
                if context == Context::Companion {
                    // Une direction nouvelle déplace le choix sans valider le précédent.
                    // Après une suspension, attendre aussi le repos du stick droit.
                    let turning = pressed & (X | UP | DOWN | LEFT | RIGHT) != 0 || dir.is_some() && dir != self.direction;
                    if frame.key == Some(KeyCode::Enter) && (self.wait[1] || turning) {
                        frame.key = None;
                    }
                    // Les flèches et le stick gauche gardent le défilement d'une part
                    // à l'autre. Leur laisser la main jusqu'au repos du stick droit.
                    if dir.is_some() || held & X != 0 {
                        self.wait[1] = true;
                    } else if frame.key != Some(KeyCode::Escape) {
                        frame.wheel = right;
                    }
                }
                self.delay -= dt;
                // Modifier d'abord la quantité si la validation tombe sur le même relevé.
                if matches!(context, Context::TradeAmount | Context::RecipeAmount)
                    && pressed & (A | X) != 0
                    && (dir.is_some() && dir != self.direction || pressed & (LB | RB) != 0
                        || context == Context::RecipeAmount && pressed & (LT | RT) != 0)
                {
                    frame.key = action(context, pressed & !(A | X));
                }
                if dir != self.direction || self.delay <= 0. {
                    frame.key = frame.key.or(dir);
                    // Conserver la fraction d'image déjà écoulée après l'échéance.
                    // Une direction nouvelle garde son délai et un à-coup ne cumule pas de retard.
                    self.delay = if dir == self.direction { (self.delay + 0.095).max(0.) } else { 0.36 };
                    self.direction = dir;
                }
            }
        }
        self.shortcut(&mut frame, left);
        frame
    }

    // Un stick au repos à la fermeture du menu peut bouger dès l'image suivante.
    // Les boutons et gâchettes restent soumis au réarmement habituel.
    pub(super) fn resume_sticks(&mut self, sample: Sample, pad: Gamepad) {
        self.resume = Some(sample.sticks(pad.dead_zone).map(|p| p != [0.; 2]));
    }

    /// À la revue, « suivant » valide le personnage. Le geste doit donc commencer
    /// sur le testeur, après le retour des deux gâchettes au seuil de repos.
    pub(super) fn vigor_page(&mut self, active: bool, sample: Sample) -> Option<KeyCode> {
        let triggers = self.last & (LT | RT);
        let left_idle = sample.axes[4] <= 6500;
        let right_idle = sample.axes[5] <= 6500;
        if !active || (left_idle && right_idle) {
            self.vigor_ready = active;
        } else if triggers != 0 && self.vigor_ready {
            self.vigor_ready = false;
            return match triggers {
                LT if right_idle => Some(KeyCode::PageUp),
                RT if left_idle => Some(KeyCode::PageDown),
                _ => None,
            };
        }
        None
    }

    pub(super) fn step_on_map(&mut self, sample: Sample, pad: Gamepad, dt: f32) -> Frame {
        let focus = self.context == Some(Context::Pipboy) && sample.buttons & !self.last & VIEW != 0;
        let mut frame = self.step(sample, Context::Pipboy, pad, dt);
        // Un seul geste : ne pas valider le lieu précédent ni déplacer le nouveau cadre.
        if focus && frame.key != Some(KeyCode::Escape) {
            self.wait[1] |= frame.pan != [0.; 2];
            frame.pan = [0.; 2];
            frame.key = Some(KeyCode::End);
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
    fn the_dpad_adjusts_the_pick_without_recentering_it() {
        let mut app = crate::App::new(crate::Options::default());
        app.start_picking(1, crate::formats::esm::Lock { level: 100, key: 0 }, 100);
        app.tick_picking(crate::game::lockpick::ENTER);
        let pad = Gamepad { dead_zone: 0., ..Gamepad::default() };
        let mut read = |buttons, x| {
            let sample = Sample { buttons, axes: [x, 0, 0, 0, 0, 0] };
            app.pad.frame = app.pad.input.step(sample, Lock, pad, 0.05);
            if let Some(key) = app.pad.frame.key {
                assert!(app.picking_key(key));
            }
            app.tick_picking(0.05);
            app.picking.as_ref().unwrap().state.pin
        };
        assert_eq!(read(RIGHT, 0), 0.);
        assert_eq!(read(0, 0), 0.);
        assert_eq!(read(0, i16::MAX), 90.);
        assert_eq!(read(LEFT, i16::MAX), 87.);
        assert_eq!(read(0, 8000), 87.);
        assert_eq!(read(0, 1), 87.);
        assert_eq!(read(RIGHT, 1), 90.);
        assert_eq!(read(0, 1), 90.);
        assert_eq!(read(0, -i16::MAX), -90.);
    }

    #[test]
    fn vigor_triggers_must_start_on_the_tester() {
        let mut input = Input::default();
        let mut read = |active, buttons, lt, rt| {
            let sample = Sample { buttons, axes: [0, 0, 0, 0, lt, rt] };
            let frame = input.step(sample, Creation, Gamepad::default(), 0.05);
            frame.key.or(input.vigor_page(active, sample))
        };
        read(false, 0, 0, 0);
        for rt in [9000, 12000, 6501, 12000, 6500, 11500] {
            assert_eq!(read(true, 0, 0, rt), None);
        }
        assert_eq!(read(true, 0, 0, 11501), Some(PageDown));
        for _ in 0..15 {
            assert_eq!(read(true, 0, 0, 22000), None);
        }
        read(true, 0, 0, 0);
        assert_eq!(read(true, 0, 9000, 22000), None);
        assert_eq!(read(true, 0, 0, 22000), None);
        read(true, 0, 0, 0);
        assert_eq!(read(true, 0, 22000, 22000), None);
        assert_eq!(read(true, 0, 22000, 0), None);
        read(true, 0, 0, 0);
        assert_eq!(read(true, 0, 22000, 0), Some(PageUp));
        read(true, 0, 0, 0);
        assert_eq!(read(true, A, 0, 22000), Some(Enter));
        assert_eq!(read(true, 0, 0, 22000), None);
        read(false, 0, 0, 0);
        assert_eq!(read(false, 0, 0, 22000), None);
    }

    #[test]
    fn a_repair_waits_for_the_chosen_spare_or_price() {
        for (shop, screen, before) in [(0, crate::Screen::Pipboy, Pipboy), (1, crate::Screen::Playing, Menu)] {
            let mut app = crate::App::new(crate::Options::default());
            app.world_loaded = true;
            app.menu.go_to(screen);
            app.menu.mending = Some(crate::game::mend::Mending::new(shop, 7, String::new()));
            let repair = app.pad_context();
            let mut input = Input::default();
            step(&mut input, before, 0, 0);
            step(&mut input, before, DOWN, 0);
            for _ in 0..10 {
                assert_eq!(step(&mut input, repair, DOWN, 0).key, None);
            }
            step(&mut input, repair, 0, 0);
            assert_eq!(step(&mut input, repair, DOWN | A, 0).key, Some(ArrowDown));
            step(&mut input, repair, DOWN, 0);
            assert_eq!(step(&mut input, repair, DOWN | A, 0).key, Some(Enter));
            step(&mut input, repair, 0, 0);
            let confirm = if shop == 0 { A } else { X };
            assert_eq!(step(&mut input, repair, confirm, 24000).key, Some(PageDown));
        }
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
    fn returning_to_the_title_with_up_held_does_not_select_quit() {
        use crate::game::menu::{Action, Page, Screen};

        let mut app = crate::App::new(crate::Options::default());
        let mut input = Input::default();
        app.menu.has_saves = true;
        app.menu.go_to(Screen::Pause);
        app.menu.open_page(Page::Leave);
        for buttons in [0, UP, 0, UP, UP | A] {
            match step(&mut input, app.pad_context(), buttons, 0).key {
                Some(ArrowUp) => app.menu.move_selection(-1, &app.game_data),
                Some(Enter) => {
                    assert_eq!(app.menu.activate(&app.game_data), Action::MainMenu);
                    app.menu.go_to(Screen::Main);
                }
                _ => {}
            }
        }
        assert!(app.menu.screen == Screen::Main);
        for _ in 0..7 {
            if step(&mut input, app.pad_context(), UP, 0).key == Some(ArrowUp) {
                app.menu.move_selection(-1, &app.game_data);
            }
        }
        assert_eq!(app.menu.activate(&app.game_data), Action::Continue);
    }

    #[test]
    fn opening_the_quit_page_with_up_held_keeps_return_selected() {
        use crate::game::menu::{Action, Page, Screen};

        let mut app = crate::App::new(crate::Options::default());
        let mut input = Input::default();
        app.menu.go_to(Screen::Pause);
        step(&mut input, app.pad_context(), 0, 0);
        assert_eq!(step(&mut input, app.pad_context(), UP, 0).key, Some(ArrowUp));
        app.menu.move_selection(-1, &app.game_data);
        assert_eq!(step(&mut input, app.pad_context(), UP | A, 0).key, Some(Enter));
        assert_eq!(app.menu.activate(&app.game_data), Action::Page(Page::Leave));
        app.menu.open_page(Page::Leave);

        // Relâcher seulement A. Une seconde validation doit ramener à la pause.
        for _ in 0..7 {
            if step(&mut input, app.pad_context(), UP, 0).key == Some(ArrowUp) {
                app.menu.move_selection(-1, &app.game_data);
            }
        }
        assert_eq!(step(&mut input, app.pad_context(), UP | A, 0).key, Some(Enter));
        assert_eq!(app.menu.activate(&app.game_data), Action::Page(Page::Root));

        // Un nouvel appui sur Haut atteint bien « Quitter ».
        step(&mut input, app.pad_context(), 0, 0);
        assert_eq!(step(&mut input, app.pad_context(), UP, 0).key, Some(ArrowUp));
        app.menu.move_selection(-1, &app.game_data);
        assert_eq!(app.menu.activate(&app.game_data), Action::Quit);
    }

    #[test]
    fn holding_sneak_descends_without_toggling_it_twice() {
        for (layout, stick, jump) in [
            (Layout::Vegas, L3, Y), (Layout::Jumper, L3, LB),
            (Layout::Southpaw, R3, Y), (Layout::Fallout4, R3, Y),
        ] {
            let settings = Gamepad { layout, ..Default::default() };
            let mut pad = crate::pad::Pad::default();
            let mut input = Input::default();
            let mut read = |context, buttons| input.step(Sample { buttons, ..Default::default() }, context, settings, 0.02);
            read(World, 0);
            pad.frame = read(World, stick);
            assert_eq!(pad.frame.key, Some(ControlLeft));
            assert_eq!(pad.rise(false, false), -1.);
            assert_eq!(pad.rise(false, true), -1.);
            assert_eq!(pad.rise(true, false), 0.);
            pad.frame = read(World, stick);
            assert_eq!(pad.frame.key, None);
            assert_eq!(pad.rise(false, false), -1.);
            pad.frame = read(World, stick | jump);
            assert_eq!(pad.rise(false, false), 0.);
            assert_eq!(pad.rise(false, true), 0.);
            assert_eq!(pad.rise(true, true), 1.);
            pad.frame = read(World, jump);
            assert_eq!(pad.rise(false, false), 1.);
            assert_eq!(pad.rise(true, false), 1.);
            read(Menu, stick);
            pad.frame = read(World, stick);
            assert_eq!(pad.rise(false, false), 0.);
            assert_eq!(pad.frame.key, None);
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
    fn mouse_aim_cancels_the_sprint_click_but_preserves_held_buttons() {
        for (layout, button) in [(Layout::Vegas, LB), (Layout::Fallout4, L3), (Layout::Jumper, Y), (Layout::Southpaw, LB)] {
            let mut app = crate::App::new(crate::Options::default());
            app.menu.go_to(crate::Screen::Playing);
            app.world_loaded = true;
            let pad = Gamepad { layout, ..Default::default() };
            app.pad.input.step(Sample::default(), World, pad, 0.02);
            let mut sample = Sample { buttons: button, ..Default::default() };
            sample.axes[if layout == Layout::Southpaw { 3 } else { 1 }] = i16::MIN;
            app.pad.frame = app.pad.input.step(sample, World, pad, 0.02);
            assert!(app.pad.motion().2);
            if layout == Layout::Fallout4 {
                sample.buttons = 0;
            }
            app.sights.held = true;
            app.frame(0.02);
            assert_eq!(app.pad.motion().2, layout != Layout::Fallout4, "{layout:?}");
            app.sights.held = false;
            app.pad.frame = app.pad.input.step(sample, World, pad, 0.02);
            assert_eq!(app.pad.motion().2, layout != Layout::Fallout4, "{layout:?}");
        }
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
    fn changing_aim_in_vats_requires_a_new_attack_press() {
        for (dir, button, trigger, arrow) in [(RIGHT, A, 0, ArrowRight), (DOWN, 0, 32767, ArrowDown)] {
            let mut input = Input::default();
            step(&mut input, Vats, 0, 0);
            assert_eq!(step(&mut input, Vats, dir | button, trigger).key, Some(arrow));
            assert_eq!(step(&mut input, Vats, dir | button, trigger).key, None);
            step(&mut input, Vats, dir, 0);
            assert_eq!(step(&mut input, Vats, dir | button, trigger).key, Some(Enter));
        }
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
    fn up_changes_ammo_once_in_play_and_never_while_assigning_an_item() {
        let mut input = Input::default();
        for held in [0, UP, UP, UP] {
            assert_eq!(step(&mut input, World, held, 0).key, None);
        }
        assert_eq!(step(&mut input, World, 0, 0).key, Some(Digit2));
        assert_eq!(step(&mut input, World, 0, 0).key, None);
        input.item = Some((2, 4, 17));
        for held in [0, R3, R3 | UP, R3, 0, R3, R3 | UP, UP, 0] {
            assert_eq!(step(&mut input, Pipboy, held, 0).key, None);
        }
    }

    #[test]
    fn diagonals_keep_their_slot_until_the_pad_returns_to_rest() {
        let mut input = Input::default();
        step(&mut input, World, 0, 0);
        for (vertical, side, key) in [
            (UP, LEFT, Digit1), (UP, RIGHT, Digit3), (DOWN, LEFT, Digit6), (DOWN, RIGHT, Digit8),
        ] {
            for first in [vertical, side] {
                for last in [vertical, side] {
                    for d in [first, vertical | side, last, last] {
                        assert_eq!(step(&mut input, World, d, 0).key, None);
                    }
                    assert_eq!(step(&mut input, World, 0, 0).key, Some(key));
                    assert_eq!(step(&mut input, World, 0, 0).key, None);
                }
            }
        }
        for (d, key) in [(UP, Some(Digit2)), (DOWN, Some(Digit7)), (LEFT, Some(Digit4)), (RIGHT, Some(Digit5))] {
            step(&mut input, World, d, 0);
            assert_eq!(step(&mut input, World, 0, 0).key, key);
        }
        for n in [10, 15] {
            for _ in 0..n { step(&mut input, World, DOWN, 0); }
            assert_eq!(step(&mut input, World, 0, 0).key, None);
        }
    }

    #[test]
    fn a_binding_starts_with_r3_alone_and_never_uses_the_item() {
        let mut input = Input::default();
        input.item = Some((2, 4, 17));
        step(&mut input, Pipboy, 0, 0);
        for buttons in [R3 | A, A, LEFT, R3 | Y] {
            for held in [R3, R3 | LEFT, buttons, LEFT | A, 0] {
                assert_eq!(step(&mut input, Pipboy, held, 0).key, None);
            }
        }
        assert!(step(&mut input, Pipboy, R3, 0).binding);
        let frame = step(&mut input, Pipboy, R3 | LEFT, 0);
        assert_eq!((frame.key, frame.pointed), (None, Some(Digit4)));
        assert_eq!(step(&mut input, Pipboy, R3, 0).key, Some(Digit4));
        assert_eq!(step(&mut input, Pipboy, R3, 0).key, None);
    }

    #[test]
    fn one_gesture_cannot_bind_and_take_or_use_a_shortcut_twice() {
        let mut a = crate::quick::tests::items();
        a.scene.machine.give(3000, 2);
        a.menu.quick.seen = Some((a.menu.pipboy_view(), 3000));
        a.pad.input.item = Some((2, 0, 3000));
        for action in [crate::App::pipboy_use, crate::App::consider_drop] {
            for buttons in [0, R3, R3 | UP | LEFT] {
                a.pad.frame = step(&mut a.pad.input, Pipboy, buttons, 0);
            }
            assert_eq!(a.pad.frame.pointed, Some(Digit1));
            assert!(action(&mut a));
            assert_eq!(step(&mut a.pad.input, Pipboy, R3, 0).key, None);
            a.pad.frame = step(&mut a.pad.input, Pipboy, 0, 0);
        }
        a.pressed.insert(Digit1);
        assert!(a.quick_key(Digit1));
        assert!(a.pipboy_use());
        assert_eq!(a.scene.machine.player().inventory[&3000], 3);
        a.pressed.remove(&Digit1);
        assert!(a.pipboy_use());
        assert_eq!(a.scene.machine.player().inventory[&3000], 2);

        a.menu.go_to(crate::Screen::Playing);
        a.pad.input.item = None;
        step(&mut a.pad.input, World, 0, 0);
        step(&mut a.pad.input, World, UP | LEFT, 0);
        a.pressed.insert(Digit1);
        assert!(a.quick_key(Digit1));
        a.pressed.remove(&Digit1);
        assert_eq!(step(&mut a.pad.input, World, 0, 0).key, None);
        assert_eq!(a.scene.machine.player().inventory[&3000], 1);
    }

    #[test]
    fn only_a_deliberate_hold_of_dpad_down_toggles_slow_walking() {
        for layout in Layout::ALL {
            let pad = Gamepad { layout, ..Default::default() };
            let mut input = Input::default();
            let mut read = |context, buttons| input.step(Sample { buttons, ..Default::default() }, context, pad, 1. / 16.).key;

            read(Menu, 0);
            assert_eq!(read(Menu, DOWN), Some(ArrowDown));
            for _ in 0..16 {
                assert_eq!(read(World, DOWN), None, "Bas déjà tenu à la reprise");
            }
            for other in [LEFT, RIGHT, UP, A] {
                read(World, 0);
                for _ in 0..4 {
                    assert_eq!(read(World, DOWN), None);
                }
                assert_eq!(read(World, DOWN | other), (other == A).then_some(KeyE));
                for _ in 0..16 {
                    assert_eq!(read(World, DOWN), None, "maintien interrompu");
                }
            }
            for _ in 0..2 {
                read(World, 0);
                for _ in 0..8 {
                    assert_eq!(read(World, DOWN), None);
                }
                assert_eq!(read(World, DOWN), Some(CapsLock));
                for _ in 0..16 {
                    assert_eq!(read(World, DOWN), None, "une seule bascule par appui");
                }
            }
        }
    }

    #[test]
    fn list_repeat_keeps_the_time_left_between_frames() {
        for fps in [30, 32, 60, 120, 144, 240] {
            let mut input = Input::default();
            step(&mut input, Menu, 0, 0);
            let held = Sample { buttons: DOWN, ..Default::default() };
            // Appui à t=0, puis 49 répétitions de 360 ms à 4 920 ms incluses.
            let mut moves = 0;
            for _ in 0..=5 * fps {
                let frame = input.step(held, Menu, Gamepad::default(), 1. / fps as f32);
                moves += usize::from(frame.key == Some(ArrowDown));
            }
            assert_eq!(moves, 50, "{fps} Hz");
            assert_eq!(step(&mut input, Menu, UP, 0).key, Some(ArrowUp));
            for _ in 0..7 {
                assert_eq!(step(&mut input, Menu, UP, 0).key, None);
            }
            assert_eq!(step(&mut input, Menu, UP, 0).key, Some(ArrowUp));
        }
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
    fn closing_a_menu_only_waits_for_sticks_that_were_deflected() {
        let pad = Gamepad::default();
        let mut input = Input::default();
        let mut sample = Sample { buttons: B, axes: [0, -32767, 0, 0, 0, 32767] };
        input.resume_sticks(sample, pad);
        sample.axes[2] = 32767;
        for _ in 0..3 {
            let frame = input.step(sample, World, pad, 1. / 60.);
            assert!(frame.look[0] > 0.);
            assert_eq!(frame.movement, [0.; 2]);
            assert!(!frame.fire && frame.key.is_none());
        }
        input.step(Sample::default(), World, pad, 1. / 60.);
        let frame = input.step(sample, World, pad, 1. / 60.);
        assert!(frame.movement[1] > 0. && frame.fire);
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
    fn partly_held_triggers_must_be_released_after_resuming() {
        let mut input = Input::default();
        let mut read = |value| {
            let sample = Sample { axes: [0, 0, 0, 0, value, value], ..Default::default() };
            let frame = input.step(sample, World, Gamepad::default(), 0.02);
            (frame.fire, frame.aim)
        };
        for value in [9000, 12000, 6501, 12000, 6500, 11500] {
            assert_eq!(read(value), (false, false), "{value}");
        }
        assert_eq!(read(11501), (true, true));
        assert_eq!(read(9000), (true, true));
        assert_eq!(read(6500), (false, false));

        assert_eq!(step(&mut input, Vats, 0, 9000).key, None);
        assert_eq!(step(&mut input, Vats, 0, 12000).key, None);
        step(&mut input, Vats, 0, 0);
        assert_eq!(step(&mut input, Vats, 0, 12000).key, Some(Enter));
    }

    #[test]
    fn holding_down_on_the_map_does_not_answer_the_travel_prompt() {
        use crate::game::talk::MessageView;
        let mut app = crate::App::new(crate::Options::default());
        app.world_loaded = true;
        app.menu.go_to(crate::Screen::Pipboy);
        let mut input = Input::default();
        step(&mut input, app.pad_context(), 0, 0);
        assert_eq!(step(&mut input, app.pad_context(), DOWN, 0).key, Some(ArrowDown));
        assert_eq!(step(&mut input, app.pad_context(), DOWN | A, 0).key, Some(Enter));
        let buttons = vec!["Oui".into(), "Non".into()];
        app.menu.ask = Some((1, MessageView { buttons, ..Default::default() }));
        for _ in 0..15 {
            if let Some(key) = step(&mut input, app.pad_context(), DOWN, 0).key {
                assert!(app.voyage_key(key));
            }
        }
        assert_eq!(app.menu.ask.as_ref().unwrap().1.selected, 0);
        step(&mut input, app.pad_context(), 0, 0);
        let key = step(&mut input, app.pad_context(), DOWN, 0).key.unwrap();
        assert!(app.voyage_key(key));
        assert_eq!(app.menu.ask.as_ref().unwrap().1.selected, 1);
        app.menu.ask = None;
        for _ in 0..15 {
            assert_eq!(step(&mut input, app.pad_context(), DOWN, 0).key, None);
        }
        step(&mut input, app.pad_context(), 0, 0);
        assert_eq!(step(&mut input, app.pad_context(), DOWN, 0).key, Some(ArrowDown));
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
    fn changing_a_texture_answer_and_confirming_together_only_moves_the_selection() {
        let mut input = Input::default();
        step(&mut input, TextureQuestion, 0, 0);
        // « Oui » est sélectionné à l'ouverture. Bas et A ne doivent pas l'accepter.
        assert_eq!(step(&mut input, TextureQuestion, DOWN | A, 0).key, Some(ArrowDown));
        assert_eq!(step(&mut input, TextureQuestion, DOWN, 0).key, None);
        assert_eq!(step(&mut input, TextureQuestion, DOWN | A, 0).key, Some(Enter));
        step(&mut input, TextureQuestion, 0, 0);
        assert_eq!(step(&mut input, TextureQuestion, UP | B, 0).key, Some(Escape));
    }

    #[test]
    fn a_held_direction_cannot_cross_the_texture_question() {
        let mut app = crate::App::new(crate::Options::default());
        assert!(app.menu.options.open(crate::game::menu::options::Section::Audio));
        let mut input = Input::default();
        step(&mut input, app.pad_context(), 0, 0);
        assert_eq!(step(&mut input, app.pad_context(), RIGHT, 0).key, Some(ArrowRight));
        app.menu.options.report("essai");
        for _ in 0..12 {
            assert_eq!(step(&mut input, app.pad_context(), RIGHT, 0).key, None);
        }
        step(&mut input, app.pad_context(), 0, 0);
        assert_eq!(step(&mut input, app.pad_context(), LEFT, 0).key, Some(ArrowLeft));
        for _ in 0..12 {
            assert_eq!(step(&mut input, app.pad_context(), LEFT, 0).key, None);
        }
        assert_eq!(step(&mut input, app.pad_context(), LEFT | A, 0).key, Some(Enter));
        app.option_key(Enter, false);
        for _ in 0..12 {
            assert_eq!(step(&mut input, app.pad_context(), LEFT, 0).key, None);
        }
        step(&mut input, app.pad_context(), 0, 0);
        assert_eq!(step(&mut input, app.pad_context(), RIGHT, 0).key, Some(ArrowRight));
        for _ in 0..7 {
            assert_eq!(step(&mut input, app.pad_context(), RIGHT, 0).key, None);
        }
        assert_eq!(step(&mut input, app.pad_context(), RIGHT, 0).key, Some(ArrowRight));
    }

    #[test]
    fn holding_up_on_a_recipe_does_not_make_ten_extra_items() {
        use crate::formats::esm::{EsmContents, recipes::Recipe};
        use crate::game::craft::Bench;
        let mut app = crate::App::new(crate::Options::default());
        let mut data = EsmContents::default();
        data.recipes.insert(100, Recipe { needs: vec![(1, 1)], yields: vec![(2, 1)], ..Default::default() });
        data.recipes.insert(101, Recipe::default());
        app.scene.contents = std::sync::Arc::new(data);
        app.scene.machine.give(1, 30);
        app.menu.go_to(crate::Screen::Playing);
        app.world_loaded = true;
        let mut bench = Bench::new(&app.scene.contents, 0, &[100, 101]);
        bench.refresh(&app.scene.contents, [(1, 30)].into(), [0; 13]);
        app.menu.bench = Some(bench);
        // Revenir à la première recette et garder Haut pendant que la quantité s'ouvre.
        let mut input = Input::default();
        for buttons in [0, DOWN, UP, UP | A].into_iter().chain([UP; 8]).chain([0, A]) {
            if let Some(key) = step(&mut input, app.pad_context(), buttons, 0).key {
                assert!(app.bench_key(key));
            }
        }
        let bag = &app.scene.machine.player().inventory;
        assert_eq!(bag.get(&1), Some(&29));
        assert_eq!(bag.get(&2), Some(&1));
    }

    fn stack_menu() -> crate::App {
        let mut app = crate::App::new(crate::Options::default());
        let mut data = crate::formats::esm::EsmContents::default();
        data.names.insert(1, "Assiette".into());
        data.names.insert(2, "Cartouche".into());
        app.scene.contents = std::sync::Arc::new(data);
        app.menu.go_to(crate::Screen::Playing);
        app.world_loaded = true;
        app
    }

    fn select_stack(app: &mut crate::App) {
        // Descendre sur la pile et garder Bas pendant que le choix de quantité s'ouvre.
        let mut input = Input::default();
        for buttons in [0, DOWN, DOWN | A].into_iter().chain([DOWN; 8]).chain([0, A]) {
            if let Some(key) = step(&mut input, app.pad_context(), buttons, 0).key {
                assert!(app.exchange_key(key) || app.barter_key(key));
            }
        }
    }

    #[test]
    fn holding_down_in_the_bag_does_not_change_the_drop_amount() {
        let mut app = crate::App::new(crate::Options::default());
        app.world_loaded = true;
        app.menu.go_to(crate::Screen::Pipboy);
        app.menu.next_pipboy_tab(1);
        let mut input = Input::default();
        step(&mut input, app.pad_context(), 0, 0);
        assert_eq!(step(&mut input, app.pad_context(), DOWN, 0).key, Some(ArrowDown));
        assert_eq!(step(&mut input, app.pad_context(), DOWN | Y, 0).key, Some(Delete));
        app.menu.dropping = Some(crate::game::container::Dropping::new(1, 30));
        for buttons in [DOWN; 8] {
            if let Some(key) = step(&mut input, app.pad_context(), buttons, 0).key {
                assert!(app.dropping_key(key));
            }
        }
        assert_eq!(app.menu.dropping.as_ref().unwrap().amount, 30);
        step(&mut input, app.pad_context(), 0, 0);
        let key = step(&mut input, app.pad_context(), DOWN, 0).key.unwrap();
        assert!(app.dropping_key(key));
        assert_eq!(app.menu.dropping.as_ref().unwrap().amount, 20);
    }

    #[test]
    fn holding_down_in_a_container_does_not_leave_ten_items_behind() {
        let mut app = stack_menu();
        let mut chest = crate::game::container::Exchange::new(9, String::new(), vec![(1, 1), (2, 30)], None);
        let stock = app.scene.machine.content(chest.form, &chest.stock);
        chest.refresh(&app.scene.contents, std::iter::empty(), stock, &|_, _| None);
        app.menu.exchange = Some(chest);
        select_stack(&mut app);
        assert_eq!(app.scene.machine.player().inventory.get(&2), Some(&30));
    }

    #[test]
    fn choosing_a_quantity_and_confirming_together_only_adjusts_it() {
        for (page, button, direction, expected) in [
            (TradeAmount, A, DOWN, ArrowDown),
            (TradeAmount, X, LEFT, ArrowLeft),
            (RecipeAmount, A, UP, ArrowUp),
            (TradeAmount, A, RB, PageDown),
            (RecipeAmount, X, LT, PageUp),
        ] {
            let mut input = Input::default();
            step(&mut input, page, 0, 0);
            assert_eq!(step(&mut input, page, direction | button, 0).key, Some(expected));
            assert_eq!(step(&mut input, page, direction, 0).key, None);
            let confirm = if button == A { Enter } else { KeyA };
            assert_eq!(step(&mut input, page, direction | button, 0).key, Some(confirm));
            assert_eq!(step(&mut input, page, direction | B, 0).key, Some(Escape));
        }
    }

    #[test]
    fn holding_down_at_a_merchant_does_not_reduce_the_offer() {
        use crate::game::barter::{Barter, Rates};
        let mut app = stack_menu();
        let rates = Rates::new(|_, usual| usual, 0.0, 0.0);
        let mut shop = Barter::new(9, 8, vec![(1, 1), (2, 30)], String::new(), 0, rates);
        let stock = app.scene.machine.content(shop.chest, &shop.stock);
        shop.refresh(&app.scene.contents, &Default::default(), stock, &[], 0xF, &|_, _| None);
        app.menu.barter = Some(shop);
        select_stack(&mut app);
        assert_eq!(app.menu.barter.as_ref().unwrap().deal.get(&2), Some(&30));
        assert!(!app.scene.machine.player().inventory.contains_key(&2));
    }

    #[test]
    fn holding_down_in_a_trade_cannot_answer_the_cancellation_prompt() {
        use crate::game::barter::{Barter, Rates};
        let mut app = stack_menu();
        let rates = Rates::new(|_, usual| usual, 0.0, 0.0);
        let mut shop = Barter::new(9, 8, vec![(1, 2), (2, 1)], String::new(), 0, rates);
        let stock = app.scene.machine.content(shop.chest, &shop.stock);
        shop.refresh(&app.scene.contents, &Default::default(), stock, &[], 0xF, &|_, _| None);
        app.menu.barter = Some(shop);
        let mut input = Input::default();
        for buttons in [0, A, 0, DOWN, DOWN | B].into_iter().chain([DOWN; 10]) {
            if let Some(key) = step(&mut input, app.pad_context(), buttons, 0).key {
                assert!(app.barter_key(key));
            }
        }
        let shop = app.menu.barter.as_ref().unwrap();
        assert_eq!(shop.deal.get(&1), Some(&1));
        assert_eq!(shop.question().unwrap().selected, 0);
        // Une nouvelle pression choisit « Non ». Au retour, elle ne déplace pas la liste.
        for buttons in [0, DOWN, DOWN | A] {
            if let Some(key) = step(&mut input, app.pad_context(), buttons, 0).key {
                assert!(app.barter_key(key));
            }
        }
        assert!(app.menu.barter.as_ref().unwrap().question().is_none());
        for _ in 0..10 {
            assert_eq!(step(&mut input, app.pad_context(), DOWN, 0).key, None);
        }
        step(&mut input, app.pad_context(), 0, 0);
        assert_eq!(step(&mut input, app.pad_context(), DOWN, 0).key, Some(ArrowDown));
    }

    #[test]
    fn choosing_no_and_confirming_together_never_accepts_travel_or_drops_a_deal() {
        use crate::game::barter::{Barter, Rates};
        use crate::game::talk::MessageView;

        let mut app = crate::App::new(crate::Options::default());
        let mut input = Input::default();
        app.menu.go_to(crate::Screen::Pipboy);
        let buttons = vec!["Oui".into(), "Non".into()];
        app.menu.ask = Some((1, MessageView { buttons, ..Default::default() }));
        step(&mut input, app.pad_context(), 0, 0);
        assert_eq!(step(&mut input, app.pad_context(), DOWN | A, 0).key, Some(ArrowDown));

        app.menu.go_to(crate::Screen::Playing);
        let rates = Rates::new(|_, usual| usual, 0.0, 0.0);
        let mut shop = Barter::new(9, 8, vec![], String::new(), 0, rates);
        shop.deal.insert(1, 1);
        shop.back(&app.game_data);
        app.menu.barter = Some(shop);
        for button in [A, X] {
            for (direction, key) in [(DOWN, ArrowDown), (RB, PageDown)] {
                step(&mut input, app.pad_context(), 0, 0);
                assert_eq!(step(&mut input, app.pad_context(), direction | button, 0).key, Some(key));
                assert_eq!(step(&mut input, app.pad_context(), direction | B, 0).key, Some(Escape));
            }
        }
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
    fn left_shoulder_leaves_radiation_without_taking_radaway() {
        use crate::game::{controls::Layout, pipboy};
        let mut app = crate::App::new(crate::Options::default());
        app.menu.go_to(crate::Screen::Pipboy);
        for layout in Layout::ALL {
            app.menu.open_sub_tab(0);
            app.menu.point_row(pipboy::status::RADIATION);
            let mut input = Input::default();
            let pad = Gamepad { layout, ..Default::default() };
            input.step(Sample::default(), Pipboy, pad, 0.02);
            let frame = input.step(Sample { buttons: LB, ..Default::default() }, Pipboy, pad, 0.02);
            let key = app.pipboy_pad_key(frame.key.unwrap());
            assert!(!key.is_some_and(|k| app.pipboy_body_key(k)), "LB ne doit pas prendre de remède");
            assert_eq!(app.menu.pipboy_view().sub, pipboy::GENERAL);
        }
    }

    #[test]
    fn viewing_a_map_goal_cannot_confirm_the_previous_pin() {
        let mut input = Input::default();
        let mut read = |buttons, x| {
            let sample = Sample { buttons, axes: [0, 0, x, 0, 0, 0] };
            input.step_on_map(sample, Gamepad::default(), 0.02)
        };
        assert_eq!(read(VIEW, 0).key, None);
        read(0, 0);
        let focus = read(VIEW | A, 30000);
        assert_eq!(focus.key, Some(End));
        assert_eq!(focus.pan, [0.; 2]);
        assert_eq!(read(VIEW | A, 30000).key, None);
        assert_eq!(read(0, 30000).pan, [0.; 2]);
        read(0, 0);
        assert_eq!(read(VIEW | B, 0).key, Some(Escape));
        read(0, 0);
        assert_eq!(read(A, 0).key, Some(Enter));
    }

    #[test]
    fn status_buttons_follow_the_row_and_leave_prompts_alone() {
        use crate::game::pipboy::status;
        let mut app = crate::App::new(crate::Options::default());
        app.menu.go_to(crate::Screen::Pipboy);
        for (row, x, y) in [(status::CONDITION, KeyS, KeyE), (status::RADIATION, KeyA, KeyX)] {
            app.menu.point_row(row);
            assert_eq!(app.pipboy_pad_key(action(Pipboy, X).unwrap()), Some(x));
            assert_eq!(app.pipboy_pad_key(action(Pipboy, Y).unwrap()), Some(y));
        }
        app.menu.ask = Some((1, Default::default()));
        for button in [LB, X, Y] {
            let key = action(Pipboy, button).unwrap();
            assert_eq!(app.pipboy_pad_key(key), Some(key));
        }
        assert_eq!(app.menu.pipboy_view().sub, 0);
    }

    #[test]
    fn pressing_the_tilted_stick_recenters_without_panning_on_release() {
        let mut input = Input::default();
        let mut sample = |buttons, x| {
            let pad = Sample { buttons, axes: [0, 0, x, 0, 0, 0] };
            input.step(pad, Pipboy, Gamepad::default(), 1. / 60.)
        };
        sample(0, 0);
        assert_eq!(sample(R3, 8000).pan, [0.; 2]);
        assert_eq!(sample(0, 8000).pan, [0.; 2], "relâchement de R3");
        sample(0, 0);
        let click = sample(R3, i16::MAX);
        assert_eq!(click.key, Some(Home));
        assert_eq!(click.pan, [0.; 2]);
        for x in [i16::MAX, 8000, 0] {
            assert_eq!(sample(0, x).pan, [0.; 2]);
        }
        assert!(sample(0, i16::MAX).pan[0] < 0.);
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
    fn the_sticks_wait_for_the_same_radius_in_every_direction_after_resuming() {
        let pad = Gamepad::default();
        for (x, y) in [(10000, 0), (6000, 8000), (-8000, 6000)] {
            let mut input = Input::default();
            let held = Sample { axes: [x, y, x, y, 0, 0], buttons: 0 };
            for context in [World, Pipboy] {
                for _ in 0..2 {
                    let frame = input.step(held, context, pad, 0.02);
                    assert_eq!((frame.movement, frame.look, frame.pan), ([0.; 2], [0.; 2], [0.; 2]));
                }
                input.step(Sample::default(), context, pad, 0.02);
                let frame = input.step(held, context, pad, 0.02);
                if context == World {
                    assert!(frame.movement != [0.; 2] && frame.look != [0.; 2]);
                } else {
                    assert_ne!(frame.pan, [0.; 2]);
                }
            }
        }
    }

    #[test]
    fn top_button_reads_a_recording_but_keeps_drop_and_trials() {
        use crate::formats::esm::{EsmContents, Note};
        let mut app = crate::App::new(crate::Options::default());
        let mut data = EsmContents::default();
        data.notes.insert(1, Note::Recording { topic: 2, speaker: 3 });
        app.scene.contents = std::sync::Arc::new(data);
        app.scene.machine.learn_note(1);
        app.world_loaded = true;
        app.menu.go_to(crate::Screen::Pipboy);
        let y = action(Pipboy, Y).unwrap();
        app.menu.next_pipboy_tab(1);
        assert_eq!(app.pad_note_key(y), Delete);
        app.menu.next_pipboy_tab(1);
        app.menu.open_sub_tab(crate::game::pipboy::NOTES);
        assert_eq!(app.pad_note_key(y), Space);
        assert_eq!(app.pad_note_key(action(Pipboy, A).unwrap()), Enter);
        assert_eq!(app.pad_note_key(action(Pipboy, X).unwrap()), KeyR);
        app.menu.ask = Some((1, Default::default()));
        assert_eq!(app.pad_note_key(y), Delete);
        app.menu.ask = None;
        assert!(app.menu.toggle_trials());
        assert_eq!(app.pad_note_key(y), Delete);
    }

    #[test]
    fn the_wheel_waits_for_neutral_and_keeps_both_navigation_methods_separate() {
        let mut input = Input::default();
        let mut push = |buttons, x| input.step(
            Sample { buttons, axes: [0, 0, x, 0, 0, 0] }, Companion, Gamepad::default(), 0.05,
        );
        let held = push(A, 32767);
        assert_eq!((held.key, held.wheel), (None, [0.; 2]));
        push(0, 32767);
        assert_eq!(push(A, 32767).key, None);
        assert_eq!(push(0, 0).wheel, [0.; 2]);
        assert_eq!(push(0, 4000).wheel, [0.; 2]);
        // La roue reçoit maintenant la position continue jusqu'à la zone morte.
        let soft = push(0, 8000).wheel;
        assert!(soft[0] > 0. && soft[0] < 0.15 && soft[1] == 0.);
        let confirm = push(A, 32767);
        assert_eq!((confirm.key, confirm.wheel), (Some(Enter), [1., 0.]));
        let dpad = push(LEFT, 32767);
        assert_eq!((dpad.key, dpad.wheel), (Some(ArrowLeft), [0.; 2]));
        assert_eq!(push(0, 32767).wheel, [0.; 2]);
        assert_eq!(push(A | RIGHT, 32767).key, Some(ArrowRight));
        push(RIGHT, 0);
        assert_eq!(push(A | RIGHT, 0).key, Some(Enter));
        push(0, 0);
        assert_eq!(push(B, 32767).key, Some(Escape));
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
