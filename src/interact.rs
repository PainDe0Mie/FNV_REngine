//! La touche E : ce qui s'ouvre, ce qui résiste, ce qu'on fouille.
//!
//! Une activation passe par trois mains, dans cet ordre. Le **script** de l'objet d'abord, qui peut
//! tout interdire ; puis la **serrure**, qui demande une clé, une épingle et du talent, ou un mot
//! de passe ; et enfin ce que le moteur fait **par défaut** pour chaque famille d'objets : pousser
//! une porte, franchir un seuil, soulever un couvercle, s'asseoir, allumer un terminal, ramasser.
//!
//! L'invite du réticule suit la même logique, si bien que ce qu'on lit est ce que E fera :
//! « Ouvrir » devient « Fermer » devant une porte ouverte, « Crocheter » devant une serrure,
//! « Voler » devant le bien d'autrui.

use crate::render::camera::SceneLight;
use std::collections::HashMap;

use winit::keyboard::KeyCode;

use crate::App;
use crate::formats::esm::{ItemKind, Lock};
use crate::game::activate::{Activatable, STRAY_BODY, Target};
use crate::game::container::{Exchange, Wish};
use crate::game::script::{Effect, stat};
use crate::render::fixtures::Fixtures;

/// Longueur du plus grand battant qu'on cherche au-delà de la portée du bras.
const LEAF: f32 = 160.0;

/// Rangs de « Crochetage » et de « Science » dans [`crate::game::character::SKILLS`].
const LOCKPICK: usize = 4;
const SCIENCE: usize = 8;

/// Portée de la main d'un habitant sur une porte, et distance à laquelle il la laisse se refermer.
const DOOR_REACH: f32 = 110.0;
const DOOR_CLEAR: f32 = 190.0;
/// La hauteur d'une poignée : un mètre.
pub(crate) const HANDLE: f32 = 70.0;
/// Les habitants plus loin du joueur ne poussent pas les portes : on ne le verrait pas.
const DOOR_WITNESS: f32 = 4_000.0;

/// Les portes que les habitants tiennent ouvertes, et la dernière position de chacun d'eux.
#[derive(Default)]
pub(crate) struct Doormen {
    clock: f32,
    held: Vec<u32>,
    last: HashMap<u32, [f32; 3]>,
}

fn apart(a: [f32; 3], b: [f32; 3]) -> f32 {
    (0..3).map(|k| (a[k] - b[k]).powi(2)).sum::<f32>().sqrt()
}

impl crate::Scene {
    /// Les pièces mobiles du lieu où se tient le joueur, et le décor qu'elles déplacent.
    /// Ce que le joueur a sous la main. Une porte se vise par son battant : son origine est sur ses
    /// gonds, à soixante unités du milieu qu'on regarde. Ouverte, elle ne se vise plus que par lui,
    /// où qu'il soit — son embrasure est vide.
    pub(crate) fn reach_for(
        &self,
        eye: [f32; 3],
        forward: [f32; 3],
        hidden: &dyn Fn(u32) -> bool,
    ) -> Option<Target> {
        let (reachables, fixtures) = (self.reachables(), self.fixtures());
        let ajar = |form| (self.machine.is_open(form) || self.ajar == Some(form)) && fixtures.is_solid(form);
        let reach = reachables.reach();
        // Le décor arrête le regard : on n'ouvre pas le coffre de la pièce d'à côté.
        let wall = self.solid().ray_surface(eye, forward, reach, self.relief()).map_or(f32::INFINITY, |hit| hit.0);
        let mut found = reachables.aim_past(eye, forward, &|form| hidden(form) || ajar(form), wall, &|body| self.pose_of(body));
        fixtures.near(eye, reach + LEAF, &mut |form| {
            let Some(item) = reachables.get(form).filter(|item| item.is_door() && !hidden(form)) else { return };
            if let Some(distance) = fixtures.struck(form, eye, forward, reach, self.solid())
                && found.as_ref().is_none_or(|target| distance < target.distance)
            {
                found = Some(reachables.target(item, distance));
            }
        });
        found
    }

    /// Le milieu de ce qu'on voit d'un objet du lieu, et sa demi-largeur.
    pub(crate) fn middle_of(&self, form: u32) -> Option<([f32; 3], f32)> {
        self.reachables().middle(form, &|body| self.pose_of(body))
    }

    /// La pose d'un corps que l'on vise, qu'il soit posé par le plugin ou jeté par le joueur.
    fn pose_of(&self, body: u32) -> Option<[[f32; 4]; 4]> {
        let physics = self.loose();
        match body & STRAY_BODY {
            0 => (!physics.is_retired(body)).then(|| physics.model_matrix(body)),
            _ => Some(self.strays().pose(body & !STRAY_BODY)),
        }
    }

