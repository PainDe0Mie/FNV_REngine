//! Le Pip-Boy : ses trois pages d'origine, « Stats », « Objets » et « Données ».
//!
//! Elles viennent des fichiers du jeu — `stats_menu.xml`, `inventory_menu.xml` et
//! `map_menu.xml` — et sont dessinées par [`super::tile`]. Ce module fait ce que le code du jeu y
//! fait : remplir les listes, poser les valeurs dans les cartouches de l'en-tête, choisir la
//! rubrique. Il lit pour cela ce que la machine à scripts a accumulé — le sac du joueur, ses
//! notes, l'état de chaque quête — et ce que le plugin en dit : le nom, le prix et le poids d'un
//! objet, le titre d'une quête et le texte de ses objectifs.
//!
//! Les listes elles-mêmes sont construites par des fonctions séparées de l'affichage, et c'est
//! sur elles que portent la plupart des tests.

use std::collections::HashMap;

use crate::formats::esm::{EsmContents, ITEM_KINDS, ItemKind, Note, challenges::{Aim, Challenge}};

use super::character::{Character, SKILLS, SPECIAL};
use super::script::{PlayerState, QuestState, alignment, standing_in, standing_title, xp_for};
use super::tile::draw::HotSpot;
use super::tile::{Button, Placement, TileId, Tiles, Value};
use crate::render::ui::Rect;

pub mod maps;
pub mod status;
pub mod tape;

/// FormID des capsules (`Caps001`), si le plugin ne les nomme pas.
///
/// Elles ne figurent pas dans la liste « Divers » du Pip-Boy, où elles noieraient tout le reste
/// sous un compte à quatre chiffres : le jeu les affiche à part, à côté du poids porté.
const CAPS_FALLBACK: u32 = 0x0000_000F;

/// Nombre de caractères au-delà duquel un nom est coupé dans une liste.
///
/// La liste des objets fait 400 unités de large, et le texte commence à 40 : à la largeur
/// moyenne d'un caractère de `Monofonto_Large`, 34 caractères la remplissent. Les plus longs
/// noms du plugin — « Tamb. étendus - PM sil. .22 » est déjà une abréviation — tiennent
/// presque tous en dessous.
const NAME_MAX_CHARS: usize = 34;

/// Ce que la partie en cours donne à lire au Pip-Boy.
pub struct Carried<'a> {
    /// Le plugin **entier**. Celui que le menu reçoit au démarrage ne contient que les libellés,
    /// et ni les objets ni les quêtes n'y figurent.
    pub contents: &'a EsmContents,
    pub player: &'a PlayerState,
    pub quests: &'a HashMap<u32, QuestState>,
    /// La quête que le joueur suit.
    pub followed: Option<u32>,
}

/// Une ligne de l'inventaire : une sorte d'objet et combien on en porte.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub form: u32,
    pub name: String,
    pub count: i32,
    /// Poids unitaire.
    pub weight: f32,
    /// Prix unitaire, en capsules.
    pub value: i32,
    /// Son état, de 0 à 1, s'il s'use.
    pub condition: Option<f32>,
}

impl Line {
    /// Le même, dans cet état : usé, il vaut moins.
    pub fn in_state(mut self, state: Option<f32>) -> Self {
        self.value = (self.value as f32 * super::script::worth(state.unwrap_or(1.0))).round() as i32;
        self.condition = state;
        self
    }
}

/// Une quête telle que l'onglet « Données » la montre.
#[derive(Debug, Clone, PartialEq)]
pub struct QuestLine {
    pub form: u32,
    pub name: String,
    pub completed: bool,
    /// Les objectifs affichés, dans l'ordre du plugin, et s'ils sont remplis.
    pub objectives: Vec<(String, bool)>,
    /// Le dernier paragraphe inscrit au journal, s'il y en a un.
    pub log: String,
    priority: u8,
}

impl Carried<'_> {
    fn caps_form(&self) -> u32 {
        self.contents.forms_by_name.get("caps001").copied().unwrap_or(CAPS_FALLBACK)
    }

    /// Les capsules portées.
    pub fn caps(&self) -> i32 {
        self.player.inventory.get(&self.caps_form()).copied().unwrap_or(0)
    }

    /// Combien on porte d'un objet, désigné par son identifiant d'éditeur.
    pub fn count(&self, editor_id: &str) -> i32 {
        self.contents
            .forms_by_name
            .get(&editor_id.to_lowercase())
            .and_then(|form| self.player.inventory.get(form))
            .copied()
            .unwrap_or(0)
    }

    fn condition(&self, item: u32) -> Option<f32> {
        let states = self.player.wear.get(&item);
        let first = || states.and_then(|states| states.first()).copied().unwrap_or(1.0);
        self.contents.durability.health.contains_key(&item).then(first)
    }

    /// Le seuil de dégâts de ce qu'on a sur soi, dans l'état où c'est.
    pub fn threshold(&self) -> f32 {
        let worn = self.player.worn.iter();
        worn.filter_map(|item| Some(self.contents.armors.get(item)?.threshold * super::script::protection(self.condition(*item).unwrap_or(1.0)))).sum()
    }

    /// Le poids de tout ce qu'on porte.
    pub fn total_weight(&self) -> f32 {
        self.player
            .inventory
            .iter()
            .filter_map(|(form, &count)| Some(self.player.weight_of(self.contents.items.get(form)?) * count as f32))
            // Un sac vide pesait « -0 ».
            .fold(0.0, |total, weight| total + weight)
    }

    /// Ce qu'on porte sous un onglet, par ordre alphabétique.
    ///
    /// Un objet que le plugin ne décrit pas — une liste de niveau donnée par un script, qu'on ne
    /// tire pas encore — va dans « Divers » sous son nom, plutôt que de disparaître en silence.
    pub fn lines(&self, kind: ItemKind) -> Vec<Line> {
        let caps = self.caps_form();
        let mut lines: Vec<Line> = self
            .player
            .inventory
            .iter()
            .filter(|&(&form, &count)| count > 0 && form != caps)
            .filter_map(|(&form, &count)| {
                let item = self.contents.items.get(&form);
                let shelved = item.map_or(ItemKind::Misc, |i| i.kind);
                (shelved == kind).then(|| Line {
                    form,
                    name: self.name(form),
                    count,
                    weight: item.map_or(0.0, |i| self.player.weight_of(i)),
                    value: item.map_or(0, |i| i.value),
                    condition: None,
                }.in_state(self.condition(form)))
            })
            .collect();
        lines.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.form.cmp(&b.form)));
        lines
    }

    /// Les quêtes que le joueur connaît : celles dont au moins un objectif est affiché.
    ///
    /// C'est le critère du jeu, et il écarte d'office les trois quarts des 436 `QUST` du plugin,
    /// qui ne sont que des porte-scripts et n'affichent jamais rien. Les quêtes en cours viennent
    /// d'abord, par priorité, les achevées ensuite.
    pub fn journal(&self) -> Vec<QuestLine> {
        let mut lines: Vec<QuestLine> = self
            .quests
            .iter()
            .filter(|(_, state)| !state.objectives_displayed.is_empty())
            .filter_map(|(&form, state)| {
                let quest = self.contents.quests.get(&form)?;
                if quest.name.is_empty() {
                    return None;
                }
                let objectives = quest
                    .objectives
                    .iter()
                    .filter(|o| state.objectives_displayed.contains(&o.index))
                    .map(|o| (o.text.clone(), state.objectives_completed.contains(&o.index)))
                    .collect();
                let log = quest
                    .stages
                    .iter()
                    .rev()
                    .filter(|stage| state.stages_done.contains(&stage.index))
                    .flat_map(|stage| stage.entries.first())
                    .map(|entry| entry.text.trim())
                    .find(|text| !text.is_empty())
                    .unwrap_or_default()
                    .to_string();
                Some(QuestLine {
                    form,
                    name: quest.name.clone(),
                    completed: state.over(),
                    objectives,
                    log,
                    priority: quest.priority,
                })
            })
            .collect();
        lines.sort_by(|a, b| {
            a.completed
                .cmp(&b.completed)
                .then(b.priority.cmp(&a.priority))
                .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        lines
    }

    /// Les notes ramassées, dans l'ordre où elles l'ont été.
    /// Les défis que le joueur peut connaître, ceux qu'il a commencés d'abord.
    pub fn trials(&self) -> Vec<&Challenge> {
        let feats = &self.player.feats;
        let mut known: Vec<&Challenge> = self.contents.challenges.all.iter().filter(|c| feats.is_known(c) && !c.name.is_empty()).collect();
        let begun = |c: &Challenge| feats.progress.get(&c.form).is_some_and(|at| *at > 0.0);
        known.sort_by_cached_key(|c| (!feats.is_open(c), !begun(c), c.name.to_lowercase()));
        known
    }

    pub fn notes(&self) -> Vec<String> {
        self.player.notes.iter().map(|&id| {
            // 160 textes du plugin français n'ont pas de titre.
            if !self.contents.names.contains_key(&id)
                && let Some(Note::Text(body)) = self.contents.notes.get(&id)
                && let Some(line) = body.trim().lines().next()
            {
                return shorten(line);
            }
            self.name(id)
        }).collect()
    }

    fn name(&self, form: u32) -> String {
        self.contents.names.get(&form).cloned().unwrap_or_else(|| format!("{form:08X}"))
    }
}

/// Toutes les lignes d'un sac ou d'un coffre, capsules comprises, par ordre alphabétique.
///
/// Ce que le plugin ne nomme pas n'y figure pas : ce sont les accessoires techniques que portent
/// les créatures, que le jeu ne montre jamais.
pub(super) fn all_lines(contents: &EsmContents, bag: impl Iterator<Item = (u32, i32)>) -> Vec<Line> {
    let mut lines: Vec<Line> = bag
        .filter(|(form, count)| *count > 0 && !contents.concealed.contains(form))
        .filter_map(|(form, count)| {
            let name = contents.names.get(&form).filter(|name| !name.trim().is_empty())?.clone();
            let item = contents.items.get(&form);
            Some(Line {
                form,
                name,
                count,
                weight: item.map_or(0.0, |i| i.weight),
                value: item.map_or(0, |i| i.value),
                condition: None,
            })
        })
        .collect();
    lines.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.form.cmp(&b.form)));
    lines
}

/// Une ligne d'objets : le nom, et le nombre au-delà d'un.
pub(super) fn line_row(line: &Line) -> Row {
    match line.count {
        1 => Row::new(shorten(&line.name)),
        n => Row::new(format!("{} ({n})", shorten(&line.name))),
    }
}

