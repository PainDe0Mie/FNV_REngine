//! Les armes du joueur : les équiper, les sortir, recharger, tirer.
//!
//! Le premier tir que le jeu demande est celui des bouteilles de Sunny Smiles, à la sortie de
//! chez Doc Mitchell : trois bouteilles de salsepareille sur une barrière, qu'un script compte
//! quand une balle les touche (`OnHitWith`). Ce module fait partir cette balle.
//!
//! **Le tir est instantané.** Une balle du jeu vole à des dizaines de milliers d'unités par
//! seconde (`PROJ`, `DATA`) : à la portée d'un tutoriel, elle arrive dans l'image où elle part.
//! On lance donc un rayon depuis l'œil, le long du regard écarté de la dispersion de l'arme, et
//! le premier obstacle rencontré l'arrête : le décor solide, un objet qu'on pourrait prendre, ou
//! quelqu'un. La machine reçoit un impact par projectile et applique les dégâts de l'arme.
//!
//! **Un coup porte quand le geste arrive**, au repère `Hit` de la séquence, et seulement à longueur
//! de bras. Il n'a pas besoin de viser juste : ce qui est devant soi et assez près le reçoit.

use crate::App;
use crate::brawl::Lunge;
use crate::formats::esm::{EsmContents, ItemKind, Weapon, vats::Part};
use crate::render::camera::vec3_dot;
use std::collections::HashMap;
use winit::keyboard::KeyCode;
use crate::game::script::point;
use crate::game::vats::in_hand;

mod reload;

/// Cadence d'une arme dont le record ne dit rien : un tir par tiers de seconde.
const DEFAULT_INTERVAL: f32 = 0.33;
/// Portée du rayon d'un tir. Le jeu laisse voler ses balles bien au-delà de `DNAM`+48, qui ne
/// borne que la décroissance des dégâts ; 8 000 unités, c'est plus loin que ce que la brume
/// laisse voir dans la Mojave.
const SHOT_RANGE: f32 = 8_000.0;
/// Demi-largeur d'un habitant vu par une balle, et hauteur de sa tête.
const BODY_RADIUS: f32 = 24.0;
/// Le projectile explosif s'arrête juste avant la surface touchée.
const STANDOFF: f32 = 6.0;
const BODY_HEIGHT: f32 = 128.0;
/// L'allonge d'une arme de mêlée de portée 1 (`fCombatDistance`), entre les surfaces de deux corps.
const BLOW_REACH: f32 = 128.0;
/// Un coup balaie devant soi : on touche quelqu'un jusqu'à cet écart du regard, en degrés. La valeur
/// de l'exécutable n'est pas dans le plugin, celle-ci est une approximation.
const SWEEP: f32 = 35.0;
/// Quand un geste n'a pas de repère, le coup porte au bout de ce temps.
const LANDING: f32 = 0.3;

/// Ce que la détente devient d'une image à l'autre.
#[derive(Debug, Default)]
pub(crate) struct Trigger {
    /// Le bouton est tenu : une arme automatique continue de tirer.
    held: bool,
    /// Temps avant le prochain tir possible.
    cooldown: f32,
    /// Arme automatique et retard du dernier tir de la rafale, en secondes.
    burst: Option<Burst>,
    shot_on_press: bool,
    reload: Option<reload::Reload>,
    /// Depuis combien de temps la touche de rechargement est tenue : voir [`App::hold_ready`].
    ready: Option<f32>,
    /// Temps avant que le coup parti ne porte.
    blow: Option<f32>,
}

#[derive(Debug)]
struct Burst {
    weapon: u32,
    interval: f32,
    late: f32,
}

impl Trigger {
    // Le premier coup part dès l'appui. Si le pas de cette même image suffit
    // déjà à en tirer un deuxième, repartir avec le délai complet.
    fn elapse(&mut self, dt: f32, weapon: Option<u32>) -> Option<f32> {
        if std::mem::take(&mut self.shot_on_press) && dt >= self.cooldown {
            return None;
        }
        let left = self.cooldown - dt;
        self.cooldown = left.max(0.);
        let burst = self.burst.as_ref()?;
        if !self.held || self.reload.is_some() || weapon != Some(burst.weapon) {
            self.burst = None;
            return None;
        }
        if left > burst.late {
            return None;
        }
        // Un seul coup par image. Après une image plus longue que l'intervalle
        // lui-même, reprendre à partir de maintenant sans dette.
        let late = if dt >= burst.interval { 0. } else { burst.late - left };
        self.burst = None;
        Some(late)
    }

    fn after_shot(&mut self, interval: f32, automatic: Option<u32>, late: Option<f32>) {
        self.cooldown = interval;
        let late = late.filter(|&time| time < interval).unwrap_or(0.);
        self.burst = automatic.map(|weapon| Burst { weapon, interval, late });
    }
}

/// Ce qu'une balle a touché.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Struck {
    /// Une référence : un objet, ou quelqu'un.
    Reference(u32, f32),
    /// Un objet que rien ne nomme mais que la physique fait bouger : un pneu, une caisse.
    Loose(u32, f32),
    /// Le décor, à cette distance : la normale de la face touchée, tournée vers le tireur, et
    /// la matière Havok, quand le relief ou le modèle la dit.
    Scenery(f32, [f32; 3], Option<u8>),
    Nothing,
}

impl App {
    /// L'arme équipée et son record, ou les poings.
    fn weapon(&self) -> Option<(u32, Weapon)> {
        let form = in_hand(&self.scene.machine);
        let weapon = self.scene.contents.weapons.get(&form)?.clone();
        Some((form, weapon))
    }

    /// Si le dernier exemplaire a disparu, attendre la nouvelle liste avant de
    /// reprendre un rang qui peut déjà désigner un autre objet.
    pub(crate) fn bag_item(&mut self, kind: ItemKind, row: usize) -> Option<crate::game::pipboy::Line> {
        let carried = crate::game::pipboy::Carried {
            contents: &self.scene.contents,
            player: self.scene.machine.player(),
            quests: self.scene.machine.quests(),
            followed: None,
        };
        let last = self.menu.last_items.get_mut(kind as usize)?;
        if last.is_some_and(|form| !carried.player.inventory.contains_key(&form)) {
            return None;
        }
        let line = carried.lines(kind).into_iter().nth(row)?;
        *last = Some(line.form);
        Some(line)
    }

