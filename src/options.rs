//! Entrées de StartMenu. Les options ont la priorité sur les raccourcis de pause, et chacune
//! s'applique dès qu'on la change, partie en cours comprise.

use crate::game::display::Effects;
use crate::game::menu::options::{HighRes, Input, Order, Section};
use crate::hires::{self, Install};
use crate::render::quality;
use crate::{App, KeyCode, Screen};
use std::time::{Duration, Instant};

/// Le temps de parcourir les choix d'un réglage aux flèches : on ne relit le monde que pour celui
/// sur lequel le joueur s'arrête.
const SETTLE: Duration = Duration::from_millis(300);

pub(crate) enum GraphicsChange {
    Start,
    Preset,
    Restore(Section),
    Adjust(Effects),
}

impl crate::Options {
    /// Au lancement les arguments explicites ont priorité sur les préférences.
    /// Ensuite, ne toucher qu'aux effets modifiés. Un changement de peau ne doit pas,
    /// par exemple, effacer une exposition réglée dans la console.
    pub(crate) fn apply_graphics(&mut self, r: &mut crate::render::Renderer, change: GraphicsChange, now: Effects) {
        let start = matches!(change, GraphicsChange::Start);
        let was = match change {
            GraphicsChange::Adjust(previous) => previous,
            _ => now,
        };
        let reset = |page| match change {
            GraphicsChange::Restore(open) => open == Section::Display || open == page,
            GraphicsChange::Adjust(_) => false,
            _ => true,
        };
        let light = reset(Section::Light);
        let image = reset(Section::Image);
        let exposure_changed = (image && !matches!(change, GraphicsChange::Preset)) || was.exposure != now.exposure;
        let percent = |n: u16| f32::from(n) / 100.0;
        if light || was.shadows != now.shadows {
            if !start {
                self.shadows = None;
            }
            r.set_sun_shadows(self.shadows.unwrap_or(now.shadows));
        }
        if light || was.lamps != now.lamps {
            r.set_lamp_shadows(now.lamps && !(start && self.shadows == Some(0)));
        }
        if light || was.ao != now.ao {
            let strength = self.ao.take().unwrap_or_else(|| percent(now.ao));
            let debug = if start { self.ao_debug } else { r.ambient_occlusion().1 };
            r.set_ambient_occlusion(strength, debug);
        }
        if exposure_changed || image || was.bloom != now.bloom {
            let (mut exposure, mut bloom) = r.tonemap();
            if exposure_changed {
                exposure = self.expo.take().unwrap_or_else(|| percent(now.exposure));
            }
            if image || was.bloom != now.bloom {
                bloom = self.bloom.take().unwrap_or_else(|| percent(now.bloom));
            }
            r.set_tonemap(exposure, bloom);
        }
        if reset(Section::Distance) || was.wind != now.wind {
            r.set_wind(self.vent.take().unwrap_or_else(|| percent(now.wind)));
        }
        if reset(Section::Distance) || was.sky != now.sky {
            r.sky_mode = self.sky_mode.take().unwrap_or(now.sky);
        }
        if reset(Section::Detail) || was.skin != now.skin {
            r.skin_quality = now.skin;
        }
        if light || was.air != now.air {
            r.set_air(now.air);
        }
        if light || was.bounce != now.bounce {
            r.set_bounce(now.bounce);
        }
        if light || was.reflections != now.reflections {
            r.reflections = now.reflections;
        }
        if reset(Section::Detail) || was.normals != now.normals {
            r.normal_maps = now.normals;
        }
        if reset(Section::Detail) || was.materials != now.materials {
            r.materials = now.materials;
        }
    }
}

impl App {
    /// Même accès aux rubriques par `--menu`, en fenêtre et en capture.
    pub(crate) fn open_requested_screen(&mut self, screen: Screen) {
        self.menu.go_to(screen);
        if screen == Screen::Loading {
            self.menu.preview_loading(&self.game_data);
        }
        if self.opts.menu_page != crate::MenuPage::Root {
            self.menu.open_page(self.opts.menu_page);
        }
        if self.opts.screenshot.is_some() {
            self.menu.advance(self.opts.advance);
        }
        if let Some(section) = self.opts.section
            && (!self.menu.has_options() || !self.menu.options.open(section))
        {
            eprintln!("[Options] Rubrique indisponible dans le XML de StartMenu.");
        }
    }

    pub(crate) fn save_options(&mut self) {
        if self.opts.headless() {
            return;
        }
        let options = &mut self.menu.options;
        for (name, result) in [
            ("des volumes", options.volumes.save()),
            ("des commandes", options.controls.save()),
            ("de l’affichage", options.display.save()),
        ] {
            if let Err(e) = result {
                let message = format!("Enregistrement {name} impossible ({e}).");
                eprintln!("[Options] {message}");
                self.console.print(message);
            }
        }
    }

