//! La nage, du côté du jeu : le souffle, l'arme qu'on range, les bruits de l'eau.
//!
//! Le mouvement lui-même est dans [`Player::step`](crate::game::player::Player::step). Le cadran du
//! souffle est celui du jeu, `AirTimer01.NIF` : seize graduations autour d'un « O₂ », dont les
//! rectangles et les coordonnées de texture sont relevés dans le fichier. Ses durées, elles, sont dans
//! l'exécutable d'origine : celles d'ici sont les nôtres.

use crate::App;
use crate::game::player::{BODY_HEIGHT, BODY_RADIUS, Mode};
use crate::render::ui::{Color, Command, DrawList, Rect};

/// Le souffle, en secondes : une base, et ce qu'ajoute chaque point d'Endurance.
const BREATH: f32 = 10.0;
const PER_ENDURANCE: f32 = 2.0;
/// On le reprend plus vite qu'on ne le perd.
const RECOVERY: f32 = 5.0;
/// Ce que coûte chaque seconde sans air, en part des points de vie.
const DROWNING: f32 = 0.1;
/// Valeur d'acteur `WaterBreathing`, celle que donne le respirateur.
const WATER_BREATHING: u32 = 53;
/// Une brasse, en secondes.
const STROKE: f32 = 1.15;

#[derive(Default)]
pub(crate) struct Swim {
    /// Les secondes passées sans respirer.
    held: f32,
    /// Le temps depuis la dernière suffocation, et depuis la dernière brasse.
    choke: f32,
    stroke: f32,
    /// L'arme était sortie : elle le sera de nouveau à la sortie de l'eau.
    holstered: bool,
    swimming: bool,
    /// La boucle qu'on entend la tête sous l'eau.
    muffled: Option<u64>,
}

impl App {
    fn lungs(&self) -> f32 {
        BREATH + PER_ENDURANCE * f32::from(self.character.special[2])
    }

    /// Ce qu'il reste de souffle, de 0 à 1. Rien quand on respire à pleins poumons.
    pub(crate) fn air(&self) -> Option<f32> {
        (self.swim.held > 0.0).then(|| (1.0 - self.swim.held / self.lungs()).max(0.0))
    }

    /// Une image dans l'eau, ou en dehors.
    pub(crate) fn tick_swim(&mut self, dt: f32) {
        let afoot = self.player.mode == Mode::FirstPerson;
        let feet = self.player.feet;
        let velocity = std::array::from_fn(|a| (feet[a] - self.last_feet[a]) / dt.max(1e-4));
        let Some(renderer) = self.renderer.as_mut() else { return };
        if afoot && renderer.wade(feet, BODY_HEIGHT, BODY_RADIUS, velocity, dt) {
            self.audio.play_named_at("FSTWaterLand", feet);
        }

        // L'oreille est à la caméra, le souffle à la bouche.
        let ear = renderer.camera().position;
        let muffled = renderer.water_height_at(ear[0], ear[1]).is_some_and(|level| ear[2] < level);
        self.muffle(muffled);
        let mouth = feet[2] + self.scene.movement.eye_height - 6.0;
        let drowned = afoot
            && self.renderer.as_ref().and_then(|r| r.water_height_at(feet[0], feet[1])).is_some_and(|level| mouth < level);

        let swimming = afoot && self.player.swimming;
        let bath = self.renderer.as_ref().and_then(|r| r.water_at(feet[0], feet[1]))
            .filter(|&(level, _)| afoot && feet[2] < level);
        self.scene.machine.bathe(bath.map(|(_, water)| (water, swimming)));
        if swimming != self.swim.swimming {
            self.swim.swimming = swimming;
            if swimming {
                self.swim.holstered = self.scene.machine.player().weapon_out;
                self.let_go();
                self.scene.machine.set_weapon_out(false);
            } else if std::mem::take(&mut self.swim.holstered) {
                self.scene.machine.set_weapon_out(true);
            }
        }
        if swimming {
            let speed = velocity.iter().map(|v: &f32| v * v).sum::<f32>().sqrt();
            self.swim.stroke += dt;
            if speed > 40.0 && self.swim.stroke >= STROKE {
                self.swim.stroke = 0.0;
                self.audio.play_named_at(if drowned { "NPCHumanSwim" } else { "NPCHumanSwimSurface" }, feet);
            }
        }
        self.hold_breath(drowned && self.applied.get(WATER_BREATHING) <= 0.0, dt);
    }

