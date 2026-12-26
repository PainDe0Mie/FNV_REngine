//! La table de blackjack : `NV_Blackjack-Table`, les cartes de `NV_Blackjack-Hand1`, `-Hand2` et
//! `-Dealer`, et les piles de jetons.
//!
//! Chaque séquence dit où sont **toutes** les cartes d'une main pendant que l'une arrive : il suffit de
//! jouer celle de la dernière carte, et de cacher celles qu'on n'a pas encore.

use std::sync::Arc;

use super::stage::{self, Lamp, Lens, Stage};
use crate::formats::esm::casino::Casino;
use crate::game::casino::blackjack::{Blackjack, Card, Seat, Step};
use crate::render::Renderer;
use crate::render::machine::Machine;
use crate::vfs::VirtualFileSystem;

const HANDS: [(&str, &str); 2] = [
    (r"meshes\terminals\nv_blackjack\nv_blackjack-hand1.nif", "Hand1"),
    (r"meshes\terminals\nv_blackjack\nv_blackjack-hand2.nif", "Hand2"),
];
const DEALER: &str = r"meshes\terminals\nv_blackjack\nv_blackjack-dealer.nif";
/// La caméra du modèle (`object0`), et ses trois lampes.
const LENS: Lens = Lens {
    at: [-32.23, 25.41, 36.33],
    right: [-0.565, -0.819, 0.096],
    forward: [0.539, -0.455, -0.709],
    up: [0.625, -0.349, 0.699],
    half: [0.4142, 0.233],
};
const LAMPS: [Lamp; 3] = [
    ([-63.19, -12.75, 33.15], [0.44, 0.43, 0.37]),
    ([-12.36, 10.96, 21.71], [0.66, 0.64, 0.56]),
    ([61.52, 0.14, -1.43], [0.59, 0.56, 0.5]),
];
const AMBIENT: f32 = 0.12;
/// L'éclairement d'une carte posée à plat devant le joueur, que rien ne change ensuite.
const CARDS: [f32; 3] = [0.95, 0.93, 0.85];
/// La valeur des cinq piles, dans l'ordre des jetons du casino, et l'épaisseur d'un jeton. Au repos
/// les piles de dix sont sous le tapis : on en sort ce qu'il faut.
const VALUES: [i32; 5] = [1, 5, 10, 25, 100];
const THICKNESS: f32 = 0.2;
const FELT: f32 = 0.05;
/// Les deux flèches vertes qui désignent la main à jouer n'ont pas de texture : on leur en donne une.
const ARROWS: [&str; 2] = [r"casino\première main", r"casino\seconde main"];

pub(crate) struct Props {
    table: Machine,
    hands: [Machine; 2],
    dealer: Machine,
    chips: Vec<Machine>,
}

/// Une main du modèle, au dos du paquet de la maison.
fn cards(vfs: &VirtualFileSystem, path: &str, casino: &Casino) -> Option<Machine> {
    let mut machine = stage::load(vfs, path)?.textured_only();
    machine.prepare(|texture, _, vertices| {
        if texture.to_ascii_lowercase().ends_with("_back.dds") {
            *texture = casino.back().unwrap_or_default();
        }
        for vertex in vertices {
            (0..3).for_each(|c| vertex.color[c] = (255.0 * CARDS[c]) as u8);
        }
    });
    Some(machine)
}

/// Combien de jetons de chaque valeur font cette mise, les plus gros d'abord.
fn change(mut amount: i32) -> [i32; 5] {
    let mut counts = [0; 5];
    for (count, value) in counts.iter_mut().zip(VALUES).rev() {
        *count = amount / value;
        amount %= value;
    }
    counts
}

impl Props {
    pub fn load(vfs: &VirtualFileSystem, renderer: &mut Renderer, casino: &Casino) -> Option<Self> {
        let mut table = stage::load(vfs, &format!(r"meshes\{}", casino.blackjack_table))?;
        stage::bake(&mut table, &LAMPS, AMBIENT);
        table.prepare(|texture, _, vertices| {
            if texture.to_ascii_lowercase().ends_with("_back.dds") {
                *texture = casino.back().unwrap_or_default();
            }
            // Les ombres non plus n'ont pas de texture : les flèches se reconnaissent à leur taille.
            let wide = |axis: usize| {
                let along = vertices.iter().map(|v| v.position[axis]);
                along.clone().fold(f32::MIN, f32::max) - along.fold(f32::MAX, f32::min)
            };
            if texture.is_empty() && wide(0) < 2.5 && wide(1) < 2.5 {
                *texture = ARROWS[usize::from(vertices[0].position[1] < 7.5)].to_string();
                vertices.iter_mut().for_each(|v| v.color = [255; 4]);
            }
        });
        let green: Arc<wgpu::BindGroup> = renderer.picture("Flèche du blackjack", 1, 1, &[0, 255, 0, 255]);
        for arrow in ARROWS {
            renderer.textures.keep(arrow, green.clone());
        }
        let mut chips = Vec::new();
        for model in casino.chips.iter().take(VALUES.len()) {
            let mut stack = stage::load(vfs, &format!(r"meshes\{model}"))?;
            stage::bake(&mut stack, &LAMPS, AMBIENT);
            chips.push(stack);
        }
        let [first, second] = HANDS.map(|(path, _)| cards(vfs, path, casino));
        Some(Self { table: table.textured_only(), hands: [first?, second?], dealer: cards(vfs, DEALER, casino)?, chips })
    }

