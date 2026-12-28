//! Raccourcis en mémoire pour la partie en cours. Les sept cases de la roue
//! désignent des FormID. Un changement de tri ne doit jamais changer leur cible.

use crate::formats::esm::{ITEM_KINDS, ItemKind};
use crate::game::pipboy::{Carried, View};
use crate::game::tile::{TileId, Tiles};
use crate::{App, KeyCode, Screen};

// Une touche et son numéro dans le XML. La deuxième case est réservée aux munitions.
const KEYS: [(KeyCode, usize); 7] = [
    (KeyCode::Digit1, 0),
    (KeyCode::Digit3, 2),
    (KeyCode::Digit4, 3),
    (KeyCode::Digit5, 4),
    (KeyCode::Digit6, 5),
    (KeyCode::Digit7, 6),
    (KeyCode::Digit8, 7),
];

pub(crate) fn slot(code: KeyCode) -> Option<usize> {
    KEYS.iter().position(|&(key, _)| key == code)
}

/// Seules les associations appartiennent à la partie. Le geste en cours et la
/// ligne affichée sont propres au menu et ne doivent pas être restaurés.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub(crate) struct Hotkeys {
    pub(crate) forms: [Option<u32>; 7],
}

impl Hotkeys {
    /// Même objet à la même place pour l'enlever. Ailleurs pour le déplacer.
    fn assign(&mut self, i: usize, form: u32) {
        let remove = self.forms[i] == Some(form);
        for old in &mut self.forms {
            if *old == Some(form) {
                *old = None;
            }
        }
        if !remove {
            self.forms[i] = Some(form);
        }
    }
}

#[derive(Default)]
pub(crate) struct Wheel {
    pub(crate) keys: Hotkeys,
    pub(crate) seen: Option<(View, u32)>,
    pub(crate) open: bool,
    pub(crate) focus: Option<usize>,
}

impl Wheel {
    pub(crate) fn visible_form(&self, view: View) -> u32 {
        self.seen.filter(|(v, _)| *v == view).map_or(0, |(_, id)| id)
    }

    pub(crate) fn display(&self, tiles: &mut Tiles, root: TileId, bag: &Carried<'_>) {
        let Some(wheel) = tiles.find(root, "im_hotkeywheel") else { return };
        tiles.set(wheel, "visible", self.open && self.seen.is_some());
        let Some((_, form)) = self.seen.filter(|_| self.open) else { return };
        // L'icône ordinaire est rétablie par ItemsPage à chaque mise à jour.
        if let Some(pic) = tiles.find(root, "im_itemicon") {
            tiles.set(pic, "visible", false);
        }
        // Sur le menu fourni, les cadres de gauche et les intitulés longs
        // recouvriraient encore plusieurs lignes cliquables du sac.
        if (tiles.num(wheel, "x") - 380.).abs() < 0.01
            && (tiles.num(wheel, "width") - 290.).abs() < 0.01
            && (tiles.num(wheel, "height") - 250.).abs() < 0.01
        {
            tiles.set(wheel, "x", 420.);
            if let Some(t) = tiles.find(wheel, "im_hotkeytext") {
                tiles.set(t, "wrapwidth", 300.);
            }
        }
        let icon = |id| bag.contents.icons.get(&id).map_or("", String::as_str);
        let text = bag.contents.names.get(&form).map_or("", String::as_str);
        tiles.set(wheel, "_selectedtext", text);
        if let Some(pic) = tiles.find(wheel, "im_hotkeyicon") {
            let file = icon(form);
            tiles.set(pic, "visible", !file.is_empty());
            if !file.is_empty() {
                tiles.set(pic, "filename", file);
            }
        }
        self.fill(tiles, wheel, bag, false);
    }

