//! Qui fait quel geste, et quand.
//!
//! Quatre raisons d'en faire un, de la plus forte à la plus faible :
//! - un script le commande (`PlayIdle`), ou la réplique qui se dit nomme le sien — Doc lève la main
//!   en disant « Wouah, du calme » ;
//! - quelqu'un parle : le jeu range ses gestes de parole par émotion et par posture dans un arbre de
//!   conditions, et tire au sort dedans. Neuf fois sur dix, une voix neutre n'a qu'un léger
//!   balancement, et une fois sur dix les mains s'en mêlent ;
//! - il est à un repère, ou suit un paquet, qui disent quoi y faire : balayer, fumer, se chauffer les
//!   mains au feu ;
//! - personne ne parle ni ne bouge : le même arbre a de quoi changer d'appui ou s'enfoncer dans une
//!   chaise.

use std::collections::HashMap;

use crate::App;
use crate::formats::esm::gestures::Pastime;
use crate::game::people::SeatKind;
use crate::game::script::{Limp, Situation};
use crate::render::world::Idler;

/// Entre deux gestes d'un oisif, en secondes : cinq au moins, douze au plus.
const PAUSE: (f32, u32) = (5.0, 7);

/// Ce que les gestes demandent de retenir d'une image à l'autre.
#[derive(Default)]
pub(crate) struct Acting {
    /// La phrase en cours : qui la dit, quelle réplique, quelle phrase.
    line: Option<(u32, u32, usize)>,
    /// Le dernier geste de chacun : l'arbre du jeu s'en sert pour ne pas se répéter.
    last: HashMap<u32, u32>,
    /// Le temps avant le prochain geste de chaque oisif.
    waits: HashMap<u32, f32>,
    /// Où en est chacun de ce que son repère ou son paquet lui fait faire.
    pastimes: HashMap<u32, Progress>,
}

/// L'avancement d'une suite de gestes.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Progress {
    /// Le repère ou le paquet qui la donne.
    from: u32,
    /// Combien de gestes ont été faits.
    done: usize,
}

impl Progress {
    /// Choisir directement parmi les gestes jouables. Un pourcentage entier multiplié
    /// par cent puis réduit modulo quatre donnait toujours le premier geste.
    fn next(&mut self, pastime: &Pastime, able: &[u32], draw: impl FnOnce(&[u32]) -> Option<u32>) -> Option<u32> {
        if able.is_empty() || pastime.once && self.done >= if pastime.in_order { able.len() } else { 1 } {
            return None;
        }
        self.done += 1;
        match pastime.in_order {
            true => Some(able[(self.done - 1) % able.len()]),
            false => draw(able),
        }
    }
}

impl App {
    /// Fait faire un geste. Rend `false` si personne ne l'a fait.
    pub(crate) fn act(&mut self, who: u32, idle: u32, ordered: bool) -> bool {
        let contents = self.scene.contents.clone();
        let here = self.scene.here;
        let place = match self.crossing() {
            // On le voit par la porte ouverte.
            Some(crossing) if !self.scene.machine.is_at(who, here) => crossing.cell,
            _ => here,
        };
        let (Some(renderer), Some(vfs)) = (self.renderer.as_mut(), self.vfs.clone()) else { return false };
        let Some(cast) = self.scene.cast_of(place) else { return false };
        let done = cast.gesture(renderer, &vfs, &contents, who, idle, ordered);
        if done {
            self.acting.last.insert(who, idle);
        }
        done
    }

    /// Cherche dans l'arbre du jeu ce que `who` fait en ce moment.
    fn act_naturally(&mut self, who: u32, target: u32, emotion: Option<u32>, seat: Option<SeatKind>) {
        let contents = self.scene.contents.clone();
        let branch = match (emotion, seat) {
            (_, Some(_)) => "furnitureidles",
            (Some(_), None) => "dialogueidles",
            (None, None) => "generalidles",
        };
        let den = self.scene.cast_here().and_then(|cast| cast.den_of(who).map(|folder| contents.gestures.dens(folder)));
        let branches = den.unwrap_or_else(|| contents.forms_by_name.get(branch).copied().into_iter().collect());
        let last = self.acting.last.get(&who).copied().unwrap_or(0);
        let situation = Situation { emotion, seat, last };
        let machine = &mut self.scene.machine;
        let found = branches.into_iter().find_map(|branch| machine.natural_idle(&contents.gestures, branch, who, target, situation));
        if let Some(idle) = found {
            self.act(who, idle, false);
        }
    }

