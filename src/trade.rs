//! Le troc côté application : l'ouvrir sur le coffre du marchand, et conclure l'affaire.

use winit::keyboard::KeyCode;

use crate::App;
use crate::game::barter::{Barter, Rates, Wish};

/// Le rang du Troc parmi les compétences.
const BARTER: usize = 0;

impl App {
    /// `ShowBarterMenu` : le marchand ouvre son coffre. `favour` est la remise de la réplique.
    pub(crate) fn open_barter(&mut self, merchant: u32, favour: f32) {
        if self.menu.barter.is_some() || self.menu.exchange.is_some() || !self.menu.has_barter() {
            return;
        }
        let contents = self.scene.contents.clone();
        let base = self.scene.machine.base_of(merchant);
        let Some(actor) = contents.resolved_actor(base) else { return };
        let name = contents.names.get(&base).cloned().unwrap_or(actor.name);
        // Les 23 marchands posés sans coffre vendent ce qu'ils ont sur eux.
        let chest = contents.trade.chests.get(&merchant).copied().unwrap_or(merchant);
        if contents.stores.placed.get(&chest).is_some_and(|base| contents.trade.restocking.contains(base)) {
            self.scene.machine.restock(chest);
        }
        let setting = |name: &str, usual: f32| contents.settings.get(&name.to_ascii_lowercase()).copied().unwrap_or(usual);
        let rates = Rates::new(setting, f32::from(self.current.skills[BARTER]), favour);
        let mut barter = Barter::new(merchant, chest, actor.stock, name, actor.services, rates);
        self.refresh_barter(&mut barter);
        self.menu.barter = Some(barter);
        self.menu.clear_talk_hits();
        self.pressed.clear();
        self.trigger(false);
        self.set_mouse_capture(false);
    }

    pub(crate) fn money(&self) -> u32 {
        self.scene.contents.forms_by_name.get("caps001").copied().unwrap_or(0xF)
    }

    fn refresh_barter(&mut self, barter: &mut Barter) {
        let money = self.money();
        let content = self.scene.machine.content(barter.chest, &barter.stock).clone();
        let player = self.scene.machine.player();
        let bag = player.inventory.iter().map(|(&item, &count)| (item, count)).collect();
        let machine = &self.scene.machine;
        let chest = barter.chest;
        let state = |side: usize, item: u32| match side {
            0 => machine.spare_state(item),
            _ => machine.state_held(chest, item),
        };
        barter.refresh(&self.scene.contents, &bag, &content, &player.worn, money, &state);
        barter.weigh(|item| self.scene.contents.items.get(&item).map_or(0.0, |i| player.weight_of(i)));
    }

    /// Une touche pendant un troc. Rend `true` si un marchand tient boutique.
    pub(crate) fn barter_key(&mut self, code: KeyCode) -> bool {
        let contents = self.scene.contents.clone();
        let Some(barter) = self.menu.barter.as_mut() else { return false };
        let mut wish = Wish::Nothing;
        match code {
            KeyCode::ArrowUp | KeyCode::KeyW => barter.step(-1),
            KeyCode::ArrowDown | KeyCode::KeyS => barter.step(1),
            KeyCode::PageUp => (0..9).for_each(|_| barter.step(-1)),
            KeyCode::PageDown => (0..9).for_each(|_| barter.step(1)),
            KeyCode::ArrowLeft => barter.turn(-1),
            KeyCode::ArrowRight => barter.turn(1),
            KeyCode::Enter | KeyCode::NumpadEnter | KeyCode::Space => wish = barter.confirm(),
            // Les raccourcis qu'affiche l'écran du jeu : A pour accepter, X pour quitter.
            KeyCode::KeyA | KeyCode::KeyQ => wish = barter.accept(&contents),
            KeyCode::KeyX | KeyCode::KeyE | KeyCode::Escape | KeyCode::Tab | KeyCode::Backspace => wish = barter.back(&contents),
            KeyCode::F2 => self.screenshot(),
            _ => {}
        }
        self.settle_wish(wish);
        true
    }

    pub(crate) fn barter_click(&mut self) -> bool {
        let hit = self.menu.talk_at(self.cursor);
        let contents = self.scene.contents.clone();
        let Some(barter) = self.menu.barter.as_mut() else { return false };
        let wish = hit.map_or(Wish::Nothing, |hit| barter.click(hit, &contents));
        self.settle_wish(wish);
        true
    }

    fn settle_wish(&mut self, wish: Wish) {
        self.menu.clear_talk_hits();
        let Some(mut barter) = self.menu.barter.take() else { return };
        match wish {
            Wish::Nothing => {}
            Wish::Moved(item) => self.item_sound(item),
            Wish::Accept => {
                let money = self.money();
                let due = barter.balance();
                self.scene.machine.trade(barter.chest, &barter.deal, money, due);
                println!("[Troc] {:08X} : {} sorte(s) d'objets, {due} capsule(s).", barter.merchant, barter.deal.len());
                self.scene.machine.tally(crate::game::script::stat::BARTERED, (due as f32).abs());
                barter.deal.clear();
                self.audio.play_interface("uimenuok");
            }
            Wish::Close => {
                // « Faites-moi signe si vous avez besoin d'autre chose. »
                let farewell = self.scene.contents.forms_by_name.get("barterexit").copied();
                if let (Some(topic), Some(dialogue)) = (farewell, self.dialogue.as_mut()) {
                    dialogue.say(barter.merchant, topic, self.scene.machine.player_form());
                }
                self.after_talk(true);
                return;
            }
        }
        if wish != Wish::Nothing {
            self.refresh_barter(&mut barter);
        }
        self.menu.barter = Some(barter);
    }
}
