//! Les objets qu'on bouscule : une balle, un coup ou un pas les fait partir, et le verre se casse.
//!
//! Dans le jeu, une balle ne fait que pousser la bouteille du tutoriel. La casser est un ajout, qui ne
//! change rien au décompte de la quête : le script reçoit l'impact avant que l'objet ne disparaisse.

use crate::arms::Struck;
use crate::formats::nif::NifModel;
use crate::game::collision::CollisionWorld;
use crate::game::physics::{PhysicsWorld, Stuff, Walker};
use crate::game::terrain::HeightField;
use crate::render::debris::{self, Debris};
use crate::render::effects::Effect;
use crate::{App, Renderer, Scene};
use std::collections::HashMap;
use std::sync::Arc;

/// Vitesse la plus grande qu'un coup donne à un objet, en unités par seconde : six mètres par seconde.
/// Sans borne, un fusil antimatériel enverrait une canette au-delà de la carte.
const FLUNG: f32 = 420.0;

/// Les modèles déjà lus pour être mis en morceaux.
pub(crate) type Broken = HashMap<String, Option<Arc<NifModel>>>;

impl Scene {
    /// Les objets libres d'ici.
    pub(crate) fn loose(&self) -> &PhysicsWorld {
        self.interiors.get(&self.here).map_or(&self.physics, |mounted| &mounted.physics)
    }

    pub(crate) fn loose_mut(&mut self) -> &mut PhysicsWorld {
        match self.interiors.get_mut(&self.here) {
            Some(mounted) => &mut mounted.physics,
            None => &mut self.physics,
        }
    }

    /// Les débris d'ici, avec le décor où ils tombent.
    pub(crate) fn wreckage(&mut self) -> (&mut Debris, &CollisionWorld, Option<&HeightField>) {
        match self.interiors.get_mut(&self.here) {
            Some(m) => (&mut m.debris, &m.collision, m.relief.as_ref()),
            None => (&mut self.debris, &self.collision, Some(&self.heights)),
        }
    }

    /// Fait avancer les objets libres et les débris de l'endroit où l'on est.
    pub(crate) fn tick_loose(&mut self, renderer: &mut Renderer, walker: Walker, dt: f32) {
        let sill = self.sill();
        let (physics, reachables, solid, ground) = match self.interiors.get_mut(&self.here) {
            Some(m) => (&mut m.physics, &mut m.reachables, &m.collision, m.relief.as_ref()),
            None => (&mut self.physics, &mut self.reachables, &self.collision, Some(&self.heights)),
        };
        physics.flood(|x, y| renderer.water_height_at(x, y));
        physics.bar(sill);
        physics.step(dt, walker, solid, ground);
        for &body in physics.moved() {
            let bounds = physics.bounding_sphere(body);
            let (centre, radius) = bounds;
            let low = [centre[0], centre[1], centre[2] - radius];
            renderer.wade(low, radius * 2.0, radius * 0.7, physics.velocity(body), dt);
            reachables.move_body(body, bounds.0);
            renderer.move_body(physics.handle(body), physics.model_matrix(body), bounds);
        }
        let (debris, solid, ground) = self.wreckage();
        debris.step(renderer, dt, walker, solid, ground);
        let (strays, solid, ground) = match self.interiors.get_mut(&self.here) {
            Some(m) => (&mut m.strays, &m.collision, m.relief.as_ref()),
            None => (&mut self.strays, &self.collision, Some(&self.heights)),
        };
        strays.bar(sill);
        strays.step(renderer, dt, walker, solid, ground);
    }

    /// La même chose là où personne ne marche : de l'autre côté d'une porte ouverte. L'eau que connaît le
    /// renderer est celle du lieu où est le joueur, et rien ne flotte donc ici.
    pub(crate) fn tick_loose_unattended(&mut self, renderer: &mut Renderer, eye: [f32; 3], dt: f32) {
        let walker = Walker { feet: eye, radius: 0.0, height: 0.0, velocity: [0.0; 3] };
        let sill = self.sill();
        let (physics, reachables, solid, ground) = match self.interiors.get_mut(&self.here) {
            Some(m) => (&mut m.physics, &mut m.reachables, &m.collision, m.relief.as_ref()),
            None => (&mut self.physics, &mut self.reachables, &self.collision, Some(&self.heights)),
        };
        physics.bar(sill);
        physics.step(dt, walker, solid, ground);
        for &body in physics.moved() {
            let bounds = physics.bounding_sphere(body);
            reachables.move_body(body, bounds.0);
            renderer.move_body(physics.handle(body), physics.model_matrix(body), bounds);
        }
        let (debris, solid, ground) = self.wreckage();
        debris.step(renderer, dt, walker, solid, ground);
    }

