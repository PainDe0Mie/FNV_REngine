//! Ce que les autres portent, quand un script ou un pilleur y a touché.
//!
//! Le plugin habille chacun de son inventaire (`EsmContents::worn`). Une partie ne retient que l'écart :
//! ce qu'on lui a fait enfiler, donné ou retiré. 137 appels changent la tenue ou l'arme d'un habitant :
//! Arcade passe l'armure Tesla, Boone reprend son fusil, les colons de Goodsprings leur cuir.

use std::collections::HashMap;

use super::{Effect, Machine};
use crate::formats::esm;

/// L'écart de quelqu'un avec ce que le plugin lui met.
#[derive(Debug, Default, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Change {
    /// Ce qu'il a dû enfiler ou prendre en main, le plus récent d'abord.
    pub on: Vec<u32>,
    /// Les armes reçues, qu'il est libre de choisir.
    pub given: Vec<u32>,
    pub off: Vec<u32>,
    /// `RemoveAllItems` : il ne lui reste rien de ce que le plugin lui donnait.
    pub bare: bool,
}

pub(super) type Wardrobe = HashMap<u32, Change>;

impl Change {
    fn put(&mut self, item: u32) {
        self.off.retain(|&other| other != item);
        self.on.retain(|&other| other != item);
        self.on.insert(0, item);
    }

    fn drop(&mut self, item: u32) {
        self.on.retain(|&other| other != item);
        self.given.retain(|&other| other != item);
        if !self.off.contains(&item) {
            self.off.push(item);
        }
    }
}

impl Machine {
    /// L'écart de `who`, s'il y en a un.
    pub fn change_of(&self, who: u32) -> Option<&Change> {
        self.wardrobe.get(&who)
    }

