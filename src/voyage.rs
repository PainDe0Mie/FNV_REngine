//! Se rendre d'un bond dans un lieu connu, attendre, dormir : tout ce qui fait passer le temps d'un coup.
//!
//! Le jeu refuse de voyager depuis une pièce close, en l'air, trop chargé ou devant un ennemi, et le dit
//! avec ses propres phrases. À l'arrivée, il s'est écoulé le temps d'y courir. Chaque lieu désigne l'endroit
//! exact où l'on se retrouve : 182 des 189 repères de la Mojave, jusqu'à douze mille unités de leur icône.

use winit::keyboard::KeyCode;

use crate::App;
use crate::formats::esm::Standing;
use crate::game::pipboy::Hit;
use crate::game::rest::{self, Rest};
use crate::game::talk::MessageView;

/// Au-delà, un ennemi n'empêche ni de partir ni de dormir (`fHostileActorExteriorDistance`, et `Interior`).
const HOSTILE_RANGE: [f32; 2] = [3000.0, 2000.0];

/// Ce qui empêche d'attendre ou de voyager.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Hindrance {
    Fighting,
    Hostile,
    Airborne,
    Loaded,
}

impl App {
    /// Le monde dont la carte vaut ici : son nom, son lieu, et où s'y trouve le joueur. Sous un toit, c'est
    /// celui de la porte ; à Freeside, la Mojave, qui porte ses repères.
    pub(crate) fn mapped_world(&self) -> (String, u32, [f32; 3]) {
        let esm = &self.scene.contents;
        let here = self.scene.here;
        let mapped = |place: u32| {
            esm.worldspaces.iter().find(|w| w.form_id == place && w.map.is_some()).map(|w| w.editor_id.clone())
        };
        if here != 0 {
            if let Some(name) = mapped(here) {
                return (name, here, self.player.feet);
            }
            // Une cave de Zion s'ouvre sur Zion, pas sur la Mojave.
            let from = Standing { place: here, position: self.player.feet, yaw: 0.0 };
            let own = esm.worldspaces.iter().filter(|w| here >> 24 != 0 && w.form_id >> 24 == here >> 24 && w.map.is_some());
            for world in own {
                if let Some(leg) = esm.route(from, world.form_id, None).and_then(|legs| legs.last().map(|leg| leg.to)) {
                    return (world.editor_id.clone(), world.form_id, leg.position);
                }
            }
        }
        let feet = if here == 0 { self.player.feet } else { self.outdoor_feet };
        (self.opts.world.worldspace.clone(), 0, feet)
    }

    pub(crate) fn hindrance(&self) -> Option<Hindrance> {
        let machine = &self.scene.machine;
        let player = machine.player_form();
        if machine.fighters().iter().any(|&(who, target)| target == player && !machine.is_dead(who)) {
            return Some(Hindrance::Fighting);
        }
        let indoors = self.scene.here != 0 && self.scene.relief().is_none();
        let range = HOSTILE_RANGE[usize::from(indoors)];
        let near = |&(who, at): &(u32, [f32; 3])| {
            crate::hostiles::flat(at, self.player.feet) < range
                && machine.is_present(who)
                && !machine.is_dead(who)
                && machine.hostile_to_player(who)
        };
        if self.residents().iter().any(near) {
            return Some(Hindrance::Hostile);
        }
        if !self.player.on_ground && self.seated.is_none() && self.player.mode != crate::Mode::God {
            return Some(Hindrance::Airborne);
        }
        let weight: f32 = machine.player().inventory.iter()
            .filter_map(|(form, &count)| Some(machine.player().weight_of(self.scene.contents.items.get(form)?) * count as f32))
            .sum();
        (weight > self.character.carry_weight).then_some(Hindrance::Loaded)
    }

    /// Pourquoi l'on ne peut pas partir, dans les mots du jeu.
    fn travel_refusal(&self, marker: u32) -> Option<String> {
        let say = |setting: &str, usual: &str| Some(self.text(setting, usual));
        let open = self.scene.contents.markers.iter().any(|m| m.form == marker && m.open);
        if !open && !self.discoveries.visited.contains(&marker) {
            return say("sNoFastTravelUndiscovered", "Vous n'avez pas encore découvert ce lieu.");
        }
        if self.scene.machine.is_grounded() || !self.controls_allowed || self.wake.is_some() {
            return say("sNoFastTravelScriptBlock", "Déplacement rapide actuellement indisponible depuis ce lieu.");
        }
        if self.scene.here != 0 && self.scene.relief().is_none() {
            return say("sNoFastTravelCell", "Déplacement rapide impossible depuis ce lieu.");
        }
        let Some(hindrance) = self.hindrance() else {
            return self.way_to(marker).and_then(|(_, hours)| self.deadly(hours, false));
        };
        match hindrance {
            Hindrance::Fighting => say("sNoFastTravelCombat", "Déplacement rapide impossible au combat !"),
            Hindrance::Hostile => {
                say("sNoFastTravelHostileActorsNear", "Déplacement rapide impossible tant que des ennemis sont à proximité.")
            }
            Hindrance::Airborne => say("sNoFastTravelInAir", "Déplacement rapide impossible pendant un saut ou une chute."),
            Hindrance::Loaded => say("sNoFastTravelOverencumbered", "Déplacement rapide impossible en cas de surcharge."),
        }
    }

