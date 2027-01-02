//! La réaction aux coups : un membre qui cède arrête un instant celui qui se battait.
//!
//! Le geste vient de l'arbre du jeu, qui choisit d'après le membre touché, son état et l'allure :
//! voir `Machine::flinch`. Il se joue par-dessus la pose, et les jambes gardent leur pas.

use crate::App;
use std::collections::HashMap;
use std::sync::Arc;

/// Le répit entre deux réactions, une fois la première finie. Une approximation : le délai de
/// l'exécutable n'est pas connu, et l'`IDLE` n'en donne pas (0 s pour les 18 gestes humains). Sans
/// lui, une arme automatique sur un bras cassé figerait sa cible jusqu'à sa mort.
const RESPITE: f32 = 1.5;

#[derive(Debug, Default)]
pub(crate) struct Flinches {
    /// Les branches de l'arbre où chercher, par dossier de séquences.
    branches: HashMap<String, Arc<[u32]>>,
    /// Le temps avant que chacun puisse agir, puis réagir de nouveau.
    reeling: HashMap<u32, (f32, f32)>,
}

impl Flinches {
    /// Laisse passer le temps.
    pub(crate) fn step(&mut self, dt: f32) {
        self.reeling.retain(|_, (busy, until)| {
            *busy = (*busy - dt).max(0.0);
            *until -= dt;
            *until > 0.0
        });
    }

    /// Il réagit, pour `time` secondes.
    fn begin(&mut self, who: u32, time: f32) {
        self.reeling.insert(who, (time, time + RESPITE));
    }

    fn may(&self, who: u32) -> bool {
        !self.reeling.contains_key(&who)
    }

    /// Le temps pendant lequel il ne peut pas frapper.
    pub(crate) fn busy(&self, who: u32) -> f32 {
        self.reeling.get(&who).map_or(0.0, |r| r.0)
    }
}

impl App {
    /// Fait réagir ceux que les coups de l'image viennent de toucher.
    pub(crate) fn tick_flinches(&mut self, dt: f32) {
        self.hostiles.flinches.step(dt);
        let struck = self.scene.machine.take_struck();
        if struck.is_empty() {
            return;
        }
        let contents = self.scene.contents.clone();
        for (who, limb) in struck {
            if !self.hostiles.flinches.may(who) {
                continue;
            }
            let Some((folder, moving)) = self.cast_by(who).and_then(|(cast, _)| {
                cast.gait(who).map(|(folder, moving)| (folder.to_owned(), moving))
            }) else { continue };
            let branches = self.hostiles.flinches.branches.entry(folder).or_insert_with_key(|folder| {
                contents.gestures.flinches(folder).into()
            }).clone();
            let Some(idle) = self.scene.machine.flinch(&contents.gestures, &branches, who, limb, moving) else { continue };
            if self.act(who, idle, true)
                && let Some((cast, _)) = self.cast_by(who)
            {
                let time = cast.gesture_left(who);
                println!("[Combat] {who:08X} accuse le coup ({time:.1} s).");
                self.hostiles.flinches.begin(who, time);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn someone_reeling_gets_a_respite_before_reeling_again() {
        let mut flinches = Flinches::default();
        flinches.begin(7, 1.0);
        assert!(!flinches.may(7) && flinches.may(8));
        assert_eq!(flinches.busy(7), 1.0);
        flinches.step(1.2);
        // Il peut de nouveau frapper, mais pas encore être arrêté.
        assert_eq!(flinches.busy(7), 0.0);
        assert!(!flinches.may(7));
        flinches.step(RESPITE);
        assert!(flinches.may(7));
    }
}
