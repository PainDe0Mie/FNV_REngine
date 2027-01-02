//! Ce qu'un tir laisse voir : l'éclair au canon, et la gerbe là où la balle s'arrête.
//!
//! Les effets eux-mêmes sont ceux d'Adamit0 (`render::effects`) ; ce module décide seulement
//! lequel jouer, où, et dans quelle direction. La règle, du plus sûr au plus vague :
//!
//! - une balle qui traverse une nappe d'eau avant de s'arrêter fait une éclaboussure à la
//!   surface, et rien d'autre : le fond ne se voit pas ;
//! - un habitant touché saigne, sans laisser de marque, puisqu'il bouge ;
//! - un objet libre de bouger soulève une poussière, sans marque non plus ;
//! - le sol prend la matière Havok de son quadrant ;
//! - le reste du décor (rochers, murs, carcasses) prend celle de sa coque, ou la pierre.
//!
//! Le bruit du choc suit la même matière, dans la liste de l'arme (`formats::esm::impact`).
//!
//! Dans les deux derniers cas la gerbe part selon la normale de la face touchée, que le rayon
//! d'Adamit0 (`CollisionWorld::ray_surface`) renvoie tournée vers le tireur : un éclat sur une
//! paroi rase file le long du mur au lieu de revenir droit sur le tireur.

use crate::App;
use crate::arms::Struck;
use crate::formats::esm::impact;
use crate::game::physics::Stuff;
use crate::render::effects::Effect;

/// Où part l'éclair en vue subjective, depuis l'œil : devant, un peu à droite et un peu
/// plus bas, là où les armes du jeu placent leur bouche à l'écran.
const MUZZLE: [f32; 3] = [52.0, 7.0, -9.0];
/// Où il part l'arme à l'œil : dans l'axe, juste sous le guidon, et deux fois plus loin puisque la vue
/// subjective y éloigne l'arme d'autant.
const SIGHTED_MUZZLE: [f32; 3] = [104.0, 0.0, -5.0];

/// La gerbe à jouer : son effet, son point, sa normale, et si elle marque la surface.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Splash {
    pub kind: Effect,
    pub at: [f32; 3],
    pub normal: [f32; 3],
    pub mark: bool,
}

/// Ce que la balle a rencontré, réduit à ce qui décide de l'effet.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Stop {
    Resident,
    /// Un objet, et sa matière Havok s'il est libre de bouger.
    Object(Option<u8>),
    /// Le décor : la normale de la face touchée, et la matière Havok quand c'est le relief.
    Scenery { normal: [f32; 3], material: Option<u8> },
}

/// Quel effet jouer pour une balle partie de `eye` vers `direction`, arrêtée à `distance`.
/// `water` est la cote de la nappe sous le point d'arrêt, s'il y en a une.
pub(crate) fn splash(eye: [f32; 3], direction: [f32; 3], distance: f32, stop: Stop, water: Option<f32>) -> Splash {
    let at: [f32; 3] = std::array::from_fn(|k| eye[k] + direction[k] * distance);
    let facing = direction.map(|v| -v);
    // La balle plonge sous la surface avant de s'arrêter : on ne voit que l'éclaboussure.
    if let Some(level) = water
        && eye[2] > level
        && at[2] < level
        && direction[2] < 0.0
    {
        let t = (level - eye[2]) / direction[2];
        let surface = [eye[0] + direction[0] * t, eye[1] + direction[1] * t, level];
        return Splash { kind: Effect::Water, at: surface, normal: [0.0, 0.0, 1.0], mark: false };
    }
    match stop {
        Stop::Resident => Splash { kind: Effect::Blood, at, normal: facing, mark: false },
        Stop::Object(matter) => Splash { kind: matter.map_or(Effect::Dirt, Effect::from), at, normal: facing, mark: false },
        Stop::Scenery { normal, material } => {
            Splash { kind: material.map_or(Effect::Stone, Effect::from), at, normal, mark: true }
        }
    }
}

impl App {
    /// L'éclair à la bouche de l'arme du joueur.
    pub(crate) fn muzzle_flash(&mut self, eye: [f32; 3], forward: [f32; 3]) {
        // À travers une lunette, on ne voit pas le bout du canon.
        if self.scope_in_view().is_some() {
            return;
        }
        let level = self.sights.level;
        let place: [f32; 3] = std::array::from_fn(|k| MUZZLE[k] + (SIGHTED_MUZZLE[k] - MUZZLE[k]) * level);
        let Some(renderer) = self.renderer.as_mut() else { return };
        let (right, up) = renderer.camera().screen_axes();
        let at = std::array::from_fn(|k| eye[k] + forward[k] * place[0] + right[k] * place[1] + up[k] * place[2]);
        renderer.emit(Effect::Muzzle, at, forward);
    }

    /// L'éclair d'un habitant qui tire vers ce qu'il vise : à la bouche de son arme, ou devant sa
    /// poitrine quand on ne la voit pas.
    pub(crate) fn resident_muzzle(&mut self, muzzle: Option<[f32; 3]>, chest: [f32; 3], aim: [f32; 3]) {
        let Some(renderer) = self.renderer.as_mut() else { return };
        let to: [f32; 3] = std::array::from_fn(|k| aim[k] - chest[k]);
        let length = to.iter().map(|v| v * v).sum::<f32>().sqrt().max(1e-6);
        let direction = to.map(|v| v / length);
        // Un peu devant le corps, pour que l'éclair ne naisse pas dans le torse.
        let at = muzzle.unwrap_or_else(|| std::array::from_fn(|k| chest[k] + direction[k] * 40.0));
        renderer.emit(Effect::Muzzle, at, direction);
    }