    /// Entrée sur une ligne de l'onglet « Objets » du Pip-Boy : une arme s'équipe, ou se range
    /// si on la tenait déjà ; un remède, de la nourriture ou un livre se prend. Rend `true` si la touche a servi.
    pub(crate) fn pipboy_use(&mut self) -> bool {
        if self.interrupt_binding() {
            return true;
        }
        let view = self.menu.pipboy_view();
        if !self.world_loaded {
            return false;
        }
        if view.tab == 2 && view.sub == crate::game::pipboy::QUESTS {
            return self.pipboy_follow(view.row);
        }
        if view.tab != 1 {
            return false;
        }
        let kind = crate::formats::esm::ITEM_KINDS[view.sub.min(crate::formats::esm::ITEM_KINDS.len() - 1)];
        if !matches!(kind, ItemKind::Weapon | ItemKind::Apparel | ItemKind::Aid) {
            return false;
        }
        let Some(line) = self.bag_item(kind, view.row) else { return false };
        self.use_line(kind, line)
    }

    pub(crate) fn use_line(&mut self, kind: ItemKind, line: crate::game::pipboy::Line) -> bool {
        if kind == ItemKind::Aid {
            return self.take(line.form);
        }
        if kind == ItemKind::Apparel {
            match self.scene.machine.player().worn.contains(&line.form) {
                true => self.scene.machine.take_off(line.form),
                false if !self.scene.machine.usable(line.form) => {
                    self.tell(self.text("sCantEquipBrokenItem", "Cet objet est cassé."));
                    return false;
                }
                // La formation vient d'une aptitude que donne une quête : celle de la Confrérie ou des Vestiges.
                false if self.scene.machine.needs_training(line.form) => {
                    self.tell(self.text("sCantEquipPowerArmor", "Un entraînement à l'armure assistée est requis pour s'équiper de cet objet."));
                    return false;
                }
                false => _ = self.scene.machine.wear(line.form),
            }
            self.audio.play_interface("uiitemsclothingup");
            println!("[Joueur] {} : seuil de dégâts {}.", line.name, self.scene.machine.player_threshold());
            return true;
        }
        let current = self.scene.machine.player().weapon;
        match current == line.form {
            true => {
                self.scene.machine.equip_weapon(0);
                self.audio.play_interface("uiitemgunssmallup");
                println!("[Armes] {} rangé.", line.name);
            }
            false if !self.scene.machine.usable(line.form) => {
                self.tell(self.text("sCantEquipBrokenItem", "Cet objet est cassé."));
                return false;
            }
            false => {
                self.scene.machine.equip_weapon(line.form);
                self.reload_now();
                let sound = self.scene.contents.weapons.get(&line.form).map_or(0, |w| w.sound_equip);
                match sound {
                    0 => self.audio.play_interface("uiitemgunssmallup"),
                    sound => self.audio.play_at(sound, self.player.feet),
                }
                println!("[Armes] {} en main, {} balle(s) au chargeur.", line.name, self.scene.machine.player().clip);
            }
        }
        self.trigger = Trigger::default();
        true
    }

    /// Entrée sur une quête du journal : c'est elle que le joueur suit. Une quête finie ne se suit plus.
    fn pipboy_follow(&mut self, row: usize) -> bool {
        let carried = crate::game::pipboy::Carried {
            contents: &self.scene.contents,
            player: self.scene.machine.player(),
            quests: self.scene.machine.quests(),
            followed: None,
        };
        let journal = carried.journal();
        let Some(quest) = journal.get(row).filter(|quest| !quest.completed).map(|quest| quest.form) else { return false };
        self.follow_quest(quest);
        self.audio.play_interface("uimenuprevnext");
        true
    }

    /// `equipitem <objet>` : l'arme ou la tenue doit être dans le sac, comme pour la prendre au Pip-Boy.
    pub(crate) fn equip_command(&mut self, name: Option<&str>) -> String {
        if !self.world_loaded {
            return "Aucune partie en cours.".into();
        }
        let Some(name) = name else {
            self.scene.machine.equip_weapon(0);
            self.trigger = Trigger::default();
            return "Arme rangée.".into();
        };
        let contents = &self.scene.contents;
        let form = contents
            .forms_by_name
            .get(&name.to_lowercase())
            .copied()
            .or_else(|| u32::from_str_radix(name.trim_start_matches("0x"), 16).ok())
            .filter(|form| contents.weapons.contains_key(form) || contents.armors.contains_key(form));
        let Some(form) = form else { return format!("'{name}' n'est ni une arme ni une tenue.") };
        if self.scene.machine.player().inventory.get(&form).copied().unwrap_or(0) <= 0 {
            return format!("'{name}' n'est pas dans le sac : additem {name} d'abord.");
        }
        if self.scene.machine.wear(form) {
            let label = self.scene.contents.names.get(&form).cloned().unwrap_or_default();
            return format!("{label} sur vous, seuil de dégâts {}.", self.scene.machine.player_threshold());
        }
        self.scene.machine.equip_weapon(form);
        self.reload_now();
        self.trigger = Trigger::default();
        let label = self.scene.contents.names.get(&form).cloned().unwrap_or_default();
        if self.scene.contents.weapons.get(&form).is_some_and(|w| w.is_thrown()) {
            return format!("{label} en main, {} en tout.", self.scene.machine.throws_left(form));
        }
        format!("{label} en main, {} balle(s) au chargeur.", self.scene.machine.player().clip)
    }

    pub(crate) fn reloading(&self) -> bool {
        self.trigger.reload.is_some()
    }

    fn reload_now(&mut self) {
        self.scene.machine.reload();
    }

    /// R : sort l'arme rangée, ou recharge celle qu'on tient.
    pub(crate) fn ready_or_reload(&mut self) {
        // On nage des deux mains.
        if self.player.swimming {
            return;
        }
        let Some((_, weapon)) = self.weapon() else { return };
        if !self.scene.machine.player().weapon_out {
            self.scene.machine.set_weapon_out(true);
            self.audio.play_at(weapon.sound_equip, self.player.feet);
            return;
        }
        self.start_reload(&weapon);
    }