    /// Regarde chaque objet du lieu depuis seize côtés, et dit ceux que le réticule ne trouve jamais. C'est
    /// l'essai qui remplace cent captures.
    pub(crate) fn check_aim(&self, hidden: &dyn Fn(u32) -> bool) -> (usize, usize, Vec<String>) {
        const EYES: f32 = 118.0;
        let (reachables, solid, ground) = (self.reachables(), self.solid(), self.relief());
        let (mut found, mut buried, mut missed) = (0, 0, Vec::new());
        for form in reachables.forms().filter(|&form| !hidden(form)) {
            let Some((middle, half)) = self.middle_of(form) else { continue };
            let (mut seen, mut instead) = (0, HashMap::new());
            let hit = (0..48).any(|i| {
                let (s, c) = (i as f32 * std::f32::consts::FRAC_PI_8).sin_cos();
                let away = half.min(70.0) + [30.0, 55.0, 15.0][i / 16];
                let above = [middle[0] + c * away, middle[1] + s * away, middle[2] + 20.0];
                let Some((fall, ..)) = solid.ray_surface(above, [0.0, 0.0, -1.0], 220.0, ground) else { return false };
                let eye = [above[0], above[1], above[2] - fall + EYES];
                let to: [f32; 3] = std::array::from_fn(|k| middle[k] - eye[k]);
                let far = to.iter().map(|x| x * x).sum::<f32>().sqrt();
                if far - half > reachables.reach() || solid.ray(eye, to.map(|x| x / far), far - half - 12.0).is_some() {
                    return false;
                }
                seen += 1;
                let target = self.reach_for(eye, to.map(|x| x / far), hidden);
                let form_of = target.as_ref().map_or(0, |t| t.form);
                *instead.entry(form_of).or_insert(0) += 1;
                form_of == form
            });
            match (hit, seen) {
                (true, _) => found += 1,
                (_, 0) => buried += 1,
                _ => {
                    let item = reachables.get(form).unwrap();
                    let kind = String::from_utf8_lossy(&item.kind).into_owned();
                    missed.push(format!("{form:08X} {kind} {} ({seen} essais, à la place : {instead:X?})", item.name));
                }
            }
        }
        (found, buried, missed)
    }

    pub(crate) fn fixtures(&self) -> &Fixtures {
        match self.interiors.get(&self.here) {
            Some(mounted) => &mounted.fixtures,
            None => &self.fixtures,
        }
    }

    /// Remet les portes et les couvercles d'un lieu dans l'état de la partie.
    pub(crate) fn settle_fixtures(&mut self, cell: u32, renderer: &mut crate::Renderer) {
        let groups = self.machine.settled_groups();
        match self.interiors.get_mut(&cell) {
            Some(mounted) => mounted.fixtures.restore(&groups, renderer, &mut mounted.collision),
            None => self.fixtures.restore(&groups, renderer, &mut self.collision),
        }
    }

    pub(crate) fn settle_all_fixtures(&mut self, renderer: &mut crate::Renderer) {
        let cells: Vec<u32> = std::iter::once(0).chain(self.interiors.keys().copied()).collect();
        for cell in cells {
            self.settle_fixtures(cell, renderer);
        }
    }

    /// Montre et cache ce que les scripts ont montré et caché dans un lieu : tout, ou la seule
    /// référence `only`.
    pub(crate) fn settle_props(&mut self, place: u32, only: Option<u32>, renderer: &mut crate::Renderer) {
        let (machine, vistas, around) = (&self.machine, &self.contents.vistas, &self.around);
        let (props, collision, fixtures, physics) = match self.interiors.get_mut(&place) {
            Some(m) => (&mut m.props, &mut m.collision, &mut m.fixtures, &mut m.physics),
            None => (&mut self.props, &mut self.collision, &mut self.fixtures, &mut self.physics),
        };
        let mut set = crate::render::props::Set { renderer, collision, fixtures, physics };
        props.settle(only, &|form| machine.is_present(form) && vistas.shows(form, around), &mut set);
    }

    /// Pose ailleurs un morceau du décor. Voir [`Props::put`].
    ///
    /// [`Props::put`]: crate::render::props::Props::put
    pub(crate) fn put_prop(&mut self, form: u32, at: &crate::formats::esm::Standing, renderer: &mut crate::Renderer) -> bool {
        let (props, collision, fixtures, physics) = match self.interiors.get_mut(&at.place) {
            Some(m) => (&mut m.props, &mut m.collision, &mut m.fixtures, &mut m.physics),
            None => (&mut self.props, &mut self.collision, &mut self.fixtures, &mut self.physics),
        };
        let mut set = crate::render::props::Set { renderer, collision, fixtures, physics };
        props.put(form, at.position, at.yaw, &mut set)
    }

