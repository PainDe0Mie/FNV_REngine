//! Fouiller un coffre ou un corps : l'écran d'échange du jeu (`container_menu.xml`).
//!
//! À gauche ce que porte le joueur, à droite ce que contient le coffre ; choisir une ligne la fait
//! passer de l'autre côté. Au-delà de quelques exemplaires, le jeu demande combien, par un second
//! écran (`quantity_menu.xml`) posé sur le premier.
//!
//! L'état de l'échange ([`Exchange`]) ne touche à rien : il dit ce que le joueur a demandé, et
//! c'est l'application qui le fait faire à la machine, puis rafraîchit les deux colonnes.

use std::collections::BTreeMap;

use super::pipboy::{self, Line, List, Row};
use super::tile::{Placement, SystemColors, TileId, Tiles};
use crate::formats::esm::EsmContents;
use crate::render::ui::{DrawList, Rect};

/// Au-delà de ce nombre d'exemplaires, on demande combien en déplacer.
pub(super) const ASK_ABOVE: i32 = 4;

/// Ce que la souris peut désigner. Les lignes des deux colonnes sont numérotées à partir de 0 et
/// de [`RIGHT`], les boutons à partir de [`TAKE_ALL`].
const RIGHT: usize = 10_000;
pub const TAKE_ALL: usize = 20_000;
pub const EXIT: usize = 20_001;
const LESS: usize = 20_002;
const MORE: usize = 20_003;
const ACCEPT: usize = 20_004;
const CANCEL: usize = 20_005;

/// Ce que le joueur vient de demander.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Wish {
    Nothing,
    /// Il prend `count` exemplaires de l'objet dans le coffre.
    Take { item: u32, count: i32 },
    /// Il les y dépose.
    Put { item: u32, count: i32 },
    TakeAll,
    Close,
}

/// Un échange en cours.
pub struct Exchange {
    /// Le coffre ou le corps.
    pub form: u32,
    pub title: String,
    /// Ce que le plugin met sur un corps. Un coffre connaît le sien.
    pub stock: Vec<(u32, i32)>,
    /// Celui à qui appartient le contenu : le prendre est un vol.
    pub owner: Option<u32>,
    /// Le poids que peut porter un compagnon. Un coffre n'en a pas.
    pub limit: Option<f32>,
    /// Ce sont les poches de quelqu'un qui ne se doute de rien, et ce qu'on ne peut pas y prendre.
    pub pocket: bool,
    pub kept: Vec<u32>,
    /// Ce qu'on lui a pris depuis l'ouverture. Le vol se juge en refermant : remettre tout en place
    /// avant de partir n'en est pas un.
    pub stolen: BTreeMap<u32, i32>,
    /// Les deux colonnes : le sac, puis le coffre.
    sides: [Vec<Line>; 2],
    selected: [usize; 2],
    side: usize,
    /// Combien en déplacer, quand la question est posée.
    amount: Option<i32>,
}

impl Exchange {
    pub fn new(form: u32, title: String, stock: Vec<(u32, i32)>, owner: Option<u32>) -> Self {
        Self {
            form,
            title,
            stock,
            owner,
            limit: None,
            pocket: false,
            kept: Vec::new(),
            stolen: BTreeMap::new(),
            sides: Default::default(),
            selected: [0; 2],
            side: 1,
            amount: None,
        }
    }

    /// Corrige les poids affichés : les munitions ne pèsent qu'en mode Hardcore.
    pub fn weigh(&mut self, weight: impl Fn(u32) -> f32) {
        self.sides.iter_mut().flatten().for_each(|line| line.weight = weight(line.form));
    }

    /// Relit les deux colonnes. La sélection reste sur son rang : vider un coffre ligne à ligne ne
    /// demande que d'appuyer plusieurs fois.
    ///
    /// `state` donne l'état d'un objet selon le côté où il est.
    pub fn refresh(
        &mut self, esm: &EsmContents, bag: impl Iterator<Item = (u32, i32)>, content: &BTreeMap<u32, i32>,
        state: &dyn Fn(usize, u32) -> Option<f32>,
    ) {
        self.sides[0] = pipboy::all_lines(esm, bag);
        self.sides[1] = pipboy::all_lines(esm, content.iter().map(|(&item, &count)| (item, count)));
        for (side, lines) in self.sides.iter_mut().enumerate() {
            lines.iter_mut().for_each(|line| *line = line.clone().in_state(state(side, line.form)));
        }
        for (side, lines) in self.sides.iter().enumerate() {
            self.selected[side] = self.selected[side].min(lines.len().saturating_sub(1));
        }
        if self.sides[self.side].is_empty() && !self.sides[1 - self.side].is_empty() {
            self.side = 1 - self.side;
        }
    }