    /// En mode Hardcore, le jeu refuse ce qui ferait mourir de soif, de faim ou de fatigue. Le plugin n'a
    /// pas de phrase pour cela : la nôtre suit celle de l'aide (« Si l'une de ces actions devait
    /// entraîner votre mort, vous ne pourrez pas l'effectuer »).
    fn deadly(&self, hours: f32, asleep: bool) -> Option<String> {
        let deadly = self.scene.machine.would_perish(self.scene.sky.seconds_in(hours), asleep);
        deadly.then(|| "Action impossible : vos besoins entraîneraient votre mort.".to_string())
    }

    /// Le joueur a choisi un lieu de la carte : on lui demande s'il part, ou on lui dit pourquoi il reste.
    pub(crate) fn consider_travel(&mut self) -> bool {
        let row = self.menu.selection();
        let Some((name, marker)) = self.menu.chart.as_ref().and_then(|c| c.chosen(row)).map(|(n, f)| (n.to_string(), f)) else {
            return false;
        };
        self.menu.ask = Some(match self.travel_refusal(marker) {
            Some(text) => (0, MessageView { text, buttons: vec![self.text("sOK", "OK")], ..Default::default() }),
            None => {
                let text = format!("{} {name} ?", self.text("sTravelQuestion", "Rejoindre").trim());
                let buttons = vec![self.text("sYes", "Oui"), self.text("sNo", "Non")];
                (marker, MessageView { text, buttons, ..Default::default() })
            }
        });
        self.menu.clear_talk_hits();
        self.audio.play_interface("uimenuok");
        true
    }

    /// La touche va à la question posée sur la carte, ou choisit un lieu.
    pub(crate) fn voyage_key(&mut self, code: KeyCode) -> bool {
        let Some((_, view)) = self.menu.ask.as_mut() else {
            let confirm = matches!(code, KeyCode::Enter | KeyCode::NumpadEnter | KeyCode::Space);
            return confirm && self.world_loaded && self.menu.chart.is_some() && self.consider_travel();
        };
        match code {
            KeyCode::ArrowUp | KeyCode::KeyW => view.selected = view.selected.saturating_sub(1),
            KeyCode::ArrowDown | KeyCode::KeyS => view.selected = (view.selected + 1).min(view.buttons.len() - 1),
            KeyCode::Enter | KeyCode::NumpadEnter | KeyCode::Space | KeyCode::KeyE => self.settle_travel(true),
            KeyCode::Escape | KeyCode::Tab | KeyCode::Backspace => self.settle_travel(false),
            KeyCode::F2 => self.screenshot(),
            _ => {}
        }
        true
    }

    fn settle_travel(&mut self, chosen: bool) {
        let Some((marker, view)) = self.menu.ask.take() else { return };
        self.menu.clear_talk_hits();
        if !chosen || view.selected != 0 || marker == 0 {
            self.audio.play_interface("uimenucancel");
            return;
        }
        self.audio.play_interface("uimenuok");
        self.enter_game();
        self.travel_to(marker);
    }

    /// La souris au-dessus du Pip-Boy.
    pub(crate) fn pipboy_hover(&mut self) {
        if self.mending_hover() || self.menu.dropping.is_some() {
            return;
        }
        if let Some((_, view)) = self.menu.ask.as_mut() {
            if let Some(answer) = self.menu.talk_at(self.cursor)
                && let Some((_, view)) = self.menu.ask.as_mut()
            {
                view.selected = answer;
            }
            return;
        }
        let hit = self.menu.pipboy_at(self.cursor);
        if let Some(chart) = self.menu.chart.as_mut() {
            let pointed = match hit {
                Some(Hit::Place(i)) => Some(i),
                _ => None,
            };
            if pointed.is_some() && pointed != chart.pointed {
                self.audio.play_interface("uimenufocus");
            }
            chart.pointed = pointed;
        } else if let Some(Hit::Row(row)) = hit
            && self.menu.point_row(row)
        {
            self.audio.play_interface("uipipboyscroll");
        }
    }