    /// De même pour toutes les pièces montées et pour le dehors.
    pub(crate) fn settle_all_props(&mut self, only: Option<u32>, renderer: &mut crate::Renderer) {
        let places: Vec<u32> = std::iter::once(0).chain(self.interiors.keys().copied()).collect();
        for place in places {
            self.settle_props(place, only, renderer);
        }
    }

    /// Montre ce qu'on ne voit que de l'endroit où l'on est, et cache le reste. Voir [`Vistas`].
    ///
    /// [`Vistas`]: crate::formats::esm::vistas::Vistas
    pub(crate) fn look_around(&mut self, world: u32, at: [f32; 3], renderer: &mut crate::Renderer) {
        let around = self.contents.vistas.around(world, at);
        if around == self.around {
            return;
        }
        let changed = self.contents.vistas.changed(&self.around, &around);
        self.around = around;
        for form in changed {
            self.settle_all_props(Some(form), renderer);
        }
    }

    /// Les lumières allumées d'un lieu.
    pub(crate) fn lights_of(&self, place: u32) -> Vec<SceneLight> {
        let lights = self.interiors.get(&place).map_or(&self.lights, |mounted| &mounted.lights);
        let moved = self.machine.posts();
        let here = lights.iter().filter(|light| self.machine.is_present(light.form));
        // Un script déplace une lampe comme le reste : elle éclaire de là où il l'a mise.
        here.map(|light| moved.get(&light.form).map_or(*light, |at| SceneLight { position: at.position, ..*light })).collect()
    }

    /// Joue une séquence là où se trouve la référence. Ailleurs que sous les yeux du joueur, elle
    /// prend directement sa pose finale. Rend `true` si le joueur peut la voir bouger.
    fn play_group(&mut self, form: u32, group: &str, renderer: &mut crate::Renderer) -> bool {
        let here = self.here;
        if here != 0 && self.fixtures.has(form, group) {
            self.fixtures.settle(form, group, renderer, &mut self.collision);
        }
        for (&cell, mounted) in &mut self.interiors {
            if cell != here && mounted.fixtures.has(form, group) {
                mounted.fixtures.settle(form, group, renderer, &mut mounted.collision);
            }
        }
        match self.interiors.get_mut(&here) {
            Some(mounted) => mounted.fixtures.play(form, group),
            None => self.fixtures.play(form, group),
        }
    }
}

impl App {
    /// Une ligne en haut à gauche, à la suite des autres.
    pub(crate) fn tell(&mut self, text: String) {
        self.console.print(text.clone());
        self.script_notices.push(text);
    }

    pub(crate) fn text(&self, setting: &str, fallback: &str) -> String {
        self.scene.contents.text(setting, fallback).to_string()
    }

    // --- L'invite ------------------------------------------------------------------------------

    /// Accorde l'invite à l'état de ce qu'elle désigne.
    pub(crate) fn qualify_target(&mut self) {
        let Some(mut target) = self.aimed.take() else { return };
        let Some(item) = self.scene.reachables().get(target.form).cloned() else {
            self.aimed = Some(target);
            return;
        };
        let machine = &self.scene.machine;
        let stolen = machine.owner_of(item.form).is_some();
        let locked = machine.lock_of(item.form);
        target.crime = stolen
            && match locked {
                Some(lock) => !machine.has(lock.key),
                None => item.is_portable() || &item.kind == b"CONT",
            };
        let esm = &self.scene.contents;
        let mut detail = String::new();
        if let Some(lock) = locked {
            if machine.has(lock.key) {
                target.verb = esm.text("sHUDUseKey", "Utiliser clé").into();
            } else if &item.kind != b"TERM" {
                if !lock.needs_key() {
                    target.verb = esm.text("sPick", "Crocheter").into();
                }
                detail = level_name(esm, lock);
            } else if !lock.needs_key() {
                detail = level_name(esm, lock);
            } else {
                detail = esm.text("sLocked", "Verrouillé(e)(s)").into();
            }
        } else {
            match &item.kind {
                b"DOOR" if self.scene.ajar == Some(item.form)
                    || item.teleport.is_none() && item.verb.is_none() && machine.is_open(item.form) => {
                    target.verb = esm.text("sCloseButton", "Fermer").into();
                }
                b"CONT" => {
                    if stolen {
                        target.verb = esm.text("sSteal", "Voler").into();
                    }
                    if machine.is_emptied(item.form) {
                        detail = esm.text("sEmpty", "[VIDE]").into();
                    }
                }
                _ if item.is_portable() && stolen => target.verb = esm.text("sSteal", "Voler").into(),
                _ => {}
            }
        }
        if !detail.is_empty() {
            let detail = detail.trim_matches(['[', ']']);
            target.name = format!("{} [{detail}]", target.name).trim_start().to_string();
        }
        target.prompt = format!("{} {}", target.verb, target.name);
        self.aimed = Some(target);
    }

