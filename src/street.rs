//! Voir l'intérieur des maisons depuis la rue.
//!
//! Le renderer sait montrer une pièce à travers une vitre ([`crate::render::windows`]). Ici se
//! décide **laquelle** : la maison la plus proche dont une vitre est dans le champ. Une seule à la
//! fois, parce que chaque pièce montrée est un second décor à dessiner ; les autres gardent la
//! vitre que le jeu leur a peinte, et l'on passe de l'une à l'autre en fondu.
//!
//! Une pièce doit être montée pour être vue. On la lit donc avant d'arriver devant elle, dans un
//! fil à part et sur peu de cœurs : le jeu continue pendant ce temps. Pousser la porte d'une
//! maison dont on s'est approché est du même coup immédiat.

use std::collections::HashSet;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use crate::game::sky::Atmosphere;
use crate::render::Renderer;
use crate::render::interior::{self, Room};
use crate::render::windows::{self, Facade, Look};
use crate::{App, Scene};

/// Distance à laquelle on commence à lire une pièce, en unités. À la course, il reste cinq
/// secondes avant de la voir, et la plus lourde des pièces à fenêtres se lit en une.
const PREPARE_AT: f32 = 2.0 * windows::FACADE_SIGHT;
/// Temps accordé à chaque image pour les textures d'une pièce qui arrive.
const UPLOAD: Duration = Duration::from_millis(2);
/// Durée d'un fondu entre la vitre peinte et la pièce, en secondes.
const FADE: f32 = 0.35;
/// Une maison ne prend la place d'une autre que si elle est nettement plus proche : sans cela,
/// marcher à mi-chemin de deux vitrines les ferait clignoter.
const CLOSER: f32 = 0.8;

/// Une pièce en train d'être lue.
struct Job {
    cell: u32,
    done: Receiver<Reading>,
}

/// Ce qu'une lecture rapporte : la pièce si elle n'était pas montée, ses vitres si elles n'étaient
/// pas calées.
#[derive(Default)]
struct Reading {
    room: Option<Result<Room, String>>,
    looks: Option<Vec<Look>>,
}

/// Ce que la rue sait de ses maisons.
#[derive(Default)]
pub(crate) struct Street {
    /// Les maisons à vitres. `None` tant qu'on ne les a pas cherchées.
    facades: Option<Vec<Facade>>,
    job: Option<Job>,
    /// Une pièce lue, dont les textures montent peu à peu en mémoire vidéo.
    arriving: Option<(u32, Room)>,
    /// Les pièces qu'on n'a pas su lire : inutile d'y revenir.
    unreadable: HashSet<u32>,
    /// La maison dont les vitres montrent l'intérieur, et leur ouverture.
    shown: Option<(u32, f32)>,
    /// Les pièces derrière les portes du lieu où l'on est, et où sont ces portes : de quoi lire d'avance
    /// celles qu'on va ouvrir.
    doors: Option<(u32, Vec<Threshold>)>,
}

/// La pièce derrière une porte, et la position de celle-ci.
type Threshold = (u32, [f32; 3]);

impl Street {
    /// La pièce que montrent les vitres.
    pub(crate) fn shown(&self) -> Option<u32> {
        self.shown.map(|(cell, _)| cell)
    }

    /// Les maisons à vitres qu'on a trouvées.
    pub(crate) fn facades(&self) -> &[Facade] {
        self.facades.as_deref().unwrap_or_default()
    }

    /// On quitte la rue : ses vitres se rouvriront en y revenant.
    pub(crate) fn leave(&mut self) {
        self.shown = None;
    }

    /// La relecture du cache couvre les images déjà envoyées à la carte.
    /// Les autres peuvent encore venir d'une pièce lue avec l'ancien pack.
    /// La rue en redemandera la lecture si elle est toujours à portée.
    pub(crate) fn pack_changed(&mut self) {
        self.job = None;
        self.arriving = None;
    }

    fn give_up(&mut self, cell: u32, reason: &str) {
        eprintln!("[Fenêtres] Cellule 0x{cell:08X} illisible : {reason}");
        self.unreadable.insert(cell);
    }

    fn facade(&self, cell: u32) -> Option<&Facade> {
        self.facades.iter().flatten().find(|facade| facade.cell == cell)
    }

