//! Le rechargement du joueur. Dans une arme à répétition, seule la cartouche qui a
//! franchi le repère `Hit` a quitté le sac. On peut donc s'arrêter avant de remplir l'arme.

use super::{App, Weapon, point};
use crate::magazines::one_by_one;

#[derive(Debug)]
pub(super) struct Reload {
    weapon: u32,
    speed: f32,
    time: f32,
    step: Step,
    stop: bool,
}

#[derive(Debug)]
enum Step {
    Start,
    Open { duration: f32, hit: f32, end: f32 },
    Insert { hit: f32, end: f32 },
    Close(f32),
    Magazine(f32),
}

impl App {
    /// Le geste commence avec un chargeur vide. Les cartouches quittent
    /// leur pile au même repère que lors d'un rechargement ordinaire.
    pub(crate) fn change_ammo(&mut self) -> bool {
        if self.striking() || self.reloading() || self.player.swimming
            || self.trigger.held || self.mouse_fire || self.pad.firing()
        {
            return false;
        }
        let Some((_, weapon)) = self.weapon() else { return false };
        let machine = &mut self.scene.machine;
        let old = machine.current_ammo();
        let Some(ammo) = machine.next_ammo(&self.scene.contents) else { return false };
        if !machine.select_ammo(&self.scene.contents, ammo) {
            return false;
        }
        self.start_reload(&weapon);

        // Remplacer le nom de la cartouche précédente, jamais une autre annonce en cours.
        let names = &self.scene.contents.names;
        if let Some(name) = names.get(&ammo).filter(|s| !s.is_empty())
            && self.notice.as_ref().is_none_or(|(text, since)| {
                since.elapsed().as_secs() >= 4 || names.get(&old) == Some(text)
            })
        {
            self.notice_mood = crate::game::hud::Mood::Neutral;
            self.notice = Some((name.clone(), std::time::Instant::now()));
        }
        true
    }

    pub(super) fn start_reload(&mut self, weapon: &Weapon) {
        if self.reloading() || weapon.is_thrown() || !self.can_add_round(weapon) {
            return;
        }
        let form = self.scene.machine.player().weapon;
        let speed = self.scene.machine.through_perks(point::RELOAD_SPEED, 1., form, 0).max(0.1);
        self.trigger.reload = Some(Reload { weapon: form, speed, time: 0., step: Step::Start, stop: false });
    }

    fn can_add_round(&self, weapon: &Weapon) -> bool {
        let player = self.scene.machine.player();
        let ammo = self.scene.machine.current_ammo();
        ammo != 0 && player.clip < weapon.clip && player.inventory.get(&ammo).is_some_and(|&n| n > 0)
    }

    /// Le clic termine la cartouche en cours, puis on referme l'arme.
    pub(super) fn stop_reload(&mut self) {
        if let Some(reload) = &mut self.trigger.reload {
            reload.stop = true;
        }
    }

    /// Ouverture ou chargement, et position de lecture dans la séquence.
    pub(crate) fn reload_pose(&self) -> Option<(bool, f32)> {
        let r = self.trigger.reload.as_ref()?;
        let p = self.scene.machine.player();
        (self.playback.is_none() && p.weapon_out && p.weapon == r.weapon && !matches!(r.step, Step::Start))
            .then_some((matches!(r.step, Step::Open { .. }), r.time))
    }