    /// Accorde les gestes à ce qui se dit et à ce qui se passe.
    pub(crate) fn tick_acting(&mut self, dt: f32) {
        self.tick_postures();
        let speech = self.dialogue.as_ref().and_then(|d| d.utterance());
        let line = speech.map(|s| (s.speaker, s.info, s.response));
        if line != self.acting.line {
            let before = std::mem::replace(&mut self.acting.line, line);
            if let Some((speaker, ..)) = before
                && let Some(cast) = self.scene.cast_here()
            {
                cast.hush(speaker);
            }
            // Qui se bat a les mains prises, et un mort n'en a plus l'usage.
            let free = |who| self.scene.machine.combat_target(who).is_none() && !self.scene.machine.is_dead(who);
            if let Some(speech) = speech.filter(|s| free(s.speaker)) {
                let own = self.scene.contents.infos.get(&speech.info)
                    .and_then(|info| info.responses.get(speech.response))
                    .map_or(0, |phrase| phrase.gesture);
                if own == 0 || !self.act(speech.speaker, own, true) {
                    self.speak_with_hands(speech);
                }
            }
        } else if let Some(speech) = speech.filter(|s| s.left > 1.5 && self.scene.machine.combat_target(s.speaker).is_none())
            && self.scene.cast_here().is_some_and(|cast| !cast.gesturing(speech.speaker))
        {
            // La phrase dure plus longtemps que son geste : un autre prend la suite.
            self.speak_with_hands(speech);
        }
        self.tick_idlers(dt, speech.map(|s| s.speaker));
    }

    /// Fait tomber, s'éteindre ou se relever ceux dont les scripts viennent de changer l'état.
    fn tick_postures(&mut self) {
        let Some(vfs) = self.vfs.clone() else { return };
        let contents = self.scene.contents.clone();
        let changed = self.scene.cast_here().map(|cast| cast.changed_postures()).unwrap_or_default();
        for (who, limp, folder) in changed {
            let idle = match limp {
                Some(Limp::Still) => self.scene.machine.limp_idle(&contents.gestures, who, &folder),
                _ => None,
            };
            if let Some(cast) = self.scene.cast_here() {
                cast.set_posture(&vfs, who, limp, idle);
            }
        }
    }

    fn speak_with_hands(&mut self, speech: crate::game::dialogue::Utterance) {
        let seat = self.scene.cast_here().and_then(|cast| cast.seat_of(speech.speaker));
        self.act_naturally(speech.speaker, speech.target, Some(speech.emotion), seat);
    }

    /// Fait faire à quelqu'un ce que demande son repère ou, à défaut, son paquet. Rend `false` s'ils ne
    /// demandent rien qu'il sache faire.
    ///
    /// 242 paquets nomment leurs gestes, dont 162 voyages : on les joue une fois arrivé.
    fn keep_busy(&mut self, dt: f32, idler: &Idler) -> bool {
        let who = idler.reference;
        let contents = self.scene.contents.clone();
        let gestures = &contents.gestures;
        let package = self.scene.machine.package_of(who);
        let arrived = || idler.seat.is_none() && self.directed.get(&who).is_none_or(|d| !d.on_the_way());
        let told = match idler.post {
            Some(marker) => gestures.markers.get(&marker).map(|pastime| (marker, pastime)),
            None if arrived() => gestures.routines.get(&package).map(|routine| (package, &routine.pastime)),
            None => None,
        };
        let Some((from, pastime)) = told.filter(|(_, pastime)| !pastime.idles.is_empty()) else {
            self.acting.pastimes.remove(&who);
            return false;
        };
        let Some(cast) = self.scene.cast() else { return false };
        let able: Vec<u32> = (pastime.idles.iter().copied())
            .filter(|id| gestures.idles.get(id).is_some_and(|idle| cast.can_play(who, &idle.path)))
            .collect();
        if able.is_empty() {
            return false;
        }
        let progress = self.acting.pastimes.entry(who).or_insert(Progress { from: 0, done: 0 });
        let wait = self.acting.waits.entry(who).or_insert(0.0);
        // Il arrive : le premier geste ne se fait pas attendre.
        if progress.from != from {
            (*progress, *wait) = (Progress { from, done: 0 }, 0.0);
        }
        *wait -= dt;
        if *wait > 0.0 {
            return true;
        }
        let machine = &mut self.scene.machine;
        let next = progress.next(pastime, &able, |choices| machine.draw(choices));
        *wait = pastime.pause;
        if let Some(idle) = next {
            self.act(who, idle, false);
        }
        true
    }

