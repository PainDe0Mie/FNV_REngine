//! Entrer dans une maison sans chargement.
//!
//! Dans le jeu, une porte qui mène ailleurs ne s'ouvre pas : elle change le lieu d'un coup. Avec l'option
//! « Charger les intérieurs », elle s'ouvre pour de bon, on voit l'autre lieu derrière elle
//! ([`crate::render::doorway`]), et l'on y passe en marchant. Une pièce reste plus grande que sa maison :
//! elle garde son propre repère, et le seuil les relie. Le lieu change quand le milieu du corps franchit
//! le plan de la porte, avec sa vitesse et son regard.
//!
//! Une seule porte est ouverte à la fois : chacune est un second décor à dessiner. Elle se referme quand
//! on le lui demande, ou derrière celui qui s'en éloigne.

use crate::App;
use crate::arms::Struck;
use crate::audio::Emitter;
use crate::crossfire::HELD_OPEN;
use crate::formats::esm::{Standing, Teleport};
use crate::game::activate::Activatable;
use crate::game::collision::{CollisionWorld, Gap};
use crate::game::physics::Pane;
use crate::game::player::Mode;
use crate::render::doorway::Doorway;
use crate::render::fixtures::{self, Fixtures};
use crate::render::windows::{Look, Seam};
use crate::Scene;

/// D'où l'on referme derrière soi, en unités : six mètres.
const FORGOTTEN: f32 = 420.0;
/// La part de son mouvement après laquelle un battant laisse passer.
const AJAR: f32 = 0.45;
/// De combien on doit s'être éloigné du seuil pour que les siens le passent à leur tour.
const ROOM: f32 = 130.0;
/// Ce qui sépare deux compagnons sur le seuil, en secondes.
const QUEUE: f32 = 0.8;
/// D'où l'on commence à lire la pièce derrière une porte, en unités. À la course, quatre secondes avant.
pub(crate) const PREPARE_AT: f32 = 1300.0;

/// Un des deux côtés du passage.
#[derive(Clone)]
struct Side {
    /// 0 pour le dehors.
    cell: u32,
    /// La porte de ce côté.
    form: u32,
    door: Doorway,
    /// Ses séquences.
    open: String,
    close: String,
    open_sound: u32,
    close_sound: u32,
}

/// Une porte ouverte sur un autre lieu.
pub(crate) struct Passage {
    here: Side,
    there: Side,
    closing: bool,
    /// Le passage est-il libre ?
    clear: bool,
    /// On est passé : la sauvegarde automatique attend que la porte se referme, un accroc de moins.
    crossed: bool,
    /// Ceux qui suivent le joueur et n'ont pas encore passé la porte.
    behind: Vec<u32>,
    queue: f32,
    /// L'œil à l'image d'avant : en vol libre, c'est lui qui passe.
    eye: [f32; 3],
    /// Le battant avait fini de tourner à l'image d'avant.
    still: bool,
    /// Le temps qu'elle attend encore ceux qui poursuivent le joueur.
    held: f32,
}

impl Passage {
    /// La porte ouverte, de ce côté-ci.
    pub(crate) fn door(&self) -> &Doorway {
        &self.here.door
    }

    pub(crate) fn beyond(&self) -> u32 {
        self.there.cell
    }

    /// Le lieu et la porte de chaque côté, celui d'ici d'abord.
    pub(crate) fn sides(&self) -> [(u32, Doorway); 2] {
        [&self.here, &self.there].map(|side| (side.cell, side.door))
    }

    /// Ses deux côtés, celui de `cell` d'abord, si l'on peut y passer et que `cell` en est un.
    pub(crate) fn ends(&self, cell: u32) -> Option<((u32, Doorway), (u32, Doorway))> {
        let [here, there] = self.sides();
        match cell {
            _ if !self.clear => None,
            _ if cell == here.0 => Some((here, there)),
            _ if cell == there.0 => Some((there, here)),
            _ => None,
        }
    }

