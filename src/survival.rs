//! La survie, du côté du jeu : le grésillement du compteur, et l'eau que l'on boit à même la rivière.
//!
//! Les calculs sont dans la machine à scripts (`game::script::exec::survival`).

use crate::App;
use crate::game::activate::Target;

/// Les bruits du compteur durent une seconde : on les enchaîne.
const CLICK: f32 = 1.0;
/// Les trois familles de bruits du jeu, et ce qu'on prend par seconde à partir de chacune. Le plugin
/// les nomme sans dire quand elles servent : ces seuils sont les nôtres.
const CLICKS: [(f32, &str); 3] =
    [(20.0, "UIPipboyRadiationC"), (5.0, "UIPipboyRadiationB"), (0.0, "UIPipboyRadiationA")];
/// Le pas du regard le long de la surface, en unités du jeu.
const STRIDE: f32 = 6.0;

impl App {
    /// Le compteur grésille tant que le joueur prend des radiations.
    pub(crate) fn tick_geiger(&mut self, dt: f32) {
        self.crackle = (self.crackle - dt).max(0.0);
        let geiger = self.scene.machine.geiger();
        if geiger.alpha < 1.0 || geiger.fading || self.crackle > 0.0 {
            return;
        }
        self.crackle = CLICK;
        if let Some((_, sound)) = CLICKS.iter().find(|(floor, _)| geiger.rate >= *floor) {
            self.audio.play_interface(sound);
        }
    }

    /// L'eau sous le réticule, à portée de main et que rien ne cache.
    pub(crate) fn aim_water(&self, eye: [f32; 3], forward: [f32; 3]) -> Option<Target> {
        if forward[2] >= 0.0 {
            return None;
        }
        let renderer = self.renderer.as_ref()?;
        let reach = self.scene.contents.setting("fMaxActivateDist", 180.0);
        let along = |far: f32| -> [f32; 3] { std::array::from_fn(|k| eye[k] + forward[k] * far) };
        let (distance, water) = (0..=(reach / STRIDE) as usize).map(|k| k as f32 * STRIDE).find_map(|far| {
            let at = along(far);
            renderer.water_at(at[0], at[1]).filter(|&(level, _)| at[2] <= level).map(|(_, water)| (far, water))
        })?;
        // Sous l'eau, on ne se penche plus dessus.
        if distance <= 0.0 || !self.scene.machine.drinkable(water) {
            return None;
        }
        let solid = self.scene.solid().ray_surface(eye, forward, reach, self.scene.relief());
        if solid.is_some_and(|hit| hit.0 < distance - STRIDE) {
            return None;
        }
        let verb = self.text("sTargetTypeDrink", "Boire");
        // La plupart des eaux portent un nom de travail en un mot (« TestGrantWater ») : seules les
        // vraies, « Eau moyenne », en ont plusieurs.
        let name = self.scene.contents.names.get(&water).filter(|name| name.contains(' ')).cloned().unwrap_or_default();
        Some(Target { form: water, prompt: format!("{verb} {name}").trim_end().to_string(), verb, name, count: 1, item: 0, distance, crime: false })
    }

    /// Boit ce que l'on vise, si c'est de l'eau.
    pub(crate) fn drink_from(&mut self, form: u32) -> bool {
        if !self.scene.contents.water.types.contains_key(&form) || !self.scene.machine.drink(form) {
            return false;
        }
        self.audio.play_named_at("NPCHumanDrinkingHand", self.player.feet);
        self.settle_body();
        self.apply_script_effects();
        true
    }
}