/// La fiche de l'objet choisi (`item_stats_display.xml`) : ce qu'il pèse et vaut, ce qu'il fait, son état.
pub(super) fn item_card(tiles: &mut Tiles, info: TileId, esm: &EsmContents, chosen: Option<&Line>) {
    for card in tiles.children(info).to_vec() {
        tiles.set(card, "visible", false);
    }
    let Some(line) = chosen else { return };
    let mut fill = |name: &str, value: Value| {
        show(tiles, info, name, true);
        card(tiles, info, name, value);
    };
    fill("weightinfo", weight(line.weight).into());
    fill("valueinfo", line.value.into());
    let state = line.condition.unwrap_or(1.0);
    if let Some(weapon) = esm.weapons.get(&line.form) {
        let blow = weapon.damage * super::script::vigour(esm, weapon.anim_type <= 2, state);
        let pace = if weapon.shots_per_second > 0.0 { weapon.shots_per_second } else { 1.0 };
        fill("dpsinfo", ((blow * pace).round() as i32).into());
        fill("daminfo", (blow.round() as i32).into());
        if let Some(ammo) = esm.names.get(&weapon.ammo) {
            fill("ammoinfo", "".into());
            if let Some(tile) = tiles.find(info, "ammoinfo") {
                tiles.set(tile, "_title", shorten(ammo));
            }
        }
        // Le fichier superpose les dégâts à ceux par seconde, et laisse au code de les séparer.
        if let Some(tile) = tiles.find(info, "daminfo") {
            tiles.set(tile, "alpha", 255.0);
            tiles.set(tile, "y", -tiles.num(info, "user1"));
        }
    } else if let Some(armor) = esm.armors.get(&line.form).filter(|armor| armor.threshold > 0.0) {
        fill("damagethresholdinfo", ((armor.threshold * super::script::protection(state)).round() as i32).into());
    } else if let Some(dose) = esm.magic.consumables.get(&line.form) {
        let effects = effects_of(esm, &dose.doses);
        if !effects.is_empty() {
            fill("effectsinfo", effects.into());
        }
    }
    if let (Some(state), Some(tile)) = (line.condition, tiles.find(info, "conditioninfo")) {
        tiles.set(tile, "visible", true);
        tiles.set(tile, "user5", state);
        tiles.set(tile, "_value", "");
        // Le repère de la jauge : aux trois quarts pour une arme, à la moitié pour une tenue.
        tiles.set(tile, "user6", esm.weapons.contains_key(&line.form));
    }
}

/// « Santé +20 (5 s), Radiations +4 » : ce que fait un remède ou un plat.
fn effects_of(esm: &EsmContents, doses: &[crate::formats::esm::magic::Dose]) -> String {
    let mut out: Vec<String> = Vec::new();
    for dose in doses {
        let Some(name) = esm.names.get(&dose.kind).filter(|name| !name.trim().is_empty()) else { continue };
        let harms = esm.magic.kinds.get(&dose.kind).is_some_and(|kind| kind.harms);
        let mut text = name.trim().to_owned();
        if dose.magnitude > 0.0 {
            text += &format!(" {}{:.0}", if harms { '-' } else { '+' }, dose.magnitude);
        }
        if dose.duration > 0.0 {
            text += &format!(" ({:.0} s)", dose.duration);
        }
        if !out.contains(&text) {
            out.push(text);
        }
    }
    out.join(", ")
}

/// L'image d'un objet, dans la tuile que chaque écran lui réserve.
pub(super) fn picture(tiles: &mut Tiles, tile: TileId, esm: &EsmContents, item: Option<u32>) {
    let path = item.and_then(|item| esm.icons.get(&item));
    tiles.set(tile, "visible", path.is_some());
    if let Some(path) = path {
        tiles.set(tile, "filename", path.as_str());
    }
}

/// Le libellé d'un onglet d'objets, tel que le plugin le traduit.
pub fn kind_label(esm: &EsmContents, kind: ItemKind) -> String {
    match kind {
        ItemKind::Weapon => esm.text("sInventoryWeapons", "Armes"),
        ItemKind::Apparel => esm.text("sInventoryApparel", "Vêtements"),
        ItemKind::Aid => esm.text("sInventoryAid", "Aide"),
        ItemKind::Misc => esm.text("sInventoryMisc", "Divers"),
        ItemKind::Ammo => esm.text("sInventoryAmmoTab", "Mun."),
        ItemKind::Note => esm.text("sMiscTabText", "Divers"),
    }
    .to_uppercase()
}

/// Les indices de `_CurrentTab` appartiennent au XML, même en l'absence de certaines pages.
const DATA_TAB_INDEX: [usize; 5] = [0, 1, 2, 3, 4];
pub const QUESTS: usize = 2;
pub const NOTES: usize = 3;
pub const RADIO: usize = 4;

/// La carte demande une projection et la radio la position du joueur, toutes deux
/// calculées dans le monde. La liste conserve les FormID dans l'ordre des lignes.
#[derive(Default)]
pub struct DataView<'a> {
    pub chart: Option<&'a maps::Chart>,
    pub stations: &'a [u32],
    pub tuned: Option<u32>,
    pub caption: &'a str,
    pub tape: Option<&'a tape::Player>,
    /// La page « Général » de « Stats » montre les réputations.
    pub reputation: bool,
    pub trials: bool,
    pub hovering_item: bool,
    /// Le jour, le mois compté depuis zéro, l'année, et l'heure.
    pub moment: ([i32; 3], f32),
}

/// Ce que la souris peut désigner dans le Pip-Boy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    /// Une ligne de la liste ouverte.
    Row(usize),
    /// Une rubrique de l'onglet.
    Sub(usize),
    /// Un lieu de la carte du monde.
    Place(usize),
    /// Un bouton de « Stats », par la touche qu'il affiche.
    Key(char),
    /// Une sous-page de la page « État ».
    Mode(usize),
}

/// Les pages de « Stats », dans l'ordre de la barre du bas : état, S.P.E.C.I.A.L., compétences,
/// aptitudes, général. Le menu les sélectionne par son trait `user0`.
pub const STATS_PAGES: usize = 5;
/// La dernière : le karma, et les réputations derrière la touche R.
pub const GENERAL: usize = 4;

/// Le nombre de rubriques d'un onglet du Pip-Boy.
pub fn sub_tab_count(tab: usize) -> usize {
    match tab {
        0 => STATS_PAGES,
        1 => ITEM_KINDS.len(),
        _ => DATA_TAB_INDEX.len(),
    }
}

/// Ce que le menu veut voir : l'onglet, sa rubrique, la ligne choisie.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct View {
    pub tab: usize,
    pub sub: usize,
    pub row: usize,
}

impl View {
    pub fn map(self) -> bool {
        self.tab == 2 && self.sub < QUESTS
    }

    pub fn notes(self) -> bool {
        self.tab == 2 && self.sub == NOTES
    }

    pub fn radio(self) -> bool {
        self.tab == 2 && self.sub == RADIO
    }
}

/// Ce qui a été affiché : la racine à dessiner, et la sélection ramenée dans la liste.
pub struct Shown {
    pub root: TileId,
    pub row: usize,
    pub rows: usize,
}

/// Le cadre où poser le Pip-Boy.
///
/// Ses trois menus sont mis en page dans un écran de 1024 × 768 (`_pipboy_width` et
/// `_pipboy_height` dans `globals.xml`), celui de l'appareil au bras du personnage. Sans le
/// modèle 3D du Pip-Boy, on centre cet écran à plat, à la hauteur du nôtre, ou
/// à sa largeur si la fenêtre est étroite.
pub fn placement(width: f32, height: f32) -> Placement {
    // Les raccourcis des soins dépassent un peu du cadre à droite, notamment
    // « (Triangle) ». Garder huit unités de chaque côté quel que soit le périphérique.
    let scale = (height / 768.0).min(width / 1040.0);
    let origin = [(width - 1024.0 * scale) / 2.0, (height - 768.0 * scale) / 2.0];
    Placement { origin, scale, alpha: 1.0 }
}

/// Les trois pages, une fois chargées.
pub struct PipboyScreens {
    stats: Option<StatsPage>,
    items: Option<ItemsPage>,
    data: Option<DataPage>,
}

impl PipboyScreens {
    pub(super) fn quick_item(&self) -> Option<u32> {
        self.items.as_ref()?.current
    }

    pub(super) fn scroll_note(&mut self, tiles: &mut Tiles, delta: f32, page: bool) {
        let Some(data) = self.data.as_mut().filter(|p| p.reading.is_some()) else { return };
        let Some(bar) = data.scrollbar else { return };
        let visible = tiles.num(bar, "_number_of_visible_items");
        let last = (tiles.num(bar, "_number_of_items") - visible).max(0.);
        // Une ligne commune à deux pages, et des pas entiers même au pavé tactile.
        let step = if page {
            data.fraction = 0.;
            delta * (visible - 1.).max(1.)
        } else {
            let lines = data.fraction + delta;
            data.fraction = lines.fract();
            lines.trunc()
        };
        let top = tiles.num(bar, "_current_value") + step;
        tiles.set(bar, "_current_value", top.clamp(0., last));
    }

    /// Charge les pages. Rend `None` si aucune n'est trouvée.
    pub fn build(tiles: &mut Tiles) -> Option<Self> {
        let screens = Self {
            stats: StatsPage::build(tiles),
            items: ItemsPage::build(tiles),
            data: DataPage::build(tiles),
        };
        (screens.stats.is_some() || screens.items.is_some() || screens.data.is_some()).then_some(screens)
    }

    /// Remplit la page de l'onglet demandé. Sans elle — son fichier manquait —, rien n'est
    /// affiché et la sélection retombe à zéro.
    pub fn update(
        &mut self,
        tiles: &mut Tiles,
        view: View,
        esm: &EsmContents,
        character: &Character,
        carried: Option<&Carried>,
        data: DataView<'_>,
    ) -> Shown {
        let (root, rows) = match view.tab {
            0 => match self.stats.as_mut() {
                Some(page) => (page.root, page.update(tiles, view, esm, character, carried, data.reputation)),
                None => return Shown { root: usize::MAX, row: 0, rows: 0 },
            },
            1 => match self.items.as_mut() {
                Some(page) => (page.root, page.update(tiles, view, esm, character, carried, data.hovering_item)),
                None => return Shown { root: usize::MAX, row: 0, rows: 0 },
            },
            _ => match self.data.as_mut() {
                Some(page) => (page.root, page.update(tiles, view, esm, carried, data)),
                None => return Shown { root: usize::MAX, row: 0, rows: 0 },
            },
        };
        Shown { root, row: view.row.min(rows.saturating_sub(1)), rows }
    }

    /// Ce que chaque zone cliquable commande, sur la page montrée.
    pub fn hits(&self, tiles: &Tiles, view: View, hot: &[HotSpot]) -> Vec<(Rect, Hit)> {
        let row = |list: Option<&List>, tile: TileId| {
            list.and_then(|l| l.items.iter().position(|&item| item == tile)).map(Hit::Row)
        };
        let sub = |tabs: Option<&Tabline>, tile: TileId| {
            tabs.and_then(|t| t.buttons.iter().position(|&button| button == tile)).map(Hit::Sub)
        };
        let find = |tile: TileId| -> Option<Hit> {
            match view.tab {
                0 => {
                    let page = self.stats.as_ref()?;
                    let named = |name: &str| tiles.find(page.root, name) == Some(tile);
                    let tab = STATS_TABS.iter().position(|name| named(name)).map(Hit::Sub);
                    let button = || STATS_BUTTONS.iter().find(|(name, _)| named(name)).map(|&(_, key)| Hit::Key(key));
                    let lists = [&page.special, &page.skills, &page.perks, &page.general, &page.reputations];
                    let mode = || status::MODES.iter().position(|name| named(name)).map(Hit::Mode);
                    tab.or_else(button).or_else(mode).or_else(|| lists.iter().find_map(|list| row(list.as_ref(), tile)))
                }
                1 => {
                    let page = self.items.as_ref()?;
                    let repair = (page.repair == Some(tile)).then_some(Hit::Key('R'));
                    repair.or_else(|| sub(page.tabs.as_ref(), tile)).or_else(|| row(page.list.as_ref(), tile))
                }
                _ => {
                    let page = self.data.as_ref()?;
                    let list = match view.sub {
                        0 => None,
                        1 => return page.maps[1].pin(tile).map(Hit::Place).or_else(|| sub(page.tabs.as_ref(), tile)),
                        QUESTS => page.quests.as_ref(),
                        _ if view.radio() => page.radio.as_ref(),
                        _ if page.swap == Some(tile) => return Some(Hit::Key('R')),
                        // Des deux, une seule liste est dessinée.
                        _ => return sub(page.tabs.as_ref(), tile).or_else(|| row(page.notes.as_ref(), tile)).or_else(|| row(page.trials.as_ref(), tile)),
                    };
                    sub(page.tabs.as_ref(), tile).or_else(|| row(list, tile))
                }
            }
        };
        hot.iter().filter_map(|spot| Some((spot.visible_rect()?, find(spot.tile)?))).collect()
    }
}