    /// De 0, fermée, à 1. Le jour qui passe grandit comme le sinus de l'angle du battant.
    pub(crate) fn openness(&self, scene: &Scene) -> f32 {
        let progress = scene.hinges(self.here.cell).progress(self.here.form).unwrap_or(1.0);
        let turned = if self.closing { 1.0 - progress } else { progress };
        (turned.clamp(0.0, 1.0) * std::f32::consts::FRAC_PI_2).sin()
    }

    fn seam(&self) -> Seam {
        self.here.door.seam(&self.there.door)
    }
}

impl Scene {
    fn hinges(&self, cell: u32) -> &Fixtures {
        self.interiors.get(&cell).map_or(&self.fixtures, |mounted| &mounted.fixtures)
    }

    fn hinges_mut(&mut self, cell: u32) -> (&mut Fixtures, &mut CollisionWorld) {
        match self.interiors.get_mut(&cell) {
            Some(mounted) => (&mut mounted.fixtures, &mut mounted.collision),
            None => (&mut self.fixtures, &mut self.collision),
        }
    }

    /// Le seuil de la porte ouverte, du côté où l'on est. Les grenades le passent ; les morts et les objets
    /// libres s'y arrêtent, faute de quoi que ce soit derrière dans leur repère.
    pub(crate) fn sill(&self) -> Option<Pane> {
        self.sills.iter().flatten().find(|(cell, _)| *cell == self.here).map(|(_, door)| door.pane())
    }

    pub(crate) fn walls(&self, cell: u32) -> &CollisionWorld {
        self.interiors.get(&cell).map_or(&self.collision, |mounted| &mounted.collision)
    }

    fn door_of(&self, cell: u32, form: u32) -> Option<&Activatable> {
        self.interiors.get(&cell).map_or(&self.reachables, |mounted| &mounted.reachables).get(form)
    }

    fn emitters_of(&self, cell: u32) -> &[Emitter] {
        self.interiors.get(&cell).map_or(&self.emitters, |mounted| &mounted.emitters)
    }

    /// Un côté du passage, ou pourquoi il ne peut pas l'être. `from` est un point devant la porte.
    fn side(&self, cell: u32, form: u32, from: [f32; 3]) -> Result<Side, &'static str> {
        if self.interiors.get(&cell).is_some_and(|mounted| mounted.relief.is_some()) {
            return Err("un monde à ciel ouvert");
        }
        let item = self.door_of(cell, form).ok_or("porte inconnue ici")?;
        let hinges = self.hinges(cell);
        let mut door = Doorway::of(hinges.leaf(form).ok_or("aucun battant")?, from).ok_or("pas une porte où l'on passe debout")?;
        // Le bas d'un battant est rarement au sol : c'est le sol qui raccorde les deux lieux.
        let above = std::array::from_fn(|k| door.foot[k] + door.normal[k] * 30.0 + if k == 2 { 60.0 } else { 0.0 });
        if let Some((fall, ..)) = self.walls(cell).ray_surface(above, [0.0, 0.0, -1.0], 100.0, self.relief_of(cell)) {
            let floor = above[2] - fall;
            door.height += door.foot[2] - floor;
            door.foot[2] = floor;
        }
        Ok(Side { cell, form, door, open: "Open".into(), close: "Close".into(), open_sound: item.open_sound, close_sound: item.close_sound })
    }

    /// Donne à chaque battant sa façon de s'ouvrir. Celui qu'on pousse tourne autour de ses propres gonds, à
    /// l'opposé du joueur : la porte de Doc, ouverte du couloir, le coinçait derrière elle. Sa jumelle doit
    /// finir au même endroit, sans quoi la porte changerait de côté quand on passe. Rend `true` si pour cela elle
    /// tourne autour de sa poignée : il faut alors la retourner. Une porte qui ne dit pas où sont ses gonds
    /// prend ceux de l'autre.
    fn hang(&self, here: &mut Side, there: &mut Side) -> bool {
        /// Une façon de s'ouvrir : ses deux séquences, où finit le battant, et ce qu'elle a de fâcheux.
        #[derive(Clone)]
        struct Way {
            /// Tourne autour de la poignée.
            wrong: bool,
            open: String,
            close: String,
            at: [f32; 3],
            fault: f32,
        }
        let ways = |side: &Side, wrong: f32| -> Vec<Way> {
            let hinges = self.hinges(side.cell);
            let own = ("Open".to_string(), "Close".to_string(), hinges.is_turned(side.form), 0.0);
            // À choisir entre deux, la séquence du jeu, qui a ses poignées et ses verrous.
            let given = [false, true].into_iter().flat_map(|right| [false, true].map(|clockwise| {
                let reversed = hinges.hinge(side.form).is_some_and(|edge| edge != right);
                (fixtures::swing(right, clockwise, true), fixtures::swing(right, clockwise, false), reversed, 0.2)
            }));
            let all = std::iter::once(own).chain(given);
            let way = |(open, close, reversed, fault): (String, String, bool, f32)| {
                let fault = fault + if reversed { wrong } else { 0.0 };
                Some(Way { at: hinges.leaf_after(side.form, &open)?, open, close, wrong: reversed, fault })
            };
            all.filter_map(way).collect()
        };
        let seam = here.door.seam(&there.door);
        let half = here.door.half;
        let mut best: Option<(f32, Way, Way)> = None;
        for mine in ways(here, 6.0) {
            let toward = if here.door.side(mine.at) > 0.2 * half { 3.0 } else { 0.0 };
            let goal = seam.carry(mine.at);
            for theirs in ways(there, 1.0) {
                let gap = (theirs.at[0] - goal[0]).hypot(theirs.at[1] - goal[1]) / half;
                let cost = mine.fault + toward + theirs.fault + 1.5 * gap;
                if best.as_ref().is_none_or(|(least, ..)| cost < *least) {
                    best = Some((cost, mine.clone(), theirs));
                }
            }
        }
        let Some((_, mine, theirs)) = best else { return false };
        (here.open, here.close) = (mine.open, mine.close);
        (there.open, there.close) = (theirs.open, theirs.close);
        theirs.wrong
    }
}

