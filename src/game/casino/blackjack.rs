//! Le blackjack : un joueur contre la maison.
//!
//! Le sabot, le paiement du blackjack et la règle du dix-sept souple viennent du casino (`CSNO`) ; les
//! boutons du menu disent le reste : tirer, rester, doubler, diviser une fois, changer de main,
//! abandonner. Une main s'arrête à sept cartes, autant que la table a de places (`Hand1_07`).
//!
//! Les séquences des modèles donnent le rythme. Chaque [`Step`] en joue une ; le coup ne se juge que
//! lorsque la dernière carte est posée.

use std::collections::VecDeque;

use super::{Bank, Dice, Fate, Key, Label, Report, Rules, Stake, Status, View};
use crate::formats::esm::casino::Casino;

pub const SUITS: [char; 4] = ['c', 'd', 'h', 's'];
/// Autant de cartes que la table a de places.
const HAND: usize = 7;
/// La durée des séquences : une carte qui arrive ou se retourne, et la table qu'on débarrasse.
const DEAL: f32 = 0.633;
const COLLECT: f32 = 1.3;
/// Le temps de lire le résultat, qu'une touche abrège, et celui de battre les cartes.
const SAVOUR: f32 = 3.0;
const SHUFFLE: f32 = 1.2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Card {
    pub suit: char,
    /// De 1, l'as, à 13, le roi.
    pub rank: u8,
}

impl Card {
    fn points(self) -> u32 {
        u32::from(self.rank.min(10))
    }
}

/// Le total d'une main, et s'il compte un as pour onze.
pub fn total(cards: &[Card]) -> (u32, bool) {
    let low: u32 = cards.iter().map(|card| card.points()).sum();
    let soft = low <= 11 && cards.iter().any(|card| card.rank == 1);
    (low + if soft { 10 } else { 0 }, soft)
}

/// Où va une carte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seat {
    Hand(usize),
    Dealer,
}

/// Ce que la table est en train de montrer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Shuffle,
    Deal(Seat, Card),
    /// La seconde carte passe à la seconde main.
    Split,
    /// Le croupier retourne sa carte cachée.
    Reveal,
    /// On ramasse les mains du joueur, puis celle du croupier.
    ClearHands,
    ClearDealer,
}

impl Step {
    fn length(self) -> f32 {
        match self {
            Step::Shuffle => SHUFFLE,
            Step::Deal(..) | Step::Split | Step::Reveal => DEAL,
            Step::ClearHands | Step::ClearDealer => COLLECT,
        }
    }

