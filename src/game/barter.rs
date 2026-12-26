//! Le troc : l'écran d'échange du jeu avec un marchand (`barter_menu.xml`).
//!
//! À gauche ce que porte le joueur, à droite ce que vend le marchand. Choisir une ligne la fait passer de
//! l'autre côté, marquée d'un carré, sans rien engager : la flèche du milieu dit ce que l'affaire coûte ou
//! rapporte, et rien ne change de mains avant « Accepter ».
//!
//! [`Barter`] ne touche à rien, comme [`super::container::Exchange`] : c'est l'application qui conclut.

use std::collections::BTreeMap;

use super::container::{ASK_ABOVE, Quantity, QuantityHit};
use super::pipboy::{self, Line, List, Row};
use super::talk::MessageView;
use super::tile::{Placement, SystemColors, TileId, Tiles};
use crate::formats::esm::EsmContents;
use crate::render::ui::{DrawList, Rect};

/// Les zones de la souris : les lignes de gauche dès 0, celles de droite dès [`RIGHT`], puis les boutons.
const RIGHT: usize = 10_000;
const ACCEPT: usize = 20_000;
const EXIT: usize = 20_001;
/// Une colonne inactive ne répond que d'un bloc : la survoler lui donne la main.
const FOCUS: usize = 30_000;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Wish {
    Nothing,
    /// Cet objet vient de passer d'un côté à l'autre.
    Moved(u32),
    /// Conclure l'affaire.
    Accept,
    Close,
}

/// À quel prix un marchand vend et achète, en fraction de la valeur d'un objet.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rates {
    buy: f32,
    sell: f32,
}

impl Rates {
    /// `skill` est la compétence Troc du joueur, `favour` ce que la réplique ajoute (`ShowBarterMenu 75`).
    ///
    /// Les quatre réglages sont ceux du plugin : on achète à 1,55 fois la valeur sans aucun talent et à
    /// 1,10 à cent, on vend à 0,45 puis à 0,90.
    ///
    /// La faveur compte comme des points de Troc en plus ou en moins, et le total s'arrête à cent :
    /// c'est une approximation. Elle s'accorde aux 90 répliques du jeu, où 75 est « le prix de gros » et
    /// −50 une punition, et empêche de racheter moins cher qu'on ne vend.
    pub fn new(setting: impl Fn(&str, f32) -> f32, skill: f32, favour: f32) -> Self {
        let talent = (skill.clamp(0.0, 100.0) + favour).clamp(-100.0, 100.0) / 100.0;
        Self {
            buy: setting("fBarterBuyBase", 1.55) + setting("fBarterBuyMult", -0.45) * talent,
            sell: (setting("fBarterSellBase", 0.45) + setting("fBarterSellMult", 0.45) * talent).max(0.0),
        }
    }

    /// Ce que le joueur paie pour un exemplaire. Arrondi à la capsule, et jamais donné s'il vaut quelque
    /// chose : l'arrondi du jeu n'est pas connu.
    fn price(self, value: i32) -> i32 {
        ((value as f32 * self.buy).round() as i32).max(value.clamp(0, 1))
    }

    /// Ce qu'il en tire.
    fn offer(self, value: i32) -> i32 {
        (value as f32 * self.sell).round() as i32
    }
}

/// Une ligne, au prix qu'elle a de ce côté-ci.
#[derive(Debug, Clone)]
struct Entry {
    line: Line,
    /// Elle vient de l'autre côté, et y retourne si on la choisit.
    moved: bool,
    worn: bool,
}

/// Une boîte posée sur le troc : une affaire impossible, ou l'abandon d'une affaire en cours.
struct Question {
    view: MessageView,
    leaving: bool,
}

