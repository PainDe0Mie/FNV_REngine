//! La vue à la troisième personne : le joueur se voit, et la caméra le suit de derrière.
//!
//! Comme dans le jeu, une touche (F) bascule d'une vue à l'autre. Le corps est celui de
//! [`Avatar`](crate::render::avatar::Avatar), refait quand l'apparence change ; la caméra se tient
//! derrière l'épaule droite, à la hauteur du cou, et se rapproche quand un mur la gênerait.

use crate::formats::esm::{Actor, EsmContents};
use crate::game::character::Character;
use crate::game::collision::CollisionWorld;
use crate::game::handling::Bearer;
use crate::game::player::Mode;
use crate::game::reflectron::Appearance;
use crate::game::script::Machine;
use crate::game::terrain::HeightField;
use crate::App;

/// Distance de la caméra au pivot, en unités : un peu plus d'un mètre et demi derrière la nuque.
const DISTANCE: f32 = 110.0;
/// Décalage vers la droite : le personnage se tient à gauche de l'image, le viseur reste libre.
const SHOULDER: f32 = 22.0;
/// Jamais plus près du mur que ça, pour ne pas voir à travers.
const WALL_MARGIN: f32 = 12.0;

/// De quoi le joueur a l'air : son visage, et ce qu'il porte. En changer refait son corps.
pub(crate) type Look = (Appearance, Vec<u32>);

/// L'apparence choisie au Reflectron, ou celle du plugin avant qu'on y passe, et la tenue.
fn player_look(character: &Character, machine: &Machine, contents: &EsmContents) -> Option<Look> {
    let appearance = character.appearance.clone().or_else(|| {
        let mut appearance = Appearance::of_player(contents)?;
        appearance.female |= machine.player().female;
        Some(appearance)
    })?;
    Some((appearance, machine.player().worn.clone()))
}

/// Le joueur habillé. Ce qu'il porte passe devant la tenue de son record, qui ne se voit plus que
/// là où il n'a rien mis : un chapeau seul ne le déshabille pas.
fn dressed((appearance, worn): &Look, contents: &EsmContents) -> Option<Actor> {
    let mut actor = appearance.actor(contents)?;
    actor.inventory.splice(0..0, worn.iter().copied());
    Some(actor)
}

/// Limiter le recul à la première surface entre la nuque et la caméra, relief compris.
fn camera_eye(solid: &CollisionWorld, ground: Option<&HeightField>, pivot: [f32; 3], wanted: [f32; 3]) -> [f32; 3] {
    // Sur une crête, le sol interpolé des pieds peut placer la nuque sous
    // le triangle dessiné. La caméra doit alors pouvoir en ressortir.
    let ground = ground.filter(|f| f.surface_at(pivot[0], pivot[1]).is_none_or(|h| pivot[2] > h));
    let length = wanted.iter().map(|v| v * v).sum::<f32>().sqrt();
    let direction: [f32; 3] = std::array::from_fn(|a| wanted[a] / length);
    let mut reach = match solid.ray(pivot, direction, length) {
        Some(hit) => (hit - WALL_MARGIN).max(0.0),
        None => length,
    };
    // Prévoir la marge avant de toucher la pente évite un bond de douze
    // unités au premier contact. Un mur plus proche reste prioritaire.
    if let Some((hit, ..)) = ground.and_then(|f| f.ray(pivot, direction, reach + WALL_MARGIN)) {
        reach = reach.min((hit - WALL_MARGIN).max(0.));
    }
    std::array::from_fn(|a| pivot[a] + direction[a] * reach)
}

impl App {
    /// Bascule entre la vue subjective et la vue à la troisième personne.
    pub(crate) fn toggle_view(&mut self) -> bool {
        self.third_person = !self.third_person;
        self.third_person
    }

    /// Pour une capture : joue `--avance` secondes du corps du joueur, image par image, comme le
    /// jeu les aurait jouées. Sans quoi un groupe imposé par la console ne serait jamais entré.
    pub(crate) fn advance_third_person(&mut self) {
        const STEP: f32 = 1.0 / 30.0;
        let frames = (self.opts.advance / STEP).round().max(1.0) as usize;
        for _ in 0..frames {
            self.tick_third_person(STEP);
        }
    }