/// Une ligne de liste : son texte, et les traits propres au gabarit qui la montre.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Row {
    pub(super) label: String,
    pub(super) traits: Vec<(&'static str, Value)>,
    template: Option<&'static str>,
}

impl Row {
    pub(super) fn new(label: impl Into<String>) -> Self {
        Self { label: label.into(), traits: Vec::new(), template: None }
    }

    /// Certaines listes, comme les commandes, mêlent jauges et choix à deux états.
    pub(super) fn with_template(mut self, name: &'static str) -> Self {
        self.template = Some(name);
        self
    }

    pub(super) fn with(mut self, name: &'static str, value: impl Into<Value>) -> Self {
        self.traits.push((name, value.into()));
        self
    }
}

/// Une liste du jeu (`list_box.xml`) et les lignes que le code y a créées.
///
/// Le fichier ne place pas les lignes : chacune a un `_y` que le code calcule en empilant les
/// hauteurs, et la liste défile par son ascenseur (`lb_scrollbar`), dont `_current_value` compte
/// en pas de `_scroll_delta` (26). La sélection, elle, est un cadre (`lb_highlight_box`) que le
/// code pose sur la ligne choisie par `_highlight_y` et `_selected_height`.
pub(super) struct List {
    container: TileId,
    scrollbar: Option<TileId>,
    template: &'static str,
    pub(super) items: Vec<TileId>,
    shown: Vec<Row>,
    /// Le nombre de lignes à montrer, quand le fichier le fixe au lieu d'une hauteur : les
    /// listes de « Stats » n'ont pas de `<height>`, mais `_number_of_visible_items` à 9, et le
    /// code en déduit la hauteur.
    fixed_rows: Option<f32>,
}

impl List {
    fn find(tiles: &Tiles, root: TileId, name: &str, template: &'static str) -> Option<Self> {
        Some(Self::new(tiles, tiles.find(root, name)?, template))
    }

    pub(super) fn new(tiles: &Tiles, container: TileId, template: &'static str) -> Self {
        let fixed_rows = (tiles.num(container, "height") <= 0.0)
            .then(|| tiles.num(container, "_number_of_visible_items"))
            .filter(|&n| n > 0.0);
        Self {
            container,
            scrollbar: tiles.find(container, "lb_scrollbar"),
            template,
            items: Vec::new(),
            shown: Vec::new(),
            fixed_rows,
        }
    }

    /// Montre `rows`, la ligne `selected` mise en évidence. Rend la sélection ramenée dans la
    /// liste.
    pub(super) fn fill(&mut self, tiles: &mut Tiles, rows: &[Row], selected: usize) -> usize {
        self.select(tiles, rows, selected, false)
    }

    pub(super) fn select(&mut self, tiles: &mut Tiles, rows: &[Row], selected: usize, hovering: bool) -> usize {
        if self.shown != rows {
            for item in self.items.drain(..) {
                tiles.remove(item);
            }
            for (index, row) in rows.iter().enumerate() {
                let template = row.template.unwrap_or(self.template);
                let Some(item) = tiles.instantiate(self.container, template) else { break };
                tiles.set(item, "string", row.label.as_str());
                tiles.set(item, "listindex", index);
                // Le gabarit de `container_menu.xml` laisse le code écrire dans son texte, là où
                // les autres recopient le libellé de la ligne.
                if let Some(text) = tiles.find(item, "listitemtext")
                    && !row.label.is_empty()
                    && tiles.get(text, "string").text().is_empty()
                {
                    tiles.set(text, "string", row.label.as_str());
                }
                for (name, value) in &row.traits {
                    tiles.set(item, name, value.clone());
                }
                self.items.push(item);
            }
            self.shown = rows.to_vec();
        }

        let selected = selected.min(self.items.len().saturating_sub(1));
        // La hauteur d'une ligne : son texte, plus l'espacement que déclare le gabarit
        // (`_VerticalSpacing`, 20) — 51 unités avec `Monofonto_Large`, soit neuf lignes dans
        // les 468 de la liste des objets, comme dans le jeu.
        //
        // Le texte est posé 20 unités sous le haut de sa ligne (`y` du gabarit) : il en occupe
        // donc le bas. Le cadre de sélection, lui, est centré sur les lettres — le milieu des
        // capitales tombe aux deux cinquièmes de la hauteur d'une ligne de texte.
        let mut rows = Vec::with_capacity(self.items.len());
        let mut y = 0.0;
        // Ce que le texte dépasse sous sa ligne : trois unités dans le menu des options.
        let mut below = 0.0f32;
        for (&item, row) in self.items.iter().zip(&self.shown) {
            let text = tiles.find(item, "listitemtext");
            // Sans la police, un libellé existe mais mesure zéro. Garder la
            // hauteur de repli, sinon les cibles de deux jauges se recouvrent.
            let (text_y, text_height) = text
                .map(|t| (tiles.num(t, "y"), tiles.num(t, "height")))
                .filter(|&(_, h)| h > 0.0 || row.label.is_empty())
                .unwrap_or((20.0, 31.0));
            let height = text_height + tiles.num(item, "_verticalspacing");
            tiles.set(item, "_y", y);
            tiles.set(item, "height", height);
            below = below.max(text_y + text_height - height);
            let centre = text_y + text_height * 0.4;
            rows.push((y, height, (centre - height / 2.0).max(0.0)));
            y += height;
        }

        if let Some(count) = self.fixed_rows {
            let row = rows.first().map_or(51.0, |r| r.1);
            // Sans ce débord, la neuvième ligne y perdait le bas de ses lettres.
            tiles.set(self.container, "height", count * row + below);
        }
        let view = tiles.num(self.container, "height").max(1.0);
        let delta = tiles.num(self.container, "_scroll_delta").max(1.0);
        let (top, height, shift) = rows.get(selected).copied().unwrap_or((0.0, 0.0, 0.0));
        // Le défilement minimal qui garde la ligne choisie entière à l'écran.
        let mut steps = ((top + height + shift - view) / delta).ceil().max(0.0);
        // Un survol ne doit pas faire défiler la ligne sous la souris, même à moitié visible.
        if hovering && let Some(bar) = self.scrollbar {
            let previous = tiles.num(bar, "_current_value");
            let y = top - previous * delta;
            if y < view && y + height > 0.0 {
                steps = previous;
            }
        }
        let offset = steps * delta;
        let visible = rows.iter().filter(|(t, h, _)| *t - offset >= 0.0 && *t + *h - offset <= view).count();

        tiles.set(self.container, "_number_of_visible_items", visible);
        tiles.set(self.container, "_highlight_y", if self.items.is_empty() { -1.0 } else { top + shift - offset });
        tiles.set(self.container, "_selected_height", height);
        if let Some(scrollbar) = self.scrollbar {
            tiles.set(scrollbar, "_number_of_items", self.items.len());
            tiles.set(scrollbar, "_number_of_visible_items", visible.max(1));
            tiles.set(scrollbar, "_current_value", steps);
        }
        selected
    }

    /// Éteint le cadre de sélection : la liste n'a pas la main. `list_box.xml` le garde visible tant
    /// que son bas dépasse le haut de la liste, d'où cette hauteur plutôt que −1.
    pub(super) fn dim(&self, tiles: &mut Tiles) {
        tiles.set(self.container, "_highlight_y", -1000.0);
    }
}

/// Une barre d'onglets du jeu (`tabline.xml`) et ses boutons.
///
/// Le fichier attend du code la position de chaque bouton (`_x`) et la longueur des traits qui
/// les relient (`_LeftLineLength`) : on répartit l'espace libre en parts égales entre les
/// boutons et aux deux bouts, chaque bouton recevant un trait de cette longueur à sa gauche.
struct Tabline {
    rect: TileId,
    buttons: Vec<TileId>,
    labels: Vec<String>,
}

impl Tabline {
    fn find(tiles: &Tiles, root: TileId, name: &str) -> Option<Self> {
        Some(Self { rect: tiles.find(root, name)?, buttons: Vec::new(), labels: Vec::new() })
    }

    fn update(&mut self, tiles: &mut Tiles, labels: &[String], indices: &[usize], current: usize) {
        if self.labels != labels {
            for button in self.buttons.drain(..) {
                tiles.remove(button);
            }
            for (label, &index) in labels.iter().zip(indices) {
                let Some(button) = tiles.instantiate(self.rect, "TabButtonTemplate") else { break };
                tiles.set(button, "string", label.as_str());
                tiles.set(button, "listindex", index);
                self.buttons.push(button);
            }
            self.labels = labels.to_vec();
        }

        tiles.set(self.rect, "_buttoncount", self.buttons.len());
        tiles.set(self.rect, "_currenttab", current);
        let width = tiles.num(self.rect, "width");
        let mut widths: Vec<f32> = self.buttons.iter().map(|&b| tiles.num(b, "width")).collect();
        // Avec la cinquième rubrique et une police large, le dernier bouton peut dépasser.
        // Répartir l'excédent sur les marges du gabarit garde les libellés entiers.
        let excess = widths.iter().sum::<f32>() - width;
        if width > 0.0 && excess > 0.0 && !widths.is_empty() {
            let trim = (excess / widths.len() as f32).ceil();
            for (&button, w) in self.buttons.iter().zip(&mut widths) {
                let margin = tiles.num(button, "_horbuf");
                tiles.set(button, "_horbuf", (margin - trim).max(0.0));
                *w = tiles.num(button, "width");
            }
        }
        let gap = ((width - widths.iter().sum::<f32>()) / (self.buttons.len() + 1) as f32).max(0.0);
        tiles.set(self.rect, "_leftlinelength", gap.floor());
        let mut x = 0.0;
        for (&button, w) in self.buttons.iter().zip(&widths) {
            x += gap;
            tiles.set(button, "_x", x.floor());
            x += w;
        }
    }
}

/// Pose une valeur dans un cartouche (`card_info.xml`).
fn card(tiles: &mut Tiles, root: TileId, name: &str, value: impl Into<Value>) {
    if let Some(tile) = tiles.find(root, name) {
        tiles.set(tile, "_value", value);
    }
}

fn show(tiles: &mut Tiles, root: TileId, name: &str, visible: bool) {
    if let Some(tile) = tiles.find(root, name) {
        tiles.set(tile, "visible", visible);
    }
}

/// Les rubriques de « Stats », en bas de l'écran, et ses boutons avec la touche qu'ils portent.
const STATS_TABS: [&str; STATS_PAGES] =
    ["stats_tailline_status", "stats_tailline_special", "stats_tailline_skills", "stats_tailline_perks", "stats_tailline_general"];
const STATS_BUTTONS: [(&str, char); 5] = [
    ("stats_stimpak_button", 'S'),
    ("stats_drbag_button", 'E'),
    ("stats_radaway_button", 'A'),
    ("stats_radx_button", 'X'),
    ("stats_genrep_button", 'R'),
];

/// « Stats » (`stats_menu.xml`).
struct StatsPage {
    root: TileId,
    special: Option<List>,
    skills: Option<List>,
    perks: Option<List>,
    general: Option<List>,
    reputations: Option<List>,
    icon: Option<TileId>,
    description: Option<TileId>,
    status: Option<status::Status>,
    body_ready: bool,
}

