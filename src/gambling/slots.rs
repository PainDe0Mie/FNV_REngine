//! La machine à sous : la caisse, son bras et ses pièces, et les trois rouleaux, chacun son modèle.
//!
//! Un rouleau n'a qu'une séquence, qui fait des tours entiers et revient où il était. Pour tomber sur
//! un symbole, il se décale de ce qu'il faut pendant qu'il tourne.

use std::f32::consts::TAU;

use super::stage::{self, Lamp, Lens, Stage, turn};
use crate::formats::esm::casino::Casino;
use crate::game::casino::slots::{Phase, Slots};
use crate::render::Renderer;
use crate::render::machine::Machine;
use crate::vfs::VirtualFileSystem;

/// Les rouleaux, avec le nœud qui tourne et la face que désignent au repos les deux flèches de la vitre.
/// Elles sont au-dessus de l'axe : la face est celle qui regarde en haut de [`LINE`].
const REELS: [(&str, &str, usize); 3] = [("01", "Cylinder06", 0), ("02", "Cylinder05", 1), ("03", "Cylinder04", 2)];
#[cfg(test)]
const LINE: f32 = FACE * 0.7;
/// La face de chaque symbole du casino : le modèle range la cerise cinquième, le record la met à la fin.
const FACES: [usize; 7] = [0, 1, 2, 3, 5, 6, 4];
/// Sept symboles, deux fois le tour, séparés par autant d'ornements.
const FACE: f32 = TAU / 14.0;
/// Ce modèle n'a pas de caméra : la nôtre se tient devant, un peu au-dessus des rouleaux.
const EYE: ([f32; 3], [f32; 3], [f32; 2]) = ([0.0, -62.0, 33.0], [0.0, 0.0, 24.5], [0.42, 0.42]);
/// Les quatre lampes du modèle, force comprise.
const LAMPS: [Lamp; 4] = [
    ([-37.23, 13.42, 6.79], [0.59, 0.57, 0.5]),
    ([-7.14, -45.91, 59.74], [0.23, 0.23, 0.21]),
    ([37.24, -16.99, 27.7], [0.93, 0.92, 0.9]),
    ([-47.38, -27.96, 24.19], [0.79, 0.78, 0.71]),
];
const AMBIENT: f32 = 0.25;

pub(crate) struct Props {
    cabinet: Machine,
    reels: Vec<Machine>,
}

/// Met les symboles du casino à la place de ceux du modèle.
fn dress(machine: &mut Machine, casino: &Casino) {
    machine.prepare(|texture, _, _| {
        let name = texture.to_ascii_lowercase();
        let Some(at) = name.rfind("-symbol") else { return };
        let Some(face) = name[at + 7..].chars().next().and_then(|c| c.to_digit(10)) else { return };
        let symbol = FACES.iter().position(|&own| own + 1 == face as usize);
        if let Some(path) = symbol.and_then(|symbol| casino.symbols.get(symbol)) {
            *texture = format!(r"textures\{path}");
        }
    });
}

/// De combien tourner un rouleau pour qu'il montre ce symbole, au plus court.
fn offset(rest: usize, symbol: usize) -> f32 {
    // Les faces se répètent au bout d'un demi-tour.
    let steps = (rest + 7 - FACES[symbol]) % 7;
    FACE * (if steps > 3 { steps as f32 - 7.0 } else { steps as f32 })
}

impl Props {
    pub fn load(vfs: &VirtualFileSystem, casino: &Casino) -> Option<Self> {
        let model = format!(r"meshes\{}", casino.slot_machine);
        let mut cabinet = stage::load(vfs, &model)?.textured_only();
        stage::bake(&mut cabinet, &LAMPS, AMBIENT);
        dress(&mut cabinet, casino);
        let folder = &model[..model.rfind('\\')? + 1];
        let mut reels = Vec::new();
        for (number, ..) in REELS {
            // La Sierra Madre a sa caisse, et les rouleaux de tout le monde.
            let own = format!("{folder}nv_slotmachine-reel{number}.nif");
            let usual = format!(r"meshes\terminals\nv_slotmachine\nv_slotmachine-reel{number}.nif");
            let path = if vfs.read_mesh(&own).is_ok() { own } else { usual };
            let mut reel = stage::load(vfs, &path)?;
            dress(&mut reel, casino);
            reels.push(reel);
        }
        Some(Self { cabinet, reels })
    }