    fn keep_looks(&mut self, cell: u32, looks: Option<Vec<Look>>) {
        let facade = self.facades.iter_mut().flatten().find(|facade| facade.cell == cell);
        if let (Some(facade), Some(looks)) = (facade, looks) {
            facade.looks = Some(looks);
        }
    }
}

/// La maison à montrer : la plus proche en vue, avec un avantage à celle qu'on montre déjà.
/// Chaque candidate est donnée par sa cellule, sa distance, et si elle est dans le champ.
fn choose(candidates: impl Iterator<Item = (u32, f32, bool)>, current: Option<u32>) -> Option<u32> {
    candidates
        .filter(|&(_, distance, seen)| seen && distance < windows::FACADE_SIGHT)
        .map(|(cell, distance, _)| (cell, if Some(cell) == current { distance * CLOSER } else { distance }))
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(cell, _)| cell)
}

impl App {
    /// Le FormID du monde extérieur chargé.
    pub(crate) fn world_form(&self) -> u32 {
        self.scene.contents.worldspace_by_editor_id(&self.opts.world.worldspace).map_or(0, |w| w.form_id)
    }

    /// Lance la lecture d'une pièce dans un fil à part.
    fn read_ahead(&mut self, cell: u32) {
        let (Some(renderer), Some(vfs)) = (self.renderer.as_ref(), self.vfs.clone()) else { return };
        let contents = self.scene.contents.clone();
        let rig = self.scene.cast.as_ref().map(|cast| cast.rig().clone());
        let (known, supports_bc) = (renderer.textures.known(), renderer.textures.supports_bc());
        let world = self.world_form();
        let mounted = self.scene.interiors.contains_key(&cell);
        let glass = self.scene.street.facade(cell).filter(|facade| facade.looks.is_none());
        let glass = glass.map(|facade| (facade.way, renderer.facade_glass(facade)));
        let (send, done) = mpsc::channel();
        let detail = crate::render::face::detail();
        std::thread::spawn(move || {
            let read = || {
                // Le réglage est propre à chaque fil : sans cela, une pièce lue d'avance gardait
                // les modèles d'origine.
                crate::render::face::set_detail(detail);
                let room = (!mounted)
                    .then(|| interior::prepare(&vfs, &contents, rig.as_ref(), cell, world, &known, supports_bc));
                let looks = glass.map(|(way, glass)| {
                    let prepared = room.as_ref().and_then(|result| result.as_ref().ok());
                    let sight = interior::sight(&vfs, &contents, cell, prepared);
                    sight.map_or_else(Vec::new, |sight| windows::looks(&sight, way, &glass))
                });
                Reading { room, looks }
            };
            // Un quart des cœurs : le reste est au jeu, qui tourne pendant ce temps.
            let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
            let reading = match rayon::ThreadPoolBuilder::new().num_threads((cores / 4).max(1)).build() {
                Ok(pool) => pool.install(read),
                Err(_) => read(),
            };
            // Si la partie a changé entre-temps, plus personne n'écoute.
            let _ = send.send(reading);
        });
        self.scene.street.job = Some(Job { cell, done });
    }

    /// Monte une cellule close si elle ne l'est pas encore, en reprenant la lecture déjà lancée.
    pub(crate) fn ensure_mounted(&mut self, cell: u32) -> Result<(), String> {
        if self.scene.interiors.contains_key(&cell) {
            return Ok(());
        }
        let arrived = self.scene.street.arriving.take_if(|(arriving, _)| *arriving == cell);
        let started = self.scene.street.job.take_if(|job| job.cell == cell);
        let reading = started.and_then(|job| job.done.recv().ok()).unwrap_or_default();
        self.scene.street.keep_looks(cell, reading.looks);
        let room = match (arrived, reading.room) {
            (Some((_, room)), _) => room,
            (None, Some(room)) => room?,
            (None, None) => {
                let renderer = self.renderer.as_ref().ok_or("aucun rendu")?;
                let vfs = self.vfs.as_ref().ok_or("aucune archive montée")?;
                let rig = self.scene.cast.as_ref().map(|cast| cast.rig());
                let (known, supports_bc) = (renderer.textures.known(), renderer.textures.supports_bc());
                interior::prepare(vfs, &self.scene.contents, rig, cell, self.world_form(), &known, supports_bc)?
            }
        };
        self.install_room(cell, room)
    }