pub struct Barter {
    pub merchant: u32,
    /// Où est la marchandise : son coffre, ou lui-même s'il n'en a pas.
    pub chest: u32,
    /// Ce que le plugin met dans son sac, quand il n'a pas de coffre.
    pub stock: Vec<(u32, i32)>,
    title: String,
    services: u32,
    rates: Rates,
    /// Ce qui passe d'un côté à l'autre : acheté si c'est positif, vendu sinon.
    pub deal: BTreeMap<u32, i32>,
    caps: [i32; 2],
    sides: [Vec<Entry>; 2],
    selected: [usize; 2],
    side: usize,
    amount: Option<i32>,
    question: Option<Question>,
}

impl Barter {
    pub fn new(merchant: u32, chest: u32, stock: Vec<(u32, i32)>, title: String, services: u32, rates: Rates) -> Self {
        Self {
            merchant, chest, stock, title, services, rates,
            deal: BTreeMap::new(),
            caps: [0; 2],
            sides: Default::default(),
            selected: [0; 2],
            side: 1,
            amount: None,
            question: None,
        }
    }

    /// Corrige les poids affichés : les munitions ne pèsent qu'en mode Hardcore.
    pub fn weigh(&mut self, weight: impl Fn(u32) -> f32) {
        self.sides.iter_mut().flatten().for_each(|entry| entry.line.weight = weight(entry.line.form));
    }

    /// Relit les deux colonnes. `money` désigne les capsules, qui ne sont pas une marchandise.
    ///
    /// `state` donne l'état d'un objet selon le côté d'où il vient : usé, il vaut moins.
    pub fn refresh(
        &mut self, esm: &EsmContents, bag: &BTreeMap<u32, i32>, content: &BTreeMap<u32, i32>, worn: &[u32], money: u32,
        state: &dyn Fn(usize, u32) -> Option<f32>,
    ) {
        self.caps = [bag, content].map(|side| side.get(&money).copied().unwrap_or(0));
        for (side, own) in [bag, content].into_iter().enumerate() {
            // Ce qui quitte ce côté est compté de l'autre.
            let toward = if side == 0 { -1 } else { 1 };
            let leaves = |item: &u32| self.deal.get(item).map_or(0, |n| (n * toward).max(0));
            let shown = |item: u32| item != money && (side == 1 || esm.trade.buys(self.services, item));
            let kept = own.iter().filter(|&(&item, _)| shown(item)).map(|(&item, &count)| (item, count - leaves(&item)));
            let came = self.deal.iter().map(|(&item, &n)| (item, -n * toward));
            let priced = |mut line: Line, moved: bool| {
                let from = if moved { 1 - side } else { side };
                line = line.clone().in_state(state(from, line.form));
                // Acheter se fait au prix d'achat des deux côtés de l'écran.
                line.value = if (side == 1) != moved { self.rates.price(line.value) } else { self.rates.offer(line.value) };
                let worn = side == 0 && !moved && worn.contains(&line.form);
                Entry { line, moved, worn }
            };
            let mut entries: Vec<Entry> = pipboy::all_lines(esm, came).into_iter().map(|line| priced(line, true)).collect();
            entries.extend(pipboy::all_lines(esm, kept).into_iter().map(|line| priced(line, false)));
            self.selected[side] = self.selected[side].min(entries.len().saturating_sub(1));
            self.sides[side] = entries;
        }
        if self.sides[self.side].is_empty() && !self.sides[1 - self.side].is_empty() {
            self.side = 1 - self.side;
        }
    }

    /// Ce que le joueur doit, ou ce qu'on lui doit si c'est négatif.
    pub fn balance(&self) -> i32 {
        let due = |side: usize| -> i32 { self.sides[side].iter().filter(|e| e.moved).map(|e| e.line.value * e.line.count).sum() };
        due(0) - due(1)
    }

    fn entry(&self) -> Option<&Entry> {
        self.sides[self.side].get(self.selected[self.side])
    }

    pub fn question(&self) -> Option<&MessageView> {
        self.question.as_ref().map(|q| &q.view)
    }