    /// Une image du joueur vu de l'extérieur : le corps refait si besoin, animé, montré à ses
    /// pieds, et la caméra placée derrière lui. Rend la position de la caméra.
    pub(crate) fn tick_third_person(&mut self, dt: f32) -> Option<[f32; 3]> {
        let loading = self.reload_pose();
        self.tick_first_person(dt, loading);
        // Pendant les attaques du V.A.T.S., le corps se montre et la caméra est ailleurs ; pendant
        // le choix des cibles, ni l'un ni l'autre ne doit passer devant.
        let played = self.playback.as_ref().map(|play| play.yaw);
        let shown = (self.third_person || played.is_some())
            && self.menu.vats.is_none()
            && matches!(self.player.mode, Mode::FirstPerson)
            && self.wake.is_none();
        let stature = self.stature();
        let renderer = self.renderer.as_mut()?;
        let machine = &self.scene.machine;
        let values = &machine.player().values;
        // xNVSE GameAPI.h, eActorVal_Dehydration et eActorVal_RadLevel.
        // Si la partie ne les renseigne pas, la peau garde sa réponse normale.
        let level = |code| values.get(&code).copied().unwrap_or(0.) / 1000.;
        let motion = if self.player.mode == Mode::FirstPerson && dt > 0. {
            let [x, y, _] = self.player.feet;
            (x - self.last_feet[0]).hypot(y - self.last_feet[1]) / dt
        } else { 0. };
        renderer.player_skin.health = machine.health_fraction(machine.player_form());
        renderer.player_skin.update(dt, motion, machine.is_dead(machine.player_form()), level(73), level(54));
        if !shown {
            self.avatar.hide(renderer);
            return None;
        }
        let vfs = self.vfs.clone()?;
        let contents = self.scene.contents.clone();

        let look = player_look(&self.character, &self.scene.machine, &contents)?;
        if self.avatar_built.as_ref() != Some(&look) || self.avatar.owner().is_none() {
            let actor = dressed(&look, &contents)?;
            let owner = crate::render::face::register_player(actor.clone());
            self.avatar.rebuild(renderer, &vfs, &contents, &actor, owner);
            self.avatar_built = Some(look);
        }

        let weapon = self.scene.machine.player().weapon;
        let out = self.scene.machine.player().weapon_out;
        self.avatar.arm(renderer, &vfs, &contents, weapon, out);

        let camera = renderer.camera();
        let (yaw, pitch) = (camera.yaw, camera.pitch);
        let feet = self.player.feet;
        let velocity: [f32; 3] = match dt > 0.0 {
            true => std::array::from_fn(|a| (feet[a] - self.last_feet[a]) / dt),
            false => [0.0; 3],
        };
        // La caméra peut tourner autour du joueur : le corps, lui, regarde où il regardait.
        let body = played.unwrap_or(yaw - self.orbit);
        self.avatar.crouch(&vfs, self.stealth.level);
        self.avatar.swim(&vfs, self.player.swimming, dt);
        self.avatar.step(velocity, body, dt);
        self.avatar.tumble(feet, body, velocity, dt, self.scene.surroundings());
        self.avatar.look(if played.is_some() { 0.0 } else { self.orbit }, if played.is_some() { 0.0 } else { pitch }, dt);
        self.avatar.feel(feet, self.scene.surroundings());
        self.avatar.show(renderer, feet, body, loading);
        if played.is_some() {
            // Le corps s'anime déjà, mais sa tête boucherait la vue tant qu'elle part de ses yeux.
            if !self.playback.as_ref().is_some_and(|play| play.filmed()) {
                self.avatar.hide(renderer);
            }
            return None;
        }

        // Le pivot : la nuque. La caméra recule dans l'axe du regard, puis s'écarte vers la droite.
        let pivot = [feet[0], feet[1], feet[2] + self.avatar.head_height * 0.92 * stature];
        let (sin_yaw, cos_yaw) = yaw.sin_cos();
        let (sin_pitch, cos_pitch) = pitch.sin_cos();
        let back = [-cos_yaw * cos_pitch, -sin_yaw * cos_pitch, -sin_pitch];
        let right = [sin_yaw, -cos_yaw, 0.0];
        // Mort, le joueur est au sol, un mètre plus bas que la nuque : la caméra recule pour le garder
        // entier dans l'image.
        let distance = if self.death.is_some() { DISTANCE * 2.0 } else { DISTANCE };
        let wanted: [f32; 3] = std::array::from_fn(|a| back[a] * distance + right[a] * SHOULDER);
        let eye = camera_eye(self.scene.solid(), self.scene.relief(), pivot, wanted);
        let eye = crate::passage::keep_inside(self.passage.as_ref(), pivot, eye);
        renderer.set_camera_position(eye);
        Some(eye)
    }

    /// Vu de l'extérieur, le joueur tend la main vers la porte, le bouton ou l'objet qu'il prend. Un coffre
    /// ou un terminal arrête le monde dès qu'il s'ouvre : la main ne partirait qu'une fois le menu
    /// refermé. Et l'on s'assoit sans les mains.
    pub(crate) fn hand_out(&mut self, target: &crate::game::activate::Target) {
        if !self.third_person {
            return;
        }
        let Some(item) = self.scene.reachables().get(target.form) else { return };
        if !item.is_door() && !item.is_portable() && &item.kind != b"ACTI" {
            return;
        }
        let [x, y, z] = item.centre.unwrap_or(item.position);
        let height = if item.is_door() { self.player.feet[2] + crate::interact::HANDLE } else { z };
        self.avatar.poise.reach([x, y, height], true);
    }