impl App {
    pub(crate) fn seamless(&self) -> bool {
        self.menu.options.display.current.interiors
    }

    /// Le joueur pousse une porte qui mène ailleurs. Rend `false` si elle doit se passer comme dans le jeu.
    pub(crate) fn push_passage(&mut self, item: &Activatable, teleport: Teleport) -> bool {
        if let Some(passage) = &self.passage
            && passage.here.form == item.form
        {
            if !passage.closing && !self.scene.fixtures().is_moving(item.form) {
                self.close_passage();
            }
            return true;
        }
        if !self.seamless() {
            return false;
        }
        match self.open_passage(item, teleport) {
            Ok(()) => true,
            Err(reason) => {
                println!("[Seuil] {:08X} garde son chargement : {reason}.", item.form);
                false
            }
        }
    }

    fn open_passage(&mut self, item: &Activatable, teleport: Teleport) -> Result<(), String> {
        let start = std::time::Instant::now();
        self.drop_passage();
        let from = self.scene.here;
        let cells = &self.scene.contents;
        let to = cells.door_cells.get(&teleport.door).copied().filter(|cell| cells.interiors.contains_key(cell)).unwrap_or(0);
        if to == from {
            return Err("elle mène au même lieu".into());
        }
        if to != 0 {
            self.ensure_mounted(to)?;
        }
        // On arrive par la jumelle devant cette porte-ci : c'est ce qui en dit l'endroit et l'envers.
        let back = self.scene.door_of(to, teleport.door).and_then(|twin| twin.teleport).ok_or("sa jumelle n'est pas chargée")?;
        let mut here = self.scene.side(from, item.form, back.position)?;
        let mut there = self.scene.side(to, teleport.door, teleport.position)?;
        if here.door.side(self.player.feet) <= 0.0 && self.player.mode == Mode::FirstPerson {
            return Err("on est derrière elle".into());
        }
        let ratio = here.door.half / there.door.half;
        if !(0.6..1.67).contains(&ratio) {
            return Err(format!("elle est {ratio:.1} fois plus large que sa jumelle"));
        }
        if self.scene.hang(&mut here, &mut there) && let Some(renderer) = self.renderer.as_mut() {
            let (hinges, solid) = self.scene.hinges_mut(to);
            hinges.turn_round(there.form, renderer, solid);
        }

        self.audio.play_at(item.open_sound, item.position);
        self.scene.machine.lidded(item.form, true);
        let (hinges, _) = self.scene.hinges_mut(from);
        if !hinges.play(here.form, &here.open) {
            return Err("elle ne s'ouvre pas".into());
        }
        let eye = self.renderer.as_ref().map_or(self.player.feet, |renderer| renderer.camera().position);
        let twins = |side: &Side, open: &str| self.scene.hinges(side.cell).leaf_after(side.form, open);
        if let (Some(a), Some(b)) = (twins(&here, &here.open), twins(&there, &there.open)) {
            let b = there.door.seam(&here.door).carry(b);
            println!("[Seuil] Écart des battants : {:.0} unités.", (a[0] - b[0]).hypot(a[1] - b[1]));
        }
        self.passage = Some(Passage { here, there, closing: false, clear: false, crossed: false, behind: Vec::new(), queue: 0.0, still: false, held: HELD_OPEN, eye });
        self.show_passage();
        println!("[Seuil] {:08X} s'ouvre en {:.1?}.", item.form, start.elapsed());
        Ok(())
    }

