//! La roulette américaine : trente-huit cases, zéro et double zéro.
//!
//! Le tapis a les points du modèle `NV_Roulette-Points` : une grille d'un pas de deux unités sur les
//! numéros, cases, lignes et coins compris, et quinze cases autour. Ce que couvre un point se lit dans
//! sa place.

use super::{Bank, Dice, Fate, Key, Label, Report, Rules, Stake, Status, View};

/// Les cases du cylindre, dans l'ordre de sa texture ; [`DOUBLE`] est le double zéro.
pub const WHEEL: [u8; 38] = [
    35, 23, 4, 16, 33, 21, 6, 18, 31, 19, 8, 12, 29, 25, 10, 27, DOUBLE, 1, 13, 36, 24, 3, 15, 34, 22, 5, 17, 32, 20, 7,
    11, 30, 26, 9, 28, 0, 2, 14,
];
pub const DOUBLE: u8 = 37;
const REDS: [u8; 18] = [1, 3, 5, 7, 9, 12, 14, 16, 18, 19, 21, 23, 25, 27, 30, 32, 34, 36];
/// La grille : ses colonnes, ses rangées, et le coin du premier point.
const COLUMNS: usize = 24;
const ROWS: usize = 6;
const CORNER: [f32; 2] = [-24.0, -2.67];
const STEP: [f32; 2] = [2.0, 2.67];
/// Le tour de roue, et combien de temps le résultat reste affiché.
const SPIN: f32 = 9.833;
const RESULT: f32 = 3.0;
/// La séquence `Bet` : le sélecteur plonge.
const DIP: f32 = 0.5;