    /// Tous ceux dont la tenue, l'arme ou l'écran n'est plus celui du plugin.
    pub fn restyled(&self) -> impl Iterator<Item = u32> + '_ {
        self.wardrobe.keys().copied().chain(self.screened())
    }

    /// Ce que porte quelqu'un d'autre que le joueur.
    pub fn worn_by(&self, who: u32) -> Vec<u32> {
        let closet = self.facts_of(who).map_or(&[][..], |facts| &facts.closet);
        let slots = |item: &u32| self.armor_specs.get(item).map_or(0, |spec| spec.0);
        let Some(change) = self.wardrobe.get(&who) else { return esm::layer(closet.iter().copied(), slots) };
        // Ce qu'on lui a mis chasse ce qui se trouvait au même endroit, comme pour le joueur.
        let (mut worn, mut covered) = (Vec::new(), 0);
        for item in &change.on {
            let here = slots(item);
            if here != 0 && here & covered == 0 {
                covered |= here;
                worn.push(*item);
            }
        }
        let left = closet.iter().copied().filter(|item| {
            !change.bare && !change.off.contains(item) && slots(item) & covered == 0
        });
        worn.extend(esm::layer(left, slots));
        worn
    }

    /// Le seuil de dégâts de ce qu'il porte.
    pub(super) fn threshold_of(&self, who: u32) -> f32 {
        match self.wardrobe.contains_key(&who) {
            true => self.worn_by(who).iter().filter_map(|item| self.armor_specs.get(item)).map(|spec| spec.1).sum(),
            false => self.facts_of(who).map_or(0.0, |facts| facts.threshold),
        }
    }

    /// `Ref.EquipItem`. Il faut qu'il l'ait : le vestiaire des paladins demande à chacun d'enfiler deux
    /// armures assistées, dont il ne possède jamais qu'une.
    pub(super) fn equip_other(&mut self, who: u32, item: u32) {
        let arms = self.armor_specs.contains_key(&item) || self.weapon_specs.contains_key(&item);
        if arms && self.owns(who, item) {
            self.restyle(who, |change| change.put(item));
        }
    }

    /// `Ref.UnequipItem` : il le garde, mais ne le porte plus.
    pub(super) fn unequip_other(&mut self, who: u32, item: u32) {
        if self.armor_specs.contains_key(&item) || self.weapon_specs.contains_key(&item) {
            self.restyle(who, |change| change.drop(item));
        }
    }

    /// Porte-t-il ou tient-il ceci ?
    pub(super) fn has_equipped(&self, who: u32, item: u32) -> bool {
        self.worn_by(who).contains(&item)
            || self.weapon_specs.contains_key(&item)
                && self.wardrobe.get(&who).and_then(|c| c.on.iter().find(|i| self.weapon_specs.contains_key(i))) == Some(&item)
    }

    /// Un objet entre dans son sac, ou le dernier vient d'en sortir.
    pub(super) fn bag_changed(&mut self, who: u32, item: u32, gained: bool) {
        if self.facts_of(who).is_none() {
            return;
        }
        let (armor, weapon) = (self.armor_specs.contains_key(&item), self.weapon_specs.contains_key(&item));
        match gained {
            true if weapon => self.restyle(who, |change| {
                change.off.retain(|&other| other != item);
                if !change.given.contains(&item) {
                    change.given.push(item);
                }
            }),
            false if weapon || armor && self.worn_by(who).contains(&item) => self.restyle(who, |change| change.drop(item)),
            _ => {}
        }
    }

    /// Il ne lui reste rien.
    pub(super) fn strip(&mut self, who: u32) {
        if self.facts_of(who).is_some() {
            self.restyle(who, |change| *change = Change { bare: true, ..Default::default() });
        }
    }

    /// Le plugin l'habille de nouveau.
    pub(super) fn forget_style(&mut self, who: u32) {
        if self.wardrobe.remove(&who).is_some() {
            self.effects.push(Effect::Restyled(who));
        }
    }

    fn restyle(&mut self, who: u32, edit: impl FnOnce(&mut Change)) {
        if who == 0 || who == self.player_form {
            return;
        }
        let change = self.wardrobe.entry(who).or_default();
        let before = change.clone();
        edit(change);
        if *change != before && !self.effects.contains(&Effect::Restyled(who)) {
            self.effects.push(Effect::Restyled(who));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::func::Func;
    use super::super::{Machine, Value};
    use super::*;
    use crate::formats::esm::{Actor, Armor, EsmContents, Weapon};

    const WHO: u32 = 0x100;
    const COAT: u32 = 1;
    const HAT: u32 = 2;
    const TESLA: u32 = 3;
    const RIFLE: u32 = 9;

    fn machine() -> Machine {
        let mut esm = EsmContents::default();
        for (form, slots, threshold) in [(COAT, 0b0100, 6.0), (HAT, 0b0001, 1.0), (TESLA, 0b1100, 20.0)] {
            esm.armors.insert(form, Armor { slots, threshold, male_model: "a.nif".into(), ..Default::default() });
        }
        esm.weapons.insert(RIFLE, Weapon::default());
        esm.actors.insert(0x50, Actor { inventory: vec![COAT, HAT], ..Default::default() });
        esm.bases.insert(WHO, 0x50);
        Machine::load(&esm)
    }

    fn tell(m: &mut Machine, func: Func, item: u32) {
        let values = [Value::Ref(item), Value::Number(1.0)];
        match func {
            Func::EquipItem | Func::UnequipItem => m.call_arms(func, WHO, &values),
            _ => m.call_things(func, WHO, &values, &[]),
        };
    }

    #[test]
    fn a_script_dresses_someone_and_loot_undresses_them() {
        let mut m = machine();
        let on = |m: &mut Machine, func, item| tell(m, func, item);
        assert_eq!((m.worn_by(WHO), m.threshold_of(WHO)), (vec![COAT, HAT], 7.0));
        on(&mut m, Func::EquipItem, TESLA);
        assert_eq!(m.worn_by(WHO), [COAT, HAT], "il ne l'a pas");
        on(&mut m, Func::AddItem, TESLA);
        assert_eq!(m.worn_by(WHO), [COAT, HAT], "la recevoir ne l'enfile pas");
        on(&mut m, Func::EquipItem, TESLA);
        assert_eq!((m.worn_by(WHO), m.threshold_of(WHO)), (vec![TESLA, HAT], 21.0));
        assert_eq!(m.drain_effects().iter().filter(|e| **e == Effect::Restyled(WHO)).count(), 1);
        on(&mut m, Func::UnequipItem, TESLA);
        assert_eq!(m.worn_by(WHO), [COAT, HAT], "il reprend son manteau");
        m.content(WHO, &[(COAT, 1), (HAT, 1)]);
        m.take_from(WHO, HAT, 1);
        assert_eq!(m.worn_by(WHO), [COAT]);
        on(&mut m, Func::RemoveAllItems, 0);
        assert!(m.worn_by(WHO).is_empty());
    }

    #[test]
    fn a_weapon_given_can_be_chosen_and_one_equipped_wins() {
        let mut m = machine();
        tell(&mut m, Func::AddItem, RIFLE);
        assert_eq!(m.change_of(WHO).unwrap().given, [RIFLE]);
        tell(&mut m, Func::EquipItem, RIFLE);
        assert!(m.has_equipped(WHO, RIFLE));
        tell(&mut m, Func::RemoveItem, RIFLE);
        let change = m.change_of(WHO).unwrap();
        assert!(change.on.is_empty() && change.given.is_empty() && change.off == [RIFLE]);
    }
}