/// Les membres du Vault Boy de la page « État », leur image, et la jauge de leur état.
const BODY: [(&str, &str); 7] = [
    ("stats_player_head", "interface\\stats\\head.dds"),
    ("stats_player_face", "interface\\stats\\face_00.dds"),
    ("stats_player_torso", "interface\\stats\\torso.dds"),
    ("stats_player_leftarm", "interface\\stats\\left_arm.dds"),
    ("stats_player_rightarm", "interface\\stats\\right_arm.dds"),
    ("stats_player_leftleg", "interface\\stats\\left_leg.dds"),
    ("stats_player_rightleg", "interface\\stats\\right_leg.dds"),
];

impl StatsPage {
    fn build(tiles: &mut Tiles) -> Option<Self> {
        let root = tiles.load_menu("stats_menu.xml")?;
        // Les deux remèdes de chaque ligne sont sur X et Y, quel que soit
        // le nom de la touche équivalente du clavier.
        for (name, key) in [
            ("stats_stimpak_button", Button::X), ("stats_drbag_button", Button::Y),
            ("stats_radaway_button", Button::X), ("stats_radx_button", Button::Y),
        ] {
            let _ = tiles.button(root, name, key);
        }
        let _ = tiles.button(root, "stats_genrep_button", Button::X);
        let template = "stats_list_template";
        Some(Self {
            root,
            special: List::find(tiles, root, "stats_special_container", template),
            skills: List::find(tiles, root, "stats_skills_container", template),
            perks: List::find(tiles, root, "stats_perks_container", template),
            general: List::find(tiles, root, "stats_general_container", template),
            reputations: List::find(tiles, root, "stats_reputation_container", template),
            icon: {
                // Les descriptions tiennent dans leur cadre : leur ascenseur reste caché.
                if let Some(scrollbar) = tiles.find(root, "stats_description_scrollbar") {
                    tiles.set(scrollbar, "_number_of_items", 1.0);
                }
                tiles.find(root, "stats_icon")
            },
            description: tiles.find(root, "stats_description"),
            status: status::Status::build(tiles, root),
            body_ready: false,
        })
    }

    fn update(
        &mut self,
        tiles: &mut Tiles,
        view: View,
        esm: &EsmContents,
        character: &Character,
        carried: Option<&Carried>,
        reputation: bool,
    ) -> usize {
        let root = self.root;
        let page = view.sub.min(STATS_PAGES - 1);
        // Les soins de la page « État », avec le nombre qu'on en porte : le jeu les écrit
        // ainsi sur leurs boutons, « Stimpak (3) ».
        for (button, editor_id, fallback) in [
            ("stats_stimpak_button", "stimpak", "Stimpak"),
            ("stats_drbag_button", "nvdoctorbag", "Trousse de médecin"),
            ("stats_radaway_button", "radaway", "RadAway"),
            ("stats_radx_button", "radx", "Rad-X"),
        ] {
            let Some(tile) = tiles.find(root, button) else { continue };
            let count = carried.map_or(0, |c| c.count(editor_id));
            let name = carried
                .and_then(|c| c.contents.forms_by_name.get(editor_id).and_then(|f| c.contents.names.get(f)))
                .map_or(fallback, String::as_str);
            tiles.set(tile, "string", format!("{name} ({count})"));
        }
        // Les valeurs de l'en-tête : le menu les lit dans ses traits `user5` à `user8`.
        tiles.set(root, "user0", page);
        tiles.set(root, "user5", format!("{}/{}", character.health.round(), character.max_health.round()));
        let ap = carried.map_or(character.action_points, |c| c.player.available_ap(character.action_points));
        tiles.set(root, "user6", format!("{}/{}", ap.round(), character.action_points.round()));
        // L'expérience, et ce qu'il en faut au total pour le niveau suivant.
        let xp = carried.map_or(0, |c| c.player.xp);
        let next = xp_for(carried.map_or(&esm.settings, |c| &c.contents.settings), character.level + 1);
        tiles.set(root, "user7", format!("{xp}/{next}"));
        tiles.set(root, "user8", character.level as f32);
        if let Some(title) = tiles.find(root, "stats_title") {
            tiles.set(title, "string", esm.text("sStats", "Stats").to_uppercase());
        }

        if !self.body_ready {
            // Les images ne changent pas entre deux soins.
            for (name, file) in BODY {
                if let Some(tile) = tiles.find(root, name) {
                    tiles.set(tile, "filename", file);
                }
            }
            if let Some(name) = tiles.find(root, "stats_player_name") {
                tiles.set(name, "string", character.name.as_str());
            }
            self.body_ready = true;
        }

        if page == 0 {
            let limbs = ["head", "torso", "leftarm", "rightarm", "leftleg", "rightleg"];
            for (code, limb) in (25..=30).zip(limbs) {
                if let Some(meter) = tiles.find(root, &format!("stats_player_{limb}_pct_meter")) {
                    let fraction = carried.map_or(1., |c| c.player.limb(code) / 100.);
                    tiles.set(meter, "_value", fraction);
                }
            }
        }

        // La page choisie, sa liste, et ce qu'on décrit de la ligne choisie.
        let mut described: Option<(String, String)> = None;
        let mut rows = 0;
        match page {
            0 => rows = self.status.as_mut().map_or(0, |status| status.update(tiles, view.row, esm, carried)),
            1 => {
                let lines: Vec<Row> = SPECIAL
                    .iter()
                    .enumerate()
                    .map(|(i, s)| Row::new(esm.actor_value(s.editor_id(), s.fallback_name())).with("user1", character.special[i] as f32))
                    .collect();
                if let Some(list) = self.special.as_mut() {
                    let row = list.fill(tiles, &lines, view.row);
                    described = esm.actor_values.get(&SPECIAL[row].editor_id().to_lowercase()).map(|v| (v.icon.clone(), v.description.clone()));
                    rows = lines.len();
                }
            }
            2 => {
                let lines: Vec<Row> = SKILLS
                    .iter()
                    .enumerate()
                    .map(|(i, s)| Row::new(esm.actor_value(s.editor_id, s.fallback_name)).with("user1", character.skills[i] as f32))
                    .collect();
                if let Some(list) = self.skills.as_mut() {
                    let row = list.fill(tiles, &lines, view.row);
                    described = esm.actor_values.get(&SKILLS[row].editor_id.to_lowercase()).map(|v| (v.icon.clone(), v.description.clone()));
                    rows = lines.len();
                }
            }
            3 => {
                // Les traits et les aptitudes, par ordre alphabétique, avec leur degré s'il compte.
                let mut owned: Vec<(&crate::formats::esm::Perk, u8)> = carried
                    .into_iter()
                    .flat_map(|c| &c.player.perks)
                    .filter_map(|(form, &rank)| Some((esm.perks.get(form)?, rank)))
                    .filter(|(perk, _)| perk.playable && !perk.hidden && !perk.name.is_empty())
                    .collect();
                owned.sort_by(|a, b| a.0.name.cmp(&b.0.name));
                let lines: Vec<Row> = owned
                    .iter()
                    .map(|(perk, rank)| match perk.ranks {
                        0 | 1 => Row::new(perk.name.as_str()),
                        _ => Row::new(perk.name.as_str()).with("user1", f32::from(*rank)),
                    })
                    .collect();
                if let Some(list) = self.perks.as_mut() {
                    let row = list.fill(tiles, &lines, view.row);
                    described = owned.get(row).map(|(perk, _)| (perk.icon.clone(), perk.description.clone()));
                    rows = lines.len();
                }
            }
            GENERAL => {
                general_header(tiles, root, esm, character, carried, reputation);
                if reputation {
                    return self.show_reputations(tiles, view.row, esm, carried);
                }
                let mut lines = vec![
                    Row::new(esm.text("sStatsLVLAbbrev", "Niveau")).with("user1", character.level as f32),
                    Row::new(esm.actor_value("AVHealth", "Santé")).with("user1", character.max_health.round()),
                    Row::new(esm.actor_value("AVActionPoints", "Points d'action")).with("user1", character.action_points.round()),
                    Row::new(esm.actor_value("AVCarryWeight", "Charge maximale")).with("user1", character.carry_weight.round()),
                    Row::new(esm.actor_value("AVMeleeDamage", "Dégâts au corps à corps")).with("user1", character.melee_damage.round()),
                ];
                // « Quêtes achevées », « Lieux découverts »… : le plugin les nomme par leur numéro.
                let stats = carried.map(|c| &c.player.feats.stats);
                lines.extend((0..super::script::stat::COUNT).filter_map(|stat| {
                    let name = esm.text(&format!("sMiscStat{stat:03}"), "");
                    let count = stats.and_then(|stats| stats.get(&stat)).copied().unwrap_or(0.0);
                    (!name.is_empty()).then(|| Row::new(name).with("user1", count.floor()))
                }));
                if let Some(list) = self.general.as_mut() {
                    list.fill(tiles, &lines, view.row);
                    rows = lines.len();
                }
            }
            _ => {}
        }

        let (icon, text) = described.unwrap_or_default();
        if let Some(tile) = self.icon {
            tiles.set(tile, "filename", icon.as_str());
            tiles.set(tile, "visible", !icon.is_empty() || !text.is_empty());
        }
        if let Some(tile) = self.description {
            tiles.set(tile, "string", text);
        }
        rows
    }
}

impl StatsPage {
    /// Les communautés où le joueur s'est fait un nom, et ce qu'on y dit de lui.
    fn show_reputations(&mut self, tiles: &mut Tiles, row: usize, esm: &EsmContents, carried: Option<&Carried>) -> usize {
        let mut known: Vec<(&crate::formats::esm::Reputation, (f32, f32))> = carried
            .into_iter()
            .flat_map(|c| c.player.reputation.iter().filter_map(|(form, &held)| Some((c.contents.reputations.get(form)?, held))))
            .filter(|(_, held)| *held != (0.0, 0.0))
            .collect();
        known.sort_by(|a, b| a.0.name.cmp(&b.0.name));
        let lines: Vec<Row> = known.iter().map(|(community, _)| Row::new(community.name.as_str())).collect();
        let Some(list) = self.reputations.as_mut() else { return 0 };
        let row = list.fill(tiles, &lines, row);
        let chosen = known.get(row);
        let (title, _) = chosen.map(|(r, held)| standing_title(esm, standing_in(r, *held))).unwrap_or_default();
        for (name, value) in [
            ("stats_reputation_title", title),
            ("stats_reputation_rep_title", chosen.map(|(r, _)| r.name.clone()).unwrap_or_default()),
        ] {
            if let Some(tile) = tiles.find(self.root, name) {
                tiles.set(tile, "string", value);
            }
        }
        if let Some(image) = tiles.find(self.root, "stats_reputation_image") {
            tiles.set(image, "filename", chosen.map(|(r, _)| r.icon.clone()).unwrap_or_default());
            tiles.set(image, "visible", chosen.is_some());
        }
        for tile in [self.icon, self.description].into_iter().flatten() {
            tiles.set(tile, "visible", false);
        }
        lines.len()
    }
}