    /// La touche de rechargement s'enfonce. Rangée, l'arme sort tout de suite ; sortie, il faut attendre
    /// de savoir si on relâche, pour recharger, ou si on insiste, pour la ranger.
    pub(crate) fn press_ready(&mut self) {
        match self.scene.machine.player().weapon_out && !self.player.swimming {
            true => self.trigger.ready = Some(0.0),
            false => self.ready_or_reload(),
        }
    }

    /// Relâchée tôt, la touche recharge ; tenue une demi-seconde, elle range l'arme, comme dans le jeu.
    fn hold_ready(&mut self, dt: f32) {
        const INSISTS: f32 = 0.5;
        let Some(held) = self.trigger.ready.take() else { return };
        if !self.in_control() {
            return;
        }
        if !self.pressed.contains(&KeyCode::KeyR) {
            self.ready_or_reload();
        } else if held + dt < INSISTS {
            self.trigger.ready = Some(held + dt);
        } else {
            self.let_go();
            self.scene.machine.set_weapon_out(false);
        }
    }

    /// Un menu ou une machine prend la main : le bouton se relâche sans que le coup préparé ne parte.
    pub(crate) fn let_go(&mut self) {
        self.mouse_fire = false;
        self.unwind();
        self.trigger(false);
    }

    /// Le bouton de tir change d'état.
    pub(crate) fn trigger(&mut self, pressed: bool) {
        if self.playback.is_some() {
            return;
        }
        let was = self.trigger.held;
        self.trigger.held = pressed;
        if !pressed {
            self.trigger.burst = None;
        }
        if pressed && !was && self.reloading() {
            return self.stop_reload();
        }
        // Au corps à corps, un coup part quand on relâche : tenu, il devient puissant.
        if pressed && !was && !self.wind_up() || !pressed && self.unwind() {
            self.fire(None);
            self.trigger.shot_on_press = self.trigger.burst.is_some();
        }
    }

    /// Le temps passe pour la détente : cadence, rechargement, et le feu continu d'une arme
    /// automatique.
    pub(crate) fn tick_weapon(&mut self, dt: f32) {
        self.hold_ready(dt);
        let player = self.scene.machine.player();
        let late = self.trigger.elapse(dt, player.weapon_out.then_some(player.weapon));
        if let Some(left) = self.trigger.blow {
            self.trigger.blow = Some(left - dt).filter(|&left| left > 0.0);
            if self.trigger.blow.is_none() {
                self.land_blow();
            }
        }
        self.tick_reload(dt);
        if self.trigger.held && self.weapon().is_some_and(|(_, w)| w.automatic && !w.is_thrown()) {
            self.fire(late);
        }
    }

    /// Un coup de détente.
    fn fire(&mut self, late: Option<f32>) {
        if self.player.swimming {
            return;
        }
        let Some((form, weapon)) = self.weapon() else { return };
        if !self.scene.machine.player().weapon_out {
            // Le premier clic sort l'arme, comme dans le jeu : on ne tire pas arme rangée.
            self.scene.machine.set_weapon_out(true);
            self.audio.play_at(weapon.sound_equip, self.player.feet);
            return;
        }
        if (self.trigger.cooldown > 0.0 && late.is_none()) || self.reloading() {
            return;
        }
        if weapon.anim_type <= 2 {
            return self.swing(form, &weapon);
        }
        let Some((eye, forward)) = self.sight() else { return };

        self.fire_from(form, weapon, eye, forward, late);
    }

    fn fire_from(
        &mut self, form: u32, weapon: Weapon, eye: [f32; 3], forward: [f32; 3], late: Option<f32>,
    ) {
        let thrown = weapon.is_thrown();
        if thrown && self.scene.machine.throws_left(form) == 0 {
            return;
        }
        let uses_ammo = !thrown && weapon.ammo != 0;
        if uses_ammo && self.scene.machine.player().clip < weapon.ammo_use {
            // Chargeur vide : le clic de la détente, puis le rechargement s'il reste de quoi.
            self.audio.play_at(weapon.sound_empty, eye);
            self.trigger.cooldown = DEFAULT_INTERVAL;
            self.start_reload(&weapon);
            return;
        }
        // Une charge doit obtenir son corps avant que la main ou le chargeur se vide.
        // Sans modèle ou sans place, elle ne devient pas non plus une balle instantanée.
        let data = self.scene.contents.clone();
        let lobbed = data.charges.get(&weapon.projectile)
            .filter(|c| c.lobbed && data.forms_by_name.get("weapnvdetonator") != Some(&form));
        if lobbed.is_some() && !self.launch_explosive(form, &weapon, eye, forward, 0.) {
            self.trigger.cooldown = DEFAULT_INTERVAL;
            return;
        }
        let paid = if thrown {
            self.scene.machine.throw_weapon(form, 0.)
        } else {
            !uses_ammo || self.scene.machine.spend(weapon.ammo_use)
        };
        debug_assert!(paid);
        self.scene.machine.weapon_fired(form);
        let cadence = if weapon.automatic { self.scene.machine.cadence(form) } else { 1.0 };
        if !thrown {
            self.scene.machine.wear_weapon();
        }
        let interval = match weapon.shots_per_second > 0.0 {
            true => 1.0 / weapon.shots_per_second,
            false => DEFAULT_INTERVAL,
        } / (cadence * self.scene.machine.through_perks(point::ATTACK_SPEED, 1.0, form, 0)).max(0.1);
        self.trigger.after_shot(interval, (weapon.automatic && !thrown).then_some(form), late);
        let spread = self.wavering(&weapon, form);
        let spread = self.scene.machine.through_perks(point::SPREAD, spread, form, 0);
        let sound = if weapon.sound_2d != 0 { weapon.sound_2d } else { weapon.sound_3d };
        self.audio.play_at(sound, eye);
        self.pad.pulse(self.menu.options.controls.current.pad.rumble, 24000, 44000, 85);
        self.gesture();
        self.make_noise(weapon.sound_level);
        if !thrown {
            self.muzzle_flash(eye, forward);
        }

        // Un seul relevé par victime, même pour une décharge de chevrotine.
        let mut poses = HashMap::new();
        let projectiles = if thrown { 1 } else { weapon.projectiles };
        if lobbed.is_some_and(|c| c.remote) {
            self.scene.machine.offer_detonator(data.forms_by_name.get("weapnvdetonator").copied().unwrap_or(0));
        }
        if lobbed.is_some() || self.launch_explosive(form, &weapon, eye, forward, spread) {
            self.apply_script_effects();
            if uses_ammo && self.scene.machine.player().clip < weapon.ammo_use {
                self.start_reload(&weapon);
            }
            return;
        }
        for shot in 0..projectiles {
            let direction = self.scatter(forward, spread, shot);
            // La porte ouverte laisse passer la balle : elle finit sa course là-bas, dans ce lieu-là.
            let here = self.scene.here;
            let (eye, direction) = match self.past_threshold(eye, direction) {
                Some((cell, at, way)) => {
                    self.scene.here = cell;
                    (at, way)
                }
                None => (eye, direction),
            };
            self.land_shot(&data, form, shot, eye, direction, &mut poses);
            self.scene.here = here;
        }
        self.apply_script_effects();
        // Le chargeur vidé par ce tir se recharge de lui-même, comme dans le jeu.
        if uses_ammo && self.scene.machine.player().clip < weapon.ammo_use {
            self.start_reload(&weapon);
        }
    }