/// Un endroit où miser.
#[derive(Debug, Clone, PartialEq)]
pub struct Spot {
    /// Sa place sur le tapis, dans le repère du modèle.
    pub at: [f32; 2],
    pub numbers: Vec<u8>,
    /// Ce qu'il rapporte pour un.
    pub odds: i32,
    pub name: Option<Label>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Phase {
    Betting,
    /// La bille court depuis tant de secondes.
    Spinning(f32),
    /// Elle est tombée, et le résultat s'affiche.
    Fallen(f32),
}

pub struct Roulette {
    dice: Dice,
    pub stake: Stake,
    pub spots: Vec<Spot>,
    /// Le point que désigne le sélecteur.
    pub aimed: usize,
    /// Les mises posées : le point, le nombre de jetons.
    pub bets: Vec<(usize, i32)>,
    pub phase: Phase,
    /// La dernière case tombée, et laquelle des trois séquences l'a amenée.
    pub fallen: Option<u8>,
    pub throw: usize,
    /// Le sélecteur plonge depuis tant de secondes, ou refuse.
    pub dip: Option<f32>,
    pub refused: Option<f32>,
    fate: Option<Fate>,
    status: Status,
    report: Report,
}

/// Une case comme la table l'écrit.
pub fn told(number: u8) -> String {
    if number == DOUBLE { "00".to_string() } else { number.to_string() }
}

/// Les numéros que touche un point de la grille.
fn covered(column: usize, row: usize) -> Vec<u8> {
    // Un rang impair est au milieu d'une case, un rang pair sur la ligne qui la précède.
    let around = |rank: usize| if rank % 2 == 1 { vec![rank.div_ceil(2)] } else { vec![rank / 2, rank / 2 + 1] };
    let lines: Vec<u8> = match row {
        // Le bord du bas prend la rangée entière.
        0 => vec![1, 2, 3],
        _ => around(row).into_iter().filter(|line| (1..=3).contains(line)).map(|line| line as u8).collect(),
    };
    let mut numbers = Vec::new();
    for block in around(column).into_iter().filter(|block| *block <= 12) {
        match block {
            // Avant la première colonne, les zéros : le double en haut, le simple en bas.
            0 => numbers.extend(match row {
                0 => vec![0, DOUBLE],
                1 | 2 => vec![0],
                3 => vec![0, DOUBLE],
                _ => vec![DOUBLE],
            }),
            _ => numbers.extend(lines.iter().map(|line| (block as u8 - 1) * 3 + line)),
        }
    }
    numbers
}

fn odds(count: usize) -> i32 {
    match count {
        1 => 35,
        2 => 17,
        3 => 11,
        4 => 8,
        5 => 6,
        6 => 5,
        12 => 2,
        _ => 1,
    }
}

/// Tous les points du tapis.
fn spots() -> Vec<Spot> {
    let mut spots = Vec::new();
    for (row, column) in (0..ROWS).flat_map(|row| (0..COLUMNS).map(move |column| (row, column))) {
        let numbers = covered(column, row);
        let at = [CORNER[0] + STEP[0] * column as f32, CORNER[1] + STEP[1] * row as f32];
        spots.push(Spot { at, odds: odds(numbers.len()), numbers, name: None });
    }
    let mut side = |x: f32, y: f32, name: Option<Label>, covers: &dyn Fn(u8) -> bool| {
        let numbers: Vec<u8> = (0..=DOUBLE).filter(|&n| covers(n)).collect();
        spots.push(Spot { at: [x, y], odds: odds(numbers.len()), numbers, name });
    };
    let real = |n: u8| (1..=36).contains(&n);
    side(-26.0, 9.33, None, &|n| n == DOUBLE);
    side(-26.0, 5.33, None, &|n| n == 0 || n == DOUBLE);
    side(-26.0, 1.33, None, &|n| n == 0);
    side(-16.0, -5.33, Some(("sFirstDozenText", "1e douzaine")), &|n| (1..=12).contains(&n));
    side(0.0, -5.33, Some(("sSecondDozenText", "2e douzaine")), &|n| (13..=24).contains(&n));
    side(16.0, -5.33, Some(("sThirdDozenText", "3e douzaine")), &|n| (25..=36).contains(&n));
    side(-20.0, -10.67, Some(("", "1 - 18")), &|n| (1..=18).contains(&n));
    side(-12.0, -10.67, Some(("sEvenText", "Pair")), &|n| real(n) && n % 2 == 0);
    side(-4.0, -10.67, Some(("sRedText", "Rouges")), &|n| REDS.contains(&n));
    side(4.0, -10.67, Some(("sBlacktext", "Noirs")), &|n| real(n) && !REDS.contains(&n));
    side(12.0, -10.67, Some(("sOddtext", "Impair")), &|n| real(n) && n % 2 == 1);
    side(20.0, -10.67, Some(("", "19 - 36")), &|n| (19..=36).contains(&n));
    for (line, y) in [(1, 0.0), (2, 5.33), (0, 10.67)] {
        side(26.0, y, Some(("sTwoToOneText", "2 contre 1")), &|n| real(n) && n % 3 == line);
    }
    spots
}

impl Roulette {
    pub fn new(stake: Stake, dice: Dice) -> Self {
        let spots = spots();
        // Le sélecteur attend au milieu du tapis, sur le dix-sept.
        let aimed = spots.iter().position(|spot| spot.numbers == [17]).unwrap_or(0);
        Self {
            dice,
            stake,
            spots,
            aimed,
            bets: Vec::new(),
            phase: Phase::Betting,
            fallen: None,
            throw: 0,
            dip: None,
            refused: None,
            fate: None,
            status: Status::Nothing,
            report: Report::default(),
        }
    }

    fn total(&self) -> i32 {
        self.bets.iter().map(|(_, amount)| amount).sum()
    }

    /// Ce que rendrait cette case, mises comprises.
    fn returned(&self, number: u8) -> i32 {
        let wins = |spot: usize| self.spots[spot].numbers.contains(&number);
        self.bets.iter().filter(|(spot, _)| wins(*spot)).map(|(spot, amount)| amount * (self.spots[*spot].odds + 1)).sum()
    }