    fn fill(&self, tiles: &mut Tiles, wheel: TileId, bag: &Carried<'_>, hud: bool) {
        // Le choix des munitions ne fait pas partie de cette roue.
        if let Some(pic) = tiles.find(wheel, "im_ammoswap") {
            tiles.set(pic, "visible", false);
        }
        tiles.set(wheel, "_selectedhotkey", self.focus.and_then(|i| KEYS.get(i)).map_or(-1., |&(_, n)| n as f32));
        for (&(_, i), &form) in KEYS.iter().zip(&self.keys.forms) {
            let id = form.unwrap_or(0);
            let Some(rect) = tiles.find(wheel, &format!("hk_item_{i}")) else { continue };
            let owned = id != 0 && bag.player.inventory.get(&id).is_some_and(|&n| n > 0);
            let image = bag.contents.icons.get(&id).filter(|s| owned && !s.is_empty());
            if hud {
                let show = image.is_some_and(|f| tiles.library.image_size(f).is_some());
                tiles.set(rect, "visible", show);
            }
            tiles.set(rect, "_hotkeyassigned", image.is_some());
            if let Some(file) = image {
                tiles.set(rect, "_hotkeyicon", file.as_str());
            }
        }
    }

    // Le HUD laisse Hokeys masqué. Dessiner sa roue séparément permet de
    // la réduire sans changer l'échelle des jauges ni couvrir le réticule.
    pub(crate) fn preview(
        &self,
        tiles: &mut Tiles,
        root: TileId,
        bag: &Carried<'_>,
    ) -> Option<(TileId, crate::game::tile::Placement)> {
        let id = self.keys.forms.get(self.focus?).copied().flatten()?;
        if id == 0 || !bag.player.inventory.get(&id).is_some_and(|&n| n > 0) {
            return None;
        }
        let icon = bag.contents.icons.get(&id)?;
        tiles.library.image_size(icon)?;
        let anchor = tiles.find(root, "Hokeys")?;
        if tiles.children(anchor).is_empty() {
            let wheel = tiles.instantiate(anchor, "template_hotkey_selector")?;
            tiles.set(wheel, "visible", true);
            tiles.set(wheel, "systemcolor", crate::game::tile::draw::HUD_MAIN);
            if let Some(pic) = tiles.find(wheel, "hotkey_icon") {
                for (key, value) in [("x", 85.), ("y", 75.), ("width", 150.), ("height", 150.)] {
                    tiles.set(pic, key, value);
                }
            }
        }
        let wheel = tiles.find(anchor, "hotkey_selector")?;
        let screen = tiles.screen();
        let right = screen.width - 2. * screen.crop[0] - 22.;
        let scale = ((right - screen.width * 0.5 - 36.) / 320.).min(0.75);
        if scale < 0.5 {
            return None;
        }
        let origin = [right - 320. * scale, (screen.height - 300. * scale) * 0.5];
        tiles.set(wheel, "_iconfilename", icon.as_str());
        tiles.set(wheel, "_iconvisible", true);
        self.fill(tiles, wheel, bag, true);
        Some((wheel, crate::game::tile::Placement { origin, scale, alpha: 1. }))
    }
}

impl App {
    // Une seule touche à la fois peut désigner la case éclairée. L'ordre des
    // touches tenues dans le HashSet n'est jamais un ordre d'appui.
    pub(crate) fn prepare_wheel(&mut self) {
        if self.menu.screen == Screen::Playing {
            self.menu.quick.open = false;
            self.menu.quick.focus = self.pad.pointed_hotkey().and_then(slot).filter(|_| {
                !self.pad.binding_hotkey()
                    && !self.console.open
                    && self.playback.is_none()
                    && self.loading.is_none()
                    && self.can_use_quick_item()
            });
            return;
        }
        let eligible = self.menu.screen == Screen::Pipboy
            && self.menu.pipboy_view().tab == 1
            && self.menu.mending.is_none()
            && self.menu.dropping.is_none()
            && self.menu.ask.is_none()
            && !self.console.open
            && !self.saves.browsing()
            && self.in_control()
            && self.world_loaded;
        let mut keys = self.pressed.iter().copied().filter_map(slot);
        let first = keys.next();
        let pad = self.pad.binding_hotkey();
        self.menu.quick.open = eligible && (pad || first.is_some());
        self.menu.quick.focus = if !self.menu.quick.open {
            None
        } else if pad {
            self.pad.pointed_hotkey().and_then(slot)
        } else {
            first.filter(|_| keys.next().is_none())
        };
    }

