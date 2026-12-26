//! L'encart des jeux de casino : `black_jack_menu.xml`, `slot_machine_menu.xml` et `roulette_menu.xml`.
//!
//! Les trois fichiers sont le même, aux noms près : la mise, les jetons et les gains dans un coin, six
//! boutons dont le moteur écrit le texte (« Set in code »), et une ligne pour ce qui vient d'arriver.

use super::{Fate, Key, Status, View};
use crate::formats::esm::EsmContents;
use crate::game::script::gambling::Game;
use crate::game::tile::{Placement, SystemColors, TileId, Tiles};
use crate::render::ui::{DrawList, Rect};

/// Les touches dans l'ordre des boutons, pour la souris : un point chaud porte ce rang.
pub const KEYS: [Key; 6] = [Key::F, Key::W, Key::E, Key::Q, Key::S, Key::R];

pub struct Panel {
    root: TileId,
    /// La mise, les jetons, les gains.
    lines: [TileId; 3],
    total: Option<TileId>,
    buttons: [TileId; 6],
    status: TileId,
}

impl Panel {
    pub fn build(tiles: &mut Tiles, game: Game) -> Option<Self> {
        let (file, prefix, buttons) = match game {
            Game::Blackjack => (
                "black_jack_menu.xml",
                "bjm_",
                ["hit", "double_deal", "split_increasebet", "switch_decreasebet", "surrender_maxbet", "stay_exit"],
            ),
            Game::Slots => (
                "slot_machine_menu.xml",
                "smm_",
                ["payoutlist", "spin", "increasebet", "decreasebet", "betmax", "exitbutton"],
            ),
            Game::Roulette => (
                "roulette_menu.xml",
                "rom_",
                ["removebet", "placebet", "increasebet", "decreasebet", "finishbet", "exitbutton"],
            ),
        };
        let root = tiles.load_menu(file)?;
        let find = |name: &str| tiles.find(root, &format!("{prefix}{name}"));
        let [a, b, c, d, e, f] = buttons.map(find);
        Some(Self {
            lines: [find("currentbetdisplay")?, find("chipsdisplay")?, find("casinonamedisplay")?],
            total: find("totalbetdisplay"),
            buttons: [a?, b?, c?, d?, e?, f?],
            status: find("statustext")?,
            root,
        })
    }

    pub fn draw(
        &self,
        tiles: &mut Tiles,
        list: &mut DrawList,
        colors: &SystemColors,
        esm: &EsmContents,
        view: &View,
    ) -> Vec<(Rect, usize)> {
        let titles = [
            (self.lines[0], esm.text("sCurrentBetText", "Mise actuelle : "), view.bet),
            (self.lines[1], esm.text("sChipCountText", "Jetons : "), view.chips),
            (self.lines[2], esm.text("sCasinoEarningsText", "Gains : "), view.winnings),
        ];
        for (tile, title, value) in titles {
            tiles.set(tile, "_value", title);
            tiles.set(tile, "_x", value.to_string());
        }
        if let (Some(tile), Some(total)) = (self.total, view.total) {
            tiles.set(tile, "_value", esm.text("sTotalBetText", "Mise totale : "));
            tiles.set(tile, "_x", total.to_string());
        }
        for (&tile, label) in self.buttons.iter().zip(&view.buttons) {
            tiles.set(tile, "visible", label.is_some());
            tiles.set(tile, "string", label.map_or("", |(setting, usual)| esm.text(setting, usual)));
        }
        let status = told(esm, &view.status);
        tiles.set(self.status, "visible", !status.is_empty());
        tiles.set(self.status, "string", status);
        let hot = tiles.draw(self.root, list, colors, Placement::default());
        hot.iter()
            .filter_map(|spot| Some((spot.rect, self.buttons.iter().position(|&b| b == spot.tile)?)))
            .collect()
    }
}

/// Le texte d'une annonce : « Gagné ! 20 jetons ».
fn told(esm: &EsmContents, status: &Status) -> String {
    let (net, fate) = match status {
        Status::Nothing => return String::new(),
        Status::Aimed { name, numbers, odds } => {
            let name = name.map_or(numbers.as_str(), |(setting, usual)| esm.text(setting, usual));
            return format!("{} : {name}  {odds}:1", esm.text("sBetText", "Mise"));
        }
        &Status::Named((setting, usual)) => return esm.text(setting, usual).to_string(),
        &Status::Result { net, fate } => (net, fate),
    };
    let line = match net {
        0 => return esm.text("sYouBreakEvenText", "Vous rentrez dans vos gains").to_string(),
        1.. => esm.text("sYouWin", "Gagné !"),
        _ => esm.text("sYouLose", "Perdu !"),
    };
    let count = net.unsigned_abs();
    let chips = esm.text("sCasinoChipText", "jeton");
    let line = format!("{line} {count} {chips}{}", if count > 1 { "s" } else { "" });
    match fate {
        Some(Fate::Lucky) if net > 0 => format!("{} {line}", esm.text("sLuckyWinText", "Vous vous sentez en veine.")),
        Some(Fate::Unlucky) if net < 0 => {
            format!("{} {line}", esm.text("sUnluckyLoseText", "Vous sentez la chance tourner."))
        }
        _ => line,
    }
}