    /// Même un essai ponctuel applique le réglage au rendu en cours.
    pub(crate) fn keep_display(&mut self) {
        let display = &mut self.menu.options.display;
        if let Some(renderer) = self.renderer.as_mut() {
            renderer.set_display(display.current);
        }
        if !self.opts.headless()
            && let Err(e) = display.save()
        {
            self.console.print(format!("Réglage non enregistré : {e}"));
        }
    }

    pub(crate) fn option_input(&mut self, input: Input) {
        let options = &mut self.menu.options;
        if input == Input::Select && options.testing_pad() {
            self.pad.test(options.controls.current.pad);
            return;
        }
        // Une direction tenue dans la question ne doit plus régler la ligne en dessous.
        if options.question().is_some() {
            use KeyCode::*;
            for (code, held) in &mut self.local_keys {
                if matches!(code, ArrowUp | ArrowDown | ArrowLeft | ArrowRight | KeyW | KeyS | KeyA | KeyD) {
                    *held = false;
                }
            }
        }
        let previous = options.volumes.current;
        let mouse = options.controls.current;
        let display = options.display.current;
        let editing = options.editing();
        options.hardcore = self.world_loaded.then(|| self.scene.machine.player().hardcore);
        let hardcore = options.hardcore;
        let preset = options.choosing_preset() && matches!(input, Input::Select | Input::Adjust(_));
        let restore = options.graphics_defaults(input);
        options.input(input);
        // Rétablir les réglages peut couper les gâchettes sans quitter « Test manette ».
        let pad = options.controls.current.pad;
        if pad.adaptive != mouse.pad.adaptive || pad.rumble != mouse.pad.rumble {
            self.pad.stop();
        }
        if let Some(on) = options.hardcore.filter(|_| options.hardcore != hardcore) {
            self.scene.machine.set_hardcore(on);
            self.audio.play_interface("uimenuprevnext");
        }
        let changed = options.volumes.current != previous;
        if changed {
            self.audio.set_levels(options.volumes.current);
        }
        if restore.is_some() || options.display.current != display {
            self.scene.machine.set_dismemberment(options.display.current.dismemberment);
            // La ligne de commande valait pour le lancement, le menu a le dernier mot.
            if preset || matches!(restore, Some(Section::Display | Section::Detail)) || options.display.current.models != display.models {
                self.opts.models = None;
            }
            self.chosen_at = Some(Instant::now());
            if let Some(renderer) = self.renderer.as_mut() {
                renderer.set_display(options.display.current);
                let change = match restore {
                    Some(page) => GraphicsChange::Restore(page),
                    None if preset => GraphicsChange::Preset,
                    None => GraphicsChange::Adjust(display.effects),
                };
                self.opts.apply_graphics(renderer, change, options.display.current.effects);
            }
        }
        if changed || options.controls.current != mouse || options.display.current != display {
            self.audio.play_interface("uimenuprevnext");
        }
        if editing && !options.editing() {
            self.save_options();
        }
        match input {
            Input::Back => self.audio.play_interface("uimenucancel"),
            Input::Select if !editing => self.audio.play_interface("uimenuok"),
            Input::Move(_) => self.audio.play_interface("uimenufocus"),
            _ => {}
        }
    }

    /// L'installation des textures haute résolution : l'ordre donné dans les options, l'avancement
    /// affiché, puis la mise en place sans quitter la partie.
    pub(crate) fn tick_high_res(&mut self) {
        let Some(dir) = crate::preferences::directory().filter(|_| self.opts.with_packs && !self.opts.headless()) else {
            // Sans packs, rien à proposer.
            self.menu.options.high_res = HighRes { installed: u32::MAX, progress: None };
            return;
        };
        match self.menu.options.take_order() {
            Some(Order::Install(level)) => self.install = Install::start(&dir, level),
            Some(Order::Stop) => {
                if let Some(install) = self.install.take() {
                    install.abandon();
                }
            }
            None => {}
        }
        if let Some(done) = self.install.as_mut().and_then(Install::finished) {
            self.install = None;
            match done {
                Ok(level) => {
                    hires::tidy(&dir, level);
                    if let (Some(vfs), Some(packs)) = (&self.vfs, self.opts.packs()) {
                        vfs.mount_packs(&packs);
                        self.scene.street.pack_changed();
                    }
                    if let Some(renderer) = self.renderer.as_mut() {
                        renderer.textures.reread();
                    }
                    self.console.print("Textures haute résolution installées.".to_owned());
                }
                Err(error) => {
                    eprintln!("[Textures] Installation interrompue : {error}.");
                    self.console.print(format!("Textures haute résolution : {error}."));
                    self.menu.options.report(&error);
                }
            }
        }
        if self.menu.options.active() || self.install.is_some() {
            self.menu.options.high_res =
                HighRes { installed: hires::installed(&dir), progress: self.install.as_ref().map(Install::percent) };
        }
    }