    pub(crate) fn quick_key(&mut self, key: KeyCode) -> bool {
        self.guard_pad_hotkey();
        if !self.world_loaded || !self.in_control() || self.console.open || self.saves.browsing() {
            return false;
        }
        if key == KeyCode::Digit2 {
            return self.can_use_quick_item() && self.change_ammo();
        }
        let Some(i) = slot(key) else { return false };
        let bag = Carried {
            contents: &self.scene.contents,
            player: self.scene.machine.player(),
            quests: self.scene.machine.quests(),
            followed: None,
        };
        if self.menu.screen == Screen::Pipboy {
            if self.menu.mending.is_some() || self.menu.dropping.is_some() || self.menu.ask.is_some() {
                return false;
            }
            let Some((view, form)) = self.menu.quick.seen else { return false };
            if view != self.menu.pipboy_view() || view.tab != 1 {
                return false;
            }
            let Some(&kind) = ITEM_KINDS.get(view.sub) else { return false };
            // L'objet affiché doit être encore à ce rang, même après la fin d'une pile.
            if !matches!(kind, ItemKind::Weapon | ItemKind::Aid)
                || form == 0
                || bag.lines(kind).get(view.row).is_none_or(|line| line.form != form)
            {
                return false;
            }
            self.menu.quick.keys.assign(i, form);
            self.audio.play_interface("uimenuok");
            return true;
        }
        if !self.can_use_quick_item() {
            return false;
        }
        let Some(form) = self.menu.quick.keys.forms[i] else { return false };
        if form == 0 || !bag.player.inventory.get(&form).is_some_and(|&n| n > 0) {
            return false;
        }
        match bag.contents.items.get(&form).map(|item| item.kind) {
            Some(ItemKind::Aid) => self.take(form),
            Some(ItemKind::Weapon)
                if !self.striking()
                    && !self.reloading()
                    && !self.player.swimming
                    && !self.mouse_fire
                    && !self.pad.firing() =>
            {
                let Some(line) = bag.lines(ItemKind::Weapon).into_iter().find(|line| line.form == form) else {
                    return false;
                };
                self.use_line(ItemKind::Weapon, line)
            }
            _ => false,
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{
        formats::esm::{EsmContents, Item, Weapon, magic::Magic},
        game::script::Machine,
    };
    use KeyCode::*;
    use std::sync::Arc;

    pub(crate) fn items() -> App {
        let mut a = App::new(crate::Options::default());
        let mut db = EsmContents::default();
        let mut magic = Magic::default();
        for f in 3000..3009u32 {
            db.names.insert(f, format!("Test {f}"));
            db.icons.insert(f, format!("icones/{f}.dds"));
            db.items.insert(f, Item { kind: ItemKind::Aid, weight: 1., value: 10 });
            magic.consumables.insert(f, Default::default());
        }
        db.names.insert(4000, "Exemple".into());
        db.weapons.insert(4000, Weapon { anim_type: 1, ..Default::default() });
        db.items.insert(4000, Item { kind: ItemKind::Weapon, weight: 1., value: 3 });
        db.magic = Arc::new(magic);
        a.world_loaded = true;
        a.scene.machine = Machine::load(&db);
        a.scene.contents = Arc::new(db);
        for f in 3000..3009 {
            a.scene.machine.give(f, 1);
        }
        a.scene.machine.give(4000, 1);
        a.menu.go_to(Screen::Pipboy);
        a.menu.next_pipboy_tab(1);
        a.menu.open_sub_tab(2);
        a
    }

    #[test]
    fn more_than_one_held_number_does_not_choose_at_random() {
        let mut a = items();
        for (one, two) in [(Digit3, Digit8), (Digit8, Digit3), (Digit1, Digit4)] {
            a.pressed.clear();
            a.prepare_wheel();
            assert!(!a.menu.quick.open);
            a.pressed.insert(one);
            a.prepare_wheel();
            assert_eq!(a.menu.quick.focus, slot(one));
            a.pressed.insert(two);
            a.prepare_wheel();
            assert_eq!(a.menu.quick.focus, None);
            assert!(a.menu.quick.open);
            a.pressed.remove(&one);
            a.prepare_wheel();
            assert_eq!(a.menu.quick.focus, slot(two));
            a.menu.ask = Some((10, Default::default()));
            a.prepare_wheel();
            assert_eq!(a.menu.quick.focus, None);
            assert!(!a.menu.quick.open);
            a.menu.ask = None;
        }
    }

    #[test]
    fn only_the_seven_form_ids_belong_to_a_game() {
        let mut keys = Hotkeys::default();
        for (i, key) in [Digit1, Digit3, Digit4, Digit5, Digit6, Digit7, Digit8].into_iter().enumerate() {
            assert_eq!(slot(key), Some(i));
            assert_eq!(KEYS[i].1, [0, 2, 3, 4, 5, 6, 7][i]);
            keys.assign(i, 101 + i as u32);
        }
        keys.assign(3, 104);
        let encoded = serde_json::to_string(&keys).unwrap();
        assert_eq!(encoded, "[101,102,103,null,105,106,107]");
        assert_eq!(serde_json::from_str::<Hotkeys>(&encoded).unwrap(), keys);
        assert!(serde_json::from_str::<Hotkeys>("[101,102,103,null,105,106,107,108]").is_err());
    }

    #[test]
    fn only_the_seven_item_slots_toggle_and_move_an_assignment() {
        let mut a = items();
        let view = a.menu.pipboy_view();
        assert_eq!((view.tab, view.sub, view.row), (1, 2, 0));
        assert!(!a.quick_key(Digit1));
        a.menu.quick.seen = Some((view, 3000));
        for key in [Digit0, Digit2, Digit9, Numpad1, Numpad2, ArrowRight, Enter] {
            assert!(!a.quick_key(key));
        }
        for (i, key) in [Digit1, Digit3, Digit4, Digit5, Digit6, Digit7, Digit8].into_iter().enumerate() {
            assert!(a.quick_key(key));
            assert_eq!(a.menu.quick.keys.forms[i], Some(3000));
            assert_eq!(a.menu.quick.keys.forms.iter().flatten().count(), 1);
        }
        assert!(a.quick_key(Digit8));
        assert_eq!(a.menu.quick.keys, Hotkeys::default());
        assert_eq!(a.scene.machine.player().inventory.get(&3000), Some(&1));
    }

    #[test]
    fn a_missing_item_never_uses_its_neighbour() {
        let mut a = items();
        let view = a.menu.pipboy_view();
        a.menu.quick.seen = Some((view, 3000));
        assert!(a.quick_key(Digit1));
        assert!(a.take(3000));
        assert!(!a.quick_key(Digit3));
        a.menu.go_to(Screen::Playing);
        assert!(!a.quick_key(Digit1));
        assert!(!a.quick_key(Digit3));
        assert_eq!(a.scene.machine.player().inventory.get(&3001), Some(&1));
        a.scene.machine.give(3000, 2);
        assert!(a.quick_key(Digit1));
        assert_eq!(a.scene.machine.player().inventory.get(&3000), Some(&1));
        a.menu.go_to(Screen::Pause);
        assert!(!a.quick_key(Digit1));
        a.menu.go_to(Screen::Playing);
        a.controls_allowed = false;
        assert!(!a.quick_key(Digit1));
        a.controls_allowed = true;
        assert!(a.quick_key(Digit1));
        assert!(!a.quick_key(Digit1));
        assert_eq!(a.scene.machine.player().inventory.get(&3001), Some(&1));
    }

    #[test]
    fn selecting_a_weapon_is_not_equipping_it() {
        let mut a = items();
        a.menu.open_sub_tab(0);
        let view = a.menu.pipboy_view();
        a.menu.quick.seen = Some((view, 4000));
        a.menu.ask = Some((8, Default::default()));
        assert!(!a.quick_key(Digit4));
        a.menu.ask = None;
        assert!(a.quick_key(Digit4));
        assert_ne!(a.scene.machine.player().weapon, 4000);
        a.menu.go_to(Screen::Playing);
        a.mouse_fire = true;
        assert!(!a.quick_key(Digit4));
        a.mouse_fire = false;
        assert!(a.quick_key(Digit4));
        assert_eq!(a.scene.machine.player().weapon, 4000);
    }
}
