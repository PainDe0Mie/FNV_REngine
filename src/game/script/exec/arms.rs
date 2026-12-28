//! Les armes du joueur, telles que les scripts les voient.
//!
//! Le premier script du jeu qui s'en soucie est celui des bouteilles de Sunny Smiles, à la sortie
//! de chez Doc Mitchell (`VCG02TargetSCRIPT`). Il ne compte une bouteille touchée que si le
//! joueur a son arme sortie, que c'est un pistolet, un fusil ou une arme à énergie
//! (`GetWeaponAnimType` entre 4 et 8), et que ce n'est pas l'appareil photo d'une quête
//! de Dead Money. Trois questions, toutes posées ici.

use super::super::func::Func;
use super::Value;
use super::super::parse::Event;
use super::Machine;
use super::bag::Fate;
use crate::formats::esm::EsmContents;

impl Machine {
    /// Équipe une arme du sac, ou range celle qu'on tient avec 0.
    ///
    /// Changer d'arme vide le chargeur dans le sac : les balles d'une arme ne vont pas dans une
    /// autre, et c'est ce que fait le jeu.
    pub fn equip_weapon(&mut self, weapon: u32) {
        if self.player.weapon != weapon {
            if !self.unload() {
                return;
            }
            self.pick_best(weapon);
        }
        let before = std::mem::replace(&mut self.player.weapon, weapon);
        if before != weapon {
            self.player.ammo = 0;
            self.note_item(Fate::Unequipped, before, self.player_form, 1);
            self.note_item(Fate::Equipped, weapon, self.player_form, 1);
        }
        self.player.weapon_out = weapon != 0;
    }

    /// Sort l'arme équipée, ou la rengaine. Sans arme, ce sont les poings qui se lèvent : le jeu les
    /// compte aussi, puisque la sécurité du Gomorrah doit écarter le type 1 pour les tolérer
    /// (`IsWeaponOut == 1 && GetWeaponAnimType != 1`).
    pub fn set_weapon_out(&mut self, out: bool) {
        self.player.weapon_out = out;
    }

    /// Enfile un vêtement ou une armure du sac, et retire ce qui couvrait les mêmes emplacements :
    /// on ne porte pas deux tenues. Rend `false` si ce n'en est pas un, ou s'il n'est pas dans le
    /// sac.
    pub fn wear(&mut self, item: u32) -> bool {
        let Some(&(slots, _)) = self.armor_specs.get(&item) else { return false };
        if self.player.inventory.get(&item).copied().unwrap_or(0) <= 0 || !self.usable(item) || self.needs_training(item) {
            return false;
        }
        if !self.player.worn.contains(&item) {
            self.pick_best(item);
        }
        let specs = &self.armor_specs;
        let mut worn = std::mem::take(&mut self.player.worn);
        let already = worn.contains(&item);
        let off: Vec<u32> = worn
            .extract_if(.., |worn| *worn == item || specs.get(worn).is_none_or(|s| s.0 & slots != 0))
            .filter(|&off| off != item)
            .collect();
        worn.insert(0, item);
        self.player.worn = worn;
        for off in off {
            self.note_item(Fate::Unequipped, off, self.player_form, 1);
        }
        if !already {
            self.note_item(Fate::Equipped, item, self.player_form, 1);
        }
        true
    }

    /// Retire un vêtement. Il reste dans le sac.
    pub fn take_off(&mut self, item: u32) {
        if self.player.worn.contains(&item) {
            self.player.worn.retain(|&worn| worn != item);
            self.note_item(Fate::Unequipped, item, self.player_form, 1);
        }
    }

    /// Le seuil de dégâts du joueur : la somme de ce qu'il porte, de ses aptitudes et des drogues.
    pub fn player_threshold(&self) -> f32 {
        let worn: f32 = self.player.worn.iter().filter_map(|item| Some(self.armor_specs.get(item)?.1 * self.protection(*item))).sum();
        (worn + self.body.threshold).max(0.0)
    }