    fn line(&self) -> Option<&Line> {
        self.sides[self.side].get(self.selected[self.side])
    }

    pub fn is_empty(&self) -> bool {
        self.sides[1].is_empty()
    }

    /// Haut et bas : la ligne, ou la quantité par dizaines.
    pub fn step(&mut self, delta: i32) {
        if self.amount.is_some() {
            return self.adjust(-delta * 10);
        }
        let last = self.sides[self.side].len().saturating_sub(1) as i32;
        let slot = &mut self.selected[self.side];
        *slot = (*slot as i32 + delta).clamp(0, last) as usize;
    }

    /// Gauche et droite : la colonne, ou la quantité à l'unité.
    pub fn turn(&mut self, delta: i32) {
        if self.amount.is_some() {
            return self.adjust(delta);
        }
        let side = usize::from(delta > 0);
        if !self.sides[side].is_empty() {
            self.side = side;
        }
    }

    fn adjust(&mut self, delta: i32) {
        let held = self.line().map_or(1, |line| line.count);
        if let Some(amount) = &mut self.amount {
            *amount = (*amount + delta).clamp(1, held.max(1));
        }
    }

    pub fn confirm(&mut self) -> Wish {
        let Some(line) = self.line() else { return Wish::Nothing };
        let (item, held) = (line.form, line.count);
        let count = match self.amount.take() {
            Some(amount) => amount,
            None if held > ASK_ABOVE => {
                self.amount = Some(held);
                return Wish::Nothing;
            }
            None => 1,
        };
        match self.side {
            0 => Wish::Put { item, count },
            _ => Wish::Take { item, count },
        }
    }

    /// Échap, ou E : renonce à la quantité, sinon ferme le coffre.
    pub fn back(&mut self) -> Wish {
        match self.amount.take() {
            Some(_) => Wish::Nothing,
            None => Wish::Close,
        }
    }

    pub fn take_all(&mut self) -> Wish {
        match self.amount {
            Some(_) => self.confirm(),
            None => Wish::TakeAll,
        }
    }

    pub fn hover(&mut self, hit: usize) {
        if hit < TAKE_ALL && self.amount.is_none() {
            let side = usize::from(hit >= RIGHT);
            let row = hit - side * RIGHT;
            if row < self.sides[side].len() {
                self.side = side;
                self.selected[side] = row;
            }
        }
    }

    pub fn click(&mut self, hit: usize) -> Wish {
        match hit {
            TAKE_ALL => Wish::TakeAll,
            EXIT | CANCEL => self.back(),
            LESS | MORE => {
                self.adjust(if hit == MORE { 1 } else { -1 });
                Wish::Nothing
            }
            ACCEPT => self.confirm(),
            _ => {
                self.hover(hit);
                self.confirm()
            }
        }
    }
}

/// Les deux écrans, chargés une fois.
pub struct Panel {
    root: TileId,
    lists: [List; 2],
    title: TileId,
    caps: Option<TileId>,
    arrow: Option<TileId>,
    data: Option<TileId>,
    icon: Option<TileId>,
    take_all: TileId,
    exit: TileId,
    quantity: Option<Quantity>,
}

/// Combien d'exemplaires : la question que posent les coffres et les marchands.
pub(super) struct Quantity {
    root: TileId,
    meter: TileId,
    buttons: [(TileId, usize); 4],
}

impl Panel {
    pub fn build(tiles: &mut Tiles) -> Option<Self> {
        let root = tiles.load_menu("container_menu.xml")?;
        // Le filtre par famille n'est pas proposé : sans lui, ses flèches n'ont rien à désigner.
        for side in ["items", "container"] {
            for arrow in ["left", "right"] {
                if let Some(tile) = tiles.find(root, &format!("cm_{side}_{arrow}filterarrow")) {
                    tiles.set(tile, "visible", false);
                }
            }
        }
        // Son `<string>` vide ne remplace pas chez nous le « Button Text » du préfabriqué.
        if let Some(subtitle) = tiles.find(root, "cm_subtitle") {
            tiles.set(subtitle, "visible", false);
        }
        let list = |name: &str| Some(List::new(tiles, tiles.find(root, name)?, "CM_list_template"));
        let lists = [list("cm_items_inventorylist")?, list("cm_container_inventorylist")?];
        Some(Self {
            lists,
            title: tiles.find(root, "cm_containertitle")?,
            caps: tiles.find(root, "cm_items_capslabel"),
            arrow: tiles.find(root, "cm_arrowicon"),
            data: tiles.find(root, "cm_itemdata"),
            icon: tiles.find(root, "cm_itemicon"),
            take_all: tiles.find(root, "cm_takeallbutton")?,
            exit: tiles.find(root, "cm_exitbutton")?,
            quantity: Quantity::build(tiles),
            root,
        })
    }