    fn install_room(&mut self, cell: u32, room: Room) -> Result<(), String> {
        let renderer = self.renderer.as_mut().ok_or("aucun rendu")?;
        let vfs = self.vfs.clone().ok_or("aucune archive montée")?;
        let location = self.scene.next_location.max(1);
        let contents = self.scene.contents.clone();
        let mounted = interior::install(renderer, &vfs, &contents, &mut self.scene.machine, room, location)?;
        self.scene.next_location = location + 1;
        self.scene.interiors.insert(cell, mounted);
        self.scene.settle_fixtures(cell, renderer);
        self.scene.settle_props(cell, None, renderer);
        self.hide_collected_in(cell);
        self.settle_posts(cell);
        self.settle_pictures(cell);
        Ok(())
    }

    /// Montre ce que le jeu réserve à la région où l'on est. Une pièce close garde ce qu'on voyait de
    /// la rue : ses fenêtres donnent dessus.
    fn look_around(&mut self) {
        if self.scene.relief().is_none() {
            return;
        }
        let world = match self.scene.here {
            0 => self.world_form(),
            world => world,
        };
        let Some(renderer) = self.renderer.as_mut() else { return };
        let at = match self.player.mode {
            crate::game::player::Mode::God => renderer.camera().position,
            _ => self.player.feet,
        };
        self.scene.look_around(world, at, renderer);
    }

    /// Lit d'avance les pièces de cette liste, donnée avec leur distance : une à la fois, la plus proche
    /// d'abord.
    fn read_rooms(&mut self, near: &[(u32, f32)]) {
        if let Some((cell, room)) = &mut self.scene.street.arriving {
            let cell = *cell;
            let there = self.renderer.as_mut().is_some_and(|renderer| room.upload(renderer, UPLOAD));
            if there && let Err(reason) = self.ensure_mounted(cell) {
                eprintln!("[Fenêtres] Cellule 0x{cell:08X} non montée : {reason}");
                self.scene.street.unreadable.insert(cell);
            }
        } else if let Some(job) = &self.scene.street.job {
            let (cell, read) = (job.cell, job.done.try_recv());
            match read.map_err(|e| (e == TryRecvError::Empty, e.to_string())) {
                Err((true, _)) => {}
                Ok(Reading { room, looks }) => {
                    self.scene.street.job = None;
                    self.scene.street.keep_looks(cell, looks);
                    match room {
                        Some(Ok(room)) => self.scene.street.arriving = Some((cell, room)),
                        Some(Err(reason)) => self.scene.street.give_up(cell, &reason),
                        None => {}
                    }
                }
                Err((false, reason)) => {
                    self.scene.street.job = None;
                    self.scene.street.give_up(cell, &reason);
                }
            }
        } else {
            let next = near
                .iter()
                .filter(|(cell, _)| {
                    let fitted = self.scene.street.facade(*cell).is_none_or(|facade| facade.looks.is_some());
                    !fitted || !self.scene.interiors.contains_key(cell)
                })
                .min_by(|a, b| a.1.total_cmp(&b.1));
            if let Some(&(cell, _)) = next {
                self.read_ahead(cell);
            }
        }
    }

    /// Les pièces closes derrière les portes à portée, avec leur distance. Vide si les portes gardent leur
    /// chargement, ou si la carte graphique est presque pleine : on lira alors la pièce en l'ouvrant.
    fn rooms_behind_doors(&mut self) -> Vec<(u32, f32)> {
        let Some(renderer) = self.renderer.as_ref().filter(|renderer| self.seamless() && renderer.has_room()) else { return Vec::new() };
        let eye = renderer.camera().position;
        let here = self.scene.here;
        if self.scene.street.doors.as_ref().is_none_or(|(place, _)| *place != here) {
            let found = self.scene.thresholds();
            self.scene.street.doors = Some((here, found));
        }
        let street = &self.scene.street;
        let away = |at: &[f32; 3]| at.iter().zip(&eye).map(|(a, b)| (a - b).powi(2)).sum::<f32>().sqrt();
        let doors = street.doors.iter().flat_map(|(_, doors)| doors).map(|(cell, at)| (*cell, away(at)));
        let mut near: Vec<(u32, f32)> = doors.filter(|&(_, distance)| distance < crate::passage::PREPARE_AT).collect();
        near.retain(|(cell, _)| !street.unreadable.contains(cell));
        // Un saloon a quatre portes : la plus proche compte.
        near.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
        near.dedup_by_key(|(cell, _)| *cell);
        near
    }