    /// Ce que le joueur a jeté là où il est.
    pub(crate) fn strays(&self) -> &Debris {
        self.interiors.get(&self.here).map_or(&self.strays, |m| &m.strays)
    }

    pub(crate) fn strays_mut(&mut self) -> &mut Debris {
        match self.interiors.get_mut(&self.here) {
            Some(m) => &mut m.strays,
            None => &mut self.strays,
        }
    }

    pub(crate) fn reachables_mut(&mut self) -> &mut crate::game::activate::Reachables {
        match self.interiors.get_mut(&self.here) {
            Some(m) => &mut m.reachables,
            None => &mut self.reachables,
        }
    }

    /// Le corps libre qu'un coup a touché, s'il en est un.
    pub(crate) fn body_struck(&self, struck: &Struck) -> Option<u32> {
        match *struck {
            Struck::Reference(form, _) => self.reachables().body_of(form),
            Struck::Loose(body, _) => Some(body),
            _ => None,
        }
    }

    /// De quoi est fait l'objet touché.
    pub(crate) fn stuff_struck(&self, struck: &Struck) -> Option<&Stuff> {
        self.loose().stuff(self.body_struck(struck)?)
    }
}

impl App {
    /// Un modèle à mettre en morceaux, lu une seule fois.
    pub(crate) fn broken_model(&mut self, path: &str) -> Option<Arc<NifModel>> {
        if let Some(known) = self.broken.get(path) {
            return known.clone();
        }
        let read = debris::model(self.vfs.as_ref()?, path).map(Arc::new);
        self.broken.insert(path.to_string(), read.clone());
        read
    }

    /// Un coup porté dans la direction `way` arrive en `at` sur un objet libre : il part, ou il se casse.
    pub(crate) fn knock(&mut self, struck: &Struck, at: [f32; 3], way: [f32; 3], weapon: u32) {
        let Some(body) = self.scene.body_struck(struck) else { return };
        let form = self.scene.reachables().form_of(body);
        if self.scene.loose().stuff(body).is_some_and(Stuff::brittle) {
            return self.shatter(body, form, at, way);
        }
        let damage = self.scene.contents.weapons.get(&weapon).map_or(0.0, |w| w.damage);
        let push = crate::corpses::push(&self.scene.contents, weapon, damage, [0.0; 3], way);
        let physics = self.scene.loose_mut();
        let most = physics.mass(body) * FLUNG;
        let force = push.iter().map(|v| v * v).sum::<f32>().sqrt();
        let share = (most / force.max(1e-3)).min(1.0);
        // Vers le haut un peu : un objet posé, poussé droit dans sa table, n'irait nulle part.
        let push = [push[0] * share, push[1] * share, push[2] * share + most.min(force) * 0.2];
        // Le tir s'arrête sur la sphère de l'objet, qui dépasse de lui.
        let (centre, radius) = physics.bounding_sphere(body);
        let off: [f32; 3] = std::array::from_fn(|k| at[k] - centre[k]);
        let far = off.iter().map(|v| v * v).sum::<f32>().sqrt().max(1e-3);
        let point = std::array::from_fn(|k| centre[k] + off[k] / far * far.min(radius * 0.6));
        physics.impulse(body, point, push);
    }

    /// Brise un objet de verre : il quitte la scène comme un objet ramassé, et ses tessons y entrent.
    fn shatter(&mut self, body: u32, form: Option<u32>, at: [f32; 3], way: [f32; 3]) {
        let physics = self.scene.loose();
        let (pose, drift, (centre, _)) = (physics.model_matrix(body), physics.velocity(body), physics.bounding_sphere(body));
        let path = physics.stuff(body).map(|stuff| stuff.model.clone()).unwrap_or_default();
        let Some(model) = self.broken_model(&path) else { return };
        let (Some(vfs), Some(renderer)) = (self.vfs.clone(), self.renderer.as_mut()) else { return };
        let contents = self.scene.contents.clone();
        self.scene.loose_mut().retire(body);
        renderer.hide_body(self.scene.loose().handle(body));
        self.hidden.extend(form);
        self.scene.wreckage().0.shatter(renderer, &vfs, &contents, &model, pose, drift, at, way);
        let (seen, back) = (self.felt(centre), self.felt_way(way.map(|v| -v)));
        if let Some(renderer) = self.renderer.as_mut() {
            renderer.emit(Effect::Glass, seen, back);
        }
        let sound = contents.forms_by_name.get("cglassmedium").copied().unwrap_or(0);
        self.sound_at(sound, centre);
        println!("[Physique] Brisé : {path}.");
    }
}