    pub fn has_quantity(&self) -> bool {
        self.quantity.is_some()
    }

    /// La question seule, par-dessus un autre écran.
    pub fn ask(&self, tiles: &mut Tiles, list: &mut DrawList, colors: &SystemColors, dropping: &Dropping) -> Vec<(Rect, usize)> {
        self.quantity.as_ref().map_or_else(Vec::new, |q| q.draw(tiles, list, colors, dropping.amount, dropping.held))
    }

    pub fn draw(
        &mut self,
        tiles: &mut Tiles,
        list: &mut DrawList,
        colors: &SystemColors,
        esm: &EsmContents,
        exchange: &Exchange,
        caps: i32,
    ) -> Vec<(Rect, usize)> {
        tiles.set(self.title, "string", pipboy::shorten(&exchange.title));
        if let Some(label) = self.caps {
            tiles.set(label, "string", format!("{} {caps}", esm.text("sInventoryCaps", "Caps.")));
        }
        for (side, rows) in self.lists.iter_mut().enumerate() {
            let lines: Vec<Row> = exchange.sides[side].iter().map(pipboy::line_row).collect();
            rows.fill(tiles, &lines, exchange.selected[side]);
            // Une seule des deux colonnes a la main.
            if side != exchange.side {
                rows.dim(tiles);
            }
        }
        let chosen = exchange.line();
        if let Some(arrow) = self.arrow {
            tiles.set(arrow, "visible", chosen.is_some());
            tiles.set(arrow, "user0", if exchange.side == 0 { 1.0 } else { 2.0 });
        }
        if let Some(data) = self.data {
            pipboy::item_card(tiles, data, esm, chosen);
        }
        if let Some(icon) = self.icon {
            pipboy::picture(tiles, icon, esm, chosen.map(|line| line.form));
        }
        let hot = tiles.draw(self.root, list, colors, Placement::default());
        if let (Some(amount), Some(quantity), Some(line)) = (exchange.amount, &self.quantity, chosen) {
            return quantity.draw(tiles, list, colors, amount, line.count);
        }
        let [bag, content] = &self.lists;
        let mut hits = super::talk::hot_rows(Some(bag), &hot);
        hits.extend(super::talk::hot_rows(Some(content), &hot).into_iter().map(|(r, i)| (r, i + RIGHT)));
        for (tile, code) in [(self.take_all, TAKE_ALL), (self.exit, EXIT)] {
            hits.extend(hot.iter().filter(|spot| spot.tile == tile).map(|spot| (spot.rect, code)));
        }
        hits
    }
}

/// Ce que désigne une zone de l'écran des quantités.
pub(super) enum QuantityHit {
    Adjust(i32),
    Accept,
    Cancel,
}

/// Combien en jeter : la même question, posée par le Pip-Boy.
#[derive(Debug, Clone, PartialEq)]
pub struct Dropping {
    pub item: u32,
    held: i32,
    pub amount: i32,
}

impl Dropping {
    pub fn asks(held: i32) -> bool {
        held > ASK_ABOVE
    }

    pub fn new(item: u32, held: i32) -> Self {
        Self { item, held, amount: held }
    }

    pub fn adjust(&mut self, delta: i32) {
        self.amount = (self.amount + delta).clamp(1, self.held.max(1));
    }

    /// Un clic : `Some` quand la question est réglée, et si l'on jette.
    pub fn click(&mut self, hit: usize) -> Option<bool> {
        match QuantityHit::of(hit)? {
            QuantityHit::Adjust(delta) => self.adjust(delta),
            QuantityHit::Accept => return Some(true),
            QuantityHit::Cancel => return Some(false),
        }
        None
    }
}

impl QuantityHit {
    pub(super) fn of(hit: usize) -> Option<Self> {
        match hit {
            LESS => Some(Self::Adjust(-1)),
            MORE => Some(Self::Adjust(1)),
            ACCEPT => Some(Self::Accept),
            CANCEL => Some(Self::Cancel),
            _ => None,
        }
    }
}

impl Quantity {
    pub(super) fn build(tiles: &mut Tiles) -> Option<Self> {
        let root = tiles.load_menu("quantity_menu.xml")?;
        let find = |name: &str| tiles.find(root, name);
        Some(Self {
            meter: find("qm_amountmeter")?,
            buttons: [
                (find("qm_decreasearrow")?, LESS),
                (find("qm_increasearrow")?, MORE),
                (find("qm_okbutton")?, ACCEPT),
                (find("qm_cancelbutton")?, CANCEL),
            ],
            root,
        })
    }

