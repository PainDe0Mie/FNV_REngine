//! La table de roulette : le tapis, le cylindre et sa bille, le sélecteur, et une pile par mise.
//!
//! Les trois séquences `Spin_…` portent la bille **et** la caméra, qui va voir le cylindre puis revient.
//! Elles finissent toutes au même endroit : c'est le cylindre qu'on décale, pendant qu'il tourne, pour
//! que la bonne case soit sous la bille.

use std::f32::consts::TAU;
use std::sync::Arc;

use super::stage::{self, Lamp, Lens, Stage, turn};
use crate::formats::esm::casino::Casino;
use crate::formats::nif::NifTransform;
use crate::game::casino::roulette::{Phase, Roulette, WHEEL};
use crate::render::Renderer;
use crate::render::machine::Machine;
use crate::vfs::VirtualFileSystem;

/// La table dont on emprunte le regard : celle de la Sierra Madre a perdu sa caméra.
const USUAL: &str = r"meshes\terminals\nv_roulette\nv_roulette-table.nif";
const SELECTOR: &str = r"meshes\terminals\nv_roulette\nv_roulette-bet.nif";
/// Le champ de la caméra du modèle, à une unité.
const HALF: [f32; 2] = [0.4142, 0.3107];
/// Ses trois lampes, qui pendent à la caméra, ramenées au repos dans le repère de la table.
const LAMPS: [Lamp; 3] = [
    ([32.47, -53.73, 22.32], [0.22, 0.22, 0.19]),
    ([7.66, -4.81, 45.53], [0.88, 0.86, 0.75]),
    ([-43.65, 63.86, -2.78], [0.59, 0.57, 0.5]),
];
const AMBIENT: f32 = 0.15;
/// L'angle, sur le cylindre, du bord de la première case de sa texture.
const FIRST: f32 = -15.3 / 360.0 * TAU;
/// Quand la bille quitte le bord : elle suit ensuite le cylindre, qui doit avoir fini de se décaler.
const DROP: f32 = 4.4;
/// La pile du modèle est sous le tapis ; un jeton la fait sortir de tant, jusqu'à sa hauteur.
const THICKNESS: f32 = 0.2;
const TALLEST: f32 = 2.0;
/// Le sélecteur et la croix du refus n'ont pas de texture : on leur en donne une.
const GREEN: &str = r"casino\sélecteur";
const RED: &str = r"casino\mise refusée";

pub(crate) struct Props {
    table: Machine,
    /// Celle qui porte la caméra, si ce n'est pas elle.
    eye: Option<Machine>,
    selector: Machine,
    /// Une pile par mise posée, prêtées dans l'ordre des mises.
    stacks: Vec<Machine>,
}

/// De combien tourner le cylindre pour que cette case soit sous la bille, dans cette pose.
fn settle(table: &Machine, pose: &[NifTransform], number: u8) -> Option<f32> {
    let world = table.skeleton.to_world(pose);
    let (ball, wheel) = (&world[table.skeleton.find("Ball")?], &world[table.skeleton.find("Roulette_Wheel")?]);
    let to: [f32; 3] = std::array::from_fn(|i| ball.translation[i] - wheel.translation[i]);
    let own: [f32; 2] = std::array::from_fn(|j| (0..3).map(|i| wheel.rotation[i][j] * to[i]).sum());
    let rank = WHEEL.iter().position(|&n| n == number)?;
    let pocket = FIRST + TAU * (rank as f32 + 0.5) / WHEEL.len() as f32;
    let angle = own[1].atan2(own[0]) - pocket;
    Some((angle + TAU / 2.0).rem_euclid(TAU) - TAU / 2.0)
}