    /// Une balle arrive au bout de sa course, dans le lieu où elle est.
    fn land_shot<'a>(
        &mut self, data: &'a EsmContents, form: u32, shot: u32, eye: [f32; 3], direction: [f32; 3],
        poses: &mut HashMap<u32, Vec<(&'a Part, [f32; 3])>>,
    ) {
        let player = self.scene.machine.player_form();
        let struck = self.trace(eye, direction);
        match struck {
            Struck::Reference(target, distance) => {
                println!("[Armes] Touché : 0x{target:08X} à {distance:.0} unités.");
                if self.scene.machine.is_dead(target) {
                    // Tombé, le corps dit lui-même ce que la balle touche ; mort à l'instant, sous
                    // les plombs d'avant, il est encore debout.
                    let pose = poses.entry(target).or_insert_with(|| self.pose_of(data, target, eye));
                    let part = along_ray(eye, direction, pose);
                    self.desecrate(target, eye, direction, part, form, 1.0);
                    self.show_impact(if shot < 2 { form } else { 0 }, eye, direction, &struck);
                    return;
                }
                let damage = self.scene.machine.hit(target, player, form);
                self.shove(target, std::array::from_fn(|k| eye[k] + direction[k] * distance), direction, form, damage);
                if damage > 0. {
                    let pose = poses.entry(target).or_insert_with(|| self.pose_of(data, target, eye));
                    if let Some(part) = along_ray(eye, direction, pose) {
                        self.scene.machine.wound(target, part, damage, form, player);
                        self.maim(target, part, form);
                    }
                }
            }
            Struck::Loose(_, distance) => println!("[Armes] Objet touché à {distance:.0} unités."),
            Struck::Scenery(distance, ..) => println!("[Armes] Balle arrêtée par le décor à {distance:.0} unités."),
            Struck::Nothing => {}
        }
        // Neuf plombs font un seul fracas : deux chocs suffisent à le dire.
        self.show_impact(if shot < 2 { form } else { 0 }, eye, direction, &struck);
        self.knock_at(&struck, eye, direction, form);
    }

    /// Une grenade part de la main, une mine tombe aux pieds, une roquette file vers ce qu'on vise.
    /// `false` si cette arme ne tire rien qui explose.
    fn launch_explosive(&mut self, form: u32, weapon: &Weapon, eye: [f32; 3], forward: [f32; 3], spread: f32) -> bool {
        let data = self.scene.contents.clone();
        let player = self.scene.machine.player_form();
        if data.forms_by_name.get("weapnvdetonator") == Some(&form) {
            self.set_off(player);
            return true;
        }
        let Some(charge) = data.charges.get(&weapon.projectile) else { return false };
        let from = std::array::from_fn(|k| eye[k] + forward[k] * 22.0 - if k == 2 { 8.0 } else { 0.0 });
        if charge.lobbed {
            let speed = if charge.proximity > 1.0 { 160.0 } else { charge.speed };
            // Un peu au-dessus du regard, comme on lance.
            let velocity = std::array::from_fn(|k| forward[k] * speed + if k == 2 { speed * 0.12 } else { 0.0 });
            return self.launch(weapon.projectile, form, player, from, velocity, from, 0);
        }
        for shot in 0..weapon.projectiles {
            let direction = self.scatter(forward, spread, shot);
            // Par la porte ouverte, elle finit sa course dans l'autre lieu.
            let here = self.scene.here;
            let past = self.past_threshold(eye, direction);
            let hit = match past {
                Some((cell, at, way)) => {
                    self.scene.here = cell;
                    self.trace(at, way)
                }
                None => self.trace(eye, direction),
            };
            self.scene.here = here;
            let sill = past.and_then(|_| self.crossing()?.door.pierced(eye, direction)).unwrap_or(0.0);
            let (distance, struck) = match hit {
                Struck::Reference(target, distance) => (distance, target),
                Struck::Loose(_, distance) | Struck::Scenery(distance, ..) => (distance, 0),
                Struck::Nothing => (SHOT_RANGE, 0),
            };
            // Juste devant le mur, pour que le souffle n'y soit pas enfermé.
            let goal = std::array::from_fn(|k| eye[k] + direction[k] * (sill + (distance - STANDOFF).max(1.0)));
            self.launch(weapon.projectile, form, player, from, [0.0; 3], goal, struck);
        }
        true
    }

    /// D'où le joueur regarde, et vers où. À la troisième personne, la caméra est derrière lui.
    fn sight(&self) -> Option<([f32; 3], [f32; 3])> {
        let camera = self.renderer.as_ref()?.camera();
        Some((camera.position, camera.forward()))
    }

    /// Le lieu d'arrivée ne doit pas recevoir un coup préparé ou lancé au départ.
    /// Conserver le délai entre deux attaques et un éventuel rechargement.
    pub(crate) fn cancel_blow(&mut self) {
        self.unwind();
        self.trigger.blow = None;
        self.spent_force();
    }

    /// Un coup est parti, et le suivant attend.
    pub(crate) fn striking(&self) -> bool {
        self.trigger.cooldown > 0.0 || self.trigger.blow.is_some()
    }