    fn hold_breath(&mut self, airless: bool, dt: f32) {
        if !airless || self.character.health <= 0.0 {
            self.swim.held = (self.swim.held - dt * RECOVERY).max(0.0);
            self.swim.choke = 0.0;
            return;
        }
        let lungs = self.lungs();
        self.swim.held = (self.swim.held + dt).min(lungs);
        if self.swim.held < lungs {
            return;
        }
        self.swim.choke += dt;
        if self.swim.choke < 1.0 {
            return;
        }
        self.swim.choke -= 1.0;
        let character = &mut self.character;
        character.health = (character.health - character.max_health * DROWNING).max(0.0);
        println!("[Nage] Vous suffoquez : il vous reste {:.0} PV.", character.health);
        self.scene.machine.sync_health(character.level, character.health, character.max_health);
        self.audio.play_named_at("NPCHumanDrowning", self.player.feet);
    }

    /// Le fond sonore de la plongée.
    fn muffle(&mut self, under: bool) {
        match (under, self.swim.muffled) {
            (true, None) => self.swim.muffled = self.audio.play_loop("AMBUnderwaterLP"),
            (false, Some(voice)) => {
                self.audio.stop_loop(voice);
                self.swim.muffled = None;
            }
            _ => {}
        }
    }
}

/// Le cadran du souffle, centré en `at`. Les graduations s'éteignent dans le sens des aiguilles.
pub(crate) fn dial(list: &mut DrawList, at: [f32; 2], air: f32, tint: Color) {
    const FACE: &str = r"textures\interface\hud\air_meter.dds";
    const TICKS: usize = 16;
    /// Du centre du cadran à celui d'une graduation, puis la taille de celle-ci.
    const REACH: f32 = 25.9;
    const TICK: [f32; 2] = [12.7, 19.9];
    let lit = (air * TICKS as f32).ceil() as usize;
    for k in TICKS - lit.min(TICKS)..TICKS {
        let angle = (k + 1) as f32 * std::f32::consts::TAU / TICKS as f32;
        let centre = [at[0] + angle.sin() * REACH, at[1] - angle.cos() * REACH];
        list.push(Command::Image {
            rect: Rect::new(centre[0] - TICK[0] * 0.5, centre[1] - TICK[1] * 0.5, TICK[0], TICK[1]),
            path: FACE.to_string(),
            color: tint,
            uv: [0.0822, 0.0820, 0.2925, 0.4132],
            angle,
        });
    }
    list.image_part(Rect::new(at[0] - 12.6, at[1] - 15.8, 32.3, 35.2), FACE, tint, [0.3816, 0.0581, 0.8466, 0.5658]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loading_underwater_starts_with_fresh_air_and_a_new_loop() {
        let mut app = App::new(crate::Options::default());
        (app.character.health, app.character.max_health) = (100.0, 100.0);
        for _ in 0..(app.lungs() * 10.0) as usize + 1 {
            app.hold_breath(true, 0.1);
        }
        assert!(app.air().unwrap() < 0.05);
        app.swim.muffled = Some(7);
        app.swim.swimming = true;
        app.swim.holstered = true;
        app.audio.silence();
        app.begin_restore();
        for _ in 0..11 {
            app.hold_breath(true, 0.1);
        }
        assert_eq!(app.character.health, 100.0);
        assert!(app.swim.muffled.is_none());
        assert!(!app.swim.holstered && !app.swim.swimming);
    }

    #[test]
    fn breath_runs_out_then_hurts_and_comes_back() {
        let mut app = App::new(crate::Options::default());
        (app.character.health, app.character.max_health) = (100.0, 100.0);
        assert_eq!(app.air(), None);
        let lungs = app.lungs();
        for _ in 0..(lungs * 10.0) as usize - 1 {
            app.hold_breath(true, 0.1);
        }
        assert!(app.air().unwrap() < 0.05);
        assert_eq!(app.character.health, 100.0, "le souffle d'abord");
        for _ in 0..25 {
            app.hold_breath(true, 0.1);
        }
        assert!((app.character.health - 80.0).abs() < 0.1, "{}", app.character.health);
        for _ in 0..(lungs * 10.0) as usize {
            app.hold_breath(false, 0.1);
        }
        assert_eq!(app.air(), None);
    }

    #[test]
    fn the_dial_loses_its_ticks() {
        let count = |air| {
            let mut list = DrawList::default();
            dial(&mut list, [100.0, 100.0], air, Color::BLACK);
            list.commands().count()
        };
        assert_eq!([count(1.0), count(0.5), count(0.01), count(0.0)], [17, 9, 2, 1]);
    }
}