    /// Un clic dans le Pip-Boy. Rend la touche à jouer à sa place, ou `None` si tout est fait.
    pub(crate) fn pipboy_click(&mut self) -> Option<KeyCode> {
        if self.mending_click() || self.dropping_click() {
            return None;
        }
        if self.menu.ask.is_some() {
            if self.menu.talk_at(self.cursor).is_some() {
                self.pipboy_hover();
                self.settle_travel(true);
            }
            return None;
        }
        match self.menu.pipboy_at(self.cursor)? {
            Hit::Row(row) => {
                self.menu.point_row(row);
                Some(KeyCode::Enter)
            }
            Hit::Sub(sub) => {
                self.menu.open_sub_tab(sub);
                self.audio.play_interface("uipipboytab");
                None
            }
            Hit::Place(_) => {
                self.pipboy_hover();
                self.consider_travel();
                None
            }
            Hit::Key('S') => Some(KeyCode::KeyS),
            Hit::Mode(mode) => {
                self.menu.point_row(mode);
                self.audio.play_interface("uipipboyselect");
                None
            }
            Hit::Key('E') => Some(KeyCode::KeyE),
            Hit::Key('A') => Some(KeyCode::KeyA),
            Hit::Key('X') => Some(KeyCode::KeyX),
            Hit::Key(_) => Some(KeyCode::KeyR),
        }
    }

    /// Où l'on arrive en partant pour ce repère, et au bout de combien d'heures.
    fn way_to(&self, marker: u32) -> Option<(Standing, f32)> {
        let contents = &self.scene.contents;
        let marker = contents.markers.iter().find(|m| m.form == marker)?;
        let place = if contents.interiors.contains_key(&marker.world) { marker.world } else { 0 };
        let at = self.scene.machine.whereabouts(marker.arrival).unwrap_or(Standing {
            place,
            position: [marker.position[0], marker.position[1], marker.height],
            yaw: 0.0,
        });
        let away = match self.scene.here == at.place {
            true => crate::hostiles::flat(self.player.feet, at.position),
            false => crate::hostiles::flat(self.outdoor_feet, at.position),
        };
        Some((at, self.scene.sky.hours_in(away / self.scene.movement.run.max(1.0))))
    }

    /// Part pour ce repère, avec ceux qui suivent.
    pub(crate) fn travel_to(&mut self, marker: u32) {
        let Some((at, hours)) = self.way_to(marker) else { return };
        println!("[Voyage] Vers {marker:08X}, {hours:.1} h.");
        if self.scene.here == at.place {
            self.company.set_out(self.retinue());
        }
        let player = self.scene.machine.player_form();
        self.move_to(player, at);
        self.skip_hours(hours);
        self.scene.machine.elapse(self.scene.sky.seconds_in(hours));
        self.auto_save();
    }

    /// Fait avancer le calendrier, et met chacun où il doit être à cette heure.
    pub(crate) fn skip_hours(&mut self, hours: f32) {
        self.scene.sky.skip(hours);
        if let Some(renderer) = &mut self.renderer {
            self.scene.sync_atmosphere(renderer);
        }
        self.scene.refresh_packages = true;
        self.commutes.arriving = true;
    }

    // --- Attendre et dormir ----------------------------------------------------------------------

    /// La touche T, un lit, ou un script. Le jeu refuse avec les mêmes raisons que pour voyager, mais ses
    /// phrases ne sont pas les mêmes selon que l'on dort ou que l'on attend.
    pub(crate) fn open_rest(&mut self, bed: u32, asleep: bool) {
        if self.talk_menu_open() || !self.menu.has_rest() {
            return;
        }
        let refusal = match (self.hindrance(), asleep) {
            (Some(Hindrance::Fighting), true) => Some(("sNoSleepCombat", "Impossible de dormir au combat.")),
            (Some(Hindrance::Fighting), false) => Some(("sNoWaitInCombat", "Impossible d'attendre au combat.")),
            (Some(Hindrance::Hostile), true) => {
                Some(("sNoSleepHostileActorsNear", "Impossible de dormir avec des ennemis à proximité."))
            }
            (Some(Hindrance::Hostile), false) => {
                Some(("sNoWaitHostilActorsNear", "Impossible d'attendre avec des ennemis à proximité."))
            }
            (Some(Hindrance::Airborne), _) => Some(("sNoWaitInAir", "Impossible d'attendre en l'air.")),
            _ if self.scene.machine.radiation_here() > 0.0 => Some(match asleep {
                true => ("sNoSleepInRadiation", "Impossible de dormir en cas d'irradiation."),
                false => ("sNoWaitInRadiation", "Impossible d'attendre en cas d'irradiation."),
            }),
            _ if !asleep && self.air().is_some() => Some(("sNoWaitUnderWater", "Impossible d'attendre sous l'eau.")),
            _ if asleep && self.scene.machine.owner_of(bed).is_some() => {
                Some(("sNoSleepInOwnedBed", "Impossible de dormir dans un lit appartenant à quelqu'un d'autre."))
            }
            _ => None,
        };
        if let Some((setting, usual)) = refusal {
            return self.tell(self.text(setting, usual));
        }
        self.menu.rest = Some(Rest::new(bed, asleep));
        self.menu.clear_talk_hits();
        self.pressed.clear();
        self.let_go();
        self.set_mouse_capture(false);
        self.audio.play_interface("uimenuok");
    }