impl Props {
    pub fn load(vfs: &VirtualFileSystem, renderer: &mut Renderer, casino: &Casino) -> Option<Self> {
        let mut table = stage::load(vfs, &format!(r"meshes\{}", casino.roulette_table))?.textured_only();
        stage::bake(&mut table, &LAMPS, AMBIENT);
        let eye = table.skeleton.find("Camera01").is_none().then(|| stage::load(vfs, USUAL)).flatten();
        let mut selector = stage::load(vfs, SELECTOR)?;
        let mut rank = 0;
        // Les deux pièces se suivent dans le fichier : le sélecteur, puis la croix.
        selector.prepare(|texture, _, vertices| {
            *texture = [GREEN, RED][rank.min(1)].to_string();
            rank += 1;
            vertices.iter_mut().for_each(|vertex| vertex.color = [255; 4]);
        });
        for (name, color) in [(GREEN, [40, 255, 60, 255]), (RED, [255, 40, 30, 255])] {
            let picture: Arc<wgpu::BindGroup> = renderer.picture("Sélecteur de la roulette", 1, 1, &color);
            renderer.textures.keep(name, picture);
        }
        Some(Self { table, eye, selector, stacks: Vec::new() })
    }

    pub fn hide(&mut self, renderer: &mut Renderer) {
        self.table.hide(renderer);
        self.selector.hide(renderer);
        self.stacks.iter_mut().for_each(|stack| stack.hide(renderer));
    }

    /// La pose de la table à cet instant de la partie.
    fn pose(&self, game: &Roulette) -> Vec<NifTransform> {
        let time = if let Phase::Spinning(time) = game.phase { time } else { f32::INFINITY };
        let Some(number) = game.fallen else { return self.table.rest() };
        let sequence = format!("Spin_{}", game.throw + 1);
        let mut pose = stage::posed(&self.table, &sequence, time);
        let end = stage::posed(&self.table, &sequence, f32::INFINITY);
        if let (Some(angle), Some(wheel)) = (settle(&self.table, &end, number), self.table.skeleton.find("Roulette_Wheel")) {
            turn(&mut pose[wheel], angle * (time / DROP).min(1.0));
        }
        pose
    }

    /// D'où l'on regarde la table à cet instant.
    fn lens(&self, game: &Roulette) -> Option<Lens> {
        let table = self.eye.as_ref().unwrap_or(&self.table);
        let time = if let Phase::Spinning(time) = game.phase { time } else { f32::INFINITY };
        let pose = match game.fallen {
            Some(_) => stage::posed(table, &format!("Spin_{}", game.throw + 1), time),
            None => table.rest(),
        };
        let world = table.skeleton.to_world(&pose);
        let at = |name: &str| table.skeleton.find(name).map(|node| world[node].translation);
        Some(Lens::toward(at("Camera01")?, at("Camera01.Target")?, HALF))
    }

    pub fn show(
        &mut self,
        stage: &mut Stage,
        renderer: &mut Renderer,
        vfs: &VirtualFileSystem,
        casino: &Casino,
        game: &Roulette,
    ) {
        let pose = self.pose(game);
        if let Some(lens) = self.lens(game) {
            stage.look(renderer, &lens);
        }
        stage.show(&mut self.table, renderer, vfs, pose, &|_| false);

        let hidden = match (game.phase, game.refused) {
            (Phase::Betting, None) => ["Bet_Invalid", ""],
            (Phase::Betting, Some(_)) => ["Bet_Selector", ""],
            _ => ["Bet_Selector", "Bet_Invalid"],
        };
        let mut pose = match game.dip {
            Some(time) => stage::posed(&self.selector, "Bet", time),
            None => self.selector.rest(),
        };
        let at = game.spots[game.aimed].at;
        shift(&mut pose, [at[0], at[1], 0.0]);
        stage.show(&mut self.selector, renderer, vfs, pose, &|node| hidden.contains(&node));

        while self.stacks.len() < game.bets.len() {
            let Some(model) = casino.chips.last() else { break };
            let Some(mut stack) = stage::load(vfs, &format!(r"meshes\{model}")) else { break };
            stage::bake(&mut stack, &LAMPS, AMBIENT);
            self.stacks.push(stack);
        }
        for (rank, stack) in self.stacks.iter_mut().enumerate() {
            let Some(&(spot, amount)) = game.bets.get(rank) else {
                stack.hide(renderer);
                continue;
            };
            let mut pose = stack.rest();
            let at = game.spots[spot].at;
            shift(&mut pose, [at[0], at[1], (amount as f32 * THICKNESS).min(TALLEST)]);
            stage.show(stack, renderer, vfs, pose, &|_| false);
        }
    }