    /// Montre l'autre lieu par la porte.
    fn show_passage(&mut self) {
        let (Some(passage), Some(renderer)) = (&self.passage, self.renderer.as_mut()) else { return };
        let (here, there) = (passage.here.clone(), passage.there.clone());
        let (hinges, _) = self.scene.hinges_mut(there.cell);
        renderer.mark_leaf(&hinges.leaf_bodies(there.form), false);
        let (hinges, _) = self.scene.hinges_mut(here.cell);
        renderer.mark_leaf(&hinges.leaf_bodies(here.form), true);
        let air = match self.scene.interiors.get(&there.cell) {
            Some(mounted) => mounted.atmosphere,
            None => self.scene.sky.atmosphere(),
        };
        let location = self.scene.interiors.get(&there.cell).map_or(0, |mounted| mounted.location);
        renderer.open_door(Look::through(here.door, &there.door), location, air, self.scene.lights_of(there.cell));
        self.scene.ajar = Some(here.form);
        self.swing_twin();
        self.hear_passage();
    }

    /// Le battant de l'autre lieu suit celui d'ici : ce sont deux portes, et l'on n'en voit qu'une.
    fn swing_twin(&mut self) {
        let (Some(passage), Some(renderer)) = (&self.passage, self.renderer.as_mut()) else { return };
        let there = &passage.there;
        let progress = self.scene.hinges(passage.here.cell).progress(passage.here.form).unwrap_or(1.0);
        let (hinges, solid) = self.scene.hinges_mut(there.cell);
        hinges.follow(there.form, if passage.closing { &there.close } else { &there.open }, progress, renderer, solid);
        renderer.swing_door(if passage.closing { 1.0 - progress } else { progress });
    }

    /// Les sons de l'autre lieu, à la place où le passage les met.
    fn hear_passage(&mut self) {
        let mut heard = self.scene.emitters_of(self.scene.here).to_vec();
        if let Some(passage) = &self.passage {
            let back = passage.there.door.seam(&passage.here.door);
            let beyond = self.scene.emitters_of(passage.there.cell).iter();
            heard.extend(beyond.map(|e| Emitter { position: back.carry(e.position), ..*e }));
        }
        self.audio.blend_emitters(heard);
        self.audio.hush(|form| self.scene.machine.is_present(form));
    }

    fn set_gap(&mut self, open: bool) {
        let Some(passage) = &self.passage else { return };
        let (door, cell) = (passage.here.door, passage.here.cell);
        let half = door.half.min(passage.there.door.half);
        let gap = open.then_some(Gap { foot: door.foot, normal: door.normal, half });
        self.scene.hinges_mut(cell).1.set_gap(gap);
    }

    /// Le battant se referme. Le trou reste jusqu'à ce qu'il soit clos.
    fn close_passage(&mut self) {
        self.set_gap(false);
        let Some(passage) = &mut self.passage else { return };
        (passage.closing, passage.clear) = (true, false);
        let here = passage.here.clone();
        let at = self.scene.hinges(here.cell).position(here.form).unwrap_or(here.door.foot);
        self.audio.play_at(here.close_sound, at);
        if !self.scene.hinges_mut(here.cell).0.play(here.form, &here.close) {
            self.end_passage();
        }
    }