    /// Haut et bas : la ligne, la réponse, ou la quantité par dizaines.
    pub fn step(&mut self, delta: i32) {
        if let Some(question) = &mut self.question {
            let last = question.view.buttons.len() as i32 - 1;
            question.view.selected = (question.view.selected as i32 + delta).clamp(0, last) as usize;
        } else if self.amount.is_some() {
            self.adjust(-delta * 10);
        } else {
            let last = self.sides[self.side].len().saturating_sub(1) as i32;
            let slot = &mut self.selected[self.side];
            *slot = (*slot as i32 + delta).clamp(0, last) as usize;
        }
    }

    /// Gauche et droite : la colonne, ou la quantité à l'unité.
    pub fn turn(&mut self, delta: i32) {
        if self.question.is_some() {
            return;
        }
        if self.amount.is_some() {
            return self.adjust(delta);
        }
        let side = usize::from(delta > 0);
        if !self.sides[side].is_empty() {
            self.side = side;
        }
    }

    fn adjust(&mut self, delta: i32) {
        let held = self.entry().map_or(1, |entry| entry.line.count);
        if let Some(amount) = &mut self.amount {
            *amount = (*amount + delta).clamp(1, held.max(1));
        }
    }

    /// Entrée : fait passer la ligne de l'autre côté, ou répond à la question.
    pub fn confirm(&mut self) -> Wish {
        if let Some(question) = self.question.take() {
            // « Oui » est le premier bouton.
            return if question.leaving && question.view.selected == 0 { Wish::Close } else { Wish::Nothing };
        }
        let Some(entry) = self.entry() else { return Wish::Nothing };
        let (item, held) = (entry.line.form, entry.line.count);
        let count = match self.amount.take() {
            Some(amount) => amount,
            None if held > ASK_ABOVE => {
                self.amount = Some(held);
                return Wish::Nothing;
            }
            None => 1,
        };
        *self.deal.entry(item).or_insert(0) += if self.side == 0 { -count } else { count };
        self.deal.retain(|_, n| *n != 0);
        Wish::Moved(item)
    }

    pub fn accept(&mut self, esm: &EsmContents) -> Wish {
        if self.question.is_some() || self.amount.is_some() {
            return self.confirm();
        }
        let due = self.balance();
        let refusal = match () {
            _ if self.deal.is_empty() => return Wish::Nothing,
            _ if due > self.caps[0] => esm.text("sNotEnoughCaps", "Vous n'avez pas assez de capsules."),
            _ if -due > self.caps[1] => esm.text("sMerchantNoGold", "Le marchand n'a pas assez de capsules."),
            _ => return Wish::Accept,
        };
        self.ask(refusal, vec![esm.text("sOK", "OK").to_owned()], false);
        Wish::Nothing
    }

    /// Échap : renonce à la quantité ou à la question, sinon quitte. Une affaire en cours se confirme.
    pub fn back(&mut self, esm: &EsmContents) -> Wish {
        if self.question.take().is_some() || self.amount.take().is_some() {
            return Wish::Nothing;
        }
        if self.deal.is_empty() {
            return Wish::Close;
        }
        let answers = vec![esm.text("sYes", "Oui").to_owned(), esm.text("sNo", "Non").to_owned()];
        self.ask(esm.text("sCancelBarter", "Annuler transaction ?"), answers, true);
        Wish::Nothing
    }

    fn ask(&mut self, text: &str, buttons: Vec<String>, leaving: bool) {
        let view = MessageView { text: text.trim().to_owned(), buttons, ..Default::default() };
        self.question = Some(Question { view, leaving });
    }

    pub fn hover(&mut self, hit: usize) {
        if let Some(question) = &mut self.question {
            question.view.selected = hit.min(question.view.buttons.len().saturating_sub(1));
        } else if hit >= FOCUS && self.amount.is_none() {
            self.turn(if hit == FOCUS { -1 } else { 1 });
        } else if hit < ACCEPT && self.amount.is_none() {
            let side = usize::from(hit >= RIGHT);
            let row = hit - side * RIGHT;
            if row < self.sides[side].len() {
                (self.side, self.selected[side]) = (side, row);
            }
        }
    }