    /// Choisit la maison dont on voit l'intérieur et fait jouer ses vitres.
    ///
    /// `wait` attend que la pièce soit prête, et l'ouvre d'un coup : c'est ce que veut une capture,
    /// qui n'a pas d'image suivante.
    pub(crate) fn tick_street(&mut self, dt: f32, wait: bool) {
        self.look_around();
        let doors = self.rooms_behind_doors();
        if self.scene.here != 0 {
            self.read_rooms(&doors);
            return;
        }
        // Option éteinte : aucune pièce n'est lue d'avance, et les vitres restent celles du jeu.
        if !self.menu.options.display.current.interiors {
            if self.scene.street.shown.take().is_some()
                && let Some(renderer) = self.renderer.as_mut()
            {
                renderer.close_windows();
            }
            self.read_rooms(&doors);
            return;
        }
        let world = self.world_form();
        let Some(renderer) = self.renderer.as_ref() else { return };
        let (eye, frustum) = (renderer.camera().position, renderer.camera().frustum());
        if self.scene.street.facades.is_none() {
            let found = windows::facades(&self.scene.contents, world, &renderer.glass());
            println!("[Fenêtres] {} maison(s) à vitres sur la carte.", found.len());
            self.scene.street.facades = Some(found);
        }
        let street = &self.scene.street;
        let facades = street.facades.as_deref().unwrap_or_default();
        let near: Vec<(u32, f32, bool)> = facades
            .iter()
            .filter(|facade| !street.unreadable.contains(&facade.cell))
            // Aucune de ses vitres ne montre la pièce comme il faut : elle garde celles du jeu.
            .filter(|facade| facade.looks.as_ref().is_none_or(|looks| !looks.is_empty()))
            .map(|facade| (facade.cell, facade.distance(eye), facade.in_view(&frustum)))
            .filter(|&(_, distance, _)| distance < PREPARE_AT)
            .collect();

        // --- Lire d'avance, une pièce à la fois, la plus proche d'abord ---
        // Une porte ouverte réserve la seconde vue au lieu où elle mène.
        let beyond = self.passage.as_ref().map(crate::passage::Passage::beyond);
        let wanted = choose(near.iter().copied(), street.shown()).filter(|&cell| beyond.is_none_or(|beyond| beyond == cell));
        if let (true, Some(cell)) = (wait, wanted) {
            if let Err(reason) = self.ensure_mounted(cell) {
                eprintln!("[Fenêtres] Cellule 0x{cell:08X} non montée : {reason}");
                self.scene.street.unreadable.insert(cell);
            }
            if self.scene.street.facade(cell).is_some_and(|facade| facade.looks.is_none()) {
                self.read_ahead(cell);
                let done = self.scene.street.job.take().and_then(|job| job.done.recv().ok());
                self.scene.street.keep_looks(cell, done.and_then(|reading| reading.looks));
            }
        } else {
            let doors = doors.into_iter().filter(|(cell, _)| near.iter().all(|(other, ..)| other != cell));
            let near: Vec<(u32, f32)> = near.iter().map(|&(cell, distance, _)| (cell, distance)).chain(doors).collect();
            self.read_rooms(&near);
        }

        // --- Ouvrir et fermer les vitres ---
        let ready = |facade: &Facade| facade.looks.as_ref().is_some_and(|looks| !looks.is_empty());
        let wanted = wanted
            .filter(|cell| self.scene.interiors.contains_key(cell))
            .filter(|&cell| self.scene.street.facade(cell).is_some_and(ready));
        let Some(renderer) = self.renderer.as_mut() else { return };
        let Scene { street, interiors, .. } = &mut self.scene;
        let step = if wait { 1.0 } else { dt / FADE };
        if let Some((cell, amount)) = &mut street.shown {
            let distance = near.iter().find(|(near, ..)| near == cell).map_or(f32::MAX, |n| n.1);
            // Hors du champ, la maison reste ouverte tant qu'aucune autre ne la réclame.
            let target = match wanted.is_none_or(|wanted| wanted == *cell) {
                true => windows::openness(distance),
                false => 0.0,
            };
            *amount += (target - *amount).clamp(-step, step);
            renderer.open_windows(*amount);
            if *amount <= 0.0 && target <= 0.0 {
                street.shown = None;
                renderer.close_windows();
            }
        }
        if let (None, Some(cell)) = (street.shown, wanted) {
            let facade = street.facades.iter().flatten().find(|facade| facade.cell == cell);
            if let (Some(facade), Some(mounted)) = (facade, interiors.get(&cell)) {
                let looks = facade.looks.clone().unwrap_or_default();
                let (air, lights): (Atmosphere, _) = (mounted.atmosphere, mounted.lights.clone());
                renderer.look_in(&facade.panes, looks, mounted.location, air, lights);
                let amount = if wait { windows::openness(facade.distance(eye)) } else { 0.0 };
                renderer.open_windows(amount);
                street.shown = Some((cell, amount));
            }
        }
    }