    /// Referme d'un coup : on change de lieu autrement, ou la partie change.
    pub(crate) fn drop_passage(&mut self) {
        if let Some(passage) = &mut self.passage {
            passage.crossed = false;
            self.end_passage();
        }
    }

    fn end_passage(&mut self) {
        self.set_gap(false);
        let Some(passage) = self.passage.take() else { return };
        self.scene.ajar = None;
        let mut kept = true;
        if let Some(renderer) = self.renderer.as_mut() {
            for side in [&passage.here, &passage.there] {
                let (hinges, solid) = self.scene.hinges_mut(side.cell);
                renderer.mark_leaf(&hinges.leaf_bodies(side.form), false);
                hinges.rest(side.form, renderer, solid);
            }
            kept = renderer.shut_door();
        }
        // Les vitres reprennent la vue que la porte leur avait prise.
        if !kept {
            self.scene.street.leave();
            self.show_outside();
        }
        self.hear_passage();
        for who in passage.behind {
            self.company.set_out(vec![who]);
        }
        if passage.crossed {
            self.auto_save();
        }
    }

    /// Fait vivre la porte ouverte, et fait passer le joueur. Rend `true` si le lieu vient de changer.
    pub(crate) fn tick_passage(&mut self, dt: f32) -> bool {
        let Some(eye) = self.renderer.as_ref().map(|renderer| renderer.camera().position) else { return false };
        let Some(passage) = &mut self.passage else { return false };
        let before = std::mem::replace(&mut passage.eye, eye);
        let progress = self.scene.hinges(passage.here.cell).progress(passage.here.form);
        let still = std::mem::replace(&mut passage.still, progress.is_none());
        if !(still && progress.is_none()) {
            self.swing_twin();
        }
        let Some(passage) = &mut self.passage else { return false };
        if passage.closing {
            if progress.is_none() {
                self.end_passage();
            }
            return false;
        }
        let door = passage.here.door;
        if !passage.clear && progress.is_none_or(|progress| progress > AJAR) {
            passage.clear = true;
            self.set_gap(true);
        }
        let Some(passage) = &mut self.passage else { return false };
        let feet = self.player.feet;
        let walking = self.player.mode == Mode::FirstPerson;
        let away = if walking { feet } else { eye };

        // Les siens passent derrière lui, un par un, quand il leur a laissé la place.
        passage.queue -= dt;
        if !passage.behind.is_empty() && passage.queue <= 0.0 && door.side(away) > ROOM {
            passage.queue = QUEUE;
            let who = passage.behind.remove(0);
            let [x, y, _] = door.normal;
            let position = [door.foot[0] + x * 25.0, door.foot[1] + y * 25.0, door.foot[2]];
            let at = Standing { place: self.scene.here, position, yaw: x.atan2(y) };
            self.bring_through(who, at);
            return false;
        }
        if (away[0] - door.foot[0]).hypot(away[1] - door.foot[1]) > FORGOTTEN && progress.is_none() && passage.behind.is_empty() {
            // Ceux qui le poursuivent la trouvent encore ouverte.
            passage.held -= dt;
            if passage.held <= 0.0 || !self.pursued() {
                self.close_passage();
                return false;
            }
        }
        let Some(passage) = &mut self.passage else { return false };
        // À pied, c'est le milieu du corps qui passe : l'œil est au-dessus.
        let raised = |[x, y, z]: [f32; 3]| [x, y, z + door.height.min(100.0) / 2.0];
        let (before, now) = if walking { (raised(self.last_feet), raised(feet)) } else { (before, eye) };
        if !passage.clear || !door.crossed(before, now) || self.seated.is_some() || self.wake.is_some() {
            return false;
        }
        self.pass_through(progress)
    }