    pub(crate) fn rest_key(&mut self, code: KeyCode) -> bool {
        let starts = matches!(code, KeyCode::Enter | KeyCode::NumpadEnter | KeyCode::Space | KeyCode::KeyW);
        let wish = self.menu.rest.as_ref().filter(|rest| starts && !rest.running()).map(|rest| (rest.hours, rest.asleep));
        if let Some(refusal) = wish.and_then(|(hours, asleep)| self.deadly(hours as f32, asleep)) {
            self.wake_up();
            self.tell(refusal);
            return true;
        }
        let Some(rest) = self.menu.rest.as_mut() else { return false };
        match code {
            KeyCode::ArrowRight | KeyCode::ArrowUp | KeyCode::KeyD => rest.adjust(1),
            KeyCode::ArrowLeft | KeyCode::ArrowDown | KeyCode::KeyA | KeyCode::KeyS => rest.adjust(-1),
            KeyCode::PageUp => rest.adjust(6),
            KeyCode::PageDown => rest.adjust(-6),
            // La touche que le bouton affiche, et celles que l'on cherche.
            KeyCode::Enter | KeyCode::NumpadEnter | KeyCode::Space | KeyCode::KeyW => {
                rest.start();
                self.audio.play_interface("uimenuok");
            }
            KeyCode::KeyE | KeyCode::Escape | KeyCode::Tab | KeyCode::Backspace => self.wake_up(),
            KeyCode::F2 => self.screenshot(),
            _ => {}
        }
        true
    }

    pub(crate) fn rest_click(&mut self) -> bool {
        let hit = self.menu.talk_at(self.cursor);
        let Some(rest) = self.menu.rest.as_mut() else { return false };
        match hit {
            Some(rest::START) => self.rest_key(KeyCode::Enter),
            Some(rest::CANCEL) => self.rest_key(KeyCode::Escape),
            _ => {
                rest.slide(self.cursor[0]);
                true
            }
        }
    }

    /// Les heures passent, une à une.
    pub(crate) fn tick_rest(&mut self, dt: f32) {
        let Some(rest) = self.menu.rest.as_mut() else { return };
        if !rest.tick(dt) {
            return;
        }
        let (bed, asleep, over) = (rest.bed, rest.asleep, rest.over());
        self.skip_hours(1.0);
        let undisturbed = self.scene.machine.pass_hour(bed, asleep, self.scene.sky.seconds_in(1.0));
        self.apply_script_effects();
        self.settle_body();
        if over || !undisturbed {
            self.wake_up();
        }
    }

    /// Referme l'écran : le temps demandé est passé, ou le joueur y renonce.
    fn wake_up(&mut self) {
        let Some(rest) = self.menu.rest.take() else { return };
        if rest.spent > 0 {
            if rest.asleep {
                self.scene.machine.rested();
                self.settle_body();
            }
            println!("[Voyage] {} heure(s) à {}.", rest.spent, if rest.asleep { "dormir" } else { "attendre" });
            self.auto_save();
        }
        self.menu.clear_talk_hits();
        self.audio.play_interface("uimenucancel");
        self.set_mouse_capture(true);
    }

    /// `SetPCSleepHours` : un script a fait dormir le joueur pendant un fondu.
    pub(crate) fn slept(&mut self, hours: u32) {
        self.skip_hours(hours as f32);
        self.scene.machine.elapse(self.scene.sky.seconds_in(hours as f32));
        self.scene.machine.sleep_off(hours as f32);
        self.scene.machine.rested();
        self.settle_body();
    }

    /// Le lit que cette référence est, si l'on peut s'y coucher.
    pub(crate) fn is_bed(&self, form: u32) -> bool {
        let contents = &self.scene.contents;
        contents.bases.get(&form).is_some_and(|base| contents.beds.contains(base))
    }
}
