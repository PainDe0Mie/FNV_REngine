//! La page « État » de « Stats » : ses sous-pages, que des boutons ouvrent à gauche de l'écran.
//!
//! `stats_menu.xml` les range dans `stats_status_container`, dont le trait `user0` dit laquelle se
//! montre : l'état des membres, les radiations, les effets en cours, et en mode Hardcore la soif, la faim
//! et le sommeil. Une aiguille lit `user1` (les radiations) sur `user2` ; le code n'a que les nombres, le
//! malaise du moment et la liste des effets à fournir. Les flèches passent d'une sous-page à l'autre :
//! c'est la « ligne choisie » de cette page.

use super::{Carried, List, Row, TileId, Tiles};
use crate::formats::esm::EsmContents;
use crate::game::script::{ailment, felt};

/// Les boutons, dans l'ordre de `user0`.
pub(super) const MODES: [&str; 6] = [
    "stats_cnd_button", "stats_rad_button", "stats_eff_button", "stats_h20_button", "stats_fod_button", "stats_slp_button",
];
/// Les premiers suffisent hors du mode Hardcore.
const USUAL: usize = 3;
pub const CONDITION: usize = 0;
pub const RADIATION: usize = 1;
const EFFECTS: usize = 2;
/// Les jauges vont jusque-là.
const MOST: f32 = 1000.0;
/// La hauteur d'une ligne d'effet, dans `stats_effects_template`.
const EFFECT_ROW: f32 = 56.0;
/// Où il range la colonne des effets, et l'écart à garder après un nom plus long.
const EFFECT_COLUMN: f32 = 300.0;
const EFFECT_GAP: f32 = 16.0;
/// Le fichier laisse au code celle de la liste : huit lignes remplissent le cadre du Pip-Boy.
const EFFECT_ROWS: usize = 8;

/// Une sous-page à jauge : le mal qu'elle montre, et les traits et tuiles où il va.
struct Gauge {
    mode: usize,
    code: u32,
    value: &'static str,
    label: &'static str,
    bracket: &'static str,
}

const GAUGES: [Gauge; 4] = [
    Gauge { mode: RADIATION, code: felt::RADS, value: "user1", label: "_rads", bracket: "stats_rad_effects_bracket" },
    Gauge { mode: 3, code: felt::THIRST, value: "user11", label: "_h20", bracket: "stats_h20_effects_bracket" },
    Gauge { mode: 4, code: felt::HUNGER, value: "user12", label: "_hunger", bracket: "stats_hunger_effects_bracket" },
    Gauge { mode: 5, code: felt::SLEEP, value: "user13", label: "_sleep", bracket: "stats_sleep_effects_bracket" },
];

pub(super) struct Status {
    root: TileId,
    container: TileId,
    buttons: [Option<TileId>; MODES.len()],
    pub(super) effects: Option<List>,
    /// Ce que chaque crochet montre, et ses tuiles.
    pinned: [(u32, Vec<TileId>); GAUGES.len()],
}

impl Status {
    pub(super) fn build(tiles: &mut Tiles, root: TileId) -> Option<Self> {
        let container = tiles.find(root, "stats_status_container")?;
        tiles.set(root, "user2", MOST);
        Some(Self {
            root,
            container,
            buttons: MODES.map(|name| tiles.find(root, name)),
            effects: List::find(tiles, root, "stats_effects_container", "stats_effects_template"),
            pinned: Default::default(),
        })
    }

    #[cfg(test)]
    pub(super) fn rows(&self) -> Vec<(String, String)> {
        let text = |row: &Row, name: &str| row.traits.iter().find(|(key, _)| *key == name).map_or(String::new(), |(_, v)| v.text());
        self.effects.iter().flat_map(|list| &list.shown).map(|row| (text(row, "user0"), text(row, "user1"))).collect()
    }

    /// Montre la sous-page `mode`. Rend leur nombre.
    pub(super) fn update(&mut self, tiles: &mut Tiles, mode: usize, esm: &EsmContents, carried: Option<&Carried>) -> usize {
        let modes = if carried.is_some_and(|c| c.player.hardcore) { MODES.len() } else { USUAL };
        let mode = mode.min(modes - 1);
        tiles.set(self.container, "user0", mode);
        for (rank, &button) in self.buttons.iter().enumerate() {
            if let Some(button) = button {
                tiles.set(button, "visible", rank < modes);
            }
        }
        let Some(carried) = carried else { return modes };
        if let Some(gauge) = GAUGES.iter().find(|gauge| gauge.mode == mode) {
            size(tiles, self.root, self.container, gauge);
        }
        for (gauge, pinned) in GAUGES.iter().zip(&mut self.pinned) {
            let value = carried.player.values.get(&gauge.code).copied().unwrap_or(0.0);
            tiles.set(self.root, gauge.value, value.floor());
            tiles.set(self.root, gauge.label, esm.value_label(gauge.code).0);
            if mode == gauge.mode {
                pin(tiles, self.root, gauge, pinned, carried);
            }
        }
        if let Some(tile) = tiles.find(self.root, "stats_rad_resist_level") {
            tiles.set(tile, "string", format!("{}%", carried.player.radiation_resistance.round()));
        }
        if mode == EFFECTS && let Some(list) = self.effects.as_mut() {
            list.fill(tiles, &effect_rows(carried), 0);
            list.dim(tiles);
            lay(tiles, list);
        }
        modes
    }
}