    // --- Le geste par défaut -------------------------------------------------------------------

    /// Ce que fait le moteur quand aucun script ne l'en empêche. `form` est ce que le joueur active.
    pub(crate) fn use_default(&mut self, form: u32) {
        // Quelqu'un : on lui parle, ou on le fouille.
        if self.open_wheel(form) || self.pick_pocket(form) || self.talk_to(form) || self.search_body(form) {
            return;
        }
        if self.scene.machine.can_target(form) && self.scene.machine.limp(form).is_some() {
            let contents = &self.scene.contents;
            let name = self.scene.machine.known_as(form).unwrap_or_default();
            let text = format!("{name} {}", contents.text("sNoTalkUnConscious", "est inconscient(e).").trim());
            return self.tell(text);
        }
        let Some(item) = self.scene.reachables().get(form).cloned() else { return };
        if !self.pass_lock(&item) {
            return;
        }
        match &item.kind {
            b"TERM" => self.open_terminal(form),
            b"TACT" => self.call_through(form),
            b"FURN" if self.is_bed(form) => self.open_rest(form, true),
            b"FURN" => self.sit_on(form, item.position),
            _ if item.is_portable() => {
                let owner = self.scene.machine.owner_of(form);
                self.pick_up(form, item.item, item.count, item.position);
                if let Some(owner) = owner {
                    self.scene.machine.report_theft(owner, &[(item.item, item.count.max(1))]);
                    self.apply_script_effects();
                }
            }
            b"CONT" => {
                let owner = self.scene.machine.owner_of(form);
                self.open_container(Exchange::new(form, item.name.clone(), Vec::new(), owner));
            }
            b"DOOR" if item.teleport.is_none() => self.push_door(&item),
            _ if item.teleport.is_some_and(|teleport| self.push_passage(&item, teleport)) => {}
            _ => {
                // Le son d'abord : il se déclenche là où la porte est, pas là où l'on arrive.
                self.audio.play_at(item.open_sound, item.position);
                if let Some(teleport) = item.teleport {
                    self.scene.machine.lidded(form, true);
                    self.cross(teleport);
                }
            }
        }
    }

    /// Un interphone : on parle à celui qu'un script a mis au bout du fil, où qu'il soit.
    fn call_through(&mut self, device: u32) {
        let speaker = self.scene.machine.voice_behind(device);
        let player = self.scene.machine.player_form();
        if !self.scene.machine.is_dead(speaker) && self.converse(speaker, player, 0) {
            self.apply_script_effects();
        }
    }

    fn open_terminal(&mut self, form: u32) {
        let contents = self.scene.contents.clone();
        if !self.talk_menu_open() && self.menu.open_terminal(&contents, &mut self.scene.machine, form) {
            self.pressed.clear();
            self.set_mouse_capture(false);
        } else {
            self.tell("Terminal inaccessible".into());
        }
    }

    /// Une porte sans destination : elle s'ouvre, ou se referme.
    fn push_door(&mut self, item: &Activatable) {
        let fixtures = self.scene.fixtures();
        if fixtures.is_moving(item.form) {
            return;
        }
        // Une porte sans séquence est un décor en forme de porte : elle fait son bruit, sans plus.
        let open = !self.scene.machine.is_open(item.form);
        if !fixtures.has(item.form, group_of(open)) {
            self.audio.play_at(item.open_sound, item.position);
            return;
        }
        self.scene.machine.set_open(item.form, open);
        self.apply_script_effects();
    }

    // --- Les serrures --------------------------------------------------------------------------