    /// Ce que les bras sentent du joueur pendant cette image.
    fn bearer(&self, dt: f32) -> Bearer {
        let Some(camera) = self.renderer.as_ref().map(|renderer| renderer.camera()) else { return Bearer::default() };
        let feet = self.player.feet;
        let velocity = match dt > 0.0 {
            true => std::array::from_fn(|a| (feet[a] - self.last_feet[a]) / dt),
            false => [0.0; 3],
        };
        let reach = self.viewmodel.length();
        let wall = (reach > 0.0).then(|| self.scene.solid().ray(camera.position, camera.forward(), reach)).flatten();
        Bearer {
            yaw: camera.yaw,
            pitch: camera.pitch,
            velocity,
            vertical: self.player.vertical_speed,
            // Dans l'eau, rien ne tombe.
            on_ground: self.player.on_ground || self.player.swimming,
            wall,
            ..Default::default()
        }
    }

    /// Une image des bras en vue subjective : habillés si besoin, armés, animés, et posés sous
    /// la caméra. Cachés en vue à la troisième personne, au réveil, et hors du mode joueur.
    fn tick_first_person(&mut self, dt: f32, loading: Option<(bool, f32)>) {
        let shown = !self.third_person
            && self.playback.is_none()
            && self.menu.vats.is_none()
            && matches!(self.player.mode, Mode::FirstPerson)
            && self.wake.is_none();
        // Derrière une lunette, on ne voit qu'elle.
        let behind = self.scope_in_view().is_some();
        let bearer = self.bearer(dt);
        let Some(renderer) = self.renderer.as_mut() else { return };
        if behind {
            self.viewmodel.hide(renderer);
            self.viewmodel.step(bearer, loading.is_some(), dt);
            return;
        }
        if !shown {
            self.viewmodel.hide(renderer);
            return;
        }
        let Some(vfs) = self.vfs.clone() else { return };
        let contents = self.scene.contents.clone();
        let Some(look) = player_look(&self.character, &self.scene.machine, &contents) else { return };
        if self.viewmodel_built.as_ref() != Some(&look) || self.viewmodel.owner().is_none() {
            let Some(actor) = dressed(&look, &contents) else { return };
            let owner = crate::render::face::register_player(actor.clone());
            self.viewmodel.rebuild(renderer, &vfs, &contents, &actor, owner);
            self.viewmodel_built = Some(look);
        }
        let weapon = self.scene.machine.player().weapon;
        let out = self.scene.machine.player().weapon_out;
        self.viewmodel.arm(renderer, &vfs, &contents, weapon, out);
        self.viewmodel.sight(self.sights.level);
        self.viewmodel.step(bearer, loading.is_some(), dt);
        let camera = renderer.camera();
        let (eye, yaw, pitch) = (camera.position, camera.yaw, camera.pitch);
        let (fovy, aspect) = (camera.fovy, camera.aspect);
        self.viewmodel.show(renderer, eye, yaw, pitch, fovy, aspect, loading);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::formats::esm::LAND_GRID;

    #[test]
    fn the_shoulder_camera_stops_before_the_uphill_slope() {
        let solid = CollisionWorld::default();
        let mut field = HeightField::default();
        // La pente monte d'une unité pour deux vers l'ouest. Le joueur regarde vers le haut.
        let row = std::array::from_fn(|i| (4. - i as f32) * 64.);
        field.insert((0, 0), &[row; LAND_GRID]);
        let pivot = [512., 512., 110.4];
        let back = [-DISTANCE * 0.5, -SHOULDER, -DISTANCE * 60f32.to_radians().sin()];
        let depth = |[x, y, z]: [f32; 3]| z - field.surface_at(x, y).unwrap();
        assert!(depth(camera_eye(&solid, None, pivot, back)) < 0.);
        let eye = camera_eye(&solid, Some(&field), pivot, back);
        assert!(depth(eye) > 0. && eye[2] < pivot[2]);

        // Une rotation de 0,02° suffit à franchir le seuil du contact.
        let at = |degrees: f32| {
            let (sin, cos) = degrees.to_radians().sin_cos();
            camera_eye(&solid, Some(&field), pivot, [-DISTANCE * cos, -SHOULDER, -DISTANCE * sin])
        };
        assert!((at(37.28)[2] - at(37.30)[2]).abs() < 0.1);
    }

    #[test]
    fn the_camera_can_leave_a_crest_above_the_pivot() {
        let solid = CollisionWorld::default();
        let mut field = HeightField::default();
        let mut heights = [[0.; LAND_GRID]; LAND_GRID];
        heights[2][3] = 320.;
        heights[3][2] = 320.;
        field.insert((0, 0), &heights);
        // Au centre, les pieds sont à 160 mais la diagonale du terrain passe à 320.
        let pivot = [320., 320., field.height_at(320., 320.).unwrap() + 110.4];
        let back = [-DISTANCE, -SHOULDER, 0.];
        for z in [pivot[2], 320.] {
            let from = [pivot[0], pivot[1], z];
            assert_eq!(camera_eye(&solid, Some(&field), from, back), camera_eye(&solid, None, from, back));
        }
    }
}
