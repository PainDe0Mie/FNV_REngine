//! Les jeux d'argent : ce que chaque casino a perdu contre le joueur, et ce qu'il en pense.
//!
//! Une table se borne à nommer son casino et ses mises ; la maison, elle, tient le compte. Ses cadeaux
//! ne sont pas écrits ici : une quête par casino lit `GetCasinoWinningsLevel` et les distribue.

use super::*;

/// Les jeux que les scripts ouvrent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Game {
    Blackjack,
    Slots,
    Roulette,
}

/// Une table à laquelle le joueur vient de s'asseoir.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Table {
    pub game: Game,
    pub casino: u32,
    pub least: i32,
    pub most: i32,
}

/// Le dernier palier : la maison n'accepte plus le joueur.
pub const BANNED: i32 = 4;

/// Les gains du joueur dans chaque casino, pertes déduites.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(super) struct Winnings {
    net: HashMap<u32, i32>,
}

#[derive(Debug, Clone, Copy)]
struct House {
    limit: i32,
    chip: u32,
    /// La quête des cadeaux. Trois sur six ne sont lancées par aucun script : le jeu s'en charge.
    quest: u32,
}

/// Ce que le plugin dit des maisons, et les trois refus.
pub(super) struct Houses {
    known: HashMap<u32, House>,
    banned: String,
    broke: String,
    unproven: String,
}

impl Houses {
    pub(super) fn new(esm: &EsmContents) -> Self {
        let text = |setting, usual| esm.text(setting, usual).to_string();
        Self {
            known: esm
                .casinos
                .iter()
                .map(|(&form, casino)| (form, House { limit: casino.limit, chip: casino.chip, quest: casino.quest }))
                .collect(),
            banned: text("sGamblingBannedText", "Vous faites l'objet d'une interdiction de jeu dans ce casino."),
            broke: text("sGamblingBrokeText", "Pour jouer à ce jeu, il faut acheter des jetons."),
            unproven: text("sGamblingMinWinText", "Vous n'avez pas gagné assez dans ce casino pour jouer à ce jeu."),
        }
    }
}

impl Machine {
    pub fn casino_winnings(&self, casino: u32) -> i32 {
        self.winnings.net.get(&casino).copied().unwrap_or(0)
    }

    /// Le palier que lisent les scripts : un par quart de la limite, et [`BANNED`] une fois atteinte.
    pub fn casino_level(&self, casino: u32) -> i32 {
        let limit = self.houses.known.get(&casino).map_or(0, |house| house.limit);
        if limit <= 0 {
            return 0;
        }
        let won = i64::from(self.casino_winnings(casino).max(0));
        (won * i64::from(BANNED) / i64::from(limit)).min(i64::from(BANNED)) as i32
    }

    /// Les jetons de ce casino que le joueur a sur lui.
    pub fn chips(&self, casino: u32) -> i32 {
        let chip = self.houses.known.get(&casino).map_or(0, |house| house.chip);
        self.player.inventory.get(&chip).copied().unwrap_or(0)
    }

    /// La table prend cette mise, ou rien si le joueur ne l'a pas.
    pub fn stake(&mut self, casino: u32, amount: i32) -> bool {
        let held = amount >= 0 && self.chips(casino) >= amount;
        if held {
            self.settle(casino, -amount);
        }
        held
    }

    /// La table rend ces jetons, mise comprise.
    pub fn pay_out(&mut self, casino: u32, amount: i32) {
        self.settle(casino, amount.max(0));
    }

    fn settle(&mut self, casino: u32, amount: i32) {
        let Some(&House { chip, .. }) = self.houses.known.get(&casino).filter(|_| amount != 0) else { return };
        self.give(chip, amount);
        let net = self.winnings.net.entry(casino).or_default();
        *net = net.saturating_add(amount);
    }

    /// Une partie se termine : la fiche du joueur les compte.
    pub fn game_played(&mut self, game: Game) {
        self.tally(
            match game {
                Game::Roulette => feats::stat::ROULETTE,
                Game::Blackjack => feats::stat::BLACKJACK,
                Game::Slots => feats::stat::SLOTS,
            },
            1.0,
        );
    }

