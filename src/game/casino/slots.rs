//! La machine à sous : trois rouleaux, une ligne.
//!
//! Le casino (`CSNO`) dit combien d'arrêts chaque symbole occupe, quatorze en tout : deux chacun, autant
//! que le rouleau du modèle a de faces à symbole. Les gains sont ceux qu'affiche la machine
//! (`NV_SlotMachine-Minigame05.dds`, dans la version d'`Update.bsa`), et les symboles du record sont
//! rangés dans leur ordre, la cerise à la fin.

use super::{Bank, Dice, Fate, Key, Report, Rules, Stake, Status, View};
use crate::formats::esm::casino::Casino;

/// Ce que rapportent trois symboles identiques, pour une mise de un.
const TRIPLES: [i32; 6] = [10, 20, 30, 40, 60, 100];
/// La cerise paie dès la première, en partant du rouleau de gauche.
const CHERRY: usize = 6;
const CHERRIES: [i32; 4] = [0, 2, 5, 10];
/// La durée des séquences : les rouleaux, les pièces qui tombent, et le tableau des gains qui descend.
const SPIN: f32 = 4.367;
const COINS: f32 = 3.167;
const LIST: f32 = 0.667;
/// Les rouleaux partent ensemble et s'arrêtent l'un après l'autre.
const START: f32 = 0.5;
const STOPS: [f32; 3] = [2.37, 3.3, 4.23];

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Phase {
    Idle,
    /// Les rouleaux tournent depuis tant de secondes.
    Spinning(f32),
    /// Les pièces tombent.
    Paying(f32),
    /// Le tableau des gains descend, ou est en place.
    Listing(f32),
    /// Il remonte.
    Closing(f32),
}

pub struct Slots {
    stops: [u32; 7],
    dice: Dice,
    pub stake: Stake,
    pub phase: Phase,
    /// Ce que montrent les rouleaux, et ce qu'ils montraient avant de tourner.
    pub shown: [usize; 3],
    pub before: [usize; 3],
    /// Ce que ce coup rapporte.
    prize: i32,
    fate: Option<Fate>,
    status: Status,
    report: Report,
}

/// Ce que rapportent ces trois symboles, pour une mise de un.
pub fn payout(reels: [usize; 3]) -> i32 {
    let cherries = reels.iter().take_while(|&&symbol| symbol == CHERRY).count();
    match reels {
        [a, b, c] if a == b && b == c && a != CHERRY => TRIPLES[a],
        _ => CHERRIES[cherries],
    }
}

impl Slots {
    pub fn new(casino: &Casino, stake: Stake, dice: Dice) -> Self {
        let stops = if casino.stops.iter().sum::<u32>() == 0 { [2; 7] } else { casino.stops };
        // Ce que montrent les modèles au repos.
        let shown = [0, 1, 2];
        Self {
            stops,
            dice,
            stake,
            phase: Phase::Idle,
            shown,
            before: shown,
            prize: 0,
            fate: None,
            status: Status::Nothing,
            report: Report::default(),
        }
    }

    /// Où en est un rouleau entre le symbole d'avant et le suivant, de zéro à un.
    pub fn progress(&self, reel: usize) -> f32 {
        match self.phase {
            Phase::Spinning(time) => ((time - START) / (STOPS[reel] - START)).clamp(0.0, 1.0),
            _ => 1.0,
        }
    }

    fn reel(&mut self) -> usize {
        let mut stop = self.dice.below(self.stops.iter().sum());
        for (symbol, &count) in self.stops.iter().enumerate() {
            if stop < count {
                return symbol;
            }
            stop -= count;
        }
        CHERRY
    }

    fn pull(&mut self) -> [usize; 3] {
        std::array::from_fn(|_| self.reel())
    }

    fn spin(&mut self, bank: &mut dyn Bank) {
        if !bank.stake(self.stake.value) {
            return;
        }
        self.before = self.shown;
        self.shown = self.pull();
        self.fate = self.dice.nudge(payout(self.shown) > 0);
        if self.fate.is_some() {
            self.shown = self.pull();
        }
        self.prize = payout(self.shown) * self.stake.value;
        self.status = Status::Nothing;
        self.report.sounds.push("GAMESlotsPullLever");
        self.phase = Phase::Spinning(0.0);
    }

    /// Le dernier rouleau s'est arrêté.
    fn judge(&mut self, bank: &mut dyn Bank) {
        bank.pay(self.prize);
        self.status = Status::Result { net: self.prize - self.stake.value, fate: self.fate };
        self.report.played += 1;
        self.report.sounds.push(match self.prize / self.stake.value {
            0 => "GAMESlotsLose",
            1..=10 => "GAMESlotsWinSmall",
            11..=40 => "GAMESlotsWinMed",
            _ => "GAMESlotsWinJackpot",
        });
        self.phase = if self.prize > 0 { Phase::Paying(0.0) } else { Phase::Idle };
        self.stake.fit(bank.chips());
    }
}

impl Rules for Slots {
    fn is_idle(&self) -> bool {
        self.phase == Phase::Idle
    }

    fn drain(&mut self) -> Report {
        std::mem::take(&mut self.report)
    }

    fn shift_bet(&mut self, by: i32, bank: &dyn Bank) -> bool {
        let moved = self.is_idle() && self.stake.shift(by, bank.chips());
        if moved {
            self.status = Status::Nothing;
            const COINS: [&str; 3] = ["GAMESlotsIncreaseBet01", "GAMESlotsIncreaseBet02", "GAMESlotsIncreaseBet03"];
            let coin = COINS[self.dice.below(3) as usize];
            self.report.sounds.push(if by > 0 { coin } else { "GAMESlotsDecreaseBet" });
        }
        moved
    }

