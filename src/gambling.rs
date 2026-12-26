//! S'asseoir à une table de casino. Les règles sont dans [`crate::game::casino`] ; ce module ouvre la
//! partie, lui passe les touches, la souris et la manette, paie, et montre la table.
//!
//! La table est celle du jeu, avec sa caméra et ses séquences, posée loin sous la cellule.

use std::collections::HashMap;

use winit::keyboard::KeyCode;

use crate::App;
use crate::formats::esm::casino::Casino;
use crate::game::casino::blackjack::Blackjack;
use crate::game::casino::roulette::{Roulette, told as roulette_number};
use crate::game::casino::slots::Slots;
use crate::game::casino::{Bank, Dice, Key, Rules, Stake, View, panel};
use crate::game::character::Special;
use crate::game::script::Machine as Scripts;
use crate::game::script::gambling::{BANNED, Game, Table};
use crate::render::Renderer;
use crate::vfs::VirtualFileSystem;

mod blackjack;
mod roulette;
mod slots;
mod stage;

use stage::Stage;

/// Une touche de mise tenue la fait courir : le temps d'arrêt, la cadence, et les pas successifs.
const DELAY: f32 = 0.35;
const PERIOD: f32 = 0.07;
const STRIDES: [i32; 3] = [1, 5, 10];
/// Combien de pas avant de passer au suivant.
const STRIDE: u32 = 10;

/// Les jetons du joueur dans ce casino.
struct Till<'a> {
    scripts: &'a mut Scripts,
    casino: u32,
}

impl Bank for Till<'_> {
    fn chips(&self) -> i32 {
        self.scripts.chips(self.casino)
    }
    fn stake(&mut self, amount: i32) -> bool {
        self.scripts.stake(self.casino, amount)
    }
    fn pay(&mut self, amount: i32) {
        self.scripts.pay_out(self.casino, amount);
    }
}

/// La partie et ce qui la montre.
enum Play {
    Blackjack(Blackjack),
    Slots(Slots),
    Roulette(Roulette),
}

impl Play {
    fn rules(&mut self) -> &mut dyn Rules {
        match self {
            Play::Blackjack(game) => game,
            Play::Slots(game) => game,
            Play::Roulette(game) => game,
        }
    }

    fn view(&self, chips: i32, winnings: i32) -> View {
        match self {
            Play::Blackjack(game) => game.view(chips, winnings),
            Play::Slots(game) => game.view(chips, winnings),
            Play::Roulette(game) => game.view(chips, winnings),
        }
    }
}

/// Les modèles d'une table, gardés d'une partie à l'autre avec leurs emplacements.
enum Props {
    Blackjack(blackjack::Props),
    Slots(slots::Props),
    Roulette(roulette::Props),
}

impl Props {
    fn load(game: Game, vfs: &VirtualFileSystem, renderer: &mut Renderer, casino: &Casino) -> Option<Self> {
        match game {
            Game::Blackjack => blackjack::Props::load(vfs, renderer, casino).map(Props::Blackjack),
            Game::Slots => slots::Props::load(vfs, casino).map(Props::Slots),
            Game::Roulette => roulette::Props::load(vfs, renderer, casino).map(Props::Roulette),
        }
    }

    fn hide(&mut self, renderer: &mut Renderer) {
        match self {
            Props::Blackjack(props) => props.hide(renderer),
            Props::Slots(props) => props.hide(renderer),
            Props::Roulette(props) => props.hide(renderer),
        }
    }
}

/// Les tables déjà montrées.
#[derive(Default)]
pub(crate) struct Tables(HashMap<(Game, u32), Props>);

/// Le joueur assis.
pub(crate) struct Seat {
    table: Table,
    play: Play,
    stage: Option<Stage>,
    /// Depuis quand une touche de mise est tenue, et combien de fois elle a servi.
    held: (f32, u32),
}