    /// Le sang d'un habitant touché par un autre.
    pub(crate) fn resident_wound(&mut self, who: u32, at: [f32; 3], from: [f32; 3]) {
        let to: [f32; 3] = std::array::from_fn(|k| at[k] - from[k]);
        let length = to.iter().map(|v| v * v).sum::<f32>().sqrt().max(1e-6);
        self.wound_at(who, at, to.map(|v| v / length));
    }

    /// Ce que foulent des pieds : l'eau, le relief, ou la coque du décor sous eux.
    pub(crate) fn floor_matter(&self, feet: [f32; 3]) -> Option<u8> {
        const WATER: u8 = 8;
        let relief = self.scene.relief();
        let water = self.renderer.as_ref().and_then(|r| r.water_height_at(feet[0], feet[1]));
        if water.is_some_and(|level| level > feet[2] + 5.0) {
            return Some(WATER);
        }
        let hit = self.scene.solid().ray_surface([feet[0], feet[1], feet[2] + 40.0], [0.0, 0.0, -1.0], 80.0, relief);
        // Un plancher dont le modèle ne dit rien est de pierre : c'est la valeur par défaut du jeu.
        hit.and_then(|hit| hit.2).or(relief.is_none().then_some(0))
    }

    /// Le choc d'une arme sur une matière (voir [`impact`]).
    pub(crate) fn thud(&mut self, weapon: u32, kind: usize, at: [f32; 3]) {
        let sound = self.scene.contents.impacts.sound(weapon, kind);
        self.sound_at(sound, at);
    }

    /// La gerbe là où une balle du joueur s'est arrêtée, et son bruit si on donne l'arme.
    pub(crate) fn show_impact(&mut self, weapon: u32, eye: [f32; 3], direction: [f32; 3], struck: &Struck) {
        let matter = self.scene.stuff_struck(struck).map(Stuff::matter);
        let kind = match *struck {
            Struck::Reference(..) | Struck::Loose(..) if matter.is_some() => impact::kind_of(matter.unwrap_or(0)),
            Struck::Reference(target, _) if self.scene.machine.facts_of(target).is_some() => {
                self.scene.contents.impacts.body(self.scene.machine.base_of(target))
            }
            // Le rayon s'arrête sur la boîte de l'objet, un peu avant sa coque.
            Struck::Reference(_, distance) => {
                let hit = self.scene.solid().ray_surface(eye, direction, distance + 40.0, None);
                impact::kind_of(hit.filter(|hit| hit.0 > distance - 40.0).and_then(|hit| hit.2).unwrap_or(0))
            }
            Struck::Scenery(_, _, material) => impact::kind_of(material.unwrap_or(0)),
            Struck::Loose(..) | Struck::Nothing => return,
        };
        let (distance, stop) = match *struck {
            Struck::Reference(target, distance) => {
                let resident = self.scene.machine.facts_of(target).is_some();
                (distance, if resident { Stop::Resident } else { Stop::Object(matter) })
            }
            Struck::Loose(_, distance) => (distance, Stop::Object(matter)),
            Struck::Scenery(distance, normal, material) => (distance, Stop::Scenery { normal, material }),
            Struck::Nothing => return,
        };
        let across = self.player_across();
        let Some(renderer) = self.renderer.as_mut() else { return };
        let end: [f32; 3] = std::array::from_fn(|k| eye[k] + direction[k] * distance);
        // Le renderer ne connaît que l'eau du lieu où est le joueur.
        let water = if across { None } else { renderer.water_height_at(end[0], end[1]) };
        let Splash { kind: splashed, at, normal, mark } = splash(eye, direction, distance, stop, water);
        match *struck {
            Struck::Reference(target, _) if splashed == Effect::Blood && matches!(stop, Stop::Resident) => {
                self.wound_at(target, at, direction)
            }
            _ => {
                let (at, normal) = (self.felt(at), self.felt_way(normal));
                if let Some(renderer) = self.renderer.as_mut() {
                    renderer.emit_with_mark(splashed, at, normal, mark);
                }
            }
        }
        self.thud(weapon, if splashed == Effect::Water { impact::WATER } else { kind }, at);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOWN: [f32; 3] = [0.6, 0.0, -0.8];

    #[test]
    fn a_shot_into_water_only_splashes_at_the_surface() {
        let rock = Stop::Scenery { normal: [0.0, 0.0, 1.0], material: None };
        let s = splash([0.0, 0.0, 100.0], DOWN, 200.0, rock, Some(20.0));
        assert_eq!(s.kind, Effect::Water);
        assert!((s.at[2] - 20.0).abs() < 1e-4 && (s.at[0] - 60.0).abs() < 1e-3);
        assert!(!s.mark);
    }

    #[test]
    fn water_below_the_stop_changes_nothing() {
        let s = splash([0.0, 0.0, 100.0], DOWN, 50.0, Stop::Resident, Some(20.0));
        assert_eq!(s.kind, Effect::Blood);
        assert!(!s.mark, "un habitant bouge : pas de marque");
    }

    #[test]
    fn the_ground_gives_its_material_and_the_face_its_normal() {
        let slope = [0.0, 0.6, 0.8];
        let s = splash([0.0, 0.0, 100.0], DOWN, 50.0, Stop::Scenery { normal: slope, material: Some(9) }, None);
        assert_eq!((s.kind, s.normal, s.mark), (Effect::Wood, slope, true));
        let wall = [-1.0, 0.0, 0.0];
        let rock = splash([0.0, 0.0, 100.0], DOWN, 50.0, Stop::Scenery { normal: wall, material: None }, None);
        assert_eq!((rock.kind, rock.normal), (Effect::Stone, wall));
    }
}