    fn press(&mut self, key: Key, bank: &mut dyn Bank) -> bool {
        match self.phase {
            // Le tableau le dit lui-même : n'importe quelle touche le referme.
            Phase::Listing(_) => self.phase = Phase::Closing(0.0),
            Phase::Paying(_) => self.phase = Phase::Idle,
            Phase::Idle => match key {
                Key::W => self.spin(bank),
                Key::E => _ = self.shift_bet(1, bank),
                Key::Q => _ = self.shift_bet(-1, bank),
                Key::S => _ = self.shift_bet(self.stake.most, bank),
                Key::F => {
                    self.status = Status::Nothing;
                    self.phase = Phase::Listing(0.0);
                }
                Key::R => return true,
            },
            Phase::Spinning(_) | Phase::Closing(_) => {}
        }
        false
    }

    fn advance(&mut self, dt: f32, bank: &mut dyn Bank) {
        match &mut self.phase {
            Phase::Idle => {}
            Phase::Spinning(time) => {
                *time += dt;
                if *time >= SPIN {
                    self.judge(bank);
                }
            }
            Phase::Listing(time) => *time = (*time + dt).min(LIST),
            Phase::Paying(time) => {
                *time += dt;
                if *time >= COINS {
                    self.phase = Phase::Idle;
                }
            }
            Phase::Closing(time) => {
                *time += dt;
                if *time >= LIST {
                    self.phase = Phase::Idle;
                }
            }
        }
    }

    fn view(&self, chips: i32, winnings: i32) -> View {
        let buttons = match self.phase {
            Phase::Idle => [
                Some(("sPayoutListText", "Liste des paiements")),
                Some(("sSpinText", "Faire tourner")),
                Some(("sIncreaseBetText", "Augmenter la mise")),
                Some(("sDecreaseBetText", "Réduire la mise")),
                Some(("sBetMax", "Mise max")),
                Some(("sExit", "Quitter")),
            ],
            _ => [None; 6],
        };
        let status = match self.phase {
            Phase::Listing(_) => Status::Named(("sSlotPressAnyButtonText", "Appuyez sur une touche pour continuer")),
            _ => self.status.clone(),
        };
        View { bet: self.stake.value, total: None, chips, winnings, buttons, status }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::Purse;
    use super::*;

    fn machine(luck: u8) -> Slots {
        let casino = Casino { stops: [2; 7], ..Default::default() };
        Slots::new(&casino, Stake::new(1, 25), Dice::new(11, luck))
    }

    #[test]
    fn three_alike_pay_and_cherries_pay_from_the_left() {
        assert_eq!(payout([0, 0, 0]), 10);
        assert_eq!(payout([5, 5, 5]), 100);
        assert_eq!(payout([5, 5, 4]), 0);
        assert_eq!([payout([6, 1, 2]), payout([6, 6, 2]), payout([6, 6, 6])], [2, 5, 10]);
        assert_eq!(payout([1, 6, 6]), 0);
    }

    #[test]
    fn a_pull_takes_the_stake_then_pays_when_the_last_reel_stops() {
        let mut slots = machine(5);
        let mut purse = Purse(100);
        assert!(!slots.press(Key::S, &mut purse));
        assert_eq!(slots.stake.value, 25);
        slots.press(Key::W, &mut purse);
        assert_eq!(purse.0, 75);
        slots.advance(4.0, &mut purse);
        assert_eq!((purse.0, slots.report.played), (75, 0), "rien ne se sait avant l'arrêt");
        assert!(!slots.press(Key::R, &mut purse), "on ne part pas pendant que ça tourne");
        slots.advance(1.0, &mut purse);
        assert_eq!((purse.0, slots.report.played), (75 + 25 * payout(slots.shown), 1));
    }

    #[test]
    fn the_payout_list_closes_on_any_key() {
        let mut slots = machine(5);
        let mut purse = Purse(5);
        slots.press(Key::F, &mut purse);
        slots.advance(9.0, &mut purse);
        assert_eq!(slots.phase, Phase::Listing(LIST));
        slots.press(Key::W, &mut purse);
        assert_eq!((slots.phase, purse.0), (Phase::Closing(0.0), 5));
        slots.advance(1.0, &mut purse);
        assert!(slots.is_idle());
    }

    /// Ce que rend la machine, sur cent mille coups : ce que promet son tableau, plus avec de la Chance.
    #[test]
    fn the_machine_returns_what_its_table_promises() {
        let back = |luck: u8| {
            let (mut slots, mut purse) = (machine(luck), Purse(1_000_000));
            for _ in 0..100_000 {
                slots.press(Key::W, &mut purse);
                slots.advance(9.0, &mut purse);
                slots.advance(9.0, &mut purse);
            }
            f64::from(purse.0 - 900_000) / 100_000.0
        };
        // 260 / 343 pour les six symboles, et la cerise : 10 / 343, 5 × 6 / 343, 2 × 42 / 343.
        let exact = (260.0 + 10.0 + 30.0 + 84.0) / 343.0;
        assert!((back(5) - exact).abs() < 0.05, "{} contre {exact}", back(5));
        assert!(back(10) > exact + 0.15 && back(1) < exact - 0.1, "{} {}", back(10), back(1));
    }
}