/// Range les effets. Une ligne qui a sa propre hauteur la garde, au lieu de suivre celle de son texte.
fn lay(tiles: &mut Tiles, list: &List) {
    tiles.set(list.container, "height", EFFECT_ROW * EFFECT_ROWS as f32);
    for (rank, &item) in list.items.iter().enumerate() {
        tiles.set(item, "_y", EFFECT_ROW * rank as f32);
        tiles.set(item, "height", EFFECT_ROW);
        // « Déshydratation critique » dépasse la colonne du fichier : ses effets se décalent.
        if let (Some(name), Some(effects)) = (tiles.find(item, "stats_effect_name"), tiles.find(item, "stats_effect_string")) {
            tiles.set(effects, "x", (tiles.num(name, "width") + EFFECT_GAP).max(EFFECT_COLUMN));
        }
    }
    if let Some(bar) = list.scrollbar {
        tiles.set(bar, "_current_value", 0.0);
        tiles.set(bar, "_number_of_visible_items", EFFECT_ROWS);
    }
}

/// Donne aux crochets d'une jauge leur taille agrandie. Le fichier la lit dans `filewidth`, « already
/// adjusted for zoom » ; notre moteur de tuiles y met celle de l'image seule, et la jauge débordait.
fn size(tiles: &mut Tiles, root: TileId, page: TileId, gauge: &Gauge) {
    let resist = gauge.bracket.replace("effects", "resist");
    let meter = gauge.bracket.replace("effects_bracket", "meter");
    for name in [gauge.bracket, &resist, &meter] {
        let Some(tile) = tiles.find(root, name) else { continue };
        let zoom = tiles.num(tile, "zoom") / 100.0;
        let [width, height] = ["filewidth", "fileheight"].map(|side| tiles.num(tile, side) * zoom);
        tiles.set(tile, "width", width);
        tiles.set(tile, "height", height);
        if name == gauge.bracket {
            tiles.set(tile, "x", tiles.num(page, "width") - width);
        }
    }
}

/// Ce que le palier atteint retire, dans le crochet de sa jauge : « -1 END ».
fn pin(tiles: &mut Tiles, root: TileId, gauge: &Gauge, pinned: &mut (u32, Vec<TileId>), carried: &Carried) {
    let Some(bracket) = tiles.find(root, gauge.bracket) else { return };
    let ailment = ailment(carried.contents, carried.player, gauge.code);
    tiles.set(bracket, "visible", ailment != 0);
    if pinned.0 == ailment {
        return;
    }
    for tile in pinned.1.drain(..) {
        tiles.remove(tile);
    }
    pinned.0 = ailment;
    let magic = &carried.contents.magic;
    let losses = magic.spells.get(&ailment).into_iter().flatten().filter_map(|dose| {
        let kind = magic.kinds.get(&dose.kind).filter(|kind| kind.harms && kind.value >= 0)?;
        Some((kind.value as u32, dose.magnitude))
    });
    for (index, (code, by)) in losses.enumerate() {
        let Some(tile) = tiles.instantiate(bracket, "stats_rad_effects_template") else { break };
        tiles.set(tile, "listindex", index);
        tiles.set(tile, "string", format!("-{by:.0}"));
        tiles.set(tile, "user1", carried.contents.value_label(code).1);
        pinned.1.push(tile);
    }
}

/// Les effets en cours, un par drogue, vêtement, aptitude ou mal : « Buffout   FOR +2, END +3 ».
fn effect_rows(carried: &Carried) -> Vec<Row> {
    let mut lines: Vec<(u32, Vec<String>)> = Vec::new();
    for &(source, code, by) in &carried.player.felt {
        let label = carried.contents.value_label(code).1;
        if label.is_empty() || by == 0.0 {
            continue;
        }
        let text = format!("{label} {by:+.0}");
        match lines.iter_mut().find(|(from, _)| *from == source) {
            Some((_, texts)) => texts.push(text),
            None => lines.push((source, vec![text])),
        }
    }
    // Une dépendance que la dose du moment fait taire.
    for (&need, _) in carried.player.addictions.iter().filter(|(_, addiction)| !addiction.craving) {
        lines.push((need, vec![carried.contents.text("sStatsAddicted", "ACCRO").to_string()]));
    }
    lines
        .into_iter()
        .filter_map(|(source, texts)| {
            let name = carried.contents.names.get(&source).filter(|name| !name.trim().is_empty())?;
            Some(Row::new("").with("user0", super::shorten(name)).with("user1", texts.join(", ")).with("user2", true))
        })
        .collect()
}