    /// Le geste d'un coup puissant part. Le suivant attend qu'il soit fini.
    pub(crate) fn power_swing(&mut self, lunge: Lunge) {
        let Some((form, weapon)) = self.weapon() else { return };
        let data = self.scene.contents.clone();
        let gesture = match (self.third_person, self.vfs.clone()) {
            (true, Some(vfs)) => self.avatar.power(&vfs, &data, lunge),
            _ => self.viewmodel.power(lunge),
        };
        let (hit, length) = gesture.unwrap_or((LANDING, LANDING * 2.0));
        let hit = if hit > 0.0 { hit } else { LANDING };
        self.trigger.blow = Some(hit);
        let speed = self.scene.machine.through_perks(point::ATTACK_SPEED, 1.0, form, 0).max(0.1);
        self.trigger.cooldown = (length / speed).max(hit + 0.05);
        self.whoosh(&weapon);
    }

    /// L'arme fend l'air.
    fn whoosh(&mut self, weapon: &Weapon) {
        let sound = if weapon.sound_2d != 0 { weapon.sound_2d } else { weapon.sound_3d };
        let chest = self.chest();
        self.audio.play_at(sound, chest);
    }

    /// Joue le geste d'attaque, vu de l'intérieur ou de l'extérieur.
    fn gesture(&mut self) -> Option<(f32, f32)> {
        if self.third_person
            && let Some(vfs) = self.vfs.clone()
        {
            let data = self.scene.contents.clone();
            return self.avatar.attack(&vfs, &data);
        }
        self.viewmodel.fire()
    }

    /// Un coup de poing ou d'arme de mêlée : le geste part, et portera plus tard.
    fn swing(&mut self, form: u32, weapon: &Weapon) {
        // Un coup puissant interrompu en changeant d'arme ne prête pas sa force au suivant.
        self.spent_force();
        let (hit, _) = self.gesture().unwrap_or((LANDING, LANDING));
        let hit = if hit > 0.0 { hit } else { LANDING };
        self.trigger.blow = Some(hit);
        let pace = if weapon.shots_per_second > 0.0 { 1.0 / weapon.shots_per_second } else { 0.0 };
        let speed = self.scene.machine.through_perks(point::ATTACK_SPEED, 1.0, form, 0).max(0.1);
        // Le coup suivant attend au moins que celui-ci ait porté.
        self.trigger.cooldown = (pace / speed).max(hit + 0.05);
        self.whoosh(weapon);
    }

    /// Le geste arrive : ce qui est devant, à portée, le reçoit.
    fn land_blow(&mut self) {
        let force = self.spent_force();
        let (Some((form, weapon)), Some((eye, forward))) = (self.weapon(), self.sight()) else { return };
        if weapon.anim_type > 2 || !self.scene.machine.player().weapon_out {
            return;
        }
        let own = if weapon.reach > 0.0 { weapon.reach } else { 1.0 };
        let reach = self.scene.contents.setting("fCombatDistance", BLOW_REACH) * own;
        let feet = self.player.feet;
        let head = [feet[0], feet[1], feet[2] + self.scene.movement.eye_height * self.stature()];
        let machine = &self.scene.machine;
        let near: Vec<_> = self
            .residents()
            .into_iter()
            .filter(|(who, _)| !self.hidden.contains(who) && machine.can_target(*who))
            .collect();
        let struck = match in_front(feet, forward, reach + 2.0 * BODY_RADIUS, &near) {
            Some((who, at)) if self.clear_between(head, at) => {
                Struck::Reference(who, (at[0] - eye[0]).hypot(at[1] - eye[1]))
            }
            // Personne : une porte, une bouteille, un mur. La caméra peut être loin derrière.
            _ => {
                let behind = (eye[0] - feet[0]).hypot(eye[1] - feet[1]);
                self.trace_within(eye, forward, 0, behind + BODY_RADIUS + reach)
            }
        };
        let player = self.scene.machine.player_form();
        if let Struck::Reference(target, distance) = struck {
            println!("[Armes] Coup porté : 0x{target:08X} à {distance:.0} unités.");
            let data = self.scene.contents.clone();
            if self.scene.machine.is_dead(target) {
                self.desecrate(target, eye, forward, None, form, force);
            }
            let force = force * self.ward(target, feet);
            let damage = self.scene.machine.hit_with(target, player, form, force);
            self.scene.machine.wear_weapon();
            self.shove(target, std::array::from_fn(|k| eye[k] + forward[k] * distance), forward, form, damage);
            if damage > 0. {
                let pose = self.pose_of(&data, target, eye);
                if let Some(part) = along_ray(eye, forward, &pose) {
                    self.scene.machine.wound(target, part, damage, form, player);
                    self.maim(target, part, form);
                }
            }
        }
        // Le sang jaillit du corps, là où passe le regard, et non du bout d'un rayon qui le manque.
        self.show_impact(form, eye, forward, &struck);
        self.knock_at(&struck, eye, forward, form);
        self.apply_script_effects();
    }

    /// Ce coup touche un objet au bout de son chemin : il part, ou il se casse.
    pub(crate) fn knock_at(&mut self, struck: &Struck, eye: [f32; 3], way: [f32; 3], weapon: u32) {
        if let Struck::Reference(_, distance) | Struck::Loose(_, distance) | Struck::Scenery(distance, ..) = *struck {
            self.batter_at(std::array::from_fn(|k| eye[k] + way[k] * distance), weapon);
        }
        if let Struck::Reference(_, distance) | Struck::Loose(_, distance) = *struck {
            self.knock(struck, std::array::from_fn(|k| eye[k] + way[k] * distance), way, weapon);
        }
    }

    /// Rien de solide entre l'œil et le torse de quelqu'un.
    fn clear_between(&self, head: [f32; 3], feet: [f32; 3]) -> bool {
        let to = [feet[0] - head[0], feet[1] - head[1], feet[2] + BODY_HEIGHT * 0.6 - head[2]];
        let far = vec3_dot(to, to).sqrt();
        far < 1.0 || self.scene.solid().ray(head, normalize(to), far - 1.0).is_none()
    }