    pub(super) fn draw(
        &self,
        tiles: &mut Tiles,
        list: &mut DrawList,
        colors: &SystemColors,
        amount: i32,
        held: i32,
    ) -> Vec<(Rect, usize)> {
        tiles.set(self.meter, "user0", held.max(1));
        tiles.set(self.meter, "user2", amount);
        let hot = tiles.draw(self.root, list, colors, Placement::default());
        let code = |tile| self.buttons.iter().find(|&&(button, _)| button == tile).map(|&(_, code)| code);
        hot.iter().filter_map(|spot| Some((spot.rect, code(spot.tile)?))).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::formats::esm::{Item, ItemKind};

    fn contents() -> EsmContents {
        let mut esm = EsmContents::default();
        for (form, name) in [(1, "Bouteille"), (2, "Cartouche"), (3, "Assiette")] {
            esm.items.insert(form, Item { kind: ItemKind::Misc, value: 1, weight: 1.0 });
            esm.names.insert(form, name.into());
        }
        esm
    }

    #[test]
    fn a_stack_asks_how_many_and_a_single_item_does_not() {
        let esm = contents();
        let mut x = Exchange::new(9, "Coffre".into(), Vec::new(), None);
        x.refresh(&esm, std::iter::empty(), &BTreeMap::from([(1, 2), (2, 30)]), &|_, _| None);
        assert_eq!(x.confirm(), Wish::Take { item: 1, count: 1 });
        x.step(1);
        assert_eq!(x.confirm(), Wish::Nothing);
        x.turn(-1);
        x.step(1);
        assert_eq!(x.amount, Some(19));
        x.step(-1);
        x.step(-1);
        assert_eq!(x.amount, Some(30), "jamais plus qu'il n'y en a");
        assert_eq!(x.back(), Wish::Nothing, "Échap renonce d'abord à la quantité");
        x.confirm();
        assert_eq!(x.click(ACCEPT), Wish::Take { item: 2, count: 30 });
        assert_eq!(x.back(), Wish::Close);
    }

    #[test]
    fn an_empty_side_hands_over_to_the_other() {
        let esm = contents();
        let mut x = Exchange::new(9, String::new(), Vec::new(), None);
        x.refresh(&esm, [(3, 1), (1, 1)].into_iter(), &BTreeMap::new(), &|_, _| None);
        assert_eq!(x.confirm(), Wish::Put { item: 3, count: 1 }, "rangés par nom");
        x.turn(1);
        assert_eq!(x.side, 0, "on ne passe pas sur une colonne vide");
        x.refresh(&esm, [(3, 1)].into_iter(), &BTreeMap::from([(1, 1)]), &|_, _| None);
        assert_eq!(x.click(RIGHT), Wish::Take { item: 1, count: 1 });
        x.hover(RIGHT + 5);
        assert_eq!(x.selected, [0, 0]);
    }

    /// Les écrans du jeu ont toutes les tuiles attendues, et chacune répond à la souris.
    #[test]
    #[ignore]
    fn the_games_screens_show_both_columns_and_their_buttons() {
        use crate::{game::tile::Library, vfs::VirtualFileSystem};
        let vfs = std::sync::Arc::new(VirtualFileSystem::mount(crate::vfs::installed_data()).unwrap());
        let settings = crate::render::world::game_settings(&vfs);
        let mut esm = contents();
        let mut tiles = Tiles::new(Library::load(vfs, &settings, esm.texts.clone()));
        let mut panel = Panel::build(&mut tiles).unwrap();
        let mut x = Exchange::new(9, "Coffre".into(), Vec::new(), None);
        x.refresh(&esm, [(3, 1)].into_iter(), &BTreeMap::from([(1, 1), (2, 30)]), &|_, _| None);
        let mut list = DrawList::default();
        panel.draw(&mut tiles, &mut list, &Default::default(), &esm, &x, 12);
        let shown = tiles.find(panel.lists[1].items[1], "listitemtext").unwrap();
        assert_eq!(tiles.get(shown, "string").text(), "Cartouche (30)");
        let mut codes = |x: &Exchange| {
            list.clear();
            let hits = panel.draw(&mut tiles, &mut list, &Default::default(), &esm, x, 12);
            assert!(hits.iter().all(|(r, _)| r.width > 0.0 && r.height > 0.0));
            hits.into_iter().map(|(_, code)| code).collect::<std::collections::BTreeSet<_>>()
        };
        assert_eq!(codes(&x), [0, RIGHT, RIGHT + 1, TAKE_ALL, EXIT].into());
        x.step(1);
        x.confirm();
        assert_eq!(codes(&x), [LESS, MORE, ACCEPT, CANCEL].into());
    }
}