    /// La serrure laisse-t-elle passer ? Sinon, dit pourquoi, ou propose de la forcer.
    fn pass_lock(&mut self, item: &Activatable) -> bool {
        let machine = &self.scene.machine;
        let Some(lock) = machine.lock_of(item.form) else { return true };
        if machine.has(lock.key) {
            let key = self.scene.contents.names.get(&lock.key).cloned().unwrap_or_default();
            self.release(item);
            self.tell(self.text("sOpenWithKey", "Déverrouillage avec %s.").replace("%s", &key));
            self.audio.play_named_at("UILockpickingUnlock", item.position);
            return true;
        }
        let terminal = &item.kind == b"TERM";
        let skill = self.current.skills[if terminal { SCIENCE } else { LOCKPICK }];
        let refusal = if terminal {
            if lock.needs_key() || machine.lock_is_broken(item.form) {
                Some(self.text("sTerminalLocked", "Impossible de pirater cet ordinateur."))
            } else if skill < lock.level {
                Some(
                    self.text("sHackIneligible", "Une compétence en %s de %d est requise pour pirater ce terminal.")
                        .replace("%s", self.scene.contents.actor_value("AVScience", "Sciences"))
                        .replace("%d", &lock.level.to_string()),
                )
            } else {
                None
            }
        } else if lock.needs_key() {
            Some(self.text("sImpossibleLock", "Cette serrure ne peut pas être crochetée. L'ouvrir nécessite une clé."))
        } else if machine.lock_is_broken(item.form) {
            Some(self.text("sLockBroken", "La serrure a été cassée."))
        } else if skill < lock.level {
            Some(
                self.text("sLockpickSkillTooLow", "Il vous faut une capacité de crochetage de %d pour crocheter cette serrure.")
                    .replace("%d", &lock.level.to_string()),
            )
        } else if self.pins() == 0 {
            Some(self.text("sNoLockPick", "Vous n'avez pas d'épingle à cheveux."))
        } else {
            None
        };
        match refusal {
            Some(reason) => {
                self.tell(reason);
                self.audio.play_named_at(if terminal { "UIHackingPassBad" } else { "DRSLocked" }, item.position);
            }
            None if terminal => self.start_hacking(item.form, lock, skill),
            None => self.start_picking(item.form, lock, skill),
        }
        false
    }

    /// Déverrouille une référence — et la porte d'en face, qui est la même vue de l'autre côté.
    fn release(&mut self, item: &Activatable) {
        self.scene.machine.unlock(item.form);
        if let Some(twin) = item.teleport.map(|t| t.door)
            && self.scene.machine.lock_of(twin).is_some()
        {
            self.scene.machine.unlock(twin);
        }
    }

    /// La serrure a cédé : le jeu récompense, puis fait ce que E demandait.
    pub(crate) fn lock_defeated(&mut self, form: u32, lock: Lock) {
        const RANKS: [(&str, f32); 5] =
            [("VeryEasy", 20.0), ("Easy", 30.0), ("Average", 40.0), ("Hard", 50.0), ("VeryHard", 60.0)];
        let Some(item) = self.scene.reachables().get(form).cloned() else { return };
        let (suffix, xp) = RANKS[lock.rank().min(4)];
        let deed = if &item.kind == b"TERM" { "iXPRewardHackComputer" } else { "iXPRewardPickLock" };
        let deeds = if &item.kind == b"TERM" { stat::COMPUTERS } else { stat::LOCKS };
        self.scene.machine.tally(deeds, 1.0);
        let xp = self.scene.machine.reward_xp(&format!("{deed}{suffix}"), xp);
        self.tell(format!("{} : {xp}", self.text("sRewardXP", "Points d'expérience acquis")));
        self.release(&item);
        self.scene.machine.report_break_in(form);
        self.apply_script_effects();
        self.use_default(form);
    }

    /// Combien d'épingles à cheveux il reste.
    pub(crate) fn pins(&self) -> i32 {
        self.scene.machine.player().inventory.get(&self.pin_form()).copied().unwrap_or(0)
    }

    pub(crate) fn pin_form(&self) -> u32 {
        self.scene.contents.forms_by_name.get("lockpick").copied().unwrap_or(0xA)
    }

    // --- Les coffres et les corps --------------------------------------------------------------

    /// Fouille quelqu'un qui est mort.
    fn search_body(&mut self, form: u32) -> bool {
        let machine = &self.scene.machine;
        if !machine.is_present(form) || !machine.is_dead(form) || !self.residents().iter().any(|&(r, _)| r == form) {
            return false;
        }
        let base = machine.base_of(form);
        let contents = &self.scene.contents;
        let name = machine.known_as(form).unwrap_or_default().to_string();
        let stock = contents.resolved_actor(base).map(|actor| actor.stock).unwrap_or_default();
        // Les affaires d'un mort ne sont plus à personne.
        self.open_container(Exchange::new(form, name, stock, None));
        true
    }

    fn open_container(&mut self, exchange: Exchange) {
        if !self.talk_menu_open() {
            self.show_exchange(exchange);
        }
    }

    pub(crate) fn show_exchange(&mut self, mut exchange: Exchange) {
        if !self.menu.has_containers() {
            return;
        }
        self.scene.machine.content(exchange.form, &exchange.stock);
        self.refresh_exchange(&mut exchange);
        self.lid(exchange.form, true);
        self.menu.exchange = Some(exchange);
        self.menu.clear_talk_hits();
        self.pressed.clear();
        self.let_go();
        self.set_mouse_capture(false);
    }