    /// Où sont les membres de `target` dans sa pose actuelle.
    fn pose_of<'a>(&mut self, data: &'a EsmContents, target: u32, eye: [f32; 3]) -> Vec<(&'a Part, [f32; 3])> {
        let body = data.resolved_actor(self.scene.machine.base_of(target)).map(|actor| actor.body_data);
        let mut pose = Vec::new();
        if let Some(parts) = body.and_then(|id| data.body_parts.get(&id))
            && let Some(cast) = self.scene.cast_here()
        {
            cast.visit_bones(eye, |who, position| {
                if who == target {
                    pose.extend(parts.iter().filter_map(|part| Some((part, position(&part.bone)?))));
                }
            });
        }
        pose
    }

    /// Écarte le regard de la dispersion de l'arme, au hasard mais de façon reproductible.
    ///
    /// `DNAM`+16 est en degrés, et c'est l'**angle total** du cône : un tir s'écarte donc d'au plus
    /// sa moitié. Le hasard vient d'un hachage de l'horloge de la machine et du rang du
    /// projectile, si bien que deux plombs d'une même cartouche ne partent pas ensemble.
    fn scatter(&self, forward: [f32; 3], spread: f32, shot: u32) -> [f32; 3] {
        if spread <= 0.0 {
            return forward;
        }
        let seed = (self.scene.machine.clock().to_bits() as u64) ^ (shot as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let mix = |x: u64| {
            let x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            let x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            ((x ^ (x >> 31)) >> 40) as f32 / (1u64 << 24) as f32
        };
        let half = (spread * 0.5).to_radians();
        let angle = half * mix(seed).sqrt();
        let turn = std::f32::consts::TAU * mix(seed.wrapping_add(1));
        // Deux axes perpendiculaires au regard.
        let up = if forward[2].abs() < 0.99 { [0.0, 0.0, 1.0] } else { [1.0, 0.0, 0.0] };
        let side = normalize(cross(forward, up));
        let lift = cross(side, forward);
        let (s, c) = angle.sin_cos();
        normalize(std::array::from_fn(|k| forward[k] * c + (side[k] * turn.cos() + lift[k] * turn.sin()) * s))
    }

    /// Ce qu'un rayon rencontre en premier : le décor, un objet, ou quelqu'un.
    fn trace(&self, eye: [f32; 3], direction: [f32; 3]) -> Struck {
        self.trace_past(eye, direction, 0)
    }

    /// Le même rayon, qui ignore quelqu'un : la balle qu'on sait l'avoir manqué.
    pub(crate) fn trace_past(&self, eye: [f32; 3], direction: [f32; 3], spared: u32) -> Struck {
        self.trace_within(eye, direction, spared, SHOT_RANGE)
    }

    pub(crate) fn trace_within(&self, eye: [f32; 3], direction: [f32; 3], spared: u32, limit: f32) -> Struck {
        // Le décor et, dehors, le relief : les deux arrêtent les balles. Le rayon contre les
        // triangles du terrain est celui d'Adamit0 (`CollisionWorld::ray_surface`).
        let ground = self.scene.relief();
        let wall = self.scene.solid().ray_surface(eye, direction, limit, ground);
        let range = wall.map_or(limit, |hit| hit.0);
        let hidden = &self.hidden;
        let mut best = self
            .scene
            .reachables()
            .shoot(eye, direction, range, &|form| form == spared || hidden.contains(&form) || !self.scene.machine.can_target(form))
            .map(|(form, distance)| (distance, form));

        // Les habitants : un cylindre debout, des pieds au sommet du crâne.
        let cast = self.scene.cast_seen();
        for (reference, feet) in self.residents() {
            // Mort à l'instant, il est encore debout jusqu'à l'image suivante.
            let there = self.scene.machine.can_target(reference)
                || self.scene.machine.is_present(reference) && cast.is_some_and(|cast| cast.stands(reference));
            if reference == spared || hidden.contains(&reference) || !there {
                continue;
            }
            // Le corps se tient là où il est dessiné, à hauteur de marche près ; on ne le cherche que pour
            // ceux que le rayon frôle.
            const LOOSE: f32 = 40.0;
            let around = [feet[0], feet[1], feet[2] - LOOSE];
            if hits_upright(eye, direction, around, BODY_RADIUS, BODY_HEIGHT + 2.0 * LOOSE).is_none() {
                continue;
            }
            let feet = [feet[0], feet[1], feet[2] - self.scene.cast_seen().map_or(0.0, |cast| cast.sag(reference))];
            if let Some(distance) = hits_upright(eye, direction, feet, BODY_RADIUS, BODY_HEIGHT) {
                if distance <= range && best.is_none_or(|(d, _)| distance < d) {
                    best = Some((distance, reference));
                }
            }
        }
        // Les morts, membre par membre.
        let nearest = best.map_or(range, |(distance, _)| distance);
        let accepts = |form| form != spared && self.corpse_visible(form);
        if let Some((form, distance, _)) = cast.and_then(|cast| cast.corpse_struck(eye, direction, nearest, accepts)) {
            best = Some((distance, form));
        }
        // Ce que rien ne nomme : la physique le connaît, et sa boîte est plus juste qu'une sphère.
        let nearest = best.map_or(range, |(distance, _)| distance);
        if let Some((body, distance)) = self.scene.loose().ray(eye, direction, nearest) {
            match self.scene.reachables().form_of(body) {
                None => return Struck::Loose(body, distance),
                Some(form) if form != spared && !hidden.contains(&form) => return Struck::Reference(form, distance),
                Some(_) => {}
            }
        }
        match (best, wall) {
            (Some((distance, form)), _) => Struck::Reference(form, distance),
            (None, Some((distance, normal, material))) => Struck::Scenery(distance, normal, material),
            (None, None) => Struck::Nothing,
        }
    }

    /// Au HUD, le nombre d'armes de jet ou « chargeur/réserve » pour les armes à feu.
    pub(crate) fn ammo_readout(&self) -> Option<String> {
        let (form, weapon) = self.weapon()?;
        if weapon.is_thrown() {
            return Some(self.scene.machine.throws_left(form).to_string());
        }
        if weapon.ammo == 0 {
            return None;
        }
        let player = self.scene.machine.player();
        let ammo = self.scene.machine.current_ammo();
        let reserve = player.inventory.get(&ammo).copied().unwrap_or(0).max(0);
        Some(format!("{}/{}", player.clip, reserve))
    }
}