    pub fn hide(&mut self, renderer: &mut Renderer) {
        self.cabinet.hide(renderer);
        self.reels.iter_mut().for_each(|reel| reel.hide(renderer));
    }

    pub fn show(&mut self, stage: &mut Stage, renderer: &mut Renderer, vfs: &VirtualFileSystem, game: &Slots) {
        stage.look(renderer, &Lens::toward(EYE.0, EYE.1, EYE.2));
        let pose = match game.phase {
            Phase::Idle => self.cabinet.rest(),
            Phase::Spinning(time) => stage::posed(&self.cabinet, "Forward", time),
            Phase::Paying(time) => stage::posed(&self.cabinet, "Backward", time),
            Phase::Listing(time) => stage::posed(&self.cabinet, "Payout_In", time),
            Phase::Closing(time) => stage::posed(&self.cabinet, "Payout_Out", time),
        };
        stage.show(&mut self.cabinet, renderer, vfs, pose, &|_| false);
        for (rank, (reel, (_, node, rest))) in self.reels.iter_mut().zip(REELS).enumerate() {
            let time = if let Phase::Spinning(time) = game.phase { time } else { f32::INFINITY };
            let mut pose = stage::posed(reel, "Forward", time);
            let (from, to) = (offset(rest, game.before[rank]), offset(rest, game.shown[rank]));
            if let Some(node) = reel.skeleton.find(node) {
                turn(&mut pose[node], from + (to - from) * game.progress(rank));
            }
            stage.show(reel, renderer, vfs, pose, &|_| false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Chaque symbole, demandé à chaque rouleau, arrive bien devant le joueur.
    #[test]
    #[ignore = "nécessite les données Steam de Fallout New Vegas"]
    fn installed_every_reel_can_stop_on_every_symbol() {
        let vfs = VirtualFileSystem::mount(crate::vfs::installed_data()).unwrap();
        for (number, node, rest) in REELS {
            let path = format!(r"meshes\terminals\nv_slotmachine\nv_slotmachine-reel{number}.nif");
            let mut reel = stage::load(&vfs, &path).unwrap();
            let node = reel.skeleton.find(node).unwrap();
            let still = reel.skeleton.to_world(&reel.rest())[node];
            for (symbol, face) in FACES.into_iter().enumerate() {
                let mut pose = stage::posed(&reel, "Forward", f32::INFINITY);
                turn(&mut pose[node], offset(rest, symbol));
                let turned = reel.skeleton.to_world(&pose)[node];
                let mut front = (f32::MAX, String::new());
                reel.prepare(|texture, _, vertices| {
                    // La face, prise au repos, remise dans le repère du nœud puis tournée.
                    for half in 0..2 {
                        let at = |v: &crate::render::shaders::ModelVertex| {
                            let p: [f32; 3] = std::array::from_fn(|i| v.position[i] - still.translation[i]);
                            let own: [f32; 3] =
                                std::array::from_fn(|j| (0..3).map(|i| still.rotation[i][j] * p[i]).sum());
                            let world = |row: usize| (0..3).map(|j| turned.rotation[row][j] * own[j]).sum::<f32>();
                            world(1) * LINE.cos() - world(2) * LINE.sin()
                        };
                        let depth = vertices[half * 4..half * 4 + 4].iter().map(at).sum::<f32>() / 4.0;
                        if depth < front.0 && !texture.to_ascii_lowercase().contains("symbols.") {
                            front = (depth, texture.to_ascii_lowercase());
                        }
                    }
                });
                assert!(front.1.ends_with(&format!("symbol{}.dds", face + 1)), "{number} {symbol} : {front:?}");
            }
        }
    }
}