/// Le karma, à droite de la page « Général » : son côté, son image, et le titre que le jeu donne à
/// ce niveau — « Rôdeur » pour un inconnu de niveau 1, « Messie » pour un saint de niveau 30.
fn general_header(tiles: &mut Tiles, root: TileId, esm: &EsmContents, character: &Character, carried: Option<&Carried>, reputation: bool) {
    let karma = carried.map_or(0, |c| c.player.karma) as f32;
    let (setting, fallback, image, band) = match alignment(karma) {
        2 => ("sAlignVeryGood", "Très bon", "saintly", "Good"),
        1 => ("sAlignGood", "Bon", "good", "Good"),
        -1 => ("sAlignEvil", "Mauvais", "bad", "Evil"),
        -2 => ("sAlignVeryEvil", "Très mauvais", "evil", "Evil"),
        _ => ("sAlignNeutral", "Neutre", "neutral", "Neutral"),
    };
    let title = esm.text(&format!("sKarmicTitle{band}{:02}", character.level.clamp(1, 30)), "").to_string();
    for (name, value) in [("stats_karma_alignment", format!("Karma : {}", esm.text(setting, fallback))), ("stats_karma_title", title)] {
        if let Some(tile) = tiles.find(root, name) {
            tiles.set(tile, "string", value);
        }
    }
    if let Some(tile) = tiles.find(root, "stats_karma_image") {
        tiles.set(tile, "filename", format!(r"Interface\Icons\PipboyImages\Karma icons\karma_{image}.dds"));
    }
    if let Some(tile) = tiles.find(root, "stats_genrep_container") {
        tiles.set(tile, "user0", if reputation { 1.0 } else { 0.0 });
    }
    // Le bouton nomme la page où il mène.
    if let Some(tile) = tiles.find(root, "stats_genrep_button") {
        let label = if reputation { esm.text("sStatsGeneral", "Général") } else { esm.text("sReputationButton", "Réputation") };
        tiles.set(tile, "string", label.to_string());
    }
}

/// « Objets » (`inventory_menu.xml`).
struct ItemsPage {
    current: Option<u32>,
    root: TileId,
    list: Option<List>,
    tabs: Option<Tabline>,
    info: Option<TileId>,
    icon: Option<TileId>,
    repair: Option<TileId>,
}

impl ItemsPage {
    fn build(tiles: &mut Tiles) -> Option<Self> {
        let root = tiles.load_menu("inventory_menu.xml")?;
        // Ni manette ni trousseau : les boutons d'équipement attendent l'une ou l'autre.
        tiles.set(root, "_equippableitem", false);
        // Le jeu affiche le seuil de dégâts de New Vegas à la place de la résistance de
        // Fallout 3, au même endroit de l'en-tête.
        show(tiles, root, "im_headline_playerdrinfo", false);
        Some(Self {
            root,
            current: None,
            list: List::find(tiles, root, "im_inventorylist", "IM_InventoryListTemplate"),
            tabs: Tabline::find(tiles, root, "im_tabline"),
            info: tiles.find(root, "im_iteminforect"),
            icon: tiles.find(root, "im_itemicon"),
            repair: tiles.button(root, "im_repairbutton", Button::X),
        })
    }

    fn update(
        &mut self, tiles: &mut Tiles, view: View, esm: &EsmContents, character: &Character,
        carried: Option<&Carried>, hovering: bool,
    ) -> usize {
        let root = self.root;
        let kind = ITEM_KINDS[view.sub.min(ITEM_KINDS.len() - 1)];

        let carried_weight = carried.map_or(0.0, |c| c.total_weight());
        card(tiles, root, "im_headline_playerwginfo", format!("{}/{}", carried_weight.round(), character.carry_weight.round()));
        card(tiles, root, "im_headline_playerhpinfo", format!("{}/{}", character.health.round(), character.max_health.round()));
        card(tiles, root, "im_headline_playerdtinfo", carried.map_or(0.0, |c| c.threshold()).round());
        card(tiles, root, "im_headline_playercapsinfo", carried.map_or(0, |c| c.caps()));

        if let Some(tabs) = self.tabs.as_mut() {
            let labels: Vec<String> = ITEM_KINDS.iter().map(|&k| kind_label(esm, k)).collect();
            let indices: Vec<usize> = (0..labels.len()).collect();
            tabs.update(tiles, &labels, &indices, view.sub);
        }

        let lines = carried.map(|c| c.lines(kind)).unwrap_or_default();
        let rows: Vec<Row> = lines
            .iter()
            .map(line_row)
            .collect();
        let selected = self.list.as_mut().map_or(0, |list| list.select(tiles, &rows, view.row, hovering));

        // La petite case pleine devant ce qu'on a en main ou sur soi (`IM_Template_ItemMarker`) : le
        // gabarit la crée cachée, et c'est au code de l'allumer.
        let equipped = |form: u32| {
            form != 0 && carried.is_some_and(|c| c.player.weapon == form || c.player.worn.contains(&form))
        };
        if let Some(list) = self.list.as_ref() {
            for (&item, line) in list.items.iter().zip(&lines) {
                if let Some(marker) = tiles.find(item, "im_template_itemmarker") {
                    tiles.set(marker, "visible", equipped(line.form));
                }
            }
        }

        // La fiche de l'objet choisi : son poids et sa valeur, dans les cartouches du bas.
        let chosen = lines.get(selected);
        self.current = chosen.filter(|_| matches!(kind, ItemKind::Weapon | ItemKind::Aid)).map(|l| l.form);
        if let Some(info) = self.info {
            item_card(tiles, info, carried.map_or(esm, |c| c.contents), chosen);
            // Ce qu'il reste de ses munitions dans le sac.
            if let (Some(c), Some(line)) = (carried, chosen)
                && let Some(weapon) = c.contents.weapons.get(&line.form).filter(|weapon| weapon.ammo != 0)
            {
                let ammo = if c.player.weapon == line.form && c.player.ammo != 0 {
                    c.player.ammo
                } else {
                    weapon.ammo
                };
                if let Some(tile) = tiles.find(info, "ammoinfo") {
                    let name = c.contents.names.get(&ammo).map(|s| shorten(s)).unwrap_or_default();
                    tiles.set(tile, "visible", !name.is_empty());
                    tiles.set(tile, "_title", name);
                }
                card(tiles, info, "ammoinfo", c.player.inventory.get(&ammo).copied().unwrap_or(0));
            }
        }
        if let Some(icon) = self.icon {
            picture(tiles, icon, carried.map_or(esm, |c| c.contents), chosen.map(|line| line.form));
        }
        // Rien à réparer sur ce qui est neuf.
        if let Some(button) = self.repair {
            tiles.set(button, "target", chosen.and_then(|line| line.condition).is_some_and(|state| state < 1.0));
        }
        lines.len()
    }
}

/// « Données » (`map_menu.xml`) : cartes, quêtes, notes et radio.
struct DataPage {
    root: TileId,
    maps: [maps::Panel; 2],
    tabs: Option<Tabline>,
    quests: Option<List>,
    notes: Option<List>,
    radio: Option<List>,
    objectives: Option<List>,
    trials: Option<List>,
    /// « Notes » et « Défis », qui se partagent un onglet, et le bouton qui passe de l'un à l'autre.
    shared: [Option<TileId>; 2],
    swap: Option<TileId>,
    data: Option<TileId>,
    text: Option<TileId>,
    image: Option<TileId>,
    scrollbar: Option<TileId>,
    frame: Option<(TileId, f32)>,
    reading: Option<u32>,
    fraction: f32,
}

impl DataPage {
    fn build(tiles: &mut Tiles) -> Option<Self> {
        let root = tiles.load_menu("map_menu.xml")?;
        let objectives = tiles
            .find(root, "mm_questobjectiveslist")
            .map(|container| List::new(tiles, container, "MM_ListMarkerTemplate"));
        let scrollbar = tiles.find(root, "mm_textscrollbar");
        if let Some(bar) = scrollbar {
            tiles.set(bar, "_number_of_items", 1.);
            tiles.set(bar, "_current_value", 0.);
        }
        Some(Self {
            root,
            tabs: Tabline::find(tiles, root, "mm_tabline"),
            maps: [maps::Panel::local(), maps::Panel::default()],
            quests: List::find(tiles, root, "mm_questslist", "MM_ListMarkerTemplate"),
            notes: List::find(tiles, root, "mm_noteslist", "MM_ListTemplate"),
            radio: List::find(tiles, root, "mm_radiostationlist", "MM_ListMarkerTemplate"),
            objectives,
            trials: List::find(tiles, root, "mm_challengelist", "MM_ListTemplate"),
            shared: ["mm_noteslist", "mm_challengelist"].map(|name| tiles.find(root, name)),
            // Le nom vient du XML. Le moteur bascule les défis par R, donc X.
            swap: tiles.button(root, "mm_buttony", Button::X),
            data: tiles.find(root, "mm_datarect"),
            text: tiles.find(root, "mm_datatext"),
            image: tiles.find(root, "mm_dataimage"),
            scrollbar,
            frame: tiles.find(root, "mm_datatextrect").map(|id| (id, tiles.num(id, "height"))),
            reading: None,
            fraction: 0.,
        })
    }

    /// Le XML décale et découpe lui-même le texte. Avancer par lignes entières
    /// garde le début de chaque page lisible, même si la police a changé.
    fn fit_note(&mut self, tiles: &mut Tiles, form: Option<u32>) {
        if self.reading == form {
            return;
        }
        self.reading = form;
        self.fraction = 0.;
        let Some(bar) = self.scrollbar else { return };
        tiles.set(bar, "_current_value", 0.);
        tiles.set(bar, "_number_of_items", 1.);
        tiles.set(bar, "_number_of_visible_items", 1.);
        if let Some((frame, height)) = self.frame {
            tiles.set(frame, "height", height);
        }
        let Some(text) = self.text.filter(|_| form.is_some()) else { return };
        let Some(font) = tiles.library.font(tiles.font_index(text)) else { return };
        let line = font.line_height;
        let visible = (tiles.num(bar, "_height") / line).floor().max(1.);
        if let Some((frame, _)) = self.frame {
            tiles.set(frame, "height", visible * line);
        }
        let count = (tiles.num(text, "height") / line).round().max(1.);
        tiles.set(bar, "_scrolldelta", line);
        tiles.set(bar, "_number_of_items", count);
        tiles.set(bar, "_number_of_visible_items", visible.min(count));
    }