/// Celui qu'un coup atteint : le mieux placé devant soi, à moins de `reach` d'un corps à l'autre. À la
/// verticale, un corps de haut suffit : on frappe ce qui est au sol comme ce qui est une marche plus haut.
fn in_front(feet: [f32; 3], forward: [f32; 3], reach: f32, near: &[(u32, [f32; 3])]) -> Option<(u32, [f32; 3])> {
    let ahead = normalize([forward[0], forward[1], 0.0]);
    near.iter()
        .filter_map(|&(who, at)| {
            let (dx, dy) = (at[0] - feet[0], at[1] - feet[1]);
            let far = dx.hypot(dy);
            // Tout contre soi, l'angle ne veut plus rien dire.
            let cos = if far > BODY_RADIUS { (dx * ahead[0] + dy * ahead[1]) / far } else { 1.0 };
            let level = (at[2] - feet[2]).abs() <= BODY_HEIGHT;
            (far <= reach && level && cos >= SWEEP.to_radians().cos()).then_some((far * (2.0 - cos), who, at))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, who, at)| (who, at))
}

/// Quand le projectile arrive, la cible peut s'être écartée. Retrouver le même cylindre
/// que pour la visée, à la marge d'arrêt près, indépendamment du rayon du souffle.
pub(crate) fn still_hit(feet: [f32; 3], at: [f32; 3]) -> bool {
    let height = at[2] - feet[2];
    let radial = (at[0] - feet[0]).hypot(at[1] - feet[1]);
    let gap = (radial - BODY_RADIUS).max(0.0).hypot(height - height.clamp(0.0, BODY_HEIGHT));
    gap <= STANDOFF + 0.01
}

/// La distance à laquelle un rayon entre dans un cylindre vertical posé sur `feet`.
fn hits_upright(eye: [f32; 3], direction: [f32; 3], feet: [f32; 3], radius: f32, height: f32) -> Option<f32> {
    // Il faut se trouver à la fois dans le disque horizontal et entre les deux
    // bases. Le premier point peut être sur le sommet, notamment vu d'un étage.
    let [dx, dy, dz] = direction;
    let [ox, oy, oz] = std::array::from_fn(|k| eye[k] - feet[k]);
    let a = dx * dx + dy * dy;
    let c = ox * ox + oy * oy - radius * radius;
    let (mut near, mut far) = (0.0_f32, f32::INFINITY);
    if a > 0.0 {
        let b = ox * dx + oy * dy;
        let disc = b * b - a * c;
        if disc < 0.0 {
            return None;
        }
        let root = disc.sqrt();
        near = near.max((-b - root) / a);
        far = (-b + root) / a;
    } else if c > 0.0 {
        return None;
    }
    if dz != 0.0 {
        let (bottom, top) = (-oz / dz, (height - oz) / dz);
        near = near.max(bottom.min(top));
        far = far.min(bottom.max(top));
    } else if !(0.0..=height).contains(&oz) {
        return None;
    }
    (near <= far).then_some(near)
}