/// La touche du menu que vaut une touche du clavier.
fn key_of(code: KeyCode) -> Option<Key> {
    Some(match code {
        KeyCode::KeyF => Key::F,
        KeyCode::KeyW => Key::W,
        KeyCode::KeyE => Key::E,
        KeyCode::KeyQ => Key::Q,
        KeyCode::KeyS => Key::S,
        KeyCode::KeyR | KeyCode::Escape | KeyCode::Tab => Key::R,
        _ => return None,
    })
}

impl App {
    /// `Show…MenuParams` : la table s'ouvre.
    pub(crate) fn sit_at(&mut self, table: Table) {
        if self.talk_menu_open() {
            return;
        }
        let contents = self.scene.contents.clone();
        let Some(casino) = contents.casinos.get(&table.casino) else { return };
        let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64);
        let dice = Dice::new(seed, self.character.special[Special::Luck.index()]);
        let mut stake = Stake::new(table.least, table.most);
        stake.fit(self.scene.machine.chips(table.casino));
        let play = match table.game {
            Game::Blackjack => Play::Blackjack(Blackjack::new(casino, stake, dice)),
            Game::Slots => Play::Slots(Slots::new(casino, stake, dice)),
            Game::Roulette => Play::Roulette(Roulette::new(stake, dice)),
        };
        let mut stage = None;
        if let (Some(renderer), Some(vfs)) = (self.renderer.as_mut(), self.vfs.as_ref()) {
            let place = (table.game, table.casino);
            if !self.tables.0.contains_key(&place)
                && let Some(props) = Props::load(table.game, vfs, renderer, casino)
            {
                self.tables.0.insert(place, props);
            }
            if !self.tables.0.contains_key(&place) {
                eprintln!("[Casino] Table illisible : {}.", casino.name);
                return;
            }
            stage = Some(Stage::new(renderer, self.player.feet));
        }
        println!("[Casino] {:?} : {}, mise de {} à {}.", table.game, casino.name, table.least, table.most);
        self.gambling = Some(Seat { table, play, stage, held: (0.0, 0) });
        self.menu.clear_talk_hits();
        self.pressed.clear();
        self.let_go();
        self.set_mouse_capture(false);
        self.tick_gambling(0.0);
    }

    /// Se lève sans rien décider : ce qui est misé reste sur la table.
    pub(crate) fn leave_table(&mut self) {
        let Some(seat) = self.gambling.take() else { return };
        self.menu.casino = None;
        self.menu.clear_talk_hits();
        if let Some(renderer) = self.renderer.as_mut() {
            if let Some(props) = self.tables.0.get_mut(&(seat.table.game, seat.table.casino)) {
                props.hide(renderer);
            }
            if let Some(stage) = seat.stage {
                stage.leave(renderer);
            }
        }
        self.pressed.clear();
        self.set_mouse_capture(true);
    }

    /// Une image de la partie.
    pub(crate) fn tick_gambling(&mut self, dt: f32) {
        self.hold_bet(dt);
        let Some(seat) = self.gambling.as_mut() else { return };
        let Table { game, casino, least, .. } = seat.table;
        let mut till = Till { scripts: &mut self.scene.machine, casino };
        seat.play.rules().advance(dt, &mut till);
        let report = seat.play.rules().drain();
        for sound in report.sounds {
            self.audio.play_interface(sound);
        }
        if let (Play::Roulette(game), 1..) = (&seat.play, report.played) {
            println!("[Casino] La bille tombe sur {}.", game.fallen.map_or(String::new(), roulette_number));
        }
        for _ in 0..report.played {
            self.scene.machine.game_played(game);
        }
        // Le coup est joué : la maison regarde ce qu'elle a perdu, et le joueur ce qui lui reste.
        if seat.play.rules().is_idle() {
            let machine = &self.scene.machine;
            let farewell = if machine.casino_level(casino) >= BANNED {
                Some(("sGamblingBannedText", "Vous faites l'objet d'une interdiction de jeu dans ce casino."))
            } else {
                (machine.chips(casino) < least)
                    .then_some(("sGamblingBrokeText", "Pour jouer à ce jeu, il faut acheter des jetons."))
            };
            if let Some((setting, usual)) = farewell {
                self.leave_table();
                self.tell(self.text(setting, usual));
                return;
            }
        }
        self.show_table();
    }

    fn show_table(&mut self) {
        let Some(seat) = self.gambling.as_mut() else { return };
        let Table { game, casino, .. } = seat.table;
        let machine = &self.scene.machine;
        self.menu.casino = Some((game, seat.play.view(machine.chips(casino), machine.casino_winnings(casino))));
        let (Some(renderer), Some(vfs), Some(stage), Some(props), Some(casino)) = (
            self.renderer.as_mut(),
            self.vfs.as_ref(),
            seat.stage.as_mut(),
            self.tables.0.get_mut(&(game, casino)),
            self.scene.contents.casinos.get(&casino),
        ) else {
            return;
        };
        match (props, &seat.play) {
            (Props::Blackjack(props), Play::Blackjack(game)) => props.show(stage, renderer, vfs, casino, game),
            (Props::Slots(props), Play::Slots(game)) => props.show(stage, renderer, vfs, game),
            (Props::Roulette(props), Play::Roulette(game)) => props.show(stage, renderer, vfs, casino, game),
            _ => {}
        }
    }

    /// Une touche de mise tenue la fait courir, de plus en plus vite.
    fn hold_bet(&mut self, dt: f32) {
        let down = |code| i32::from(self.pressed.contains(&code));
        let mut way = down(KeyCode::KeyE) - down(KeyCode::KeyQ) + self.pad.bet();
        let arrows = [
            down(KeyCode::ArrowRight) - down(KeyCode::ArrowLeft),
            down(KeyCode::ArrowUp) - down(KeyCode::ArrowDown),
        ];
        let Some(seat) = self.gambling.as_mut() else { return };
        // À la roulette, les flèches promènent le sélecteur ; ailleurs, elles valent les touches de mise.
        let walks = seat.table.game == Game::Roulette;
        if !walks {
            way += arrows[1];
        }
        if way == 0 && (!walks || arrows == [0, 0]) {
            seat.held = (0.0, 0);
            return;
        }
        seat.held.0 += dt;
        while seat.held.0 > DELAY {
            seat.held.0 -= PERIOD;
            let stride = STRIDES[((seat.held.1 / STRIDE) as usize).min(STRIDES.len() - 1)];
            seat.held.1 += 1;
            if way == 0 {
                seat.play.rules().aim(arrows);
                continue;
            }
            let till = Till { scripts: &mut self.scene.machine, casino: seat.table.casino };
            _ = seat.play.rules().shift_bet(way.signum() * stride, &till);
        }
    }

    /// Une touche, tant qu'une partie est ouverte. Rend `true` si elle l'est.
    pub(crate) fn gambling_key(&mut self, code: KeyCode) -> bool {
        let Some(seat) = self.gambling.as_mut() else { return false };
        if code == KeyCode::F2 {
            self.screenshot();
            return true;
        }
        if seat.table.game == Game::Roulette {
            let way = match code {
                KeyCode::ArrowLeft => [-1, 0],
                KeyCode::ArrowRight => [1, 0],
                KeyCode::ArrowUp => [0, 1],
                KeyCode::ArrowDown => [0, -1],
                _ => [0, 0],
            };
            seat.play.rules().aim(way);
        }
        let code = match code {
            _ if seat.table.game == Game::Roulette && code != KeyCode::Escape && code != KeyCode::Tab => code,
            KeyCode::ArrowUp => KeyCode::KeyE,
            KeyCode::ArrowDown => KeyCode::KeyQ,
            // On ne se lève pas au milieu d'un coup : Échap n'y vaut pas « Continuer ».
            KeyCode::Escape | KeyCode::Tab if seat.table.game != Game::Roulette && !seat.play.rules().is_idle() => return true,
            _ => code,
        };
        if let Some(key) = key_of(code) {
            let mut till = Till { scripts: &mut self.scene.machine, casino: seat.table.casino };
            if seat.play.rules().press(key, &mut till) {
                self.audio.play_interface("uimenucancel");
                self.leave_table();
                return true;
            }
        }
        self.show_table();
        true
    }

    /// La manette parle comme au blackjack, où A tire une carte. Les deux autres menus y mettent leur
    /// action principale (`xbuttona`), que le clavier a sur l'autre touche.
    pub(crate) fn table_button(&self, code: KeyCode) -> KeyCode {
        match (self.gambling.as_ref().map(|seat| seat.table.game), code) {
            (Some(Game::Slots | Game::Roulette), KeyCode::KeyF) => KeyCode::KeyW,
            (Some(Game::Slots | Game::Roulette), KeyCode::KeyW) => KeyCode::KeyF,
            _ => code,
        }
    }

    pub(crate) fn gambling_click(&mut self) -> bool {
        if self.gambling.is_none() {
            return false;
        }
        let codes = [KeyCode::KeyF, KeyCode::KeyW, KeyCode::KeyE, KeyCode::KeyQ, KeyCode::KeyS, KeyCode::KeyR];
        if let Some(rank) = self.menu.talk_at(self.cursor).filter(|&rank| rank < panel::KEYS.len()) {
            self.gambling_key(codes[rank]);
        } else if self.point_at_table() {
            self.gambling_key(KeyCode::KeyW);
        }
        true
    }

    /// La souris promène le sélecteur de la roulette.
    pub(crate) fn gambling_hover(&mut self) -> bool {
        if self.gambling.is_some() && self.menu.talk_at(self.cursor).is_none() {
            self.point_at_table();
        }
        self.gambling.is_some()
    }

    /// Désigne ce que la souris montre du tapis, et dit s'il y a où miser.
    fn point_at_table(&mut self) -> bool {
        let cursor = self.cursor;
        let (Some(seat), Some(renderer)) = (self.gambling.as_mut(), self.renderer.as_ref()) else { return false };
        let place = (seat.table.game, seat.table.casino);
        let (Some(Props::Roulette(props)), Some(stage), Play::Roulette(game)) =
            (self.tables.0.get(&place), &seat.stage, &mut seat.play)
        else {
            return false;
        };
        let spot = props.under(stage, renderer, cursor, game);
        spot.is_some_and(|spot| game.point(spot))
    }

    /// La console et les captures : s'asseoir, puis jouer ces touches. Un point laisse passer une seconde.
    pub(crate) fn gamble_from_console(&mut self, game: Game, casino: &str, keys: &str) -> Result<(), String> {
        let contents = self.scene.contents.clone();
        let find = |name: &str| contents.forms_by_name.get(name).copied().filter(|form| contents.casinos.contains_key(form));
        let name = casino.to_lowercase();
        let casino = find(&name).or_else(|| find(&format!("{name}casinodata"))).ok_or(format!("Casino inconnu : {casino}."))?;
        let most = if game == Game::Slots { 25 } else { 200 };
        self.sit_at(Table { game, casino, least: 1, most });
        for key in keys.chars() {
            let code = match key.to_ascii_uppercase() {
                'F' => KeyCode::KeyF,
                'W' => KeyCode::KeyW,
                'E' => KeyCode::KeyE,
                'Q' => KeyCode::KeyQ,
                'S' => KeyCode::KeyS,
                'R' => KeyCode::KeyR,
                _ => {
                    (0..20).for_each(|_| self.tick_gambling(0.05));
                    continue;
                }
            };
            self.gambling_key(code);
        }
        Ok(())
    }
}