    fn refuse(&mut self) {
        self.refused = Some(0.0);
        self.report.sounds.push("GAMERouletteInvalidBet");
    }

    /// Pose la mise au point désigné, dans la limite de la table.
    fn place(&mut self, bank: &mut dyn Bank) {
        self.status = Status::Nothing;
        let placed = self.bets.iter().find(|(spot, _)| *spot == self.aimed).map_or(0, |(_, amount)| *amount);
        let amount = self.stake.value.min(self.stake.most - placed);
        if amount <= 0 || !bank.stake(amount) {
            return self.refuse();
        }
        match self.bets.iter_mut().find(|(spot, _)| *spot == self.aimed) {
            Some((_, placed)) => *placed += amount,
            None => self.bets.push((self.aimed, amount)),
        }
        self.dip = Some(0.0);
        self.report.sounds.push("GAMERouletteValidBet");
    }

    fn remove(&mut self, bank: &mut dyn Bank) {
        match self.bets.iter().position(|(spot, _)| *spot == self.aimed) {
            Some(rank) => {
                bank.pay(self.bets.remove(rank).1);
                self.report.sounds.push("GAMERouletteDecreaseBet");
            }
            None => self.refuse(),
        }
    }

    fn spin(&mut self) {
        let mut number = WHEEL[self.dice.below(38) as usize];
        self.fate = self.dice.nudge(self.returned(number) > self.total());
        if self.fate.is_some() {
            number = WHEEL[self.dice.below(38) as usize];
        }
        // La caméra de la première séquence part d'où l'on s'assied ; les deux autres, d'où elle s'arrête.
        self.throw = if self.fallen.is_none() { 0 } else { 1 + self.dice.below(2) as usize };
        self.fallen = Some(number);
        self.status = Status::Nothing;
        (self.dip, self.refused) = (None, None);
        self.phase = Phase::Spinning(0.0);
        self.report.sounds.push("GAMERouletteSpin");
    }

    fn judge(&mut self, bank: &mut dyn Bank) {
        let returned = self.fallen.map_or(0, |number| self.returned(number));
        let net = returned - self.total();
        bank.pay(returned);
        self.status = Status::Result { net, fate: self.fate };
        self.report.played += 1;
        if returned > 0 {
            self.report.sounds.push("GAMERouletteWin");
        }
        self.phase = Phase::Fallen(0.0);
    }

    /// Les jetons quittent la table.
    fn clear(&mut self, bank: &dyn Bank) {
        self.bets.clear();
        self.phase = Phase::Betting;
        self.stake.fit(bank.chips());
    }

    /// Ce que le sélecteur désigne : « 1, 2 », « Rouges ».
    fn target(&self) -> Status {
        let spot = &self.spots[self.aimed];
        let numbers = spot.numbers.iter().copied().map(told).collect::<Vec<_>>().join(", ");
        Status::Aimed { name: spot.name, numbers, odds: spot.odds }
    }
}

impl Rules for Roulette {
    fn is_idle(&self) -> bool {
        self.phase == Phase::Betting && self.bets.is_empty()
    }

    fn drain(&mut self) -> Report {
        std::mem::take(&mut self.report)
    }

    fn shift_bet(&mut self, by: i32, bank: &dyn Bank) -> bool {
        let moved = self.phase == Phase::Betting && self.stake.shift(by, bank.chips());
        if moved {
            self.report.sounds.push(if by > 0 { "GAMERouletteIncreaseBet" } else { "GAMERouletteDecreaseBet" });
        }
        moved
    }