    /// `Show…MenuParams casino miseMin miseMax gainsMin` : la table s'ouvre, ou dit pourquoi elle refuse.
    pub(super) fn call_gambling(&mut self, func: Func, values: &[Value]) -> Value {
        let casino = values.first().copied().unwrap_or(Value::ZERO).form();
        let number = |i: usize| values.get(i).copied().unwrap_or(Value::ZERO).number() as i32;
        let game = match func {
            Func::ShowBlackjackMenu => Game::Blackjack,
            Func::ShowSlotMachineMenu => Game::Slots,
            Func::ShowRouletteMenu => Game::Roulette,
            _ => return Value::Number(self.casino_level(casino) as f32),
        };
        let Some(&House { quest, .. }) = self.houses.known.get(&casino) else { return Value::ZERO };
        let least = number(1).max(1);
        let refusal = if self.casino_level(casino) >= BANNED {
            Some(&self.houses.banned)
        } else if self.casino_winnings(casino) < number(3) {
            Some(&self.houses.unproven)
        } else {
            (self.chips(casino) < least).then_some(&self.houses.broke)
        };
        let answer = match refusal {
            Some(text) => Effect::Message(text.clone()),
            None => {
                if let Some(state) = self.quests.get_mut(&quest) {
                    state.running = true;
                }
                Effect::Gamble(Table { game, casino, least, most: number(2).max(least) })
            }
        };
        self.effects.push(answer);
        Value::ZERO
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::formats::esm::casino::Casino;

    const HOUSE: u32 = 0x10;
    const CHIP: u32 = 0x20;

    fn machine() -> Machine {
        let mut esm = EsmContents::default();
        esm.casinos.insert(HOUSE, Casino { limit: 1000, chip: CHIP, ..Default::default() });
        Machine::load(&esm)
    }

    fn sit(m: &mut Machine, required: f32) -> Effect {
        let values = [Value::Ref(HOUSE), Value::Number(5.0), Value::Number(200.0), Value::Number(required)];
        m.call_gambling(Func::ShowBlackjackMenu, &values);
        m.drain_effects().pop().expect("la table répond")
    }

    #[test]
    fn the_house_counts_gains_and_losses_by_quarters_of_its_limit() {
        let mut m = machine();
        m.give(CHIP, 100);
        assert!(m.stake(HOUSE, 100) && !m.stake(HOUSE, 1), "on ne mise pas ce qu'on n'a pas");
        assert_eq!((m.casino_winnings(HOUSE), m.casino_level(HOUSE)), (-100, 0));
        for (paid, level) in [(349, 0), (1, 1), (250, 2), (250, 3), (249, 3), (1, BANNED), (9000, BANNED)] {
            m.pay_out(HOUSE, paid);
            assert_eq!(m.casino_level(HOUSE), level, "à {}", m.casino_winnings(HOUSE));
        }
        assert_eq!(m.chips(HOUSE), 10_100);
    }

    #[test]
    fn a_table_refuses_the_broke_the_newcomer_and_the_banned() {
        let mut m = machine();
        let refused = |effect: Effect| matches!(effect, Effect::Message(_));
        assert!(refused(sit(&mut m, 0.0)));
        m.give(CHIP, 5);
        let open = Table { game: Game::Blackjack, casino: HOUSE, least: 5, most: 200 };
        assert_eq!(sit(&mut m, 0.0), Effect::Gamble(open));
        assert!(refused(sit(&mut m, 50.0)));
        m.pay_out(HOUSE, 1000);
        assert!(refused(sit(&mut m, 0.0)));
    }

    #[test]
    fn the_account_is_saved_and_old_games_have_none() {
        let mut m = machine();
        m.pay_out(HOUSE, 600);
        let mut json = serde_json::to_value(m.snapshot()).unwrap();
        let mut again = machine();
        again.restore(serde_json::from_value(json.clone()).unwrap());
        assert_eq!((again.casino_winnings(HOUSE), again.casino_level(HOUSE)), (600, 2));
        json.as_object_mut().unwrap().remove("winnings").unwrap();
        again.restore(serde_json::from_value(json).unwrap());
        assert_eq!(again.casino_winnings(HOUSE), 0);
    }

    fn installed() -> EsmContents {
        let data = crate::vfs::installed_data();
        esm::load_order::LoadOrder::find(&data, crate::DEFAULT_ESM, true).load(None).unwrap()
    }

    fn wait(m: &mut Machine, seconds: usize) {
        for _ in 0..seconds {
            m.tick(Frame { delta: 1.0, hour: 12.0, days: 1.0, ..Default::default() });
        }
    }

    /// Les cadeaux du plugin, d'un palier à l'autre, et la porte à la fin.
    #[test]
    #[ignore = "nécessite les données Steam de Fallout New Vegas"]
    fn installed_the_wrangler_offers_its_comps_then_bans_the_player() {
        let esm = installed();
        let id = |name: &str| esm.forms_by_name[name];
        let mut m = Machine::load(&esm);
        let house = id("atomicwranglercasinodata");
        let held = |m: &Machine, name: &str| m.player().inventory.get(&id(name)).copied().unwrap_or(0);
        m.give(esm.casinos[&house].chip, 1);
        m.call_gambling(Func::ShowSlotMachineMenu, &[Value::Ref(house), Value::Number(1.0)]);
        // Un palier donne un verre de plus que le précédent, et le chapeau ou la tenue, qui sont des listes.
        for (gift, count) in [("beer", 1), ("whiskey", 2), ("absinthe", 3)] {
            wait(&mut m, 12);
            assert_eq!(held(&m, gift), 0);
            let before = m.player().inventory.len();
            m.pay_out(house, 1250);
            wait(&mut m, 12);
            assert_eq!(m.player().inventory.len() - before, count, "{gift}");
            assert_eq!(held(&m, gift), 1, "{gift}");
        }
        m.drain_effects();
        m.pay_out(house, 1250);
        assert_eq!(m.casino_level(house), BANNED);
        wait(&mut m, 12);
        assert!(m.drain_effects().iter().any(|e| matches!(e, Effect::Ask { .. } | Effect::Message(_))), "la maison le dit");
    }

    /// Chaque table du jeu, activée par le joueur, ouvre son jeu avec les mises de son script.
    #[test]
    #[ignore = "nécessite les données Steam de Fallout New Vegas"]
    fn installed_every_table_script_opens_its_game() {
        let esm = installed();
        let id = |name: &str| esm.forms_by_name[name];
        let mut seen = Vec::new();
        for (script, casino, most, game) in [
            ("vvikkiandvanceblackjackscript", "vikkivancecasinodata", 200, Game::Blackjack),
            ("vvikkivanceslotscript", "vikkivancecasinodata", 25, Game::Slots),
        ] {
            let mut m = Machine::load(&esm);
            m.give(esm.casinos[&id(casino)].chip, 10);
            let table = 0xFF00_0001;
            m.place(&esm::Reference { form_id: table, ..Default::default() }, id(script));
            m.activate(table, m.player_form());
            seen.extend(m.drain_effects().into_iter().filter(|e| matches!(e, Effect::Gamble(_))));
            assert_eq!(seen.pop(), Some(Effect::Gamble(Table { game, casino: id(casino), least: 1, most })), "{script}");
        }
    }

    /// Le caissier du Tops : des capsules contre des jetons, puis l'inverse, en capsules ou en billets.
    #[test]
    #[ignore = "nécessite les données Steam de Fallout New Vegas"]
    fn installed_the_cashier_changes_chips() {
        const TO_CAPS: u32 = 0x145c6c;
        const TO_NOTES: u32 = 0x145c71;
        let esm = installed();
        let id = |name: &str| esm.forms_by_name[name];
        let mut m = Machine::load(&esm);
        let chairmen = id("vtopschairmenfaction");
        let house = id("thetopscasinodata");
        let cashier = *esm.bases.keys().filter(|&&form| m.in_faction(form, chairmen)).min().unwrap();
        let held = |m: &Machine, name: &str| m.player().inventory.get(&id(name)).copied().unwrap_or(0);
        m.give(esm.casinos[&house].chip, 97);
        let before = m.casino_winnings(house);
        m.run_info(TO_CAPS, true, cashier);
        assert_eq!((m.chips(house), held(&m, "caps001")), (0, 97));
        m.give(esm.casinos[&house].chip, 97);
        m.run_info(TO_NOTES, true, cashier);
        // 97 jetons : deux billets de 100 à 40 capsules, deux de 20 à 8, et une capsule.
        let notes = ["moneyncr100", "moneyncr20", "moneyncr5"].map(|name| held(&m, name));
        assert_eq!((m.chips(house), notes, held(&m, "caps001")), (0, [2, 2, 0], 98));
        assert_eq!(m.casino_winnings(house), before, "changer n'est pas gagner");
    }
}