    /// Les habitants de la pièce qu'on voit de la rue prennent leur place, sans que le temps passe.
    pub(crate) fn pose_residents_beyond(&mut self) {
        let Some(renderer) = self.renderer.as_mut() else { return };
        let Some(eye) = renderer.carried_eye() else { return };
        let beyond = self.passage.as_ref().map(crate::passage::Passage::beyond);
        self.scene.animate_beyond(renderer, eye, 0.0, beyond);
    }
}

impl Scene {
    /// Les pièces closes où mènent les portes d'ici.
    fn thresholds(&self) -> Vec<Threshold> {
        let doors = self.reachables();
        let leads = |form: u32| {
            let item = doors.get(form)?;
            let cell = *self.contents.door_cells.get(&item.teleport?.door)?;
            // Un monde à ciel ouvert garde son chargement : inutile de le lire d'avance.
            (self.contents.interiors.get(&cell).is_some_and(|room| !room.open) && cell != self.here).then_some((cell, item.position))
        };
        doors.forms().filter_map(leads).collect()
    }

    /// Fait vivre les habitants du lieu que montrent les fenêtres d'ici, ou la porte ouverte.
    pub(crate) fn animate_beyond(&mut self, renderer: &mut Renderer, eye: [f32; 3], dt: f32, beyond: Option<u32>) {
        let hour = self.sky.hour();
        let place = match self.here {
            0 => self.street.shown(),
            _ => Some(0),
        };
        let Some(place) = beyond.or(place) else { return };
        self.sync_cast_of(place, renderer, None);
        if beyond.is_some() {
            // Celui qu'une balle y a tué tombe.
            let here = std::mem::replace(&mut self.here, place);
            self.tumble(eye, dt);
            self.here = here;
        }
        if let Some((cast, solid)) = self.cast_with_scenery(place) {
            cast.animate(renderer, solid, eye, hour, dt);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_pack_discards_a_pending_room_without_closing_the_window() {
        let (send, done) = mpsc::channel();
        let mut street = Street {
            job: Some(Job { cell: 2, done }),
            shown: Some((1, 0.6)),
            ..Street::default()
        };
        street.pack_changed();
        assert!(send.send(Reading::default()).is_err());
        assert!(street.job.is_none());
        assert_eq!(street.shown, Some((1, 0.6)));
    }

    #[test]
    fn the_street_shows_the_nearest_house_in_view_without_wavering() {
        let pick = |houses: &[(u32, f32, bool)], current| choose(houses.iter().copied(), current);
        assert_eq!(pick(&[(1, 900.0, true), (2, 500.0, true)], None), Some(2));
        assert_eq!(pick(&[(1, 900.0, true), (2, 500.0, false)], None), Some(1), "la plus proche est dans le dos");
        assert_eq!(pick(&[(1, 550.0, true), (2, 500.0, true)], Some(1)), Some(1), "à peine plus proche");
        assert_eq!(pick(&[(1, 900.0, true), (2, 500.0, true)], Some(1)), Some(2));
        assert_eq!(pick(&[(1, windows::FACADE_SIGHT + 1.0, true)], Some(1)), None);
        assert_eq!(windows::openness(windows::FACADE_SIGHT), 0.0);
        assert_eq!(windows::openness(100.0), 1.0);
    }
}