    fn update(
        &mut self,
        tiles: &mut Tiles,
        view: View,
        esm: &EsmContents,
        carried: Option<&Carried>,
        data: DataView<'_>,
    ) -> usize {
        let chart = data.chart;
        let root = self.root;
        let sub = view.sub.min(DATA_TAB_INDEX.len() - 1);
        if let Some(tabs) = self.tabs.as_mut() {
            let labels = [
                esm.text("sLocalMapTabText", "Carte locale").to_uppercase(),
                esm.text("sWorldMapTabText", "Monde").to_uppercase(),
                esm.text("sQuestsTabText", "Quêtes").to_uppercase(),
                esm.text("sMiscTabText", "Divers").to_uppercase(),
                esm.text("sRadioTabText", "Radio").to_uppercase(),
            ];
            tabs.update(tiles, &labels, &DATA_TAB_INDEX, DATA_TAB_INDEX[sub]);
        }
        // La date et l'heure, en haut à droite. Le mois se compte depuis zéro.
        if let Some(date) = tiles.find(root, "mm_headline_timedateinfo") {
            let ([day, month, year], hour) = data.moment;
            let text = format!(
                "{:02}.{:02}.{}, {}:{:02}",
                day,
                month + 1,
                year,
                hour.floor() as i32,
                (hour.fract() * 60.0).floor() as i32,
            );
            tiles.set(date, "string", text);
        }

        if let Some(label) = tiles.find(root, "mm_headline_locationinfo") {
            let name = chart.map_or("", |c| c.caption(view.row, esm));
            // Le cartouche du lieu et la date sont tous deux alignés à droite. Avec certaines
            // polices, la date commence avant la fin prévue pour le lieu.
            if let (Some(title), Some(date)) = (
                tiles.find(root, "mm_headline_title"), tiles.find(root, "mm_headline_timedateinfo"),
            ) {
                let left = tiles.num(title, "x") + tiles.num(title, "width") + 12.0;
                let right = tiles.num(date, "x") - tiles.num(date, "width") - 12.0;
                tiles.set(label, "x", right);
                tiles.set(label, "string", fit_label(tiles, label, name, right - left));
            } else {
                tiles.set(label, "string", name);
            }
        }
        let mut item_type = 0.0;
        // Sur cet onglet, seul le bouton R sert : il passe des notes aux défis.
        if let Some(button) = tiles.find(root, "mm_buttonx") {
            tiles.set(button, "visible", sub == QUESTS && carried.is_some_and(|c| !c.journal().is_empty()));
        }
        for (tile, trials) in self.shared.into_iter().zip([false, true]) {
            if let Some(tile) = tile {
                tiles.set(tile, "visible", view.notes() && data.trials == trials);
            }
        }
        if let Some(button) = self.swap {
            let label = match data.trials {
                true => esm.text("sNotesToggle", "Messages"),
                false => esm.text("sChallengeToggle", "Défis"),
            };
            tiles.set(button, "string", label);
            tiles.set(button, "target", true);
        }
        if let Some(headline) = tiles.find(root, "mm_headline_challengetype") {
            tiles.set(headline, "visible", view.notes() && data.trials);
        }
        let mut reading = None;
        let rows = if view.map() {
            self.maps[sub].update(tiles, root, chart, view.row)
        } else if sub == QUESTS {
            let journal = carried.map(|c| c.journal()).unwrap_or_default();
            let rows: Vec<Row> = journal
                .iter()
                .map(|q| {
                    let followed = carried.is_some_and(|c| c.followed == Some(q.form));
                    // Un carré plein devant la quête suivie ; les quêtes finies s'effacent à demi.
                    let row = Row::new(q.name.as_str()).with("_selected", if followed { 1.0 } else { 0.0 });
                    row.with("_textalpha", if q.completed { 128.0 } else { 255.0 })
                })
                .collect();
            let selected = self.quests.as_mut().map_or(0, |list| list.fill(tiles, &rows, view.row));
            // Les objectifs de la quête choisie, chacun devant sa case : pleine s'il est rempli.
            // Le gabarit choisit l'image par `_selected` (0 ou 1) et ne montre la case vide que
            // si on le lui demande.
            if let Some(quest) = journal.get(selected) {
                item_type = 4.0;
                let objectives: Vec<Row> = quest
                    .objectives
                    .iter()
                    .map(|(text, done)| {
                        Row::new(text.as_str()).with("_showemptymarker", true).with("_selected", if *done { 1.0 } else { 0.0 })
                    })
                    .collect();
                if let Some(list) = self.objectives.as_mut() {
                    list.fill(tiles, &objectives, usize::MAX);
                    tiles.set(list.container, "_highlight_y", -1.0);
                }
            }
            journal.len()
        } else if view.radio() {
            let mut rows = Vec::new();
            if let Some(c) = carried {
                for id in data.stations {
                    if let Some(s) = c.contents.stations.iter().find(|s| s.form == *id) {
                        let active = Some(*id) == data.tuned;
                        rows.push(Row::new(&s.name).with("_showemptymarker", true)
                            .with("_selected", if active { 1.0 } else { 0.0 }));
                    }
                }
            }
            if let Some(list) = self.radio.as_mut() {
                list.fill(tiles, &rows, view.row);
            }
            if let Some(text) = self.text.filter(|_| !data.caption.is_empty()) {
                tiles.set(text, "string", data.caption);
                item_type = 1.;
            }
            rows.len()
        } else if data.trials {
            let trials = carried.map(|c| c.trials()).unwrap_or_default();
            let feats = carried.map(|c| &c.player.feats);
            let done = |form: u32| feats.and_then(|f| f.done.get(&form)).copied().unwrap_or(0);
            let rows: Vec<Row> = trials
                .iter()
                .map(|c| Row::new(shorten(&c.name)).with("_textalpha", if feats.is_some_and(|f| f.is_open(c)) { 255.0 } else { 128.0 }))
                .collect();
            let selected = self.trials.as_mut().map_or(0, |list| list.fill(tiles, &rows, view.row));
            if let Some(chosen) = trials.get(selected) {
                let heading = match chosen.aim {
                    Aim::Kill | Aim::Breed(_) => esm.text("sChallengeKill", "Défis massacres"),
                    Aim::Damage { .. } | Aim::Strike { .. } => esm.text("sChallengeDamage", "Défis dégâts"),
                    _ => esm.text("sChallengeOther", "Autres défis"),
                };
                if let Some(headline) = tiles.find(root, "mm_headline_challengetype") {
                    tiles.set(headline, "string", heading);
                }
                let at = feats.and_then(|f| f.progress.get(&chosen.form)).copied().unwrap_or(0.0);
                let mut body = format!("{}\n\n{:.0} / {:.0}", chosen.text.trim(), at.floor(), chosen.goal);
                if done(chosen.form) > 0 {
                    body += &format!("\n{} : {}", esm.text("sChallengeComplete", "Défi réussi"), done(chosen.form));
                }
                if let Some(text) = self.text {
                    tiles.set(text, "string", fit_words(tiles, text, &body));
                    item_type = 1.;
                }
            }
            trials.len()
        } else {
            let notes = carried.map(|c| c.notes()).unwrap_or_default();
            let rows: Vec<Row> = notes.iter().map(Row::new).collect();
            let selected = self.notes.as_mut().map_or(0, |list| list.fill(tiles, &rows, view.row));
            if let Some(c) = carried && let Some(&id) = c.player.notes.get(selected) {
                match (c.contents.notes.get(&id), self.text, self.image) {
                    (Some(Note::Text(body)), Some(text), _) => {
                        if self.reading != Some(id) {
                            tiles.set(text, "string", fit_words(tiles, text, body));
                        }
                        item_type = 1.;
                        reading = Some(id);
                    }
                    (Some(Note::Image(path)), _, Some(image)) if tiles.library.image_size(path).is_some() => {
                        tiles.set(image, "filename", path.as_str());
                        item_type = 2.;
                    }
                    (Some(Note::Recording { .. }), _, _) => {
                        if let Some(deck) = data.tape {
                            item_type = self.recording(tiles, c.contents, deck, id);
                            if item_type == 1. {
                                reading = Some(id);
                            }
                        }
                    }
                    _ => {}
                }
            }
            notes.len()
        };
        if let Some(data) = self.data {
            tiles.set(data, "visible", item_type > 0.0);
            tiles.set(data, "_itemtype", item_type);
        }
        self.fit_note(tiles, reading);
        rows
    }
}

/// Le retour à la ligne normal garde chaque mot entier. Dans 14 notes françaises
/// un mot seul dépasse les 400 pixels du cadre, parfois de presque autant.
pub(super) fn fit_words(tiles: &Tiles, text: TileId, body: &str) -> String {
    let width = tiles.num(text, "wrapwidth");
    let Some(font) = tiles.library.font(tiles.font_index(text)).filter(|_| width > 0.) else {
        return body.into();
    };
    let mut out = String::with_capacity(body.len());
    let mut word = 0.;
    for c in body.chars() {
        if c.is_whitespace() {
            word = 0.;
        } else {
            let advance = font.glyph(c).map_or(0., |g| g.advance);
            if word > 0. && word + advance > width {
                out.push('\n');
                word = 0.;
            }
            word += advance;
        }
        out.push(c);
    }
    out
}

pub(super) fn fit_label(tiles: &Tiles, label: TileId, name: &str, room: f32) -> String {
    let Some(font) = tiles.library.font(tiles.font_index(label)) else { return name.to_string() };
    if font.measure(name) <= room {
        return name.to_string();
    }
    // Le dernier mot distingue souvent deux portes d'un même bâtiment.
    let suffix = name.rsplit_once(' ').map_or("", |(_, last)| last);
    let suffix = if font.measure(suffix) < room * 0.45 { suffix } else { "" };
    let mut remaining = room - font.measure("...") - font.measure(suffix);
    let start: String = name.chars().take_while(|&c| {
        remaining -= font.glyph(c).map_or(0.0, |g| g.advance);
        remaining >= 0.0
    }).collect();
    if start.is_empty() { String::new() } else { format!("{}...{suffix}", start.trim_end()) }
}

pub(super) fn shorten(name: &str) -> String {
    match name.chars().count() > NAME_MAX_CHARS {
        true => format!("{}...", name.chars().take(NAME_MAX_CHARS - 3).collect::<String>().trim_end()),
        false => name.to_string(),
    }
}