    fn aim(&mut self, [x, y]: [i32; 2]) {
        if self.phase != Phase::Betting {
            return;
        }
        let from = self.spots[self.aimed].at;
        let cost = |spot: &Spot| {
            let (dx, dy) = (spot.at[0] - from[0], spot.at[1] - from[1]);
            if x != 0 {
                (dx * x as f32 > 1.0 && dy.abs() < 1.5).then_some(dx.abs() + dy.abs())
            } else {
                // Compter double la hauteur empêche de sauter une rangée.
                (dy * y as f32 > 1.0).then_some(2.0 * dy.abs() + dx.abs())
            }
        };
        let near = self.spots.iter().enumerate().filter_map(|(rank, spot)| Some((rank, cost(spot)?)));
        if let Some((rank, _)) = near.min_by(|a, b| a.1.total_cmp(&b.1)) {
            self.aimed = rank;
            self.status = Status::Nothing;
        }
    }

    fn point(&mut self, [x, y]: [f32; 2]) -> bool {
        let far = |spot: &Spot| (spot.at[0] - x).hypot(spot.at[1] - y);
        let nearest = self.spots.iter().enumerate().min_by(|a, b| far(a.1).total_cmp(&far(b.1)));
        let Some((rank, _)) = nearest.filter(|(_, spot)| self.phase == Phase::Betting && far(spot) < 5.0) else {
            return false;
        };
        if self.aimed != rank {
            self.aimed = rank;
            self.status = Status::Nothing;
        }
        true
    }

    fn press(&mut self, key: Key, bank: &mut dyn Bank) -> bool {
        match (self.phase, key) {
            (Phase::Spinning(_), _) => {}
            (Phase::Fallen(_), _) => self.clear(bank),
            (Phase::Betting, Key::W) => self.place(bank),
            (Phase::Betting, Key::F) => self.remove(bank),
            (Phase::Betting, Key::E) => _ = self.shift_bet(1, bank),
            (Phase::Betting, Key::Q) => _ = self.shift_bet(-1, bank),
            (Phase::Betting, Key::S) if self.bets.is_empty() => self.refuse(),
            (Phase::Betting, Key::S) => self.spin(),
            // La bille n'est pas lancée : les mises reviennent à qui se lève.
            (Phase::Betting, Key::R) => {
                bank.pay(self.total());
                self.bets.clear();
                return true;
            }
        }
        false
    }

    fn advance(&mut self, dt: f32, bank: &mut dyn Bank) {
        for clock in [&mut self.dip, &mut self.refused] {
            *clock = clock.map(|time| time + dt).filter(|time| *time < DIP);
        }
        match &mut self.phase {
            Phase::Betting => {}
            Phase::Spinning(time) => {
                *time += dt;
                if *time >= SPIN {
                    self.judge(bank);
                }
            }
            Phase::Fallen(time) => {
                *time += dt;
                if *time >= RESULT {
                    self.clear(bank);
                }
            }
        }
    }