    /// Soulève ou rabat le couvercle, avec le son du coffre.
    fn lid(&mut self, form: u32, open: bool) {
        self.scene.machine.lidded(form, open);
        let Some(item) = self.scene.reachables().get(form) else { return };
        let (sound, position) = (if open { item.open_sound } else { item.close_sound }, item.position);
        self.audio.play_at(sound, position);
        if let Some(renderer) = self.renderer.as_mut() {
            self.scene.play_group(form, group_of(open), renderer);
        }
    }

    fn refresh_exchange(&mut self, exchange: &mut Exchange) {
        let mut content = self.scene.machine.content(exchange.form, &exchange.stock).clone();
        content.retain(|item, _| !exchange.kept.contains(item));
        let bag = self.scene.machine.player().inventory.iter().map(|(&item, &count)| (item, count));
        let machine = &self.scene.machine;
        let chest = exchange.form;
        let state = |side: usize, item: u32| match side {
            0 => machine.spare_state(item),
            _ => machine.state_held(chest, item),
        };
        exchange.refresh(&self.scene.contents, bag, &content, &state);
        let player = machine.player();
        exchange.weigh(|item| self.scene.contents.items.get(&item).map_or(0.0, |i| player.weight_of(i)));
    }

    /// Une touche pendant un échange. Rend `true` si un coffre est ouvert.
    pub(crate) fn exchange_key(&mut self, code: KeyCode) -> bool {
        let Some(exchange) = self.menu.exchange.as_mut() else { return false };
        let wish = match code {
            KeyCode::ArrowUp | KeyCode::KeyW => {
                exchange.step(-1);
                Wish::Nothing
            }
            KeyCode::ArrowDown | KeyCode::KeyS => {
                exchange.step(1);
                Wish::Nothing
            }
            KeyCode::PageUp | KeyCode::PageDown => {
                (0..9).for_each(|_| exchange.step(if code == KeyCode::PageUp { -1 } else { 1 }));
                Wish::Nothing
            }
            KeyCode::ArrowLeft | KeyCode::ArrowRight => {
                exchange.turn(if code == KeyCode::ArrowRight { 1 } else { -1 });
                Wish::Nothing
            }
            KeyCode::Enter | KeyCode::NumpadEnter | KeyCode::Space => exchange.confirm(),
            // Les raccourcis qu'affiche l'écran du jeu : A pour tout prendre, E pour quitter.
            KeyCode::KeyA | KeyCode::KeyQ => exchange.take_all(),
            KeyCode::KeyE | KeyCode::Escape | KeyCode::Tab | KeyCode::Backspace => exchange.back(),
            KeyCode::F2 => {
                self.screenshot();
                Wish::Nothing
            }
            _ => Wish::Nothing,
        };
        self.fulfil(wish);
        true
    }

    pub(crate) fn exchange_click(&mut self) -> bool {
        let hit = self.menu.talk_at(self.cursor);
        let Some(exchange) = self.menu.exchange.as_mut() else { return false };
        let wish = hit.map_or(Wish::Nothing, |hit| exchange.click(hit));
        self.fulfil(wish);
        true
    }

    fn fulfil(&mut self, wish: Wish) {
        self.menu.clear_talk_hits();
        let Some(mut exchange) = self.menu.exchange.take() else { return };
        let form = exchange.form;
        match wish {
            Wish::Nothing => {}
            Wish::Take { item, count } | Wish::Put { item, count } if exchange.pocket => {
                if !self.sneak_across(&mut exchange, item, count, matches!(wish, Wish::Put { .. })) {
                    return self.caught(form);
                }
            }
            Wish::Take { item, count } => {
                let taken = self.scene.machine.take_from(form, item, count);
                *exchange.stolen.entry(item).or_insert(0) += taken;
                self.item_sound(item);
            }
            Wish::Put { item, count } if self.overburdened(&exchange, item, count) => {
                let text = self.scene.contents.text("sTeammateOverencumbered", "ne peut rien porter de plus.").trim().to_string();
                self.audio.play_interface("uimenucancel");
                self.tell(format!("{} {text}", exchange.title));
            }
            Wish::Put { item, count } => {
                let given = self.scene.machine.put_into(form, item, count);
                if let Some(stolen) = exchange.stolen.get_mut(&item) {
                    *stolen -= given;
                }
                self.item_sound(item);
            }
            Wish::TakeAll | Wish::Close => {
                if wish == Wish::TakeAll {
                    // Ce qui ne se voit pas ne se prend pas : les armes de Boone restent à Boone.
                    let contents = self.scene.contents.clone();
                    let content = self.scene.machine.content(form, &exchange.stock);
                    let shown = content.iter().filter(|(item, _)| !contents.concealed.contains(item));
                    let all: Vec<_> = shown.map(|(&i, &n)| (i, n)).collect();
                    if let Some(&(item, _)) = all.first() {
                        self.item_sound(item);
                    }
                    for (item, count) in all {
                        if exchange.pocket {
                            if exchange.kept.contains(&item) {
                                continue;
                            }
                            if !self.sneak_across(&mut exchange, item, count, false) {
                                return self.caught(form);
                            }
                            continue;
                        }
                        let taken = self.scene.machine.take_from(form, item, count);
                        *exchange.stolen.entry(item).or_insert(0) += taken;
                    }
                }
                self.lid(form, false);
                // Un compagnon échange sans quitter la conversation.
                self.set_mouse_capture(!self.talk_menu_open());
                let stolen: Vec<(u32, i32)> = exchange.stolen.into_iter().filter(|&(_, n)| n > 0).collect();
                if let Some(owner) = exchange.owner.filter(|_| !stolen.is_empty()) {
                    self.scene.machine.report_theft(owner, &stolen);
                    self.apply_script_effects();
                }
                return;
            }
        }
        if wish != Wish::Nothing {
            self.refresh_exchange(&mut exchange);
        }
        self.menu.exchange = Some(exchange);
    }

