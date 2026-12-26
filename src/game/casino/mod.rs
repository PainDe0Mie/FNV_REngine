//! Les jeux de casino : leurs règles, sans rien de ce qui les montre.
//!
//! Une partie reçoit une [`Key`], avance avec le temps, et dit ce qu'on entend ; l'argent passe par une
//! [`Bank`]. Les tables, les cartes et les rouleaux sont des modèles du jeu : `crate::gambling` les pose
//! devant l'œil d'après l'état d'ici. L'encart est celui du jeu, dans [`panel`].

pub mod blackjack;
pub mod panel;
pub mod roulette;
pub mod slots;

/// Les six touches que nomment les trois menus (`_PCButton_…`), dans l'ordre de leurs boutons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    F,
    W,
    E,
    Q,
    S,
    R,
}

/// La caisse : les jetons du joueur dans ce casino.
pub trait Bank {
    fn chips(&self) -> i32;
    /// Prend une mise, ou rien si le joueur ne l'a pas.
    fn stake(&mut self, amount: i32) -> bool;
    fn pay(&mut self, amount: i32);
}

/// Ce que les trois jeux ont en commun, pour qui leur passe les touches et le temps.
pub trait Rules {
    /// Rend `true` quand le joueur se lève.
    fn press(&mut self, key: Key, bank: &mut dyn Bank) -> bool;
    /// Change la mise de tant, si c'est le moment, et dit si elle a bougé.
    fn shift_bet(&mut self, by: i32, bank: &dyn Bank) -> bool;
    /// Déplace le sélecteur d'un pas, à la roulette.
    fn aim(&mut self, _way: [i32; 2]) {}
    /// Le pose à cet endroit du tapis, et dit s'il y avait où miser.
    fn point(&mut self, _at: [f32; 2]) -> bool {
        false
    }
    fn advance(&mut self, dt: f32, bank: &mut dyn Bank);
    fn view(&self, chips: i32, winnings: i32) -> View;
    /// Rien n'est en jeu : le joueur peut partir sans rien perdre.
    fn is_idle(&self) -> bool;
    fn drain(&mut self) -> Report;
}

/// Ce qui s'est passé depuis la dernière question.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Report {
    /// Ce qui s'entend, par nom d'éditeur.
    pub sounds: Vec<&'static str>,
    /// Les coups finis.
    pub played: u32,
}

/// Ce que l'encart écrit. Un bouton sans texte ne se montre pas.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct View {
    pub bet: i32,
    /// La mise de toute la table, pour la roulette.
    pub total: Option<i32>,
    pub chips: i32,
    pub winnings: i32,
    pub buttons: [Option<Label>; 6],
    pub status: Status,
}

/// Un texte du jeu : son réglage, et ce qu'il dit à défaut.
pub type Label = (&'static str, &'static str);

/// Ce que l'encart annonce.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum Status {
    #[default]
    Nothing,
    /// Le bilan d'un coup, et ce que la Chance y a fait.
    Result { net: i32, fate: Option<Fate> },
    /// Un texte du jeu.
    Named(Label),
    /// Où l'on s'apprête à miser, et ce que cela rapporte pour un.
    Aimed { name: Option<Label>, numbers: String, odds: i32 },
}

/// La Chance a retourné un coup, en bien ou en mal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fate {
    Lucky,
    Unlucky,
}

/// Le hasard d'une table, et la Chance de qui s'y assied.
///
/// Le plugin ne dit rien de l'effet de la Chance, et les réglages de l'exécutable ne sont pas publiés :
/// la règle est la nôtre. Cinq ne change rien. Chaque point de plus donne [`Dice::NUDGE`] chances sur
/// cent de rejouer une fois un mauvais tirage, chaque point de moins de rejouer un bon.
#[derive(Debug, Clone)]
pub struct Dice {
    state: u64,
    luck: u8,
}

impl Dice {
    const NUDGE: u32 = 5;

    pub fn new(seed: u64, luck: u8) -> Self {
        Self { state: seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1, luck: luck.clamp(1, 10) }
    }

    /// Un nombre au hasard sous `count`.
    pub fn below(&mut self, count: u32) -> u32 {
        self.state ^= self.state << 13;
        self.state ^= self.state >> 7;
        self.state ^= self.state << 17;
        ((self.state >> 33) % u64::from(count.max(1))) as u32
    }

    /// La Chance rejoue-t-elle ce tirage ? `good` dit s'il arrange le joueur.
    pub fn nudge(&mut self, good: bool) -> Option<Fate> {
        let (points, fate) = match good {
            true => (5u8.saturating_sub(self.luck), Fate::Unlucky),
            false => (self.luck.saturating_sub(5), Fate::Lucky),
        };
        (self.below(100) < u32::from(points) * Self::NUDGE).then_some(fate)
    }
}

/// Une mise entre les bornes de la table, que le joueur peut payer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stake {
    pub least: i32,
    pub most: i32,
    pub value: i32,
}

impl Stake {
    pub fn new(least: i32, most: i32) -> Self {
        Self { least, most, value: least }
    }

    /// Le plus que ce joueur puisse miser ici.
    pub fn ceiling(&self, chips: i32) -> i32 {
        self.most.min(chips).max(self.least)
    }

    /// Change la mise de `by`, et dit si elle a bougé.
    pub fn shift(&mut self, by: i32, chips: i32) -> bool {
        let next = (self.value + by).clamp(self.least, self.ceiling(chips));
        std::mem::replace(&mut self.value, next) != next
    }

    /// La ramène à ce que le joueur a encore.
    pub fn fit(&mut self, chips: i32) {
        self.shift(0, chips);
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Une bourse d'essai.
    pub struct Purse(pub i32);

    impl Bank for Purse {
        fn chips(&self) -> i32 {
            self.0
        }
        fn stake(&mut self, amount: i32) -> bool {
            let held = self.0 >= amount;
            self.0 -= if held { amount } else { 0 };
            held
        }
        fn pay(&mut self, amount: i32) {
            self.0 += amount;
        }
    }

    #[test]
    fn a_stake_stays_between_the_table_and_the_purse() {
        let mut stake = Stake::new(5, 200);
        assert!(!stake.shift(-1, 100) && stake.shift(500, 100));
        assert_eq!(stake.value, 100);
        stake.fit(40);
        assert_eq!(stake.value, 40);
        assert!(stake.shift(500, 1000));
        assert_eq!(stake.value, 200);
    }

    #[test]
    fn luck_five_changes_nothing_and_the_ends_pull_each_way() {
        let count = |luck, good| {
            let mut dice = Dice::new(7, luck);
            (0..10_000).filter(|_| dice.nudge(good).is_some()).count()
        };
        assert_eq!((count(5, true), count(5, false), count(10, true), count(1, false)), (0, 0, 0, 0));
        assert!((2300..2700).contains(&count(10, false)), "{}", count(10, false));
        assert!((1800..2200).contains(&count(1, true)), "{}", count(1, true));
    }
}