    pub(super) fn tick_reload(&mut self, dt: f32) {
        let Some(mut r) = self.trigger.reload.take() else { return };
        let player = self.scene.machine.player();
        if player.weapon != r.weapon || !player.weapon_out || self.playback.is_some() {
            return;
        }
        let Some(weapon) = self.scene.contents.weapons.get(&r.weapon) else { return };
        r.time += dt * r.speed;
        loop {
            // La fraction d'image après chaque repère appartient déjà au geste suivant.
            r.step = match r.step {
                Step::Start if one_by_one(weapon.reload_anim) => {
                    // Choisir tous les repères dès l'ouverture. Un changement de vue
                    // en plein geste ne doit pas décaler l'entrée de la première cartouche.
                    let clips = if self.third_person { &self.avatar.reload } else { &self.viewmodel.reload };
                    let duration = clips.open.as_ref().map_or(0., |c| c.animation.duration());
                    let fallback = weapon.reload_time.max(0.1);
                    let (hit, end) = match &clips.load {
                        Some(c) if c.animation.duration() > 0. => (c.reload_time(true), c.animation.duration()),
                        _ => (fallback, fallback),
                    };
                    Step::Open { duration, hit, end }
                }
                Step::Start => Step::Magazine(weapon.reload_time.max(0.5 * r.speed)),
                Step::Open { duration, hit, end } if r.time >= duration => {
                    if !self.can_add_round(weapon) {
                        return;
                    }
                    r.time -= duration;
                    Step::Insert { hit, end }
                }
                Step::Insert { hit, end } if r.time >= hit => {
                    if self.scene.machine.load_rounds(1) == 0 || r.stop || !self.can_add_round(weapon) {
                        Step::Close(end)
                    } else {
                        r.time -= hit;
                        Step::Insert { hit, end }
                    }
                }
                Step::Close(end) if r.time >= end => return,
                Step::Magazine(end) if r.time >= end => return self.reload_now(),
                _ => break,
            };
        }
        self.trigger.reload = Some(r);
    }
}

#[cfg(test)]
mod tests {
    use crate::App;
    use crate::formats::esm::{EsmContents, Weapon};
    use crate::game::script::Machine;

    fn gun(code: u8, rounds: i32) -> App {
        let mut app = App::new(crate::Options::default());
        let mut data = EsmContents::default();
        let weapon = Weapon {
            anim_type: 3,
            ammo: 2,
            ammo_use: 1,
            clip: 6,
            reload_anim: code,
            reload_time: 0.625,
            ..Default::default()
        };
        data.weapons.insert(1, weapon.clone());
        data.weapons.insert(3, weapon);
        app.scene.machine = Machine::load(&data);
        app.scene.contents = std::sync::Arc::new(data);
        app.scene.machine.equip_weapon(1);
        app.scene.machine.give(2, rounds);
        app.ready_or_reload();
        app
    }

    fn with_choices(code: u8) -> App {
        use crate::formats::esm::{Item, ItemKind};
        let mut a = gun(code, 8);
        a.world_loaded = true;
        a.menu.go_to(crate::Screen::Playing);
        a.tick_weapon(5.);
        let data = std::sync::Arc::get_mut(&mut a.scene.contents).unwrap();
        data.weapons.get_mut(&1).unwrap().ammo_list = 10;
        data.form_lists.insert(10, vec![2, 4, 5]);
        for (id, name) in [(2, "A"), (4, "B"), (5, "C")] {
            data.names.insert(id, name.into());
            data.items.insert(id, Item { kind: ItemKind::Ammo, weight: 0., value: 1 });
        }
        a.scene.machine.give(1, 1);
        a.scene.machine.give(5, 3);
        a
    }

    #[test]
    fn changing_ammo_returns_the_clip_before_the_gesture_takes_the_new_rounds() {
        use crate::KeyCode::Digit2;
        let mut a = with_choices(12);
        assert_eq!(a.ammo_readout().unwrap(), "6/2");
        assert!(a.quick_key(Digit2));
        assert_eq!(a.scene.machine.current_ammo(), 5);
        assert_eq!(a.scene.machine.player().inventory[&2], 8);
        assert_eq!(a.ammo_readout().unwrap(), "0/3");
        assert!(!a.quick_key(Digit2));
        a.tick_weapon(0.6);
        assert_eq!(a.ammo_readout().unwrap(), "0/3");
        a.tick_weapon(0.1);
        assert_eq!(a.ammo_readout().unwrap(), "3/0");
        assert_eq!(a.notice.as_ref().unwrap().0, "C");
        assert!(a.scene.machine.spend(1));
        assert!(a.quick_key(Digit2));
        assert_eq!(a.notice.as_ref().unwrap().0, "A");
        a.tick_weapon(1.);
        assert_eq!(a.ammo_readout().unwrap(), "6/2");
        assert_eq!(a.scene.machine.player().inventory[&5], 2);
    }