    /// Surpris : l'échange s'arrête net, et le crime se juge.
    fn caught(&mut self, form: u32) {
        self.lid(form, false);
        self.set_mouse_capture(true);
        self.apply_script_effects();
    }

    /// Un compagnon plierait-il sous ce qu'on lui tend ?
    fn overburdened(&mut self, exchange: &Exchange, item: u32, count: i32) -> bool {
        let Some(limit) = exchange.limit else { return false };
        let contents = self.scene.contents.clone();
        let player = self.scene.machine.player().clone();
        let weight = |item: u32| contents.items.get(&item).map_or(0.0, |i| player.weight_of(i));
        let content = self.scene.machine.content(exchange.form, &exchange.stock);
        let carried: f32 = content.iter().map(|(&item, &n)| weight(item) * n as f32).sum();
        let added = weight(item) * count as f32;
        added > 0.0 && carried + added > limit
    }

    /// Le bruit de chaque famille d'objets : une arme ne se ramasse pas comme un chiffon.
    pub(crate) fn item_sound(&mut self, item: u32) {
        self.audio.play_interface(match self.scene.contents.items.get(&item).map(|i| i.kind) {
            Some(ItemKind::Weapon) => "uiitemgunssmallup",
            Some(ItemKind::Apparel) => "uiitemsclothingup",
            Some(ItemKind::Ammo) => "uiitemsammobbsup",
            _ => "uiitemgenericup",
        });
    }

    // --- Ce que les scripts demandent ----------------------------------------------------------

    /// Applique un effet qui touche aux portes, aux sons et aux activations. Rend `true` si c'en
    /// était un.
    pub(crate) fn apply_interaction(&mut self, effect: &Effect) -> bool {
        match effect {
            Effect::Swing { form, open } => {
                let Some(renderer) = self.renderer.as_mut() else { return true };
                if self.scene.play_group(*form, group_of(*open), renderer)
                    && let Some(item) = self.scene.reachables().get(*form)
                {
                    let sound = if *open { item.open_sound } else { item.close_sound };
                    self.audio.play_at(sound, item.position);
                }
            }
            Effect::Group { form, group } => {
                if let Some(renderer) = self.renderer.as_mut() {
                    self.scene.play_group(*form, group, renderer);
                }
            }
            Effect::Music(form) => self.audio.play_music(*form),
            Effect::Sound { sound, at: 0 } => {
                let ear = self.renderer.as_ref().map_or(self.player.feet, |r| r.camera().position);
                self.audio.play_at(*sound, ear);
            }
            Effect::Sound { sound, at } => {
                let place = self.scene.reachables().get(*at).map(|item| item.position);
                let place = place.or_else(|| self.residents().iter().find(|(r, _)| r == at).map(|&(_, p)| p));
                // Une référence qu'on ne trouve pas ici est ailleurs : on ne l'entendrait pas.
                if let Some(place) = place {
                    self.audio.play_at(*sound, place);
                }
            }
            Effect::Activated { form, by } => {
                if *by == self.scene.machine.player_form() {
                    self.use_default(*form);
                } else if let Some(item) = self.scene.reachables().get(*form).cloned()
                    && &item.kind == b"DOOR"
                    && item.teleport.is_none()
                {
                    // Un levier, un détecteur : la porte obéit, serrure ou non.
                    self.push_door(&item);
                }
            }
            _ => return false,
        }
        true
    }