    /// Le choix de la partie survit à la dernière balle et au rechargement.
    /// Zéro dans une ancienne partie désigne la cartouche d'origine.
    pub fn current_ammo(&self) -> u32 {
        if self.player.ammo != 0 {
            self.player.ammo
        } else {
            self.weapon_specs.get(&self.player.weapon).map_or(0, |s| s.1)
        }
    }

    /// Les autres cartouches permettant au moins un tir, en reprenant après celle en cours.
    fn other_rounds(&self, esm: &EsmContents) -> Vec<u32> {
        let p = &self.player;
        let Some(gun) = esm.weapons.get(&p.weapon) else { return Vec::new() };
        let need = gun.ammo_use.max(1);
        if !p.weapon_out || gun.ammo_list == 0 || gun.clip < need || esm.concealed.contains(&p.weapon)
            || !p.inventory.get(&p.weapon).is_some_and(|&n| n > 0) || !self.usable(p.weapon)
        {
            return Vec::new();
        }
        let mut choices = esm.ammo_options(gun, self.ammo_additions(gun.ammo_list));
        let current = self.current_ammo();
        if let Some(i) = choices.iter().position(|&id| id == current) {
            choices.rotate_left(i + 1);
            choices.pop();
        } else if p.clip != 0 {
            // Le contenu du chargeur ne peut pas être réinterprété comme une autre munition.
            return Vec::new();
        }
        choices.retain(|id| p.inventory.get(id).is_some_and(|&n| n.max(0) as u32 >= need));
        choices
    }

    pub fn next_ammo(&self, esm: &EsmContents) -> Option<u32> {
        self.other_rounds(esm).first().copied()
    }

    /// Choisit la cartouche, sans prélever les balles du prochain rechargement.
    pub fn select_ammo(&mut self, esm: &EsmContents, ammo: u32) -> bool {
        if !self.other_rounds(esm).contains(&ammo) || !self.unload() {
            return false;
        }
        let original = self.weapon_specs.get(&self.player.weapon).is_some_and(|s| s.1 == ammo);
        self.player.ammo = if original { 0 } else { ammo };
        true
    }

    /// Vérifier la restitution complète avant de toucher au chargeur.
    fn unload(&mut self) -> bool {
        if self.player.clip == 0 {
            return true;
        }
        let ammo = self.current_ammo();
        let held = self.player.inventory.get(&ammo).copied().unwrap_or(0);
        let Ok(count) = i32::try_from(self.player.clip) else { return false };
        let Some(total) = held.checked_add(count) else { return false };
        if ammo == 0 || held < 0 {
            return false;
        }
        // C'est une restitution, pas un ramassage. Ne pas déclencher OnAdd
        // ni avancer un défi en remettant la même cartouche dans le sac.
        self.player.clip = 0;
        self.player.inventory.insert(ammo, total);
        true
    }

    /// Ce que les scripts ont ajouté à cette liste de munitions. Les DLC y versent les leurs en jeu.
    pub fn ammo_additions(&self, list: u32) -> &[u32] {
        self.talk.form_lists.added.get(&list).map_or(&[], Vec::as_slice)
    }

    /// Vérifie, au chargement d'une partie, la cartouche choisie : un mod retiré peut l'emporter.
    ///
    /// À n'appeler qu'une fois les listes reprises. Il n'est pas exigé d'en avoir encore dans le sac,
    /// puisque les dernières peuvent être dans l'arme. Si la sorte n'existe plus, ses balles partent
    /// avec elle : les garder en ferait des balles ordinaires, que le joueur n'a jamais eues.
    pub fn check_ammo(&mut self, esm: &EsmContents) {
        let chosen = self.player.ammo;
        if chosen == 0 {
            return;
        }
        let known = esm.weapons.get(&self.player.weapon)
            .is_some_and(|gun| esm.ammo_options(gun, self.ammo_additions(gun.ammo_list)).contains(&chosen));
        if !known {
            self.player.ammo = 0;
            self.player.clip = 0;
        }
    }