    pub fn click(&mut self, hit: usize, esm: &EsmContents) -> Wish {
        if self.question.is_some() {
            self.hover(hit);
            return self.confirm();
        }
        match (hit, QuantityHit::of(hit)) {
            (_, Some(QuantityHit::Adjust(delta))) => self.adjust(delta),
            (_, Some(QuantityHit::Accept)) => return self.confirm(),
            (_, Some(QuantityHit::Cancel)) | (EXIT, _) => return self.back(esm),
            (ACCEPT, _) => return self.accept(esm),
            (FOCUS.., _) => self.hover(hit),
            _ => {
                self.hover(hit);
                return self.confirm();
            }
        }
        Wish::Nothing
    }
}

/// L'écran, chargé une fois.
pub struct Panel {
    root: TileId,
    lists: [List; 2],
    caps: [TileId; 2],
    title: TileId,
    /// Les deux moitiés de l'écran.
    halves: [TileId; 2],
    flow: TileId,
    accept: TileId,
    exit: TileId,
    data: Option<TileId>,
    icon: Option<TileId>,
    quantity: Option<Quantity>,
}

impl Panel {
    pub fn build(tiles: &mut Tiles) -> Option<Self> {
        let root = tiles.load_menu("barter_menu.xml")?;
        // Comme pour les coffres, le filtre par famille n'est pas proposé.
        for name in ["bm_items_leftfilterarrow", "bm_items_rightfilterarrow", "bm_container_leftfilterarrow", "bm_container_rightfilterarrow"] {
            if let Some(tile) = tiles.find(root, name) {
                tiles.set(tile, "visible", false);
            }
        }
        let list = |name: &str| Some(List::new(tiles, tiles.find(root, name)?, "BM_list_template"));
        let lists = [list("bm_items_inventorylist")?, list("bm_container_inventorylist")?];
        Some(Self {
            lists,
            caps: [tiles.find(root, "bm_items_capslabel")?, tiles.find(root, "bm_container_capslabel")?],
            title: tiles.find(root, "bm_containertitle")?,
            halves: [tiles.find(root, "bm_items_focusrect")?, tiles.find(root, "bm_container_focusrect")?],
            flow: tiles.find(root, "bm_capsflow")?,
            accept: tiles.find(root, "bm_buttonx")?,
            exit: tiles.find(root, "bm_buttonb")?,
            data: tiles.find(root, "bm_itemdata"),
            icon: tiles.find(root, "bm_itemicon"),
            quantity: Quantity::build(tiles),
            root,
        })
    }