    fn sound(self) -> &'static str {
        match self {
            Step::Shuffle => "GAMEBlackJackCardShuffle",
            Step::Deal(..) | Step::Split => "GAMEBlackJackCardDeal",
            Step::Reveal => "GAMEBlackJackCardFlip",
            Step::ClearHands => "GAMEBlackJackCardCollect",
            Step::ClearDealer => "GAMEBlackJackCardCollectDealer",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Phase {
    Betting,
    /// Les quatre premières cartes.
    Opening,
    Playing,
    Dealer,
    /// Le résultat est affiché depuis tant de secondes.
    Over(f32),
    Clearing,
}

#[derive(Debug, Clone, Default)]
pub struct Hand {
    pub cards: Vec<Card>,
    bet: i32,
    done: bool,
}

pub struct Blackjack {
    decks: u32,
    shuffle: f32,
    pays: f32,
    stands_on_soft: bool,
    dice: Dice,
    shoe: Vec<Card>,
    pub stake: Stake,
    phase: Phase,
    pub hands: Vec<Hand>,
    pub active: usize,
    pub dealer: Vec<Card>,
    pub revealed: bool,
    queue: VecDeque<Step>,
    /// Ce qui se joue, et depuis quand.
    step: Option<(Step, f32)>,
    fate: Option<Fate>,
    status: Status,
    report: Report,
}

impl Blackjack {
    pub fn new(casino: &Casino, stake: Stake, dice: Dice) -> Self {
        let mut game = Self {
            decks: casino.decks.max(1),
            shuffle: casino.shuffle,
            pays: casino.blackjack_pays,
            stands_on_soft: casino.stands_on_soft,
            dice,
            shoe: Vec::new(),
            stake,
            phase: Phase::Betting,
            hands: Vec::new(),
            active: 0,
            dealer: Vec::new(),
            revealed: false,
            queue: VecDeque::new(),
            step: None,
            fate: None,
            status: Status::Nothing,
            report: Report::default(),
        };
        game.fill_shoe();
        game
    }

    fn fill_shoe(&mut self) {
        self.shoe = (0..self.decks)
            .flat_map(|_| SUITS)
            .flat_map(|suit| (1..=13).map(move |rank| Card { suit, rank }))
            .collect();
        for i in (1..self.shoe.len()).rev() {
            let other = self.dice.below(i as u32 + 1) as usize;
            self.shoe.swap(i, other);
        }
    }

    fn draw(&mut self) -> Card {
        if self.shoe.is_empty() {
            self.fill_shoe();
        }
        self.shoe.pop().expect("un sabot plein")
    }

    /// Une carte pour le joueur, que sa Chance peut lui faire changer : celle qui le ferait sauter s'il
    /// en a, celle qui l'arrangeait s'il en manque.
    fn draw_for(&mut self, hand: usize) -> Card {
        let card = self.draw();
        let held = [self.hands[hand].cards.as_slice(), &[card]].concat();
        let good = match total(&held).0 {
            22.. => false,
            19..=21 => true,
            _ => return card,
        };
        match self.dice.nudge(good) {
            Some(fate) => {
                self.fate = Some(fate);
                self.shoe.insert(0, card);
                self.draw()
            }
            None => card,
        }
    }

    pub fn step(&self) -> Option<(Step, f32)> {
        self.step
    }

    /// Ce que le joueur a sur la table.
    pub fn staked(&self) -> i32 {
        match self.phase {
            Phase::Betting | Phase::Clearing => self.stake.value,
            _ => self.hands.iter().map(|hand| hand.bet).sum(),
        }
    }

    /// La main à jouer, quand il y en a deux.
    pub fn pointed(&self) -> Option<usize> {
        (self.phase == Phase::Playing && self.hands.len() > 1).then_some(self.active)
    }

    fn waiting(&self) -> bool {
        self.step.is_none() && self.queue.is_empty()
    }

    fn can_double(&self, chips: i32) -> bool {
        let hand = &self.hands[self.active];
        hand.cards.len() == 2 && chips >= hand.bet
    }

    fn can_split(&self, chips: i32) -> bool {
        match self.hands.as_slice() {
            [hand] => matches!(hand.cards[..], [a, b] if a.points() == b.points()) && chips >= hand.bet,
            _ => false,
        }
    }

    fn can_switch(&self) -> bool {
        self.hands.len() == 2 && !self.hands[1 - self.active].done
    }

    fn can_surrender(&self) -> bool {
        self.hands.len() == 1 && self.hands[0].cards.len() == 2
    }

    fn open(&mut self, bank: &mut dyn Bank) {
        if !bank.stake(self.stake.value) {
            return;
        }
        self.status = Status::Nothing;
        self.fate = None;
        self.active = 0;
        self.revealed = false;
        self.dealer.clear();
        self.hands = vec![Hand { bet: self.stake.value, ..Hand::default() }];
        if (self.shoe.len() as f32) < self.shuffle * (self.decks * 52) as f32 {
            self.fill_shoe();
            self.queue.push_back(Step::Shuffle);
        }
        for seat in [Seat::Hand(0), Seat::Dealer, Seat::Hand(0), Seat::Dealer] {
            let card = self.draw();
            self.queue.push_back(Step::Deal(seat, card));
        }
        self.phase = Phase::Opening;
    }

    fn play(&mut self, key: Key, bank: &mut dyn Bank) {
        let (active, chips) = (self.active, bank.chips());
        match key {
            Key::F => {
                let card = self.draw_for(active);
                self.queue.push_back(Step::Deal(Seat::Hand(active), card));
            }
            Key::W if self.can_double(chips) => {
                bank.stake(self.hands[active].bet);
                self.hands[active].bet *= 2;
                self.hands[active].done = true;
                self.report.sounds.push("GAMEBlackJackIncreaseBet");
                let card = self.draw_for(active);
                self.queue.push_back(Step::Deal(Seat::Hand(active), card));
            }
            Key::E if self.can_split(chips) => {
                let bet = self.hands[0].bet;
                bank.stake(bet);
                self.report.sounds.push("GAMEBlackJackIncreaseBet");
                let moved = self.hands[0].cards.pop().expect("une paire");
                self.hands.push(Hand { cards: vec![moved], bet, done: false });
                self.queue.push_back(Step::Split);
                for hand in 0..2 {
                    let card = self.draw();
                    self.queue.push_back(Step::Deal(Seat::Hand(hand), card));
                }
            }
            Key::Q if self.can_switch() => self.active = 1 - active,
            Key::S if self.can_surrender() => {
                let bet = self.hands[0].bet;
                bank.pay(bet / 2);
                self.finish(bet / 2 - bet);
            }
            Key::R => {
                self.hands[active].done = true;
                self.follow(bank);
            }
            _ => {}
        }
    }

    fn settled(&mut self, step: Step) {
        match step {
            Step::Reveal => self.revealed = true,
            Step::ClearHands => self.hands.clear(),
            Step::ClearDealer => {
                self.dealer.clear();
                self.revealed = false;
            }
            _ => {}
        }
    }

    /// La table est immobile : que se passe-t-il ensuite ?
    fn follow(&mut self, bank: &mut dyn Bank) {
        match self.phase {
            Phase::Opening => {
                let natural = |cards: &[Card]| total(cards).0 == 21;
                if natural(&self.hands[0].cards) || natural(&self.dealer) {
                    self.hands[0].done = true;
                    return self.dealers_turn();
                }
                self.phase = Phase::Playing;
            }
            Phase::Playing => {
                for hand in &mut self.hands {
                    hand.done |= hand.cards.len() >= HAND || total(&hand.cards).0 > 21;
                }
                if !self.hands[self.active].done {
                    return;
                }
                match self.hands.iter().position(|hand| !hand.done) {
                    Some(other) => self.active = other,
                    None => self.dealers_turn(),
                }
            }
            Phase::Dealer if self.dealer_draws() => {
                let card = self.draw();
                self.queue.push_back(Step::Deal(Seat::Dealer, card));
            }
            Phase::Dealer => self.judge(bank),
            Phase::Clearing => {
                self.phase = Phase::Betting;
                self.stake.fit(bank.chips());
            }
            Phase::Betting | Phase::Over(_) => {}
        }
    }

    fn dealers_turn(&mut self) {
        self.phase = Phase::Dealer;
        self.queue.push_back(Step::Reveal);
    }

    fn natural(&self) -> bool {
        self.hands.len() == 1 && self.hands[0].cards.len() == 2 && total(&self.hands[0].cards).0 == 21
    }

    /// Le croupier tire jusqu'à dix-sept, s'il reste quelqu'un à battre.
    fn dealer_draws(&self) -> bool {
        let standing = self.hands.iter().any(|hand| total(&hand.cards).0 <= 21) && !self.natural();
        let (points, soft) = total(&self.dealer);
        standing && self.dealer.len() < HAND && (points < 17 || points == 17 && soft && !self.stands_on_soft)
    }

    fn judge(&mut self, bank: &mut dyn Bank) {
        let (house, _) = total(&self.dealer);
        let house_natural = house == 21 && self.dealer.len() == 2;
        let natural = self.natural();
        let mut net = 0;
        for hand in &self.hands {
            let points = total(&hand.cards).0;
            let back = if points > 21 || house_natural && !natural {
                0
            } else if natural && !house_natural {
                // Les fractions de jeton restent à la maison.
                hand.bet + (hand.bet as f32 * self.pays) as i32
            } else if house > 21 || points > house {
                hand.bet * 2
            } else if points == house {
                hand.bet
            } else {
                0
            };
            bank.pay(back);
            net += back - hand.bet;
        }
        self.finish(net);
    }

    fn finish(&mut self, net: i32) {
        match net {
            1.. => self.report.sounds.push("GAMEBlackJackWin"),
            0 => {}
            _ => self.report.sounds.push("GAMEBlackJackLose"),
        }
        self.status = Status::Result { net, fate: self.fate };
        self.report.played += 1;
        self.phase = Phase::Over(0.0);
    }

    fn clear_table(&mut self) {
        self.status = Status::Nothing;
        self.queue.extend([Step::ClearHands, Step::ClearDealer]);
        self.phase = Phase::Clearing;
    }
}

impl Rules for Blackjack {
    fn is_idle(&self) -> bool {
        self.phase == Phase::Betting && self.waiting()
    }

    fn drain(&mut self) -> Report {
        std::mem::take(&mut self.report)
    }

    fn shift_bet(&mut self, by: i32, bank: &dyn Bank) -> bool {
        let moved = self.is_idle() && self.stake.shift(by, bank.chips());
        if moved {
            self.status = Status::Nothing;
            self.report.sounds.push(if by > 0 { "GAMEBlackJackIncreaseBet" } else { "GAMEBlackJackDecreaseBet" });
        }
        moved
    }

    fn press(&mut self, key: Key, bank: &mut dyn Bank) -> bool {
        if let Phase::Over(_) = self.phase {
            self.clear_table();
            return false;
        }
        if !self.waiting() {
            return false;
        }
        match self.phase {
            Phase::Betting => match key {
                Key::W => self.open(bank),
                Key::E => _ = self.shift_bet(1, bank),
                Key::Q => _ = self.shift_bet(-1, bank),
                Key::S => _ = self.shift_bet(self.stake.most, bank),
                Key::R => return true,
                Key::F => {}
            },
            Phase::Playing => self.play(key, bank),
            _ => {}
        }
        false
    }

    fn advance(&mut self, dt: f32, bank: &mut dyn Bank) {
        if let Phase::Over(time) = &mut self.phase {
            *time += dt;
            if *time >= SAVOUR {
                self.clear_table();
            }
            return;
        }
        if let Some((step, time)) = &mut self.step {
            *time += dt;
            if *time < step.length() {
                return;
            }
            let step = *step;
            self.step = None;
            self.settled(step);
            if self.queue.is_empty() {
                return self.follow(bank);
            }
        }
        if let Some(step) = self.queue.pop_front() {
            self.report.sounds.push(step.sound());
            match step {
                Step::Deal(Seat::Dealer, card) => self.dealer.push(card),
                Step::Deal(Seat::Hand(hand), card) => self.hands[hand].cards.push(card),
                _ => {}
            }
            self.step = Some((step, 0.0));
        }
    }

    fn view(&self, chips: i32, winnings: i32) -> View {
        let shown = |condition: bool, label: Label| condition.then_some(label);
        let buttons = match self.phase {
            Phase::Betting if self.waiting() => [
                None,
                Some(("sDealText", "Distribuer")),
                Some(("sIncreaseBetText", "Augmenter la mise")),
                Some(("sDecreaseBetText", "Réduire la mise")),
                Some(("sBetMax", "Mise max")),
                Some(("sExit", "Quitter")),
            ],
            Phase::Playing if self.waiting() => [
                Some(("sHitText", "Carte")),
                shown(self.can_double(chips), ("sDoubleDownText", "Doubler la mise")),
                shown(self.can_split(chips), ("sSplitText", "Diviser")),
                shown(self.can_switch(), ("sSwitchHandsText", "Changer de main")),
                shown(self.can_surrender(), ("sSurrenderText", "Abandonner")),
                Some(("sStayText", "Continuer")),
            ],
            _ => [None; 6],
        };
        View { bet: self.staked(), total: None, chips, winnings, buttons, status: self.status.clone() }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::Purse;
    use super::*;

    fn card(rank: u8) -> Card {
        Card { suit: 'h', rank }
    }

    /// Une table dont on connaît les prochaines cartes : joueur, croupier, joueur, croupier, puis la suite.
    fn table(ranks: &[u8]) -> Blackjack {
        let casino = Casino { decks: 1, shuffle: 0.0, blackjack_pays: 1.5, stands_on_soft: true, ..Default::default() };
        let mut game = Blackjack::new(&casino, Stake { value: 10, ..Stake::new(1, 200) }, Dice::new(1, 5));
        game.shoe = ranks.iter().rev().map(|&rank| card(rank)).collect();
        game
    }

    /// Laisse la table finir ce qu'elle montre.
    fn rest(game: &mut Blackjack, purse: &mut Purse) {
        for _ in 0..400 {
            if matches!(game.phase, Phase::Over(_)) || game.waiting() && game.phase != Phase::Opening {
                return;
            }
            game.advance(0.1, purse);
        }
        panic!("la table ne s'arrête pas : {:?}", game.phase);
    }

    /// Joue ces touches et rend le bilan annoncé.
    fn run(game: &mut Blackjack, purse: &mut Purse, keys: &[Key]) -> Option<i32> {
        for &key in keys {
            assert!(!game.press(key, purse));
            rest(game, purse);
        }
        match game.status {
            Status::Result { net, .. } => Some(net),
            _ => None,
        }
    }

    #[test]
    fn an_ace_counts_eleven_while_it_can() {
        assert_eq!(total(&[card(1), card(13)]), (21, true));
        assert_eq!(total(&[card(1), card(1), card(9)]), (21, true));
        assert_eq!(total(&[card(1), card(13), card(5)]), (16, false));
    }

    #[test]
    fn a_natural_pays_three_to_two_and_the_house_keeps_the_change() {
        let mut purse = Purse(100);
        let mut game = table(&[1, 9, 13, 8]);
        assert_eq!(run(&mut game, &mut purse, &[Key::W]), Some(15));
        assert_eq!((purse.0, game.report.played, game.revealed), (115, 1, true));
        let mut game = table(&[1, 9, 13, 8]);
        game.stake.value = 1;
        assert_eq!(run(&mut game, &mut purse, &[Key::W]), Some(1));
        // Le croupier en a un aussi : chacun reprend sa mise.
        assert_eq!(run(&mut table(&[1, 13, 13, 1]), &mut purse, &[Key::W]), Some(0));
        // Et s'il est seul à l'avoir, le joueur ne joue pas.
        assert_eq!(run(&mut table(&[9, 13, 13, 1]), &mut purse, &[Key::W]), Some(-10));
    }

    #[test]
    fn the_dealer_draws_to_seventeen() {
        let mut purse = Purse(100);
        let mut game = table(&[10, 10, 9, 2, 4, 10]);
        assert_eq!(run(&mut game, &mut purse, &[Key::W, Key::R]), Some(10));
        assert_eq!(game.dealer.len(), 4, "12, 16, puis il saute");
        // Dix-sept souple : la règle de la maison décide.
        for (stands, cards) in [(true, 2), (false, 3)] {
            let mut game = table(&[10, 6, 9, 1, 10]);
            game.stands_on_soft = stands;
            run(&mut game, &mut purse, &[Key::W, Key::R]);
            assert_eq!(game.dealer.len(), cards);
        }
    }

    #[test]
    fn a_bust_loses_before_the_dealer_plays() {
        let mut purse = Purse(100);
        let mut game = table(&[10, 5, 6, 5, 10]);
        assert_eq!(run(&mut game, &mut purse, &[Key::W, Key::F]), Some(-10));
        assert_eq!((purse.0, game.dealer.len()), (90, 2));
    }

    #[test]
    fn doubling_takes_one_card_and_twice_the_stake() {
        let mut purse = Purse(100);
        let mut game = table(&[6, 10, 5, 7, 10]);
        assert_eq!(run(&mut game, &mut purse, &[Key::W, Key::W]), Some(20));
        assert_eq!((purse.0, game.hands[0].cards.len()), (120, 3));
        // Sans de quoi doubler, le bouton n'est pas là.
        let mut purse = Purse(15);
        let mut game = table(&[6, 10, 5, 7, 10]);
        run(&mut game, &mut purse, &[Key::W]);
        assert_eq!(game.view(purse.0, 0).buttons[1], None);
    }

    #[test]
    fn a_pair_splits_into_two_hands_played_in_any_order() {
        let mut purse = Purse(100);
        // 8 et 8 contre 17 : dix-huit d'un côté, et l'autre saute.
        let mut game = table(&[8, 10, 8, 7, 10, 5, 10]);
        run(&mut game, &mut purse, &[Key::W, Key::E]);
        assert_eq!((purse.0, game.hands.len(), game.pointed()), (80, 2, Some(0)));
        run(&mut game, &mut purse, &[Key::Q]);
        assert_eq!(game.pointed(), Some(1));
        run(&mut game, &mut purse, &[Key::F]);
        assert_eq!(game.pointed(), Some(0), "la seconde a sauté, reste la première");
        assert_eq!(run(&mut game, &mut purse, &[Key::R]), Some(0));
        assert_eq!(purse.0, 100);
    }

    #[test]
    fn surrender_gives_half_back() {
        let mut purse = Purse(100);
        assert_eq!(run(&mut table(&[10, 10, 6, 7]), &mut purse, &[Key::W, Key::S]), Some(-5));
        assert_eq!(purse.0, 95);
    }

    #[test]
    fn the_table_is_cleared_and_the_stake_follows_the_purse() {
        let mut purse = Purse(12);
        let mut game = table(&[10, 10, 6, 10, 10]);
        run(&mut game, &mut purse, &[Key::W, Key::R]);
        assert_eq!(purse.0, 2);
        assert!(!game.is_idle());
        game.press(Key::R, &mut purse);
        rest(&mut game, &mut purse);
        assert!(game.is_idle() && game.hands.is_empty() && game.dealer.is_empty());
        assert_eq!(game.stake.value, 2);
        assert!(game.press(Key::R, &mut purse), "le joueur se lève");
    }

    /// Dix mille coups joués à la manière du croupier : la maison garde un petit avantage, et la
    /// Chance l'efface.
    #[test]
    fn the_house_keeps_a_small_edge_that_luck_wears_away() {
        let back = |luck: u8| {
            let casino = Casino { decks: 3, shuffle: 0.35, blackjack_pays: 1.5, stands_on_soft: true, ..Default::default() };
            let mut game = Blackjack::new(&casino, Stake { value: 10, ..Stake::new(1, 200) }, Dice::new(3, luck));
            let mut purse = Purse(1_000_000);
            while game.report.played < 10_000 {
                let key = match game.phase {
                    Phase::Playing if total(&game.hands[0].cards).0 < 17 => Key::F,
                    Phase::Playing => Key::R,
                    _ => Key::W,
                };
                game.press(key, &mut purse);
                game.advance(5.0, &mut purse);
            }
            f64::from(purse.0 - 1_000_000) / 100_000.0
        };
        let fair = back(5);
        assert!((-0.09..-0.02).contains(&fair), "{fair}");
        assert!(back(10) > fair + 0.02 && back(1) < fair - 0.01, "{} {}", back(10), back(1));
    }
}