    /// L'endroit du tapis sous ce point de l'écran.
    pub fn under(&self, stage: &Stage, renderer: &Renderer, cursor: [f32; 2], game: &Roulette) -> Option<[f32; 2]> {
        let lens = self.lens(game)?;
        let ray = stage.ray(renderer, &lens, cursor);
        let far = -lens.at[2] / ray[2];
        (far > 0.0).then(|| [lens.at[0] + ray[0] * far, lens.at[1] + ray[1] * far])
    }
}

/// Déplace ce que porte la racine, qui est elle-même prise par la table.
fn shift(pose: &mut [NifTransform], by: [f32; 3]) {
    if let Some(node) = pose.get_mut(1) {
        (0..3).for_each(|axis| node.translation[axis] += by[axis]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// La bille finit dans la case tirée, quelle qu'elle soit, et la caméra revient au tapis.
    #[test]
    #[ignore = "nécessite les données Steam de Fallout New Vegas"]
    fn installed_every_table_has_its_eye() {
        let vfs = VirtualFileSystem::mount(crate::vfs::installed_data()).unwrap();
        for path in [r"terminals\nv_roulette\nv_roulette-table.nif", r"nvdlc01\terminals\nvdlc01_roulette\nvdlc01_roulette-table.nif"] {
            let table = stage::load(&vfs, &format!(r"meshes\{path}")).unwrap();
            let eye = if table.skeleton.find("Camera01").is_some() { table } else { stage::load(&vfs, USUAL).unwrap() };
            assert!(["Camera01", "Camera01.Target"].iter().all(|name| eye.skeleton.find(name).is_some()), "{path}");
        }
    }

    #[test]
    #[ignore = "nécessite les données Steam de Fallout New Vegas"]
    fn installed_the_ball_ends_in_any_pocket() {
        let vfs = VirtualFileSystem::mount(crate::vfs::installed_data()).unwrap();
        let table = stage::load(&vfs, r"meshes\terminals\nv_roulette\nv_roulette-table.nif").unwrap();
        let wheel = table.skeleton.find("Roulette_Wheel").unwrap();
        let camera = table.skeleton.find("Camera01").unwrap();
        let mut before = table.rest()[camera].translation;
        for throw in ["Spin_1", "Spin_2", "Spin_3"] {
            let end = stage::posed(&table, throw, f32::INFINITY);
            for number in WHEEL {
                let mut pose = end.clone();
                turn(&mut pose[wheel], settle(&table, &end, number).unwrap());
                assert!(settle(&table, &pose, number).unwrap().abs() < 0.01, "{throw} {number}");
            }
            // Chaque coup reprend la caméra où le précédent l'a laissée, et va voir le cylindre.
            let eye = |time: f32| stage::posed(&table, throw, time)[camera].translation;
            // Une fois descendue, elle ne change plus de case, à un rebond près.
            let turned = |time: f32| settle(&table, &stage::posed(&table, throw, time), 0).unwrap();
            assert!((turned(5.5) - turned(9.8)).abs() < TAU / 38.0, "{throw}");
            let gap = |a: [f32; 3], b: [f32; 3]| (0..3).map(|i| (a[i] - b[i]).powi(2)).sum::<f32>().sqrt();
            assert!(gap(before, eye(0.0)) < 0.1 && gap(before, eye(4.0)) > 20.0, "{throw}");
            before = eye(f32::INFINITY);
        }
    }
}