    #[test]
    fn a_single_round_can_be_interrupted_and_resumed_without_returning_to_the_default() {
        let mut a = with_choices(20);
        a.notice = Some(("Objet reçu".into(), std::time::Instant::now()));
        assert!(a.quick_key(crate::KeyCode::Digit2));
        assert_eq!(a.notice.as_ref().unwrap().0, "Objet reçu");
        a.tick_weapon(0.75);
        assert_eq!(a.ammo_readout().unwrap(), "1/2");
        a.trigger(true);
        a.trigger(false);
        a.tick_weapon(2.);
        assert_eq!(a.ammo_readout().unwrap(), "2/1");
        a.ready_or_reload();
        a.tick_weapon(2.);
        assert_eq!(a.ammo_readout().unwrap(), "3/0");
        assert_eq!(a.scene.machine.player().inventory[&2], 8);
    }

    #[test]
    fn the_console_keeps_room_for_the_selected_rounds_on_return() {
        let mut a = with_choices(12);
        assert!(a.quick_key(crate::KeyCode::Digit2));
        a.tick_weapon(1.);
        assert_eq!(a.ammo_readout().unwrap(), "3/0");
        a.add_item_command("5", i32::MAX);
        assert_eq!(a.ammo_readout().unwrap(), "3/0");
        a.add_item_command("5", i32::MAX - 3);
        a.add_item_command("5", 1);
        a.scene.machine.equip_weapon(0);
        let player = a.scene.machine.player();
        assert_eq!((player.weapon, player.clip), (0, 0));
        assert_eq!(player.inventory[&5], i32::MAX);
        a.add_item_command("5", 1);
        a.add_item_command("5", i32::MIN);
        assert_eq!(a.scene.machine.player().inventory[&5], i32::MAX);
        a.add_item_command("5", -1);
        assert_eq!(a.scene.machine.player().inventory[&5], i32::MAX - 1);
    }

    #[test]
    fn a_busy_player_cannot_switch_ammo_or_empty_the_clip() {
        use crate::KeyCode::Digit2;
        let mut a = with_choices(12);
        a.menu.go_to(crate::Screen::Pipboy);
        assert!(!a.quick_key(Digit2));
        a.menu.go_to(crate::Screen::Playing);
        a.player.swimming = true;
        assert!(!a.quick_key(Digit2));
        a.player.swimming = false;
        a.mouse_fire = true;
        assert!(!a.quick_key(Digit2));
        a.mouse_fire = false;
        a.console.open = true;
        assert!(!a.quick_key(Digit2));
        a.console.open = false;
        a.scene.machine.set_weapon_out(false);
        assert!(!a.quick_key(Digit2));
        a.scene.machine.set_weapon_out(true);
        assert_eq!(a.ammo_readout().unwrap(), "6/2");
        assert!(!a.reloading());
        assert!(a.quick_key(Digit2));
    }

    #[test]
    fn the_hud_counts_each_round_and_the_rest_stays_in_the_bag() {
        for code in 20..=22 {
            let mut app = gun(code, 8);
            app.tick_weapon(0.6);
            assert_eq!(app.ammo_readout().unwrap(), "0/8");
            app.tick_weapon(0.1);
            assert_eq!(app.ammo_readout().unwrap(), "1/7");
            app.ready_or_reload();
            app.tick_weapon(1.2);
            assert_eq!(app.ammo_readout().unwrap(), "3/5");
            app.tick_weapon(2.);
            assert_eq!(app.ammo_readout().unwrap(), "6/2");
            assert!(!app.reloading());
        }
    }

    #[test]
    fn the_trigger_finishes_the_current_round_and_the_next_reload_keeps_it() {
        let mut app = gun(20, 5);
        app.tick_weapon(0.75);
        app.trigger(true);
        app.trigger(false);
        app.tick_weapon(2.);
        assert_eq!(app.ammo_readout().unwrap(), "2/3");
        assert!(!app.reloading());
        app.ready_or_reload();
        app.tick_weapon(2.);
        assert_eq!(app.ammo_readout().unwrap(), "5/0");
        assert!(!app.reloading());
    }

    #[test]
    fn swapping_guns_mid_reload_never_fills_the_other_gun() {
        let mut app = gun(21, 5);
        app.tick_weapon(1.);
        assert_eq!(app.ammo_readout().unwrap(), "1/4");
        app.scene.machine.equip_weapon(3);
        assert_eq!(app.reload_pose(), None);
        app.tick_weapon(1.);
        assert_eq!(app.ammo_readout().unwrap(), "0/5");
        assert!(!app.reloading());
    }