    /// Recharge l'arme équipée : le chargeur se remplit de ce que le sac contient.
    ///
    /// Rend le nombre de balles ajoutées.
    pub fn reload(&mut self) -> u32 {
        self.load_rounds(u32::MAX)
    }

    /// Transfère au plus `limit` cartouches, sans réserver celles du geste suivant.
    pub(crate) fn load_rounds(&mut self, limit: u32) -> u32 {
        let Some(&(kind, _, clip)) = self.weapon_specs.get(&self.player.weapon) else { return 0 };
        let ammo = self.current_ammo();
        if kind == 13 || ammo == 0 {
            return 0;
        }
        let held = self.player.inventory.get(&ammo).copied().unwrap_or(0).max(0) as u32;
        let wanted = clip.saturating_sub(self.player.clip).min(held).min(limit);
        if wanted > 0 {
            self.give(ammo, -(wanted as i32));
            self.player.clip += wanted;
        }
        wanted
    }

    /// Les grenades, les mines et les armes de jet (types 10 à 13) sont leur propre munition.
    pub fn throws_left(&self, form: u32) -> u32 {
        self.player.inventory.get(&form).copied().unwrap_or(0).max(0) as u32
    }

    /// Qui pose du C-4 reçoit le détonateur qui va avec.
    pub fn offer_detonator(&mut self, form: u32) {
        if form != 0 && !self.has(form) {
            self.give(form, 1);
        }
    }

    /// Au lâcher, même un raté coûte une arme. La main se vide au dernier exemplaire.
    /// Hors V.A.T.S., le lancer ne coûte aucun PA.
    pub fn throw_weapon(&mut self, form: u32, cost: f32) -> bool {
        if self.player.weapon != form || !self.player.weapon_out
            || !self.weapon_specs.get(&form).is_some_and(|s| s.0 >= 10)
            || self.throws_left(form) == 0 || (cost != 0. && !self.spend_ap(cost))
        {
            return false;
        }
        self.give(form, -1);
        true
    }

    /// Consomme `count` balles du chargeur. Rend `false` s'il n'y en a pas assez.
    pub fn spend(&mut self, count: u32) -> bool {
        match self.player.clip >= count {
            true => {
                self.player.clip -= count;
                true
            }
            false => false,
        }
    }

    /// Un projectile touche une référence : `OnHit` filtré par le tireur, puis `OnHitWith`
    /// filtré par l'arme. Le tireur est la référence d'action des deux blocs.
    /// Renvoie les dégâts du projectile après armure pour le membre atteint.
    pub fn hit(&mut self, target: u32, attacker: u32, weapon: u32) -> f32 {
        self.hit_with(target, attacker, weapon, 1.0)
    }

    /// Le même, plus fort : `force` multiplie les dégâts avant l'armure. C'est un coup puissant.
    pub fn hit_with(&mut self, target: u32, attacker: u32, weapon: u32, force: f32) -> f32 {
        self.weapon_hit(target, attacker, weapon, force, false)
    }

    /// Le bonus du V.A.T.S. ne s'applique qu'à la cible du tir accepté.
    pub fn vats_hit(&mut self, target: u32, weapon: u32) -> f32 {
        self.weapon_hit(target, self.player_form, weapon, 1., true)
    }

    fn weapon_hit(&mut self, target: u32, attacker: u32, weapon: u32, force: f32, vats: bool) -> f32 {
        if !self.can_target(target) {
            return 0.;
        }
        self.budget = self.budget.max(1);
        self.fire_matching(target, Event::OnHit, attacker, attacker);
        self.fire_matching(target, Event::OnHitWith, weapon, attacker);
        self.apply_impact(target, attacker, weapon, force, vats)
    }