    // --- À chaque image ------------------------------------------------------------------------

    /// Fait avancer les pièces en mouvement et sonner celles qui le demandent.
    pub(crate) fn tick_fixtures(&mut self, dt: f32) {
        let Some(renderer) = self.renderer.as_mut() else { return };
        let here = self.scene.here;
        let cues = match self.scene.interiors.get_mut(&here) {
            Some(mounted) => mounted.fixtures.advance(dt, renderer, &mut mounted.collision),
            None => self.scene.fixtures.advance(dt, renderer, &mut self.scene.collision),
        };
        let scene = &mut self.scene;
        let (outside, inside) = (&scene.fixtures, &scene.interiors);
        let place = inside.get(&here).map_or(outside, |mounted| &mounted.fixtures);
        scene.machine.end_groups(|form, group| place.is_playing(form, Some(group)) || here != 0 && outside.is_playing(form, Some(group)));
        for cue in cues {
            // Une porte dont le record nomme déjà ses deux sons les répète dans ses séquences.
            let told = self.scene.reachables().get(cue.form).is_some_and(|i| i.open_sound | i.close_sound != 0);
            if !told {
                self.audio.play_named_at(&cue.sound, cue.position);
            }
        }
    }

    /// Les habitants poussent les portes qui les gênent et les referment derrière eux.
    ///
    /// Leurs chemins suivent le maillage de navigation, qui traverse les battants : sans ce geste
    /// ils passeraient au travers d'une porte close.
    pub(crate) fn tick_doormen(&mut self, dt: f32) {
        self.doormen.clock += dt;
        if self.doormen.clock < 0.25 {
            return;
        }
        self.doormen.clock = 0.0;
        let feet = self.player.feet;
        let mut walkers = Vec::new();
        let mut present = vec![feet];
        for (who, at) in self.residents() {
            if apart(at, feet) > DOOR_WITNESS || !self.scene.machine.can_act(who) {
                continue;
            }
            present.push(at);
            if self.doormen.last.insert(who, at).is_some_and(|before| apart(before, at) > 4.0) {
                walkers.push((who, at));
            }
        }
        let fixtures = self.scene.fixtures();
        let mut wanted: Vec<(u32, (u32, [f32; 3]))> = Vec::new();
        for walker in walkers {
            fixtures.near(walker.1, DOOR_REACH, &mut |form| {
                if !wanted.iter().any(|&(other, _)| other == form) {
                    wanted.push((form, walker));
                }
            });
        }
        wanted.retain(|&(form, _)| {
            let door = self.scene.reachables().get(form);
            door.is_some_and(|d| &d.kind == b"DOOR" && d.teleport.is_none())
                && !self.scene.machine.is_open(form)
                && !fixtures.is_moving(form)
                && fixtures.has(form, "Open")
                && self.scene.machine.lock_of(form).is_none()
                && !self.hidden.contains(&form)
                && !self.scene.machine.has_activation_handler(form)
        });
        let clear: Vec<u32> = (self.doormen.held.iter().copied())
            .filter(|&form| {
                fixtures.position(form).is_none_or(|door| present.iter().all(|&p| apart(p, door) > DOOR_CLEAR))
            })
            .collect();
        for form in clear {
            self.doormen.held.retain(|&held| held != form);
            self.scene.machine.set_open(form, false);
        }
        for (form, (who, at)) in wanted {
            // La main sur le battant, à hauteur de poignée.
            let door = self.scene.reachables().get(form).map(|door| door.centre.unwrap_or(door.position));
            if let (Some(door), Some(cast)) = (door, self.scene.cast_here()) {
                cast.reach(who, [door[0], door[1], at[2] + HANDLE]);
            }
            self.doormen.held.push(form);
            self.scene.machine.set_open(form, true);
        }
        self.apply_script_effects();
    }
}

/// Le nom de la séquence qui ouvre ou qui ferme.
fn group_of(open: bool) -> &'static str {
    if open { "Open" } else { "Close" }
}

/// « Facile », « Très diffi. », « Nécessite une clé » : les libellés du plugin.
pub(crate) fn level_name(esm: &crate::esm::EsmContents, lock: Lock) -> String {
    const NAMES: [(&str, &str); 6] = [
        ("sLockLevelNameVeryEasy", "Très facile"),
        ("sLockLevelNameEasy", "Facile"),
        ("sLockLevelNameAverage", "Moyen"),
        ("sLockLevelNameHard", "Difficile"),
        ("sLockLevelNameVeryHard", "Très diffi."),
        ("sLockLevelNameImpossible", "Nécessite une clé"),
    ];
    let (setting, fallback) = NAMES[lock.rank()];
    esm.text(setting, fallback).to_string()
}