    fn tick_idlers(&mut self, dt: f32, speaker: Option<u32>) {
        let Some(cast) = self.scene.cast_here() else { return };
        let idlers = cast.idlers();
        let noises = cast.take_noises();
        for (position, name) in noises {
            self.audio.play_named_at(&name, position);
        }
        for idler in idlers.into_iter().filter(|i| Some(i.reference) != speaker) {
            if self.keep_busy(dt, &idler) {
                continue;
            }
            // Le premier geste vient au bout d'un temps propre à chacun : une salle entière ne
            // change pas d'appui à la même seconde.
            let own = PAUSE.0 + (idler.reference % PAUSE.1) as f32;
            let wait = self.acting.waits.entry(idler.reference).or_insert(own);
            *wait -= dt;
            if *wait <= 0.0 {
                *wait = own;
                // Celui qui écoute son voisin hoche la tête ou croise les bras : l'arbre du jeu a une
                // branche pour cela (`NPCListening`).
                let aside = self.dialogue.as_ref().and_then(|d| d.aside());
                match aside.filter(|&(_, listener)| listener == idler.reference) {
                    Some((speaker, listener)) => self.act_naturally(listener, speaker, Some(0), idler.seat),
                    None => {
                        let player = self.scene.machine.player_form();
                        self.act_naturally(idler.reference, player, None, idler.seat);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_single_gesture_can_play_again_in_the_restored_game() {
        let mut app = App::new(crate::Options::default());
        let pastime = Pastime { in_order: true, once: true, ..Default::default() };
        let gesture = |app: &mut App| {
            let progress = app.acting.pastimes.entry(11).or_insert(Progress { from: 42, done: 0 });
            progress.next(&pastime, &[12], |_| unreachable!())
        };
        assert_eq!(gesture(&mut app), Some(12));
        assert_eq!(gesture(&mut app), None);
        app.begin_restore();
        assert_eq!(gesture(&mut app), Some(12));
    }

    #[test]
    fn a_marker_is_followed_in_order_at_random_or_once() {
        let run = |in_order, once| {
            let pastime = Pastime { in_order, once, ..Default::default() };
            let mut progress = Progress { from: 1, done: 0 };
            (0..4).map(|n| progress.next(&pastime, &[0, 1, 2], |ids| Some(ids[(7 + n) % ids.len()]))).collect::<Vec<_>>()
        };
        assert_eq!(run(true, false), [Some(0), Some(1), Some(2), Some(0)]);
        assert_eq!(run(true, true), [Some(0), Some(1), Some(2), None]);
        assert_eq!(run(false, false), [Some(1), Some(2), Some(0), Some(1)]);
        assert_eq!(run(false, true), [Some(1), None, None, None]);
        assert_eq!(Progress { from: 1, done: 0 }.next(&Pastime::default(), &[], |_| unreachable!()), None);
    }

    #[test]
    fn a_random_marker_can_play_all_four_gestures() {
        let mut machine = crate::game::script::Machine::load(&crate::formats::esm::EsmContents::default());
        let mut progress = Progress { from: 1, done: 0 };
        let pastime = Pastime { in_order: false, once: false, ..Default::default() };
        let gestures = [11, 23, 37, 42];
        let mut seen = std::collections::HashSet::new();
        for _ in 0..128 {
            seen.insert(progress.next(&pastime, &gestures, |choices| machine.draw(choices)).unwrap());
        }
        assert_eq!(seen, gestures.into_iter().collect());
    }
}
