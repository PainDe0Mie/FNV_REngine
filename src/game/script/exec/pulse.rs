//! Les capacités qui touchent aussi l'entourage du joueur.
//!
//! Une seule compte dans le jeu : l'impulsion que lance une tenue de faction
//! (`DisguiseFactionPulseActorEffect`), chaque seconde et à vingt-cinq pieds. Son script retire aux
//! chiens renifleurs et aux officiers l'amitié que la tenue inspire aux autres, puis la leur rend quand
//! l'effet s'achève : le déguisement ne tient que de loin.

use super::{Event, Machine, distance};
use crate::formats::esm::magic::{Dose, EffectKind};

/// Un pied, en unités du jeu. L'étendue d'une capacité s'écrit en pieds.
const FOOT: f32 = 21.333;

/// L'effet d'une capacité du joueur sur quelqu'un d'autre.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Pulse {
    who: u32,
    /// La capacité, son effet et le script de celui-ci.
    source: u32,
    kind: u32,
    script: u32,
    left: f32,
}

impl Pulse {
    pub(super) fn is(&self, who: u32, kind: Option<u32>, source: Option<u32>) -> bool {
        self.who == who && (Some(self.kind) == kind || Some(self.source) == source)
    }
}

impl Machine {
    /// Étend l'effet à ceux qui sont assez près. Qui l'a déjà le garde plus longtemps.
    pub(super) fn spread(&mut self, source: u32, kind: EffectKind, dose: &Dose) {
        if dose.area <= 0.0 || dose.duration <= 0.0 || kind.archetype != EffectKind::SCRIPT {
            return;
        }
        let near: Vec<u32> = self.bystanders.iter().copied()
            .filter(|&who| self.where_is(who).is_some_and(|at| distance(at, self.now.player) <= dose.area * FOOT))
            .collect();
        for who in near {
            if let Some(pulse) = self.player.pulses.iter_mut().find(|p| p.who == who && p.source == source && p.kind == dose.kind) {
                pulse.left = dose.duration;
                continue;
            }
            self.player.pulses.push(Pulse { who, source, kind: dose.kind, script: kind.script, left: dose.duration });
            self.run_effect_on(who, kind.script, &Event::ScriptEffectStart, Vec::new(), 0.0);
        }
    }

    pub(super) fn tick_pulses(&mut self, dt: f32) {
        if self.player.pulses.is_empty() {
            return;
        }
        for pulse in &mut self.player.pulses {
            pulse.left -= dt;
        }
        let over: Vec<Pulse> = self.player.pulses.extract_if(.., |pulse| pulse.left <= 0.0).collect();
        for pulse in over {
            self.run_effect_on(pulse.who, pulse.script, &Event::ScriptEffectFinish, Vec::new(), 0.0);
        }
    }
}