    /// `GetWeaponAnimType` : 1 pour les poings, 4 pour un pistolet. C'est le type du record, plus un.
    ///
    /// Les aptitudes le montrent : « As de la gâchette » demande 4 et ne vaut que pour les armes de
    /// poing, « Super Slam » 3 et les armes de mêlée à deux mains. L'arbre des gestes du V.A.T.S.
    /// range de même ses coups de poing sous 1.
    pub(super) fn weapon_kind(&self, who: u32) -> f32 {
        let weapon = if who == self.player_form { self.player.weapon } else { who };
        match self.weapon_specs.get(&weapon) {
            Some(specs) => f32::from(specs.0) + 1.0,
            None if weapon == 0 => 1.0,
            None => 0.0,
        }
    }

    /// Le même numéro, pour une arme et non pour qui la tient.
    pub(super) fn weapon_kind_of(&self, weapon: u32) -> f32 {
        self.weapon_specs.get(&weapon).map_or(1.0, |specs| f32::from(specs.0) + 1.0)
    }

    /// Ce que le corps ajoute aux dégâts d'une arme de mêlée : la force pour une lame ou une masse,
    /// la compétence « Mains nues » pour un poing. C'est tout ce que font des poings vides, dont le
    /// record vaut zéro.
    pub fn brawn(&self, weapon: u32) -> f32 {
        const STRENGTH: u32 = 5;
        const UNARMED: u32 = 45;
        let setting = |name: &str| self.settings.get(name).copied().unwrap_or(0.0);
        let value = |code: u32| self.player.values.get(&code).copied().unwrap_or(0.0).max(0.0);
        match self.weapon_specs.get(&weapon).map(|s| s.0) {
            Some(0) => setting("favdunarmeddamagebase") + setting("favdunarmeddamagemult") * value(UNARMED),
            Some(1 | 2) => setting("favdmeleedamagestrengthoffset") + setting("favdmeleedamagestrengthmult") * value(STRENGTH),
            _ => 0.0,
        }
    }