    /// Reprend une installation que la fermeture du jeu avait coupée.
    pub(crate) fn resume_high_res(&mut self) {
        if self.opts.with_packs && !self.opts.headless()
            && let Some(dir) = crate::preferences::directory()
            && let Some(level) = hires::pending(&dir)
        {
            self.install = Install::start(&dir, level);
        }
    }

    /// Amène les modèles et les textures déjà chargés à la qualité choisie, un peu par image, même
    /// en pause. `wait` finit tout d'un coup : c'est ce que veut une capture.
    pub(crate) fn tick_quality(&mut self, wait: bool) {
        if !self.world_loaded || !wait && self.chosen_at.is_some_and(|at| at.elapsed() < SETTLE) {
            return;
        }
        let budget = if self.menu.screen.world_runs() { quality::PLAYING } else { quality::PAUSED };
        let budget = (!wait).then_some(budget);
        let level = self.opts.models.unwrap_or(self.menu.options.display.current.models);
        if crate::render::face::detail() != level {
            crate::render::face::set_detail(level);
            // Le corps et les bras du joueur se rhabillent à la prochaine image où on les voit.
            (self.avatar_built, self.viewmodel_built) = (None, None);
        }
        let Some(renderer) = self.renderer.as_mut() else { return };
        renderer.hold_memory();
        let contents = self.scene.contents.clone();
        while let Some(location) = renderer.stale_models(level) {
            let mut cast = match location {
                0 => self.scene.cast.as_mut().map(|cast| (cast, &self.scene.collision)),
                _ => {
                    let room = self.scene.interiors.values_mut().find(|room| room.location == location);
                    room.and_then(|room| Some((room.cast.as_mut()?, &room.collision)))
                }
            };
            let changed = renderer.refine_models(&contents, location, level, cast.as_mut().map(|(cast, _)| &mut **cast), budget);
            // En pause personne n'anime la scène : la rejouer sur place montre les nouveaux corps.
            if changed && let Some((cast, solid)) = cast {
                cast.animate(renderer, solid, renderer.camera().position, self.scene.sky.hour(), 0.0);
            }
            if !wait {
                break;
            }
        }
        if renderer.prepare_textures() {
            let changed = renderer.textures_changed();
            let done = renderer.renew_textures(&contents, budget);
            // Les nuages et la lune ne passent pas par le cache. Après, une fois la qualité adoptée.
            if changed && let Some(vfs) = &self.vfs {
                renderer.load_sky(vfs, &self.scene.sky);
            }
            if done {
                let rooms = self.scene.interiors.values_mut().filter_map(|room| room.cast.as_mut());
                renderer.finish_textures(self.scene.cast.iter_mut().chain(rooms), &mut self.avatar, &mut self.viewmodel);
            }
        }
    }

    pub(crate) fn option_key(&mut self, code: KeyCode, repeat: bool) {
        let input = match code {
            _ if repeat && self.menu.options.question().is_some() => return,
            KeyCode::ArrowUp | KeyCode::KeyW => Input::Move(-1),
            KeyCode::ArrowDown | KeyCode::KeyS => Input::Move(1),
            KeyCode::ArrowLeft | KeyCode::KeyA => Input::Adjust(-1),
            KeyCode::ArrowRight | KeyCode::KeyD => Input::Adjust(1),
            _ if repeat => return,
            KeyCode::Escape | KeyCode::Tab => Input::Back,
            KeyCode::Enter | KeyCode::NumpadEnter | KeyCode::Space => Input::Select,
            KeyCode::KeyR => Input::Defaults,
            KeyCode::F2 => return self.screenshot(),
            _ => return,
        };
        self.option_input(input);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Options, formats::ini::Ini, preferences::Profile};
    use std::{fs, time::SystemTime};

    #[test]
    fn headless_display_settings_never_reach_the_player_profile() {
        let stamp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("rengine-display-{}-{stamp}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("Display.ini");
        let original = "[Display]\r\niModelDetail=0\r\n";
        fs::write(&path, original).unwrap();
        let mut app = App::new(Options::default());
        app.menu.options.display = Profile::from_path(&Ini::default(), Some(path.clone()));
        app.menu.options.display.current.models = 1;
        for mode in 0..4 {
            app.opts = Options::default();
            match mode {
                0 => app.opts.bench = Some(1),
                1 => app.opts.screenshot = Some("vue.png".into()),
                2 => app.opts.saves.save = Some("essai.sav".into()),
                _ => app.opts.saves.export = Some("essai.fos".into()),
            }
            app.keep_display();
            app.save_options();
            assert_eq!(fs::read_to_string(&path).unwrap(), original);
            assert_eq!(app.menu.options.display.current.models, 1);
        }
        app.opts = Options::default();
        app.keep_display();
        assert!(fs::read_to_string(&path).unwrap().contains("iModelDetail=1"));
        fs::remove_file(path).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