    /// Où une balle continue, si elle passe la porte ouverte avant de rien toucher : le lieu, le point du
    /// seuil et la direction, tels qu'ils y sont.
    pub(crate) fn past_threshold(&self, eye: [f32; 3], way: [f32; 3]) -> Option<(u32, [f32; 3], [f32; 3])> {
        let passage = self.passage.as_ref().filter(|passage| passage.clear)?;
        let reach = passage.here.door.pierced(eye, way)?;
        if !matches!(self.trace_within(eye, way, passage.here.form, reach), Struck::Nothing) {
            return None;
        }
        let seam = passage.seam();
        let at = seam.carry(std::array::from_fn(|k| eye[k] + way[k] * reach));
        Some((passage.there.cell, at, seam.outward(way)))
    }

    /// Le chemin vers ici, pendant qu'une balle finit sa course dans l'autre lieu.
    pub(crate) fn way_back(&self) -> Option<Seam> {
        let passage = self.passage.as_ref().filter(|passage| passage.there.cell == self.scene.here)?;
        Some(passage.there.door.seam(&passage.here.door))
    }

    /// Le joueur passe le seuil : le lieu change autour de lui, et rien d'autre.
    fn pass_through(&mut self, progress: Option<f32>) -> bool {
        let start = std::time::Instant::now();
        self.set_gap(false);
        let Some(passage) = self.passage.take() else { return false };
        let seam = passage.seam();
        let (feet, from) = (self.player.feet, self.scene.here);
        let arriving = self.commutes.arriving;
        self.scene.ajar = None;
        // Ce qu'on entendait par la porte continue : `hear_passage` remet chaque son à sa place.
        if !self.enter_place(passage.there.cell, true) {
            return false;
        }
        // Personne n'est arrivé d'un coup : on voyait déjà ceux d'ici par la porte.
        self.commutes.arriving = arriving;
        if from == 0 {
            // Revenir par ce seuil, c'est se retrouver devant la porte.
            let door = &passage.here.door;
            self.outdoor_feet = std::array::from_fn(|k| feet[k] + door.normal[k] * 20.0);
        }
        self.player.carry(&seam);
        self.last_feet = seam.carry(self.last_feet);
        if let Some(renderer) = self.renderer.as_mut() {
            renderer.carry_through(&seam);
        }
        self.avatar.face_now();
        let mut behind = self.company.hold();
        behind.extend(passage.behind.iter().copied().filter(|who| !behind.contains(who)).collect::<Vec<_>>());
        behind.retain(|&who| !self.scene.machine.is_at(who, passage.there.cell));

        // Le battant d'ici reprend le mouvement de celui de là-bas.
        let side = &passage.there;
        if let Some(renderer) = self.renderer.as_mut() {
            let (hinges, solid) = self.scene.hinges_mut(side.cell);
            match progress {
                Some(progress) => hinges.play_from(side.form, &side.open, progress),
                None => hinges.settle(side.form, &side.open, renderer, solid),
            }
        }
        let eye = self.renderer.as_ref().map_or(feet, |renderer| renderer.camera().position);
        self.passage = Some(Passage {
            here: passage.there, there: passage.here, closing: false, clear: true, crossed: !passage.crossed, behind, queue: 0.0, still: false, held: HELD_OPEN, eye,
        });
        self.show_passage();
        self.set_gap(true);
        if let Some(renderer) = self.renderer.as_mut() {
            renderer.time_next_image("Seuil", start);
        }
        println!("[Seuil] Passé en {:.1?}.", start.elapsed());
        true
    }
}

/// En vue extérieure, la caméra reste du côté du joueur : derrière la porte, il n'y a rien d'ici.
pub(crate) fn keep_inside(passage: Option<&Passage>, pivot: [f32; 3], eye: [f32; 3]) -> [f32; 3] {
    const MARGIN: f32 = 4.0;
    let Some(door) = passage.map(Passage::door) else { return eye };
    let (a, b) = (door.side(pivot), door.side(eye));
    if a <= 0.0 || b >= MARGIN || door.along(pivot).abs() > 2.0 * door.half {
        return eye;
    }
    let t = ((a - MARGIN) / (a - b)).clamp(0.0, 1.0);
    std::array::from_fn(|k| pivot[k] + (eye[k] - pivot[k]) * t)
}