/// Un poids tel que le Pip-Boy l'écrit : entier quand il l'est, au dixième sinon.
fn weight(w: f32) -> String {
    match (w - w.round()).abs() < 0.05 {
        true => format!("{}", w.round()),
        false => format!("{w:.1}"),
    }
    .replace('.', ",")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::formats::esm::{Item, Quest, QuestLogEntry, QuestObjective, QuestStage};

    #[test]
    fn hovering_over_a_visible_row_keeps_it_under_the_pointer() {
        let mut library = crate::game::tile::Library::default();
        library.add_file("list.xml", br#"<menu name="Test">
            <rect name="list"><height>468</height><_scroll_delta>26</_scroll_delta>
                <rect name="lb_scrollbar"><_current_value>0</_current_value></rect>
            </rect>
            <template name="slot"><hotrect name="item"><_verticalspacing>20</_verticalspacing></hotrect></template>
        </menu>"#);
        let mut tiles = Tiles::new(library);
        let root = tiles.load_menu("list.xml").unwrap();
        let mut list = List::new(&tiles, tiles.find(root, "list").unwrap(), "slot");
        let bar = list.scrollbar.unwrap();
        let rows: Vec<_> = (0..12).map(|i| Row::new(i.to_string())).collect();
        list.fill(&mut tiles, &rows, 11);
        let scroll = tiles.num(bar, "_current_value");
        assert!(scroll > 0.);
        // Après la douzième, la cinquième est entière et la quatrième dépasse en haut.
        for row in [4, 3] {
            list.select(&mut tiles, &rows, row, true);
            assert_eq!(tiles.num(bar, "_current_value"), scroll);
        }
        // Après le transfert du dernier exemplaire, son successeur prend sa place.
        list.select(&mut tiles, &rows[..11], 3, true);
        assert_eq!(tiles.num(bar, "_current_value"), scroll);
        list.select(&mut tiles, &rows[..11], 0, false);
        assert_eq!(tiles.num(bar, "_current_value"), 0.);
    }

    #[test]
    fn pipboy_hits_follow_the_drawn_clip() {
        use crate::{game::tile::Library, render::ui::DrawList};
        let mut library = Library::default();
        library.add_file("map_menu.xml", br#"<menu name="Plan">
            <rect name="frame">
                <x>10</x><y>20</y><width>60</width><height>30</height>
                <locus>&true;</locus><clipwindow>&true;</clipwindow>
                <hotrect name="mm_buttony">
                    <target>&true;</target><clips>&true;</clips>
                    <x>50</x><y>-5</y><width>20</width><height>15</height>
                </hotrect>
            </rect>
        </menu>"#);
        let mut tiles = Tiles::new(library);
        let screens = PipboyScreens { stats: None, items: None, data: DataPage::build(&mut tiles) };
        let page = screens.data.as_ref().unwrap();
        let button = page.swap.unwrap();
        let view = View { tab: 2, sub: NOTES, row: 0 };
        let hits = |tiles: &Tiles| {
            let at = Placement { origin: [8., 4.], scale: 2., alpha: 1. };
            let hot = tiles.draw(page.root, &mut DrawList::default(), &Default::default(), at);
            screens.hits(tiles, view, &hot)
        };
        assert_eq!(hits(&tiles), [(Rect::new(128., 44., 20., 20.), Hit::Key('R'))]);
        tiles.set(button, "x", 60.);
        assert!(hits(&tiles).is_empty());
        // Un bouton sans image peut déborder du parent s'il ne demande aucun découpage.
        tiles.set(button, "clips", false);
        assert_eq!(hits(&tiles), [(Rect::new(148., 34., 40., 30.), Hit::Key('R'))]);
    }

    #[test]
    #[ignore = "nécessite le plugin et les menus de Fallout New Vegas"]
    fn installed_doctor_bag_updates_the_six_meters_in_place() {
        use crate::{formats::esm, game::{script::{Machine, Taken}, tile::Library}, vfs};
        let vfs = std::sync::Arc::new(vfs::VirtualFileSystem::mount(vfs::installed_data()).unwrap());
        let esm = esm::load(&vfs.data_path().join(crate::DEFAULT_ESM)).unwrap();
        let settings = crate::render::world::game_settings(&vfs);
        let mut tiles = Tiles::new(Library::load(vfs, &settings, esm.texts.clone()));
        let mut page = StatsPage::build(&mut tiles).unwrap();
        for name in ["stats_stimpak_button", "stats_drbag_button"] {
            let button = tiles.find(page.root, name).unwrap();
            let label = tiles.get(button, "_PCButtonText").text();
            assert!(!label.ends_with(')') || label.contains('('), "{label}");
        }
        let character = Character::new(&esm);
        let quests = HashMap::new();
        let mut machine = Machine::load(&esm);
        machine.sync_health(1, 100., 100.);
        let bag = esm.forms_by_name["nvdoctorbag"];
        machine.give(bag, 2);
        assert_eq!(machine.consume(bag), Some(Taken::IntactLimbs));
        let view = View { tab: 0, sub: 0, row: 0 };
        let limbs = ["head", "torso", "leftarm", "rightarm", "leftleg", "rightleg"];
        for code in 25..=30 {
            machine.set_actor_value(code, (code - 25) as f32 * 10.);
        }
        for remaining in [2, 1] {
            let carried = Carried { contents: &esm, player: machine.player(), quests: &quests, followed: None };
            page.update(&mut tiles, view, &esm, &character, Some(&carried), false);
            let button = tiles.find(page.root, "stats_drbag_button").unwrap();
            assert_eq!(tiles.get(button, "string").text(), format!("{} ({remaining})", esm.names[&bag]));
            for (i, name) in limbs.iter().enumerate() {
                let meter = tiles.find(page.root, &format!("stats_player_{name}_pct_meter")).unwrap();
                let expected = if remaining == 2 { i as f32 / 10. } else { 1. };
                assert_eq!(tiles.num(meter, "_value"), expected, "{name}");
            }
            if remaining == 2 {
                assert!(matches!(machine.consume(bag), Some(Taken::Done { .. })));
            }
        }
        assert_eq!(machine.player_vitals(), Some(100.));
    }

    /// Les sous-pages de la page « État », sur les menus du jeu.
    #[test]
    #[ignore = "nécessite le plugin et les menus de Fallout New Vegas"]
    fn installed_status_pages() {
        use crate::{formats::esm, game::{script::{Frame, Machine}, tile::Library}, vfs};
        let vfs = std::sync::Arc::new(vfs::VirtualFileSystem::mount(vfs::installed_data()).unwrap());
        let esm = esm::load(&vfs.data_path().join(crate::DEFAULT_ESM)).unwrap();
        let settings = crate::render::world::game_settings(&vfs);
        let mut tiles = Tiles::new(Library::load(vfs, &settings, esm.texts.clone()));
        let mut page = StatsPage::build(&mut tiles).unwrap();
        let character = Character::new(&esm);
        let quests = HashMap::new();
        let mut machine = Machine::load(&esm);
        machine.sync_health(1, 100., 100.);
        machine.set_actor_value(54, 450.);
        machine.set_actor_value(7, 6.);
        for (item, count) in [("radaway", 2), ("buffout", 1)] {
            machine.give(esm.forms_by_name[item], count);
        }
        machine.consume(esm.forms_by_name["buffout"]);
        machine.tick(Frame { delta: 0.1, ..Default::default() });
        let mut show = |row, machine: &Machine| {
            let carried = Carried { contents: &esm, player: machine.player(), quests: &quests, followed: None };
            let view = View { tab: 0, sub: 0, row };
            let modes = if machine.player().hardcore { 6 } else { 3 };
            assert_eq!(page.update(&mut tiles, view, &esm, &character, Some(&carried), false), modes);
            let root = page.root;
            let find = |name: &str| tiles.find(root, name).unwrap_or_else(|| panic!("{name}"));
            let bracket = find("stats_rad_effects_bracket");
            let losses: Vec<_> = tiles.children(bracket).iter()
                .map(|&tile| (tiles.get(tile, "string").text(), tiles.get(tile, "user1").text(), tiles.num(tile, "x"))).collect();
            let shown = |name: &str| tiles.get(find(name), "visible").truthy();
            let text = |name: &str| tiles.get(find(name), "string").text();
            (
                losses,
                shown("stats_radiation_container"),
                shown("stats_rad_effects_bracket"),
                [text("stats_player_rads"), text("stats_rad_resist_level"), text("stats_radaway_button")],
                page.status.as_ref().unwrap().rows(),
            )
        };
        let (losses, on, bracket, texts, _) = show(status::RADIATION, &machine);
        assert!(on && bracket);
        let named: Vec<_> = losses.iter().map(|(by, value, _)| (by.as_str(), value.as_str())).collect();
        assert_eq!(named, [("-2", "END"), ("-1", "AGL")]);
        assert!(losses[0].2 > 0. && losses[1].2 > losses[0].2, "{losses:?}");
        assert_eq!(texts, ["450", "10%", "RadAway (2)"]);

        let (.., effects) = show(2, &machine);
        assert!(effects.iter().any(|(name, text)| name == "Buffout" && text.contains("FOR +2")), "{effects:?}");
        assert!(effects.iter().any(|(name, text)| name.contains("par rad.") && text.contains("END -2")), "{effects:?}");
        machine.set_actor_value(54, 10.);
        let (losses, _, bracket, ..) = show(status::RADIATION, &machine);
        assert!(losses.is_empty() && !bracket);
        assert!(!show(status::CONDITION, &machine).1);

        machine.set_hardcore(true);
        machine.set_actor_value(73, 640.);
        machine.tick(Frame { delta: 0.1, ..Default::default() });
        show(2, &machine);
        show(3, &machine);
        let root = page.root;
        let find = |name: &str| tiles.find(root, name).unwrap_or_else(|| panic!("{name}"));
        let (list, meter) = (find("stats_effects_container"), find("stats_h20_meter"));
        assert!(tiles.num(list, "height") > 0. && !tiles.get(find("stats_no_effects"), "visible").truthy());
        let rows = &page.status.as_ref().unwrap().effects.as_ref().unwrap().items;
        assert!(rows.len() > 1 && tiles.num(rows[0], "y") == 0., "la première ligne est en haut");
        for &row in rows {
            let [name, effects] = ["stats_effect_name", "stats_effect_string"].map(|name| tiles.find(row, name).unwrap());
            assert!(tiles.num(name, "width") < tiles.num(effects, "x"));
        }
        assert_eq!(tiles.num(meter, "x") + tiles.num(meter, "width"), tiles.num(find("stats_status_container"), "width"));
        assert!(tiles.num(meter, "width") > tiles.num(meter, "_full_pos"), "le dernier trait est dans le cadre");
        assert!(tiles.get(find("stats_dehydration_container"), "visible").truthy());
        assert!(tiles.get(find("stats_slp_button"), "visible").truthy());
        assert_eq!(tiles.get(find("stats_player_h20"), "string").text(), "640");
        let bracket = find("stats_h20_effects_bracket");
        let losses: Vec<_> = tiles.children(bracket).iter().map(|&t| tiles.get(t, "string").text()).collect();
        assert!(tiles.get(bracket, "visible").truthy() && losses == ["-3", "-2", "-1"], "{losses:?}");
    }

    #[test]
    #[ignore = "nécessite le plugin et les menus de Fallout New Vegas"]
    fn installed_radio_menu() {
        use crate::{formats::esm, game::tile::Library, vfs};
        let data = std::env::var_os("FNV_DATA").map(std::path::PathBuf::from).unwrap_or_else(vfs::default_data_path);
        let vfs = std::sync::Arc::new(vfs::VirtualFileSystem::mount(data).unwrap());
        let esm = esm::load(&vfs.data_path().join(crate::DEFAULT_ESM)).unwrap();
        let settings = crate::render::world::game_settings(&vfs);
        let mut tiles = Tiles::new(Library::load(vfs, &settings, esm.texts.clone()));
        let mut page = DataPage::build(&mut tiles).unwrap();
        let player = PlayerState::default();
        let quests = HashMap::new();
        let carried = Carried { contents: &esm, player: &player, quests: &quests, followed: None };
        let world = esm.worldspace_by_editor_id("WastelandNV").unwrap().form_id;
        let received = |at| esm.stations.iter()
            .filter(|s| !s.disabled && s.reaches(world, 0, at))
            .map(|s| s.form).collect::<Vec<_>>();
        let goodsprings = received([-67584., 2048., 8384.]);
        let guardian = received([94586., 70337., 6575.]);
        assert!(!goodsprings.is_empty());
        assert!(guardian.contains(&esm.forms_by_name["nvcgradioref"]));
        assert!(!goodsprings.contains(&esm.forms_by_name["nvcgradioref"]));
        let view = View { tab: 2, sub: RADIO, row: 1 };
        for stations in [guardian.as_slice(), &goodsprings, &[]] {
            let data = DataView {
                stations, tuned: stations.first().copied(), caption: "Bulletin de test", ..Default::default()
            };
            assert_eq!(page.update(&mut tiles, view, &esm, Some(&carried), data), stations.len());
            let list = page.radio.as_ref().unwrap();
            assert!(tiles.get(list.container, "visible").truthy());
            assert_eq!(list.items.len(), stations.len());
            for (i, &item) in list.items.iter().enumerate() {
                assert_eq!(tiles.num(item, "_selected"), if i == 0 { 1.0 } else { 0.0 });
            }
            assert_eq!(tiles.get(page.text.unwrap(), "string").text(), "Bulletin de test");
            let tabs = page.tabs.as_ref().unwrap();
            let last = *tabs.buttons.last().unwrap();
            assert_eq!(tiles.num(last, "listindex"), RADIO as f32);
            assert!(tiles.num(last, "_x") + tiles.num(last, "width") <= tiles.num(tabs.rect, "width") + 1.);
        }
        let view = View { sub: QUESTS, ..view };
        page.update(&mut tiles, view, &esm, Some(&carried), DataView::default());
        assert!(!tiles.get(page.radio.unwrap().container, "visible").truthy());
    }

    #[test]
    fn notes_keep_the_players_order_and_do_not_reuse_a_missing_page() {
        let mut lib = crate::game::tile::Library::default();
        lib.add_file("map_menu.xml", br#"<menu name="Test">
            <rect name="MM_NotesList"/>
            <template name="MM_ListTemplate"><rect name="row"/></template>
            <rect name="MM_DataRect">
                <text name="MM_DataText"/><image name="MM_DataImage"/>
            </rect>
        </menu>"#);
        lib.add_image_size("plan.dds", [16., 16.]);
        let mut tiles = Tiles::new(lib);
        let mut page = DataPage::build(&mut tiles).unwrap();
        let mut esm = EsmContents::default();
        esm.names.insert(2, "Titre".into());
        esm.notes.insert(2, Note::Text("Contenu".into()));
        esm.notes.insert(1, Note::Image("plan.dds".into()));
        esm.notes.insert(3, Note::Image("absent.dds".into()));
        esm.notes.insert(5, Note::Text("\nPremier indice\nDeuxième indice".into()));
        let player = PlayerState { notes: vec![2, 1, 3, 4, 5], ..Default::default() };
        let carried = Carried { contents: &esm, player: &player, quests: &HashMap::new(), followed: None };
        assert_eq!(carried.notes()[4], "Premier indice");
        for (row, kind) in [(0, 1.), (1, 2.), (2, 0.), (3, 0.)] {
            let view = View { tab: 2, sub: NOTES, row };
            let count = page.update(&mut tiles, view, &esm, Some(&carried), DataView::default());
            assert_eq!(count, 5);
            assert_eq!(tiles.num(page.data.unwrap(), "_itemtype"), kind);
            assert_eq!(tiles.get(page.data.unwrap(), "visible").truthy(), kind != 0.);
            if row == 0 {
                assert_eq!(tiles.get(page.text.unwrap(), "string").text(), "Contenu");
            } else if row == 1 {
                assert_eq!(tiles.get(page.image.unwrap(), "filename").text(), "plan.dds");
            }
        }
    }

    #[test]
    #[ignore = "nécessite le plugin, les menus et les polices de Fallout New Vegas"]
    fn installed_long_note_scrolls_to_its_last_line() {
        use crate::{formats::esm, game::tile::Library, vfs};
        let data = std::env::var_os("FNV_DATA").map(std::path::PathBuf::from).unwrap_or_else(vfs::default_data_path);
        let vfs = std::sync::Arc::new(vfs::VirtualFileSystem::mount(&data).unwrap());
        let esm = esm::load_groups(&data.join(crate::DEFAULT_ESM), Some(&[b"NOTE"])).unwrap();
        let settings = crate::render::world::game_settings(&vfs);
        let mut tiles = Tiles::new(Library::load(vfs, &settings, esm.texts.clone()));
        let mut screens = PipboyScreens::build(&mut tiles).unwrap();
        let mut notes: Vec<_> = esm.notes.iter().filter_map(|(&id, note)| match note {
            Note::Text(body) => Some((body.len(), id)),
            _ => None,
        }).collect();
        notes.sort_unstable();
        let player = PlayerState { notes: vec![notes.last().unwrap().1, notes[0].1], ..Default::default() };
        let carried = Carried { contents: &esm, player: &player, quests: &HashMap::new(), followed: None };
        let show = |screens: &mut PipboyScreens, tiles: &mut Tiles, row| {
            let view = View { tab: 2, sub: NOTES, row };
            screens.data.as_mut().unwrap().update(tiles, view, &esm, Some(&carried), DataView::default());
        };
        show(&mut screens, &mut tiles, 0);
        let page = screens.data.as_ref().unwrap();
        let text = page.text.unwrap();
        let bar = page.scrollbar.unwrap();
        let line = tiles.num(bar, "_scrolldelta");
        let height = tiles.num(bar, "_height");
        assert!(height > line && tiles.num(text, "height") > height);
        screens.scroll_note(&mut tiles, 1., true);
        assert_eq!(tiles.num(text, "y"), line - height);
        screens.scroll_note(&mut tiles, 0.5, false);
        screens.scroll_note(&mut tiles, 0.5, false);
        assert_eq!(tiles.num(text, "y"), -height);
        screens.scroll_note(&mut tiles, 10000., false);
        show(&mut screens, &mut tiles, 0);
        assert_eq!(tiles.num(text, "y") + tiles.num(text, "height"), height);
        show(&mut screens, &mut tiles, 1);
        assert_eq!(tiles.num(text, "y"), 0.);
    }

    fn plugin() -> EsmContents {
        let mut esm = EsmContents::default();
        let mut item = |form: u32, name: &str, kind: ItemKind, value: i32, weight: f32| {
            esm.items.insert(form, Item { kind, value, weight });
            esm.names.insert(form, name.to_string());
        };
        item(0x0F, "Capsule", ItemKind::Misc, 1, 0.0);
        item(0x100, "Stimpak", ItemKind::Aid, 75, 0.0);
        item(0x101, "Pistolet 9 mm", ItemKind::Weapon, 200, 3.0);
        item(0x102, "Bière", ItemKind::Aid, 5, 1.0);
        item(0x103, "Clé du saloon", ItemKind::Misc, 0, 0.0);
        esm.forms_by_name.insert("caps001".into(), 0x0F);
        esm.quests.insert(
            0x200,
            Quest {
                editor_id: "VMS01".into(),
                name: "Encore un effort".into(),
                script: 0,
                start_enabled: true,
                repeats: false,
                priority: 50,
                delay: 5.0,
                stages: vec![
                    QuestStage {
                        index: 10,
                        entries: vec![QuestLogEntry { text: "Le doc m'a recousu.".into(), result: String::new(), completes: false, fails: false, conditions: Vec::new() }],
                    },
                    QuestStage { index: 20, entries: vec![] },
                ],
                objectives: vec![
                    QuestObjective { index: 10, text: "Parler au doc".into(), targets: vec![] },
                    QuestObjective { index: 20, text: "Sortir".into(), targets: vec![] },
                    QuestObjective { index: 30, text: "Pas encore montré".into(), targets: vec![] },
                ],
            },
        );
        // Une quête qui n'est qu'un porte-script : pas de titre, jamais affichée.
        esm.quests.insert(0x201, Quest { name: String::new(), ..esm.quests[&0x200].clone() });
        esm
    }

    fn state() -> (PlayerState, HashMap<u32, QuestState>) {
        let mut player = PlayerState::default();
        player.inventory.extend([(0x0F, 120), (0x100, 3), (0x101, 1), (0x102, 6), (0x103, 1), (0x999, 2)]);
        let mut quest = QuestState::default();
        quest.objectives_displayed.extend([10, 20]);
        quest.objectives_completed.insert(10);
        quest.stages_done.extend([10, 20]);
        let mut hidden = QuestState::default();
        hidden.objectives_displayed.insert(10);
        (player, HashMap::from([(0x200, quest), (0x201, hidden)]))
    }

    #[test]
    fn items_are_shelved_by_kind_and_sorted_by_name() {
        let esm = plugin();
        let (player, quests) = state();
        let carried = Carried { contents: &esm, player: &player, quests: &quests, followed: None };

        let aid: Vec<String> = carried.lines(ItemKind::Aid).into_iter().map(|l| l.name).collect();
        assert_eq!(aid, ["Bière", "Stimpak"]);
        assert_eq!(carried.lines(ItemKind::Weapon)[0].value, 200);
        assert!(carried.lines(ItemKind::Ammo).is_empty());
    }

    /// Les capsules se comptent à part, et ce que le plugin ne décrit pas tombe dans « Divers »
    /// au lieu de disparaître.
    #[test]
    fn caps_stand_apart_and_unknown_forms_are_kept() {
        let esm = plugin();
        let (player, quests) = state();
        let carried = Carried { contents: &esm, player: &player, quests: &quests, followed: None };

        assert_eq!(carried.caps(), 120);
        let misc: Vec<String> = carried.lines(ItemKind::Misc).into_iter().map(|l| l.name).collect();
        assert_eq!(misc, ["00000999", "Clé du saloon"], "pas de capsules dans la liste");
    }

    #[test]
    fn the_load_counts_every_unit() {
        let esm = plugin();
        let (player, quests) = state();
        let carried = Carried { contents: &esm, player: &player, quests: &quests, followed: None };
        assert_eq!(carried.total_weight(), 3.0 + 6.0, "un pistolet et six bières");
    }

    /// Une quête apparaît dès qu'un objectif est affiché, avec ses seuls objectifs affichés et le
    /// dernier paragraphe de journal écrit. Un porte-script sans titre n'apparaît jamais.
    #[test]
    fn the_journal_lists_known_quests_only() {
        let esm = plugin();
        let (player, quests) = state();
        let carried = Carried { contents: &esm, player: &player, quests: &quests, followed: None };

        let journal = carried.journal();
        assert_eq!(journal.len(), 1);
        let quest = &journal[0];
        assert_eq!(quest.name, "Encore un effort");
        assert_eq!(quest.objectives, [("Parler au doc".to_string(), true), ("Sortir".to_string(), false)]);
        assert_eq!(quest.log, "Le doc m'a recousu.", "l'étape 20 est muette : on remonte à la 10");
    }

    #[test]
    fn completed_quests_come_last() {
        let mut esm = plugin();
        let other = Quest { name: "Achevée".into(), priority: 99, ..esm.quests[&0x200].clone() };
        esm.quests.insert(0x202, other);
        let (player, mut quests) = state();
        let mut done = quests[&0x200].clone();
        done.completed = true;
        quests.insert(0x202, done);

        let carried = Carried { contents: &esm, player: &player, quests: &quests, followed: None };
        let names: Vec<String> = carried.journal().into_iter().map(|q| q.name).collect();
        assert_eq!(names, ["Encore un effort", "Achevée"], "malgré sa priorité plus haute");
    }

    #[test]
    fn weights_are_written_like_the_game() {
        assert_eq!(weight(3.0), "3");
        assert_eq!(weight(0.5), "0,5");
        assert_eq!(weight(12.25), "12,2");
    }

    #[test]
    fn long_names_are_cut() {
        let long = "a".repeat(60);
        assert_eq!(shorten(&long).chars().count(), NAME_MAX_CHARS);
        assert_eq!(shorten("Stimpak"), "Stimpak");
    }

    /// Chaque onglet a ses rubriques : les cinq pages de « Stats », les cinq étagères du sac,
    /// et les rubriques de « Données » que le moteur sait remplir.
    #[test]
    fn every_tab_has_its_sections() {
        assert_eq!(sub_tab_count(0), 5);
        assert_eq!(sub_tab_count(1), ITEM_KINDS.len());
        assert_eq!(sub_tab_count(2), 5);
        assert!(View { tab: 2, sub: 4, row: 0 }.radio());
        assert!(!View { tab: 1, sub: 4, row: 0 }.radio());
    }

    #[test]
    fn narrow_screens_leave_room_for_the_last_pipboy_shortcut() {
        for width in [1200., 1280.] {
            let at = placement(width, 960.);
            let [x, y] = at.origin;
            assert!(x >= 0. && y >= 0.);
            // La dernière parenthèse de « (Triangle) » finit à 1028 dans le menu.
            assert!(x + 1028. * at.scale <= width);
            assert!((x + 512. * at.scale - width / 2.).abs() < 0.001);
            assert!((y + 384. * at.scale - 480.).abs() < 0.001);
        }
    }

    /// L'écran de 1024 × 768 du Pip-Boy est mis à la hauteur du nôtre et centré.
    #[test]
    fn the_pipboy_screen_is_scaled_and_centred() {
        let placement = placement(1706.0, 960.0);
        assert_eq!(placement.scale, 1.25);
        assert_eq!(placement.origin, [(1706.0 - 1280.0) / 2.0, 0.0]);
    }
}