/// Le cylindre du tir a déjà désigné la victime. On approche le membre
/// touché par l'os de visée le plus proche du rayon, sur la pose actuelle.
fn along_ray<'a>(eye: [f32; 3], dir: [f32; 3], pose: &[(&'a Part, [f32; 3])]) -> Option<&'a Part> {
    pose.iter().filter_map(|&(part, p)| {
        let v = [p[0] - eye[0], p[1] - eye[1], p[2] - eye[2]];
        let t = vec3_dot(v, dir);
        let off = [v[0] - t * dir[0], v[1] - t * dir[1], v[2] - t * dir[2]];
        let d = vec3_dot(off, off);
        (t > 0. && d.is_finite()).then_some((d, part))
    }).min_by(|a, b| a.0.total_cmp(&b.0)).map(|(_, part)| part)
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn normalize(v: [f32; 3]) -> [f32; 3] {
    let length = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt().max(1e-12);
    v.map(|x| x / length)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn using_up_a_stack_cannot_take_the_next_aid_before_redraw() {
        use std::sync::Arc;
        let mut data = EsmContents::default();
        for form in [7, 8] {
            Arc::make_mut(&mut data.magic).consumables.insert(form, Default::default());
            data.items.insert(form, crate::formats::esm::Item { kind: ItemKind::Aid, weight: 1., value: 1 });
        }
        let mut app = App::new(crate::Options::default());
        app.world_loaded = true;
        app.scene.machine = crate::game::script::Machine::load(&data);
        app.scene.contents = Arc::new(data);
        app.scene.machine.give(7, 2);
        app.scene.machine.give(8, 1);
        app.menu.go_to(crate::game::menu::Screen::Pipboy);
        app.menu.next_pipboy_tab(1);
        app.menu.open_sub_tab(2);
        assert!(app.pipboy_use());
        assert!(app.pipboy_use(), "on peut reprendre le même soin");
        assert!(!app.pipboy_use());
        assert_eq!(app.scene.machine.player().inventory.get(&8), Some(&1));
    }

    #[test]
    fn continuous_fire_keeps_the_fraction_of_a_frame_until_the_next_round() {
        for hz in [30, 60, 120, 144, 240] {
            let mut trigger = Trigger { held: true, ..Default::default() };
            trigger.after_shot(0.1, Some(1), None);
            let mut shots = 0;
            // Une demi-période de marge pour ne pas tester l'arrondi du dernier instant.
            for _ in 0..10 * hz + hz / 20 {
                if let Some(late) = trigger.elapse(1. / hz as f32, Some(1)) {
                    trigger.after_shot(0.1, Some(1), Some(late));
                    shots += 1;
                }
            }
            assert_eq!(shots, 100, "{hz} Hz");
        }
    }

    #[test]
    fn interrupted_fire_cannot_borrow_time_from_the_previous_burst() {
        for (held, weapon) in [(false, Some(1)), (true, Some(2)), (true, None)] {
            let mut trigger = Trigger { held, ..Default::default() };
            trigger.after_shot(0.1, Some(1), Some(0.03));
            assert_eq!(trigger.elapse(0.08, weapon), None);
            assert!(trigger.cooldown > 0. && trigger.burst.is_none());
        }
        let mut trigger = Trigger { held: true, ..Default::default() };
        trigger.after_shot(0.04, Some(1), Some(0.06));
        assert_eq!(trigger.elapse(0.02, Some(1)), None);
    }

    #[test]
    fn an_automatic_press_and_a_stall_do_not_grant_an_extra_shot() {
        let mut trigger = Trigger { held: true, ..Default::default() };
        trigger.after_shot(0.0625, Some(1), None);
        trigger.shot_on_press = true;
        assert_eq!(trigger.elapse(0.1, Some(1)), None);
        assert_eq!(trigger.cooldown, 0.0625);
        let late = trigger.elapse(0.09375, Some(1));
        assert_eq!(late, Some(0.0));
        trigger.after_shot(0.0625, Some(1), late);
        assert_eq!(trigger.elapse(0.03125, Some(1)), None);
    }

    #[test]
    fn impact_prefers_the_bone_on_the_ray_even_when_the_arm_is_closer_to_the_eye() {
        let head = Part { name: String::new(), bone: String::new(), root: String::new(),
            kind: 1, value: 25, health: 20, chance: 30, absolute: false, ..Default::default() };
        let arm = Part { value: 27, ..head.clone() };
        let bones = [(&arm, [50., 3., 1.]), (&head, [65., 1., 1.]), (&arm, [-1., 1., 1.])];
        let dir = [1., 0., 0.];
        assert_eq!(along_ray([1.; 3], dir, &bones), Some(&head));
        assert_eq!(along_ray([1., 3., 1.], dir, &bones), Some(&arm));
        assert_eq!(along_ray([66., 1., 1.], dir, &bones), None);
        assert_eq!(along_ray([0.; 3], dir, &[]), None);
    }

    #[test]
    fn a_melee_blow_started_before_a_door_cannot_land_on_the_other_side() {
        let mut app = App::new(crate::Options::default());
        let mut data = EsmContents::default();
        data.weapons.insert(1, Weapon { anim_type: 1, ..Default::default() });
        app.scene.machine = crate::game::script::Machine::load(&data);
        app.scene.contents = std::sync::Arc::new(data);
        app.scene.machine.equip_weapon(1);
        let door = crate::formats::esm::Teleport { door: 2, position: [4096., 0., 0.], rotation: [0.; 3] };

        app.trigger(true);
        app.trigger(false);
        assert!(app.trigger.blow.is_some());
        let delay = app.trigger.cooldown;
        app.land_at(door);
        assert!(app.trigger.blow.is_none());
        assert_eq!(app.trigger.cooldown, delay);

        app.tick_weapon(delay);
        app.trigger(true);
        app.land_at(crate::formats::esm::Teleport { position: [0.; 3], ..door });
        app.trigger(false);
        assert!(app.trigger.blow.is_none());
    }

    #[test]
    fn a_blow_takes_whoever_stands_in_front_and_close_enough() {
        let forward = normalize([1., 0., -0.6]);
        let people = [(1, [150., 0., 0.]), (2, [90., 40., 10.]), (3, [-60., 0., 0.]), (4, [100., 0., 300.])];
        assert_eq!(in_front([0.; 3], forward, 176., &people).unwrap().0, 2, "le plus proche, même un peu de côté");
        assert_eq!(in_front([0.; 3], forward, 80., &people), None);
        assert_eq!(in_front([0.; 3], [-1., 0., 0.], 80., &people).unwrap().0, 3);
        assert_eq!(in_front([0.; 3], [0., -1., 0.], 500., &people), None, "ni de côté, ni à l'étage");
        assert_eq!(in_front([0.; 3], [0., 1., 0.], 500., &[(5, [10., -3., 0.])]).unwrap().0, 5, "tout contre soi");
    }

    #[test]
    fn a_steep_shot_hits_the_end_of_the_body_before_the_ground() {
        let feet = [0., 0., 20.];
        let hit = |eye, way| hits_upright(eye, way, feet, 24., 128.);
        assert_eq!(hit([0., 0., 300.], [0., 0., -1.]), Some(152.));
        assert_eq!(hit([0., 0., -30.], [0., 0., 1.]), Some(50.));
        assert_eq!(hit([25., 0., 300.], [0., 0., -1.]), None);
        assert_eq!(hit([0., 0., 300.], [0., 0., 1.]), None);
        assert_eq!(hit([0., 0., 50.], [0., 0., -1.]), Some(0.));
        // Le rayon passe au-dessus du bord proche, entre par le haut et ressort par le côté.
        let way = normalize([1., 0., -1.]);
        let distance = hit([-50., 0., 198.], way).unwrap();
        assert!((distance - 50. * 2f32.sqrt()).abs() < 0.001);
        assert_eq!(hit([-50., 0., 258.], way), None);
    }

    #[test]
    fn a_charge_without_a_model_never_leaves_the_hand_or_the_magazine() {
        use crate::formats::esm::explosion::Charge;
        for thrown in [true, false] {
            let mut data = EsmContents::default();
            let weapon = Weapon {
                anim_type: if thrown { 10 } else { 4 }, projectile: 7, ammo: if thrown { 0 } else { 2 }, clip: 5, ammo_use: 1, ..Default::default()
            };
            data.weapons.insert(1, weapon.clone());
            data.charges.insert(7, Charge { lobbed: true, remote: true, ..Default::default() });
            data.forms_by_name.insert("weapnvdetonator".into(), 8);
            let mut app = App::new(crate::Options::default());
            app.scene.machine = crate::game::script::Machine::load(&data);
            app.scene.contents = std::sync::Arc::new(data);
            let m = &mut app.scene.machine;
            m.give(1, 1);
            m.equip_weapon(1);
            if !thrown {
                m.give(2, 5);
                assert_eq!(m.reload(), 5);
            }
            app.fire_from(1, weapon, [0.; 3], [1., 0., 0.], None);
            let m = &app.scene.machine;
            assert_eq!(m.throws_left(1), 1);
            assert_eq!(m.player().clip, if thrown { 0 } else { 5 });
            assert_eq!(m.throws_left(8), 0);
            assert!(app.charges.is_empty());
        }
    }

    #[test]
    fn a_ray_enters_an_upright_body_at_its_side() {
        let hit = hits_upright([0.0, 0.0, 100.0], [1.0, 0.0, 0.0], [500.0, 0.0, 0.0], 24.0, 128.0);
        assert!((hit.unwrap() - 476.0).abs() < 0.01);
        assert_eq!(hits_upright([0.0, 0.0, 300.0], [1.0, 0.0, 0.0], [500.0, 0.0, 0.0], 24.0, 128.0), None, "au-dessus de la tête");
        assert_eq!(hits_upright([0.0, 0.0, 100.0], [-1.0, 0.0, 0.0], [500.0, 0.0, 0.0], 24.0, 128.0), None, "dans le dos");
    }
}