    pub fn draw(&mut self, tiles: &mut Tiles, list: &mut DrawList, colors: &SystemColors, esm: &EsmContents, barter: &Barter) -> Vec<(Rect, usize)> {
        tiles.set(self.title, "string", pipboy::shorten(&barter.title));
        tiles.set(self.root, "_iscontainerlistselected", barter.side == 1);
        for (side, rows) in self.lists.iter_mut().enumerate() {
            tiles.set(self.caps[side], "string", format!("{} {}", esm.text("sInventoryCaps", "Caps."), barter.caps[side]));
            let lines: Vec<Row> = barter.sides[side]
                .iter()
                .map(|entry| {
                    pipboy::line_row(&entry.line)
                        .with("_value", entry.line.value)
                        .with("_isequipped", entry.worn)
                        .with("_isbarterselected", entry.moved)
                })
                .collect();
            rows.fill(tiles, &lines, barter.selected[side]);
            if side != barter.side {
                rows.dim(tiles);
            }
        }
        let due = barter.balance();
        tiles.set(self.flow, "visible", !barter.deal.is_empty());
        tiles.set(self.flow, "_value", due.abs());
        // 1 : les capsules partent chez le marchand ; 2 : elles viennent au joueur.
        tiles.set(self.root, "_arrowdirection", if due < 0 { 2.0 } else { 1.0 });
        tiles.set(self.accept, "target", !barter.deal.is_empty());
        let chosen = barter.entry().map(|entry| &entry.line);
        if let Some(data) = self.data {
            pipboy::item_card(tiles, data, esm, chosen);
        }
        if let Some(icon) = self.icon {
            pipboy::picture(tiles, icon, esm, chosen.map(|line| line.form));
        }
        let hot = tiles.draw(self.root, list, colors, Placement::default());
        if let (Some(amount), Some(quantity), Some(line)) = (barter.amount, &self.quantity, chosen) {
            return quantity.draw(tiles, list, colors, amount, line.count);
        }
        let [bag, content] = &self.lists;
        let mut hits = super::talk::hot_rows(Some(bag), &hot);
        hits.extend(super::talk::hot_rows(Some(content), &hot).into_iter().map(|(r, i)| (r, i + RIGHT)));
        let [left, right] = self.halves;
        for (tile, code) in [(self.accept, ACCEPT), (self.exit, EXIT), (left, FOCUS), (right, FOCUS + 1)] {
            hits.extend(hot.iter().filter(|spot| spot.tile == tile).map(|spot| (spot.rect, code)));
        }
        hits
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::formats::esm::{Item, ItemKind, trade::service};

    const CAPS: u32 = 0xF;

    fn contents() -> EsmContents {
        let mut esm = EsmContents::default();
        for (form, name, value, family) in
            [(1, "Bière", 2, service::ALCOHOL), (2, "Pistolet", 100, service::WEAPONS), (3, "Balle", 1, service::WEAPONS), (CAPS, "Capsule", 1, service::MISC)]
        {
            esm.items.insert(form, Item { kind: ItemKind::Misc, value, weight: 1.0 });
            esm.names.insert(form, name.into());
            esm.trade.wares.insert(form, family);
        }
        esm
    }

    fn rates(skill: f32, favour: f32) -> Rates {
        Rates::new(|_, usual| usual, skill, favour)
    }

    fn deal(esm: &EsmContents, services: u32) -> Barter {
        let mut barter = Barter::new(9, 8, Vec::new(), "Chet".into(), services, rates(0.0, 0.0));
        refresh(&mut barter, esm);
        barter
    }

    fn refresh(barter: &mut Barter, esm: &EsmContents) {
        let bag = BTreeMap::from([(1, 1), (2, 1), (CAPS, 100)]);
        let content = BTreeMap::from([(2, 2), (3, 50), (CAPS, 60)]);
        barter.refresh(esm, &bag, &content, &[2], CAPS, &|_, _| None);
    }

    #[test]
    fn skill_and_favour_narrow_the_gap_but_never_close_it() {
        assert_eq!((rates(0.0, 0.0).price(100), rates(0.0, 0.0).offer(100)), (155, 45));
        assert_eq!((rates(100.0, 0.0).price(100), rates(100.0, 0.0).offer(100)), (110, 90));
        assert_eq!(rates(40.0, 95.0), rates(100.0, 0.0));
        assert_eq!((rates(0.0, -50.0).price(100), rates(0.0, -50.0).offer(100)), (178, 23));
        assert_eq!((rates(100.0, 0.0).price(1), rates(0.0, 0.0).price(0)), (1, 0));
    }

    #[test]
    fn a_bargain_crosses_over_marked_and_comes_back() {
        let esm = contents();
        let mut barter = deal(&esm, service::WEAPONS);
        // Trudy n'achèterait pas d'arme, Chet pas de bière ; les capsules ne sont pas à vendre.
        assert_eq!(barter.sides.each_ref().map(|s| s.iter().map(|e| e.line.form).collect::<Vec<_>>()), [vec![2], vec![3, 2]]);
        assert!(barter.sides[0][0].worn);
        barter.step(1);
        assert_eq!(barter.confirm(), Wish::Moved(2));
        refresh(&mut barter, &esm);
        assert_eq!(barter.balance(), 155);
        assert!(barter.sides[0][0].moved && !barter.sides[0][0].worn && barter.sides[0].len() == 2);
        assert_eq!(barter.sides[1][1].line.count, 1);
        // On ne peut pas la payer.
        assert_eq!(barter.accept(&esm), Wish::Nothing);
        assert!(barter.question().unwrap().text.contains("assez de capsules"));
        assert_eq!(barter.confirm(), Wish::Nothing);
        barter.turn(-1);
        assert_eq!(barter.confirm(), Wish::Moved(2));
        refresh(&mut barter, &esm);
        assert!(barter.deal.is_empty());
        assert_eq!(barter.balance(), 0);
    }

    #[test]
    fn a_stack_asks_how_many_and_leaving_a_bargain_asks_twice() {
        let esm = contents();
        let mut barter = deal(&esm, service::WEAPONS);
        assert_eq!(barter.confirm(), Wish::Nothing);
        barter.step(1);
        assert_eq!(barter.confirm(), Wish::Moved(3));
        refresh(&mut barter, &esm);
        assert_eq!((barter.deal[&3], barter.balance()), (40, 80));
        assert_eq!(barter.accept(&esm), Wish::Accept);
        assert_eq!(barter.back(&esm), Wish::Nothing);
        barter.step(1);
        assert_eq!(barter.confirm(), Wish::Nothing, "« Non » : on reste");
        barter.back(&esm);
        assert_eq!(barter.click(0, &esm), Wish::Close);
        assert_eq!(deal(&esm, service::WEAPONS).back(&esm), Wish::Close);
    }

    #[test]
    fn a_merchant_cannot_pay_more_than_he_has() {
        let esm = contents();
        let mut barter = deal(&esm, service::WEAPONS);
        barter.rates = rates(100.0, 0.0);
        barter.turn(-1);
        assert_eq!(barter.confirm(), Wish::Moved(2));
        refresh(&mut barter, &esm);
        assert_eq!(barter.balance(), -90);
        assert_eq!(barter.accept(&esm), Wish::Nothing);
        assert!(barter.question().unwrap().text.contains("marchand"));
    }

    /// L'écran du jeu a toutes les tuiles attendues, et chacune répond à la souris.
    #[test]
    #[ignore = "nécessite les données Steam de Fallout New Vegas"]
    fn installed_barter_screen_shows_prices_and_the_total() {
        use crate::{game::tile::Library, vfs::VirtualFileSystem};
        let vfs = std::sync::Arc::new(VirtualFileSystem::mount(crate::vfs::installed_data()).unwrap());
        let settings = crate::render::world::game_settings(&vfs);
        let esm = contents();
        let mut tiles = Tiles::new(Library::load(vfs, &settings, esm.texts.clone()));
        let mut panel = Panel::build(&mut tiles).unwrap();
        let mut barter = deal(&esm, service::WEAPONS);
        barter.step(1);
        barter.confirm();
        refresh(&mut barter, &esm);
        let mut list = DrawList::default();
        let hits = panel.draw(&mut tiles, &mut list, &Default::default(), &esm, &barter);
        let codes: std::collections::BTreeSet<usize> = hits.into_iter().map(|(_, code)| code).collect();
        assert_eq!(codes, [FOCUS, RIGHT, RIGHT + 1, ACCEPT, EXIT].into());
        barter.hover(FOCUS);
        assert_eq!(barter.side, 0);
        let hits = panel.draw(&mut tiles, &mut list, &Default::default(), &esm, &barter);
        let codes: std::collections::BTreeSet<usize> = hits.into_iter().map(|(_, code)| code).collect();
        assert_eq!(codes, [0, 1, FOCUS + 1, ACCEPT, EXIT].into());
        let total = tiles.find(panel.root, "bm_transactionamount").unwrap();
        assert_eq!(tiles.get(total, "string").text(), "155");
        let price = tiles.find(panel.lists[1].items[1], "bm_list_template_itemvalue").unwrap();
        assert_eq!(tiles.get(price, "string").text(), "155");
        let marker = tiles.find(panel.lists[0].items[0], "bm_list_template_itemmarker").unwrap();
        assert!(tiles.num(marker, "visible") != 0.0);
    }
}
