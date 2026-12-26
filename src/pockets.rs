//! Les poches des autres : l'écran d'échange s'ouvre sur ce qu'ils portent sans le montrer, et chaque
//! objet déplacé est un tirage. Voir `game::script::exec::pockets` pour les chances.

use crate::App;
use crate::formats::esm::ItemKind;
use crate::game::container::Exchange;
use crate::game::script::Pocket;

/// Le temps qu'il reste au joueur pour s'éloigner d'une grenade glissée dans une poche.
const FUSE: f32 = 3.0;

/// Ce que le joueur a glissé dégoupillé dans une poche.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Planted {
    who: u32,
    weapon: u32,
    left: f32,
}

impl App {
    /// E sur quelqu'un qui ne nous voit pas : on lui fait les poches.
    pub(crate) fn pick_pocket(&mut self, form: u32) -> bool {
        if !self.residents().iter().any(|&(who, _)| who == form) {
            return false;
        }
        let machine = &self.scene.machine;
        let name = machine.known_as(form).unwrap_or_default().to_string();
        match machine.pocket_of(form) {
            Pocket::Closed => return false,
            Pocket::Wary => {
                let text = self.text("sNoPickPocketAgain", "vous a déjà attrapé.");
                self.tell(format!("{name} {}", text.trim()));
                return true;
            }
            Pocket::Open => {}
        }
        let base = machine.base_of(form);
        let stock = self.scene.contents.resolved_actor(base).map(|actor| actor.stock).unwrap_or_default();
        // Ce qu'il porte et ce qu'il tient ne se prend pas sans qu'il le sente.
        let mut kept = machine.worn_by(form);
        kept.push(self.weapon_in_hand(form));
        let mut exchange = Exchange::new(form, name, stock, None);
        exchange.pocket = true;
        exchange.kept = kept;
        self.show_exchange(exchange);
        true
    }

    /// Un objet passe d'une poche à l'autre. `false` : pris la main dans le sac.
    pub(crate) fn sneak_across(&mut self, exchange: &mut Exchange, item: u32, count: i32, put: bool) -> bool {
        let who = exchange.form;
        let explosive = put && self.explosive(item).is_some();
        if put && !explosive {
            self.audio.play_interface("uimenucancel");
            let text = self.text("sInvalidPickpocket", "Impossible de placer des objets dans un conteneur tout en jouant au pickpocket.");
            self.tell(text);
            return true;
        }
        let count = if put { 1 } else { count };
        let value = self.scene.contents.items.get(&item).map_or(0, |i| i.value) as f32 * count as f32;
        if !self.scene.machine.try_pocket(who, value) {
            let text = self.text("sPickpocketFail", "Vous avez été surpris en train de faire les poches.");
            self.tell(text);
            return false;
        }
        if put {
            self.scene.machine.give(item, -1);
            self.planted.push(Planted { who, weapon: item, left: FUSE });
        } else {
            self.scene.machine.take_from(who, item, count);
            self.scene.machine.pocketed(who);
        }
        self.item_sound(item);
        true
    }

    /// L'explosion que porte cette arme, si c'en est une qu'on dégoupille.
    fn explosive(&self, item: u32) -> Option<u32> {
        let data = &self.scene.contents;
        data.items.get(&item).filter(|i| i.kind == ItemKind::Weapon)?;
        let charge = data.charges.get(&data.weapons.get(&item)?.projectile)?;
        (charge.lobbed && charge.explosion != 0).then_some(charge.explosion)
    }

    /// Les grenades glissées dans les poches.
    pub(crate) fn tick_planted(&mut self, dt: f32) {
        if self.planted.is_empty() {
            return;
        }
        let residents = self.residents();
        let player = self.scene.machine.player_form();
        for mut planted in std::mem::take(&mut self.planted) {
            planted.left -= dt;
            if planted.left > 0.0 {
                self.planted.push(planted);
                continue;
            }
            // Parti d'ici, il emporte son sort avec lui.
            let Some(&(_, at)) = residents.iter().find(|&&(who, _)| who == planted.who) else { continue };
            if let Some(explosion) = self.explosive(planted.weapon) {
                self.detonate(explosion, [at[0], at[1], at[2] + 60.0], player, planted.weapon, planted.who);
            }
        }
    }
}