    fn view(&self, chips: i32, winnings: i32) -> View {
        let betting = self.phase == Phase::Betting;
        let buttons = if betting {
            let any = !self.bets.is_empty();
            let here = self.bets.iter().any(|(spot, _)| *spot == self.aimed);
            [
                here.then_some(("sRemoveBetText", "Retirer la mise")),
                Some(("sPlaceBetText", "Miser")),
                Some(("sIncreaseBetText", "Augmenter la mise")),
                Some(("sDecreaseBetText", "Réduire la mise")),
                any.then_some(("sFinsihBetText", "Terminer la mise")),
                Some(("sExit", "Quitter")),
            ]
        } else {
            [None; 6]
        };
        let status = if betting && self.status == Status::Nothing { self.target() } else { self.status.clone() };
        View { bet: self.stake.value, total: Some(self.total()), chips, winnings, buttons, status }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::Purse;
    use super::*;

    fn table() -> Roulette {
        Roulette::new(Stake::new(1, 200), Dice::new(3, 5))
    }

    fn at(game: &Roulette, x: f32, y: f32) -> Spot {
        game.spots.iter().find(|spot| (spot.at[0] - x).hypot(spot.at[1] - y) < 0.1).unwrap().clone()
    }

    #[test]
    fn the_felt_covers_what_its_lines_say() {
        let game = table();
        assert_eq!(game.spots.len(), 159);
        for (x, y, numbers, odds) in [
            (-22.0, 0.0, vec![1], 35),
            (22.0, 10.67, vec![36], 35),
            (-22.0, 2.67, vec![1, 2], 17),
            (-20.0, 0.0, vec![1, 4], 17),
            (-20.0, 2.67, vec![1, 2, 4, 5], 8),
            (-22.0, -2.67, vec![1, 2, 3], 11),
            (-20.0, -2.67, vec![1, 2, 3, 4, 5, 6], 5),
            (-24.0, -2.67, vec![0, DOUBLE, 1, 2, 3], 6),
            (-24.0, 0.0, vec![0, 1], 17),
            (-24.0, 2.67, vec![0, 1, 2], 11),
            (-24.0, 5.33, vec![0, DOUBLE, 2], 11),
            (-24.0, 8.0, vec![DOUBLE, 2, 3], 11),
            (-24.0, 10.67, vec![DOUBLE, 3], 17),
        ] {
            let spot = at(&game, x, y);
            assert_eq!((&spot.numbers, spot.odds), (&numbers, odds), "{x} {y}");
        }
        let count = |x, y| (at(&game, x, y).numbers.len(), at(&game, x, y).odds);
        assert_eq!([count(-16.0, -5.33), count(26.0, 5.33), count(-4.0, -10.67)], [(12, 2), (12, 2), (18, 1)]);
        assert_eq!(at(&game, 26.0, 10.67).numbers[..2], [3, 6]);
    }

    /// La maison prend deux cases sur trente-huit partout, et trois sur la mise à cinq numéros.
    #[test]
    fn every_bet_leaves_the_house_its_two_zeros() {
        for spot in table().spots {
            let back = spot.numbers.len() as i32 * (spot.odds + 1);
            assert_eq!(back, if spot.numbers.len() == 5 { 35 } else { 36 }, "{spot:?}");
        }
        let mut wheel = WHEEL;
        wheel.sort();
        assert!(wheel.iter().enumerate().all(|(rank, &number)| rank == number as usize));
    }

    #[test]
    fn a_bet_is_placed_taken_back_and_paid() {
        let mut game = table();
        let mut purse = Purse(300);
        game.press(Key::S, &mut purse);
        assert_eq!(game.phase, Phase::Betting, "rien à jouer");
        game.shift_bet(149, &purse);
        game.press(Key::W, &mut purse);
        game.press(Key::W, &mut purse);
        assert_eq!((game.total(), purse.0), (200, 100), "pas plus de deux cents au même endroit");
        game.press(Key::F, &mut purse);
        assert_eq!((game.total(), purse.0), (0, 300));

        game.stake.value = 10;
        game.press(Key::W, &mut purse);
        game.press(Key::S, &mut purse);
        game.fallen = Some(17);
        assert!(!game.press(Key::R, &mut purse) && purse.0 == 290);
        game.advance(10.0, &mut purse);
        assert_eq!((purse.0, game.report.played), (290 + 360, 1));
        game.advance(4.0, &mut purse);
        assert!(game.is_idle());

        game.press(Key::W, &mut purse);
        assert!(game.press(Key::R, &mut purse) && purse.0 == 650, "ce qui n'est pas joué revient");
    }

    #[test]
    fn the_selector_walks_the_whole_felt() {
        let mut game = table();
        let mut seen = std::collections::HashSet::from([game.aimed]);
        let mut open = vec![game.aimed];
        while let Some(from) = open.pop() {
            for way in [[1, 0], [-1, 0], [0, 1], [0, -1]] {
                game.aimed = from;
                game.aim(way);
                if seen.insert(game.aimed) {
                    open.push(game.aimed);
                }
            }
        }
        assert_eq!(seen.len(), game.spots.len());
        assert!(game.point([-22.3, 0.4]) && game.spots[game.aimed].numbers == [1]);
        assert!(!game.point([-60.0, 0.0]));
    }
}