    /// Les fonctions de script des armes. Seul le joueur en tient une pour l'instant.
    pub(super) fn call_arms(&mut self, func: Func, on: u32, values: &[Value]) -> Value {
        let player = on == self.player_form;
        let form = |i: usize| values.get(i).copied().unwrap_or(Value::ZERO).form();
        match func {
            Func::IsWeaponOut => Value::of(player && self.player.weapon_out),
            Func::GetWeaponAnimType => {
                Value::Number(if player { self.weapon_kind(on) } else { 0.0 })
            }
            Func::GetEquipped => {
                let item = form(0);
                Value::of(match player {
                    true => item != 0 && (item == self.player.weapon || self.player.worn.contains(&item)),
                    false => self.has_equipped(on, item),
                })
            }
            Func::EquipItem if !player => {
                self.equip_other(on, form(0));
                Value::ZERO
            }
            Func::UnequipItem if !player => {
                self.unequip_other(on, form(0));
                Value::ZERO
            }
            Func::UnequipItem => {
                let item = form(0);
                self.take_off(item);
                if item != 0 && self.player.weapon == item {
                    self.equip_weapon(0);
                }
                Value::ZERO
            }
            // Doc Mitchell habille le joueur ainsi. L'objet doit être dans le sac.
            Func::EquipItem => {
                let item = form(0);
                if !self.wear(item)
                    && self.weapon_specs.contains_key(&item)
                    && self.player.inventory.contains_key(&item)
                    && self.player.weapon != item
                {
                    self.equip_weapon(item);
                    self.reload();
                }
                Value::ZERO
            }
            _ => Value::ZERO,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::Machine;
    use crate::formats::esm::{Armor, EsmContents};

    fn cartridges() -> (EsmContents, Machine) {
        use crate::formats::esm::{Item, ItemKind, Weapon};
        let mut esm = EsmContents::default();
        for ammo in [7, 8, 9] {
            esm.items.insert(ammo, Item { kind: ItemKind::Ammo, weight: 0., value: 1 });
        }
        esm.form_lists.insert(10, vec![7, 8]);
        for (id, list) in [(1, 10), (2, 0)] {
            esm.weapons.insert(id, Weapon {
                anim_type: 4, ammo: 7, ammo_list: list, clip: 4, ammo_use: 2, ..Default::default()
            });
        }
        let mut m = Machine::load(&esm);
        for id in [1, 2, 7, 8, 9] {
            m.give(id, if id < 3 { 1 } else { 6 });
        }
        m.equip_weapon(1);
        (esm, m)
    }

    #[test]
    fn changing_rounds_returns_each_clip_to_its_own_stack() {
        let (esm, mut m) = cartridges();
        assert_eq!(m.reload(), 4);
        assert!(m.spend(2));
        assert_eq!(m.next_ammo(&esm), Some(8));
        assert!(m.select_ammo(&esm, 8));
        assert_eq!((m.player.clip, m.player.inventory[&7], m.player.inventory[&8]), (0, 4, 6));
        assert_eq!(m.load_rounds(1), 1);
        m.equip_weapon(1);
        assert_eq!((m.current_ammo(), m.player.clip), (8, 1));
        assert_eq!(m.load_rounds(1), 1);
        assert!(m.spend(2));
        assert_eq!(m.current_ammo(), 8);
        assert_eq!(m.reload(), 4);
        m.equip_weapon(2);
        assert_eq!((m.current_ammo(), m.player.clip), (7, 0));
        assert_eq!((m.player.inventory[&7], m.player.inventory[&8]), (4, 4));
        assert!(!m.select_ammo(&esm, 8));
    }

    #[test]
    fn a_saved_clip_keeps_the_rounds_added_by_a_script() {
        let (esm, mut m) = cartridges();
        m.talk.form_lists.add(10, 9);
        assert_eq!(m.reload(), 4);
        assert!(m.spend(2));
        assert!(m.select_ammo(&esm, 9));
        assert_eq!(m.load_rounds(3), 3);

        let bytes = serde_json::to_vec(&m.snapshot()).unwrap();
        let mut loaded = Machine::load(&esm);
        loaded.restore(serde_json::from_slice(&bytes).unwrap());
        loaded.check_ammo(&esm);
        assert_eq!((loaded.current_ammo(), loaded.player.clip), (9, 3));
        assert_eq!((loaded.player.inventory[&7], loaded.player.inventory[&9]), (4, 3));
        assert!(loaded.spend(2));
        assert!(loaded.select_ammo(&esm, 7));
        assert_eq!(loaded.reload(), 4);
        assert_eq!((loaded.player.ammo, loaded.player.clip), (0, 4));
        assert_eq!((loaded.player.inventory[&8], loaded.player.inventory[&9]), (6, 4));
    }

    #[test]
    fn only_a_compatible_full_shot_can_replace_the_current_rounds() {
        let (esm, mut m) = cartridges();
        m.give(8, -5);
        assert_eq!(m.reload(), 4);
        let before = m.player.inventory.clone();
        assert_eq!(m.next_ammo(&esm), None);
        for bad in [0, 7, 8, 9, 10] {
            assert!(!m.select_ammo(&esm, bad));
        }
        assert_eq!(m.player.inventory, before);
        assert_eq!((m.current_ammo(), m.player.clip), (7, 4));
        m.talk.form_lists.add(10, 9);
        assert_eq!(m.next_ammo(&esm), Some(9));
        assert!(m.select_ammo(&esm, 9));
        assert_eq!(m.next_ammo(&esm), Some(7));
        assert!(m.select_ammo(&esm, 7));
        assert_eq!((m.player.ammo, m.current_ammo()), (0, 7));
        assert!(m.select_ammo(&esm, 9));
        assert_eq!(m.load_rounds(1), 1);
        m.give(1, -1);
        assert_eq!((m.current_ammo(), m.player.clip), (0, 0));
        assert_eq!(m.player.inventory[&9], 6);
    }

    /// Une tenue remplace l'autre, un chapeau s'y ajoute, et ce qui quitte le sac ne protège plus.
    #[test]
    fn worn_armor_adds_up_and_leaves_with_the_bag() {
        let mut esm = EsmContents::default();
        for (form, slots, threshold) in [(1, 0b0100, 6.0), (2, 0b0100, 12.0), (3, 0b0001, 1.0)] {
            esm.armors.insert(form, Armor { slots, threshold, ..Default::default() });
        }
        let mut machine = Machine::load(&esm);
        assert!(!machine.wear(1), "elle n'est pas dans le sac");
        (1..=3).for_each(|form| machine.give(form, 1));
        assert!(machine.wear(1) && machine.wear(3) && machine.wear(2));
        assert_eq!(machine.player().worn, [2, 3]);
        assert_eq!(machine.player_threshold(), 13.0);
        assert_eq!(machine.through_player_armor(20.0), 7.0);
        assert!(machine.through_player_armor(5.0) > 0.0, "un coup faible passe toujours un peu");
        machine.give(2, -1);
        assert_eq!((machine.player().worn.as_slice(), machine.player_threshold()), (&[3][..], 1.0));
    }

    /// Une arme neuve, tant que l'usure n'existe pas : le tutoriel de réparation ne se
    /// déclenche pas au réveil.
    #[test]
    fn weapons_are_in_full_health_until_wear_exists() {
        use super::super::super::func::{Func, Support, Vocabulary};
        let contents = crate::formats::esm::EsmContents::default();
        let mut machine = Machine::load(&contents);
        let player = machine.player_form();
        assert_eq!(machine.call_wear(Func::GetWeaponHealthPerc, player, &[]).number(), 100.0);
        let vocabulary = Vocabulary::default();
        assert_eq!(vocabulary.look_up("GetWeaponHealthPerc"), Some((Func::GetWeaponHealthPerc, Support::Kept)));
    }

    /// Le tutoriel de Sunny Smiles sur les vraies données : trois bouteilles touchées au fusil à
    /// vermines ou au pistolet remplissent l'objectif 10 de `VCG02` : le script accepte les types 4 à
    /// 8. Au couteau ou arme rangée, rien ne compte.
    #[test]
    #[ignore = "nécessite les données Steam de Fallout New Vegas"]
    fn installed_sunny_counts_three_bottles() {
        let data = crate::vfs::installed_data();
        let contents = crate::formats::esm::load(&data.join("FalloutNV.esm")).unwrap();
        let id = |name: &str| contents.forms_by_name[name];
        let mut machine = Machine::load(&contents);
        let bottle = id("vcg02bottle");
        let bottles: Vec<_> = contents.references.iter().filter(|r| r.base_id == bottle).collect();
        assert_eq!(bottles.len(), 7, "les sept bouteilles de la barrière");
        let script = contents.object_scripts[&bottle];
        for reference in &bottles {
            machine.place(reference, script);
        }
        // Elles n'y sont pas d'avance : une réplique de Sunny les pose, en allumant leur parent.
        assert!(bottles.iter().all(|r| !machine.is_present(r.form_id)));
        machine.show(id("vcg02bottlemarkerref"), true);
        assert!(bottles.iter().all(|r| machine.is_present(r.form_id)));
        let (quest, player) = (id("vcg02"), machine.player_form());
        machine.set_stage(quest, 10);
        let done = |m: &Machine| m.quests()[&quest].objectives_completed.contains(&10);

        let (rifle, pistol, knife) = (id("weapnvvarmintrifle"), id("weapnv9mmpistol"), id("weapknife"));
        machine.give(knife, 1);
        machine.equip_weapon(knife);
        for reference in &bottles[..3] {
            machine.hit(reference.form_id, player, knife);
        }
        machine.give(rifle, 1);
        machine.equip_weapon(rifle);
        machine.set_weapon_out(false);
        machine.hit(bottles[1].form_id, player, rifle);
        assert!(!done(&machine), "ni au couteau, ni arme rangée");

        machine.set_weapon_out(true);
        for reference in &bottles[2..4] {
            machine.hit(reference.form_id, player, rifle);
        }
        assert!(!done(&machine), "deux ne suffisent pas");
        machine.give(pistol, 1);
        machine.equip_weapon(pistol);
        assert_eq!(machine.weapon_kind(player), 4.);
        machine.hit(bottles[4].form_id, player, pistol);
        // Une même bouteille ne compte qu'une fois (`bDoneOnce`).
        machine.hit(bottles[2].form_id, player, rifle);
        assert!(done(&machine), "trois bouteilles touchées valident l'objectif");
    }

    #[test]
    fn weapon_kinds_count_from_one_and_muscle_adds_to_blows_only() {
        let mut data = crate::formats::esm::EsmContents::default();
        for (form, anim_type) in [(1, 0), (2, 2), (3, 3)] {
            data.weapons.insert(form, crate::formats::esm::Weapon { anim_type, damage: 10., ..Default::default() });
        }
        let mut m = Machine::load(&data);
        for (name, value) in [("favdunarmeddamagebase", 0.5), ("favdunarmeddamagemult", 0.05), ("favdmeleedamagestrengthmult", 0.5)] {
            m.settings.insert(name.into(), value);
        }
        m.player.values.insert(45, 40.);
        m.player.values.insert(5, 6.);
        let mut kind = |weapon| {
            m.equip_weapon(weapon);
            m.weapon_kind(m.player_form)
        };
        assert_eq!([0, 1, 2, 3].map(&mut kind), [1., 1., 3., 4.]);
        assert_eq!([1, 2, 3].map(|weapon| m.brawn(weapon)), [2.5, 3., 0.]);
    }

    /// Chaque arme de mêlée trouve un geste, bas ou au corps, dont l'animation dit quand elle touche.
    #[test]
    #[ignore = "nécessite les données Steam de Fallout New Vegas"]
    fn installed_blows_have_a_gesture_that_lands() {
        let esm = crate::formats::esm::load(&crate::vfs::installed_data().join("FalloutNV.esm")).unwrap();
        let vfs = crate::vfs::VirtualFileSystem::mount(crate::vfs::installed_data()).unwrap();
        let bones = vfs.read(crate::render::world::SKELETON_MESH).unwrap();
        let skeleton = crate::formats::nif::parse_skeleton(&bones).unwrap();
        let mut m = Machine::load(&esm);
        let mut path = |weapon: u32, height: f32, draw: f32| {
            let swing = super::super::Swing { weapon, height, ..Default::default() };
            let idle = m.vats_swing(&esm.gestures, &swing, &mut || draw).unwrap();
            let path = esm.gestures.idles[&idle].path.clone();
            let clip = crate::game::animator::read_clip(&vfs, &skeleton, &path).unwrap();
            assert!((0.2..2.).contains(&clip.hit()), "{path} : {}", clip.hit());
            path.to_lowercase().rsplit('_').next().unwrap().to_owned()
        };
        let fists = crate::game::vats::FISTS;
        assert_eq!(path(fists, 100., 0.1), "midsection.kf");
        assert_eq!(path(fists, 30., 0.9), "low.kf");
        assert_eq!(path(esm.forms_by_name["weapripper"], 30., 0.5), "ripperlow.kf");
        assert_eq!(path(esm.forms_by_name["weappowerfist"], 100., 0.1), "powerfistmid.kf");
        for name in ["weapknife", "weapbaseballbat", "weapsupersledge", "weapbrassknuckles"] {
            for height in [30., 100.] {
                for draw in [0.1, 0.3, 0.6, 0.9] {
                    path(esm.forms_by_name[name], height, draw);
                }
            }
        }
    }
}