    pub fn hide(&mut self, renderer: &mut Renderer) {
        let Self { table, hands, dealer, chips } = self;
        [table, dealer].into_iter().chain(hands).chain(chips).for_each(|machine| machine.hide(renderer));
    }

    pub fn show(
        &mut self,
        stage: &mut Stage,
        renderer: &mut Renderer,
        vfs: &VirtualFileSystem,
        casino: &Casino,
        game: &Blackjack,
    ) {
        stage.look(renderer, &LENS);
        let (step, time) = game.step().map_or((None, 0.0), |(step, time)| (Some(step), time));

        let pointed = game.pointed();
        self.table.conceal(|texture, _| {
            ARROWS.iter().position(|arrow| *arrow == texture).map(|hand| pointed != Some(hand))
        });
        let pose = match step {
            Some(Step::ClearHands) => stage::posed(&self.table, "Players_Discard", time),
            Some(Step::ClearDealer) => stage::posed(&self.table, "Dealers_Discard", time),
            _ => self.table.rest(),
        };
        stage.show(&mut self.table, renderer, vfs, pose, &|_| false);

        for (rank, (machine, (_, name))) in self.hands.iter_mut().zip(HANDS).enumerate() {
            let held = game.hands.get(rank).map_or(&[][..], |hand| &hand.cards);
            let (count, end) = (held.len(), f32::INFINITY);
            let (sequence, time) = match step {
                Some(Step::ClearHands) => (format!("{name}_Discard"), time),
                Some(Step::Deal(Seat::Hand(hand), _)) if hand == rank => (format!("{name}_{count:02}"), time),
                Some(Step::Split) if rank == 1 => (format!("{name}_01"), time),
                _ => (format!("{name}_{count:02}"), end),
            };
            place(machine, name, held, casino, (&sequence, time), stage, renderer, vfs);
        }

        let count = game.dealer.len();
        let (sequence, time) = match step {
            Some(Step::ClearDealer) => ("Dealer_Discard".to_string(), time),
            Some(Step::Reveal) => ("Dealer_Reveal".to_string(), time),
            Some(Step::Deal(Seat::Dealer, _)) => (format!("Dealer_{count:02}"), time),
            _ if game.revealed && count == 2 => ("Dealer_Reveal".to_string(), f32::INFINITY),
            _ => (format!("Dealer_{count:02}"), f32::INFINITY),
        };
        place(&mut self.dealer, "Dealer", &game.dealer, casino, (&sequence, time), stage, renderer, vfs);

        for (machine, count) in self.chips.iter_mut().zip(change(game.staked())) {
            let mut pose = machine.rest();
            if let Some(stack) = pose.get_mut(1) {
                stack.translation[2] += FELT + THICKNESS * count as f32;
            }
            stage.show(machine, renderer, vfs, pose, &|_| count == 0);
        }
    }
}

/// Montre une main : ses cartes, pas les suivantes, au moment donné de cette séquence.
#[allow(clippy::too_many_arguments)]
fn place(
    machine: &mut Machine,
    name: &str,
    held: &[Card],
    casino: &Casino,
    (sequence, time): (&str, f32),
    stage: &Stage,
    renderer: &mut Renderer,
    vfs: &VirtualFileSystem,
) {
    for (rank, card) in held.iter().enumerate() {
        if let Some(face) = casino.face(card.suit, card.rank) {
            machine.set_texture(&format!("{name}_{:02}", rank + 1), &face);
        }
    }
    let pose = if held.is_empty() { machine.rest() } else { stage::posed(machine, sequence, time) };
    let waiting: Vec<String> = (held.len() + 1..=7).map(|rank| format!("{name}_{rank:02}")).collect();
    stage.show(machine, renderer, vfs, pose, &|node| waiting.iter().any(|hidden| hidden == node));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stake_is_paid_with_the_biggest_chips() {
        assert_eq!(change(200), [0, 0, 0, 0, 2]);
        assert_eq!(change(94), [4, 1, 1, 3, 0]);
        assert_eq!(change(0), [0; 5]);
    }

    /// Les modèles ont bien les séquences et les nœuds que ce module nomme.
    #[test]
    #[ignore = "nécessite les données Steam de Fallout New Vegas"]
    fn installed_the_models_have_every_card_and_every_move() {
        let vfs = VirtualFileSystem::mount(crate::vfs::installed_data()).unwrap();
        for (path, name) in [HANDS[0], HANDS[1], (DEALER, "Dealer")] {
            let machine = stage::load(&vfs, path).unwrap();
            for rank in 1..=7 {
                let card = format!("{name}_{rank:02}");
                assert!(machine.sequence(&card).is_some() && machine.skeleton.find(&card).is_some(), "{card}");
            }
            assert!(machine.sequence(&format!("{name}_Discard")).is_some());
        }
        // La carte cachée du croupier est la première, et `Dealer_Reveal` la retourne.
        let dealer = stage::load(&vfs, DEALER).unwrap();
        let hole = dealer.skeleton.find("Dealer_01").unwrap();
        let up = |sequence: &str| dealer.skeleton.to_world(&stage::posed(&dealer, sequence, 9.0))[hole].rotation[2][2];
        assert!(up("Dealer_02") < -0.9 && up("Dealer_Reveal") > 0.9);
    }
}