    fn gun_with_clips() -> App {
        use crate::formats::nif::Animation;
        use crate::game::animator::Clip;
        let clip = |stop| {
            let animation = Animation { stop, text_keys: vec![(0.25, "Hit".into())], ..Default::default() };
            Some(Box::new(Clip { animation, pace: 0., bones: vec![], feet: vec![] }))
        };
        let mut app = gun(20, 2);
        app.viewmodel.reload.open = clip(0.5);
        app.viewmodel.reload.load = clip(1.);
        app.trigger.reload.as_mut().unwrap().speed = 2.;
        app
    }

    #[test]
    fn switching_views_during_opening_keeps_the_first_hit() {
        let mut app = gun_with_clips();
        app.tick_weapon(0.125);
        app.toggle_view(); // Le corps n'a pas de séquence dans cet essai.
        app.tick_weapon(0.25);
        assert_eq!(app.ammo_readout().unwrap(), "1/1");
        app.tick_weapon(0.125);
        assert_eq!(app.ammo_readout().unwrap(), "2/0");
        app.tick_weapon(0.375);
        assert!(!app.reloading());
    }

    #[test]
    fn the_camera_follows_one_clock_from_opening_to_closing() {
        let mut app = gun_with_clips();
        app.tick_weapon(0.125);
        assert_eq!(app.reload_pose(), Some((true, 0.25)));
        app.tick_weapon(0.3125);
        assert_eq!(app.ammo_readout().unwrap(), "1/1");
        app.toggle_view();
        assert_eq!(app.reload_pose(), Some((false, 0.125)));
        app.tick_weapon(0.0625);
        assert_eq!(app.ammo_readout().unwrap(), "2/0");
        app.toggle_view();
        assert_eq!(app.reload_pose(), Some((false, 0.25)));
        app.tick_weapon(0.375);
        assert!(!app.reloading());
    }

    #[test]
    fn a_save_preserves_only_the_rounds_already_inserted() {
        let mut app = gun(22, 7);
        app.tick_weapon(1.5);
        app.world_loaded = true;
        app.menu.go_to(crate::game::menu::Screen::Pipboy);
        app.frame(3.);
        assert_eq!(app.ammo_readout().unwrap(), "2/5");
        let state = serde_json::to_string(&app.scene.machine.snapshot()).unwrap();
        app.tick_weapon(4.);
        app.begin_restore();
        app.scene.machine.restore(serde_json::from_str(&state).unwrap());
        app.tick_weapon(4.);
        assert_eq!(app.ammo_readout().unwrap(), "2/5");
        assert!(!app.reloading());
        app.ready_or_reload();
        app.tick_weapon(3.);
        assert_eq!(app.ammo_readout().unwrap(), "6/1");
    }

    /// R relâché recharge ; tenu, il range l'arme ; rangée, il la sort aussitôt.
    #[test]
    fn holding_the_reload_key_puts_the_weapon_away() {
        let mut app = gun(12, 8);
        app.tick_weapon(2.);
        assert!(!app.reloading() && app.scene.machine.player().weapon_out);
        app.player.mode = crate::game::player::Mode::FirstPerson;
        app.controls_allowed = true;
        app.pressed.insert(winit::keyboard::KeyCode::KeyR);
        app.press_ready();
        app.tick_weapon(0.3);
        assert!(app.scene.machine.player().weapon_out);
        app.tick_weapon(0.3);
        assert!(!app.scene.machine.player().weapon_out && !app.reloading());
        // Toujours enfoncée, elle ne la ressort pas.
        app.tick_weapon(1.);
        assert!(!app.scene.machine.player().weapon_out);
        app.pressed.clear();
        app.press_ready();
        assert!(app.scene.machine.player().weapon_out);

        app.scene.machine.give(2, 1);
        app.press_ready();
        app.tick_weapon(0.01);
        assert!(app.scene.machine.player().weapon_out);
    }

    #[test]
    fn a_detachable_magazine_still_loads_in_one_go() {
        let mut app = gun(12, 8);
        app.tick_weapon(0.6);
        assert_eq!(app.ammo_readout().unwrap(), "0/8");
        app.tick_weapon(0.1);
        assert_eq!(app.ammo_readout().unwrap(), "6/2");
        assert!(!app.reloading());
    }
}
