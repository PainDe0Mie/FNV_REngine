//! Les cris de ceux qui se battent, tels que le joueur les entend.
//!
//! La machine note ce qui arrive (voir `script::exec::cries`) ; ici, on choisit qui crie. Une seule voix à
//! la fois, comme pour tout ce qui se dit dans le moteur : un mort coupe la parole aux autres, et une
//! réplique de quête la coupe à tous. Le plugin fait le reste : 249 `Attack`, 156 `Hit`, 93 `Death`, que
//! leurs conditions donnent à la bonne voix.

use crate::App;
use crate::game::script::Cry;

/// D'où l'on entend quelqu'un crier, en unités (`fDialogMaxDistance`).
const EARSHOT: f32 = 2_000.0;
/// Le silence entre deux cris, et celui entre deux provocations, en secondes. Le jeu a ses réglages
/// (`fCombatDialogueAttackMinElapsedTime`…) dont le plugin ne donne pas les valeurs : celles-ci sont
/// les nôtres.
const BREATH: f32 = 1.0;
const TAUNTS: [f32; 2] = [5.0, 12.0];
/// Combien de blessés sur cent crient. Même remarque (`fCombatSpeakHitChance`).
const HURT: f32 = 35.0;

#[derive(Default)]
pub(crate) struct Barks {
    quiet: f32,
    /// Le temps avant la prochaine provocation.
    taunt: f32,
}

/// Ce qui passe avant le reste.
fn weight(topic: &str) -> u8 {
    match topic {
        "Death" => 4,
        "DeathResponse" => 3,
        "NormalToCombat" => 2,
        "CombatToNormal" => 0,
        _ => 1,
    }
}

impl App {
    pub(crate) fn tick_barks(&mut self, dt: f32) {
        let mut cries = self.scene.machine.take_cries();
        self.barks.quiet -= dt;
        self.barks.taunt -= dt;
        let fighters = self.scene.machine.fighters();
        if cries.is_empty() && (fighters.is_empty() || self.barks.taunt > 0.0) {
            return;
        }
        if self.barks.taunt <= 0.0 {
            let part = self.scene.machine.percent() / 100.0;
            self.barks.taunt = TAUNTS[0] + (TAUNTS[1] - TAUNTS[0]) * part;
            let able: Vec<u32> = fighters.iter().map(|&(who, _)| who).filter(|&who| !self.hostiles.flights.away(who)).collect();
            // N'importe lequel, puis ses voisins : un chien ou une voix sans provocation laisse son tour.
            let first = self.scene.machine.draw(&able).and_then(|who| able.iter().position(|&w| w == who)).unwrap_or(0);
            cries.extend(able[first..].iter().chain(&able[..first]).map(|&who| {
                let about = self.scene.machine.combat_target(who).unwrap_or(0);
                Cry { who, topic: "Attack", about }
            }));
        }
        cries.sort_by_key(|cry| std::cmp::Reverse(weight(cry.topic)));
        let feet = self.player.feet;
        let around = self.residents();
        for cry in cries {
            let last = cry.topic == "Death";
            if !last && self.barks.quiet > 0.0 || cry.topic == "Hit" && self.scene.machine.percent() >= HURT {
                continue;
            }
            let heard = around.iter().any(|&(who, at)| who == cry.who && crate::hostiles::distance(at, feet) <= EARSHOT);
            if !heard || self.hidden.contains(&cry.who) || self.scene.machine.limp(cry.who).is_some() {
                continue;
            }
            if self.bark(cry) {
                self.barks.quiet = BREATH;
                return;
            }
        }
    }

    fn bark(&mut self, cry: Cry) -> bool {
        let topic = self.scene.machine.cry_topic(cry.topic);
        let (Some(dialogue), Some(vfs)) = (self.dialogue.as_mut(), self.vfs.clone()) else { return false };
        let contents = self.scene.contents.clone();
        let spoke = dialogue.shout(cry.who, topic, cry.about, cry.topic == "Death", &contents, &mut self.scene.machine, &vfs);
        if spoke {
            if let Some((_, text)) = self.dialogue.as_ref().and_then(|d| d.subtitle()) {
                println!("[Cri] {:08X} ({}) : {text}", cry.who, cry.topic);
            }
            self.after_talk(false);
        }
        spoke
    }
}
