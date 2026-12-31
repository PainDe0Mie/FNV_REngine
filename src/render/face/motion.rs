//! Chaque tête a sa forme au repos. Deux habitants qui la partagent peuvent
//! cligner des yeux à des instants différents, y compris dans la même image.

use super::look::{self, Look};
use super::{Key, model_key, sibling};
use crate::formats::tri::{self, Morph};
use crate::formats::{lip, nif::NifTransform};
use crate::game::dialogue::Expression;
use crate::game::people::{Crowd, Presence};
use crate::vfs::VirtualFileSystem;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

type Point = [f32; 3];
pub(crate) type Shapes = Arc<[Target]>;

// L'ordre vient de TRDT, zéro désigne un visage neutre.
const EMOTIONS: [&str; 7] = ["Anger", "Disgust", "Fear", "Sad", "Happy", "Surprise", "Pained"];
pub(crate) const ANGER: usize = 0;
const DISGUST: usize = 1;
const FEAR: usize = 2;
const SAD: usize = 3;
const HAPPY: usize = 4;
const SURPRISE: usize = 5;
pub(crate) const PAINED: usize = 6;

// Les voies de `lip::NAMES` que le visage prend de lui-même.
const LIDS: [usize; 2] = [16, 17];
const BROWS_DOWN: [usize; 4] = [18, 19, 20, 21];
const BROWS_UP: [usize; 2] = [22, 23];
const LOOK_DOWN: usize = 24;
const LOOK_LEFT: usize = 25;
const LOOK_RIGHT: usize = 26;
const LOOK_UP: usize = 27;

enum Driver {
    Voice(usize),
    Emotion(u32),
}

/// Retrouver une fois au chargement la voie de chaque morphe. Les noms
/// absents d'une pièce sont normaux, les dents du haut sont même fixes.
pub(crate) struct Target {
    driver: Driver,
    deltas: Arc<[(u32, Point)]>,
    /// Où est l'œil que ce morphe tourne, en unités à droite du nez ; zéro pour le reste.
    side: f32,
}

impl Target {
    fn new(morph: Morph, frame: Option<NifTransform>) -> Option<Self> {
        let driver = if let Some(i) = lip::NAMES.iter().position(|&name| name == morph.name) {
            Driver::Voice(i)
        } else {
            let i = EMOTIONS.iter().position(|&name| name == morph.name)?;
            Driver::Emotion(1 + i as u32)
        };
        let mut deltas = morph.deltas;
        if deltas.is_empty() {
            return None;
        }
        if let Some(mut frame) = frame {
            // Un déplacement suit la rotation et l'échelle de la pièce,
            // jamais la translation du nœud racine, déjà dans le repos.
            frame.translation = [0.; 3];
            for (_, delta) in Arc::make_mut(&mut deltas) {
                *delta = frame.apply_point(*delta);
            }
        }
        Some(Self { driver, deltas, side: 0.0 })
    }

    /// Un .tri est clairsemé. Un parent absent apporte zéro, et le
    /// déplacement du milieu reste relatif à sa nouvelle position de repos.
    fn extend(&mut self, count: usize, parents: &[[u32; 2]]) {
        if parents.is_empty() {
            return;
        }
        let mut all = vec![[0.0; 3]; count + parents.len()];
        let mut deltas = self.deltas.to_vec();
        for &(i, delta) in &deltas {
            all[i as usize] = delta;
        }
        for (i, &[a, b]) in parents.iter().enumerate() {
            let delta = std::array::from_fn(|k| 0.5 * (all[a as usize][k] + all[b as usize][k]));
            if delta != [0.0; 3] {
                all[count + i] = delta;
                deltas.push(((count + i) as u32, delta));
            }
        }
        self.deltas = deltas.into();
    }

    fn weight(&self, pose: &Expression, life: Option<&Life>) -> f32 {
        let told = match self.driver {
            Driver::Voice(i) => pose.voice.as_ref().map_or(0., |w| w[i]),
            Driver::Emotion(id) if id == pose.emotion => pose.strength,
            _ => 0.,
        };
        let Some(life) = life else { return told };
        match self.driver {
            // Le sourire du jeu relève la commissure d'un quart d'unité, quatre millimètres : à peine de quoi le voir.
            Driver::Emotion(id) if id as usize == HAPPY + 1 => 1.25 * life.moods[HAPPY],
            Driver::Emotion(id) => life.moods[id as usize - 1],
            Driver::Voice(LOOK_LEFT) => (-look::turn_of(&life.look, self.side) / look::SIDE).clamp(0., 1.1),
            Driver::Voice(LOOK_RIGHT) => (look::turn_of(&life.look, self.side) / look::SIDE).clamp(0., 1.1),
            // Une paupière déjà baissée par le regard a moins de chemin à faire pour se fermer.
            Driver::Voice(i) if LIDS.contains(&i) => told.max(life.face[i]) * (1. - 0.8 * life.face[LOOK_DOWN]),
            Driver::Voice(i) => (told + life.face[i]).min(1.2),
        }
    }
}

/// Un .tri par chemin, une adaptation par modèle, le temps du chargement
/// parallèle. Seuls les déplacements des pièces montées survivent à ce lot.
#[derive(Default)]
pub(crate) struct Library {
    files: HashMap<String, OnceLock<Option<tri::Tri>>>,
    models: HashMap<String, OnceLock<(usize, Shapes)>>,
}

impl Library {
    pub(crate) fn get(&self, key: &str, sub: usize) -> Option<Shapes> {
        let (index, shapes) = self.models.get(key)?.get()?;
        (*index == sub).then(|| shapes.clone())
    }

    pub(super) fn reserve(&mut self, key: Key) {
        self.files.entry(key.path.to_owned()).or_default();
        self.models.entry(model_key(key.owner, key.hat, key.path)).or_default();
    }

    pub(super) fn prepare(
        &self,
        vfs: &VirtualFileSystem,
        key: Key,
        sub: usize,
        (count, parents): (usize, &[[u32; 2]]),
        frame: Option<NifTransform>,
        side: f32,
        fit: impl FnOnce(&mut [Point]),
    ) {
        let Some(file) = self.files.get(key.path) else { return };
        let Some(slot) = self.models.get(&model_key(key.owner, key.hat, key.path)) else { return };
        let Some(tri) = file.get_or_init(|| tri::parse(&vfs.read_mesh(&sibling(key.path, "", "tri")).ok()?))
        else {
            return;
        };
        let Some(morphs) = tri.fit(count, fit) else { return };
        let mut shapes: Vec<_> = morphs.into_iter().filter_map(|m| Target::new(m, frame)).collect();
        for target in &mut shapes {
            target.extend(count, parents);
            target.side = side;
        }
        if !shapes.is_empty() {
            let _ = slot.set((sub, shapes.into()));
        }
    }
}

/// Un battement par fenêtre de 4,8 s, décalée selon l'habitant. Le tirage
/// varie d'une fenêtre à l'autre sans dépendre du nombre d'images calculées
/// ni de l'ordre dans lequel les habitants entrent en scène.
fn blink(time: f64, phase: f32) -> f32 {
    let t = time / 4.8 + f64::from(phase);
    let seed =
        (t.floor() as u32).wrapping_mul(2_654_435_761).wrapping_add(phase.to_bits().wrapping_mul(1_664_525));
    let start = 1.2 + 2.4 * f64::from(seed) / f64::from(u32::MAX);
    let age = (t.fract() * 4.8 - start) as f32;
    // Fermeture vive, court contact, ouverture plus lente.
    (age / 0.06).min((0.20 - age) / 0.11).clamp(0., 1.)
}

/// Ce qu'un visage montre de lui-même, en plus de ce que dit la voix. Absent : il est trop loin pour que cela se
/// voie, ou l'option est éteinte.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Life {
    pub(crate) look: Look,
    /// Ce qu'il ressent sans qu'une réplique le dise : il se bat, il est blessé.
    pub(crate) feels: Option<(usize, f32)>,
    face: lip::Weights,
    moods: [f32; EMOTIONS.len()],
}

/// L'humeur de quelqu'un. Le jeu donne une émotion à chaque phrase et rend le masque neutre dès qu'elle se tait :
/// un sourire tombait net entre deux répliques.
#[derive(Debug, Clone, Copy, Default)]
struct Mood {
    /// Ce qui en reste une fois la phrase finie, et qui s'use lentement.
    kept: [f32; EMOTIONS.len()],
    shown: [f32; EMOTIONS.len()],
}

impl Mood {
    /// La part d'une émotion qui survit à sa phrase, et en combien de secondes elle s'efface.
    const KEPT: f32 = 0.42;
    const FADING: f32 = 9.0;

    fn follow(&mut self, told: &Expression, feels: Option<(usize, f32)>, dt: f32) -> [f32; EMOTIONS.len()] {
        for i in 0..EMOTIONS.len() {
            let said = if told.emotion as usize == i + 1 { told.strength } else { 0.0 };
            let felt = feels.filter(|&(which, _)| which == i).map_or(0.0, |(_, how)| how);
            // Une émotion chasse l'autre.
            let fading = if told.emotion != 0 && told.emotion as usize != i + 1 { 1.2 } else { Self::FADING };
            self.kept[i] = (self.kept[i] * (-dt / fading).exp()).max(said * Self::KEPT);
            let goal = said.max(felt).max(self.kept[i]);
            let pace = if goal > self.shown[i] { 0.16 } else { 0.65 };
            self.shown[i] += (goal - self.shown[i]) * (1.0 - (-dt / pace).exp());
        }
        self.shown.map(|v| if v < 0.004 { 0.0 } else { v })
    }
}

impl Life {
    pub(crate) fn new(look: Look, feels: Option<(usize, f32)>) -> Self {
        Life { look, feels, ..Default::default() }
    }

    /// Paupières et sourcils, d'après le regard. Les morphes `SquintLeft` et `SquintRight` ne servent à rien : celui
    /// des femmes pousse la nuque d'une unité, celui des hommes ferme les yeux du King à moitié.
    fn settle(&mut self, blink: f32) {
        let up = self.look.at[1] / look::UP;
        let down = -self.look.at[1] / look::DOWN;
        self.face = [0.0; lip::NAMES.len()];
        self.face[LOOK_UP] = up.clamp(0.0, 1.0);
        self.face[LOOK_DOWN] = down.clamp(0.0, 1.0);
        for i in LIDS {
            self.face[i] = blink.max(self.look.blink);
        }
        for i in BROWS_UP {
            self.face[i] = 0.30 * up.clamp(0.0, 1.0);
        }
    }

    /// Les plis de la peau : front plissé, sourcils froncés, joues qui remontent, coin des yeux. Rangés sur six
    /// bits chacun dans un nombre que le shader relit sans perte.
    fn creases(&self, told: &Expression) -> f32 {
        let voice = |i: usize| told.voice.as_ref().map_or(0.0, |w| w[i]) + self.face[i];
        let m = &self.moods;
        let down = BROWS_DOWN.iter().map(|&i| voice(i)).sum::<f32>() * 0.25;
        let up = BROWS_UP.iter().map(|&i| voice(i)).sum::<f32>() * 0.5;
        let blink = 0.5 * (voice(LIDS[0]) + voice(LIDS[1])).min(2.0);
        let raise = (0.75 * up).max(m[SURPRISE]).max(0.7 * m[FEAR]).max(0.35 * m[SAD]);
        let frown = m[ANGER].max(down).max(0.8 * m[PAINED]).max(0.5 * m[DISGUST]).max(0.45 * m[SAD]);
        let smile = m[HAPPY].max(0.7 * m[DISGUST]).max(0.5 * m[PAINED]);
        let squint = (0.9 * m[HAPPY]).max(0.7 * m[PAINED]).max(0.45 * blink);
        [raise, frown, smile, squint].iter().rev().fold(0u32, |all, v| (all << 6) | (v.clamp(0.0, 1.0) * 63.0).round() as u32) as f32
    }
}

#[derive(Default)]
pub(crate) struct Stage {
    pub(crate) parts: Vec<Option<Shapes>>,
    pub(crate) speaker: Option<(u32, Expression)>,
    /// Ce que chacun ajoute de lui-même, au rang de la scène. Vide quand l'option est éteinte.
    pub(crate) lives: Vec<Option<Life>>,
    /// De quoi éclairer un visage déformé, par morceau. Prêt la première fois qu'on le voit de près.
    pub(crate) folds: HashMap<usize, super::fold::Fold>,
    moods: HashMap<u32, Mood>,
    /// L'émotion que la console fait prendre à tout le monde, pour la regarder de près.
    pub(crate) posed: Option<(u32, f32)>,
    time: f64,
    weights: Vec<Expression>,
}

fn eyelids(weight: f32) -> lip::Weights {
    let mut voice = [0.; lip::NAMES.len()];
    voice[16] = weight;
    voice[17] = weight;
    voice
}

impl Stage {
    pub(crate) fn advance(&mut self, dt: f32, crowd: &Crowd) {
        self.time += f64::from(dt.max(0.));
        self.weights.clear();
        for &i in crowd.on_stage() {
            let who = &crowd.people()[i];
            let mut pose = Expression::default();
            if who.presence == Presence::Here && (who.limp.is_some() || crowd.is_asleep(i)) {
                // Les yeux clos, et la bouche muette.
                pose.voice = Some(eyelids(1.0));
            } else if who.presence == Presence::Here {
                if let Some((_, current)) = self.speaker.filter(|(id, _)| *id == who.reference) {
                    pose = current;
                }
                // Les .lip portent déjà leurs propres clignements.
                if pose.voice.is_none() {
                    // Deux références du même patron peuvent partir du même point.
                    let offset = who.reference.wrapping_mul(2_654_435_761) as f32 / u32::MAX as f32;
                    let weight = blink(self.time, (who.phase + offset).fract());
                    if weight > 0. {
                        pose.voice = Some(eyelids(weight));
                    }
                }
                if let Some((emotion, strength)) = self.posed {
                    (pose.emotion, pose.strength) = (emotion, strength);
                }
                if let Some(life) = self.lives.get_mut(self.weights.len()).and_then(Option::as_mut) {
                    life.moods = self.moods.entry(who.reference).or_default().follow(&pose, life.feels, dt.max(0.));
                    let shut = pose.voice.as_ref().map_or(0., |w| w[LIDS[0]]);
                    life.settle(shut);
                }
            }
            if (who.presence != Presence::Here || who.limp.is_some() || crowd.is_asleep(i))
                && let Some(life) = self.lives.get_mut(self.weights.len())
            {
                *life = None;
            }
            self.weights.push(pose);
        }
    }

    /// Les plis que ce visage doit creuser, pour le shader de la peau.
    pub(crate) fn creases(&self, rank: usize) -> f32 {
        match (self.lives.get(rank), self.weights.get(rank)) {
            (Some(Some(life)), Some(pose)) => life.creases(pose),
            _ => 0.0,
        }
    }

    /// Est-ce un œil ? Ses normales suivent celles de son globe, pas celles de sa surface.
    pub(crate) fn gaze_of(&self, rank: usize, part: usize) -> Option<[f32; 2]> {
        let life = self.lives.get(rank)?.as_ref()?;
        let side = self.parts[part].as_ref()?.first().map(|shape| shape.side).filter(|&side| side != 0.0)?;
        Some([look::turn_of(&life.look, side), life.look.at[1]])
    }

    /// Ce visage est-il animé de lui-même, donc vu d'assez près pour que sa lumière compte ?
    pub(crate) fn lives(&self, rank: usize) -> bool {
        matches!(self.lives.get(rank), Some(Some(_)))
    }

    /// La forme et les normales d'un morceau, visage déplacé.
    pub(crate) fn shape<'a>(
        &self, rank: usize, part: usize, (rest, normals): (&'a [Point], &'a [Point]), bench: &'a mut super::fold::Bench,
    ) -> (&'a [Point], &'a [Point]) {
        bench.moved.clear();
        self.positions(rank, part, rest, &mut bench.moved);
        if bench.moved.is_empty() {
            return (rest, normals);
        }
        if self.lives(rank) {
            match (self.gaze_of(rank, part), self.folds.get(&part)) {
                (Some(turn), _) => bench.roll(normals, turn),
                (None, Some(fold)) => fold.turn(rest, normals, bench),
                _ => return (&bench.moved, normals),
            }
            return (&bench.moved, bench.turned(normals));
        }
        (&bench.moved, normals)
    }

    /// Renvoyer directement le repos tant que rien ne bouge. Au premier
    /// déplacement, la copie de travail appartient au seul rendu en cours.
    pub(crate) fn positions<'a>(
        &self,
        rank: usize,
        part: usize,
        rest: &'a [Point],
        scratch: &'a mut Vec<Point>,
    ) -> &'a [Point] {
        let Some(shapes) = &self.parts[part] else { return rest };
        let pose = &self.weights[rank];
        let life = self.lives.get(rank).and_then(Option::as_ref);
        if life.is_none() && pose.voice.is_none() && (pose.emotion == 0 || pose.strength == 0.) {
            return rest;
        }
        scratch.clear();
        for shape in shapes.iter() {
            let weight = shape.weight(pose, life);
            if weight == 0. {
                continue;
            }
            if scratch.is_empty() {
                scratch.extend_from_slice(rest);
            }
            for &(i, delta) in shape.deltas.iter() {
                let p = &mut scratch[i as usize];
                for k in 0..3 {
                    p[k] += weight * delta[k];
                }
            }
        }
        if scratch.is_empty() { rest } else { scratch }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::people::Person;

    #[test]
    fn new_vertices_follow_sparse_morphs_without_moving_at_rest() {
        let mut shape = Target { driver: Driver::Voice(16), deltas: Arc::from([(0, [0., 0., -2.])]), side: 0. };
        shape.extend(2, &[[0, 1], [1, 2]]);
        let mut stage = Stage::default();
        stage.parts.push(Some(Arc::from([shape])));
        stage.weights.push(Expression::default());
        let rest = [[0., 0., 2.], [2., 0., 2.], [1., 0., 2.1], [1.5, 0., 2.05]];
        let mut scratch = Vec::new();
        assert_eq!(stage.positions(0, 0, &rest, &mut scratch), rest);
        stage.weights[0].voice = Some(eyelids(1.));
        let closed = stage.positions(0, 0, &rest, &mut scratch);
        for (p, z) in closed.iter().zip([0., 2., 1.1, 1.55]) {
            assert!((p[2] - z).abs() < 1e-6);
        }
        stage.weights[0] = Expression::default();
        assert_eq!(stage.positions(0, 0, &rest, &mut scratch), rest);
    }

    #[test]
    fn blinking_is_reproducible_but_not_in_unison() {
        let trace = |phase| (0..1800).map(|i| blink(f64::from(i) / 60., phase)).collect::<Vec<_>>();
        let a = trace(0.1);
        assert_eq!(a, trace(0.1));
        assert_ne!(a, trace(0.2));
        let events = a.windows(2).filter(|w| w[0] == 0. && w[1] > 0.).count();
        assert!((5..=7).contains(&events));
        assert!(a.contains(&1.));
        assert!(a.iter().all(|&w| (0.0..=1.0).contains(&w)));
    }

    #[test]
    fn two_people_one_mesh_no_accumulation_and_no_blink_after_death() {
        let rest = [[1., 2., 3.]];
        let mut scratch = Vec::new();
        let mut stage = Stage::default();
        stage.parts.push(Some(Arc::from([Target {
            driver: Driver::Voice(16),
            deltas: Arc::from([(0, [0., 0., -1.])]),
            side: 0.0,
        }])));
        let mut people = Vec::new();
        for i in 0..3 {
            let mut p = Person::new([i as f32, 0., 0.], 0., 1., 0, i);
            p.phase = 0.;
            p.reference = u32::from(i == 1);
            if i == 2 {
                p.presence = Presence::Fallen(1.);
            }
            people.push(p);
        }
        let mut crowd = Crowd::new(people);
        crowd.restage([0.; 3]);
        stage.advance(1.27, &crowd);
        assert_eq!(crowd.on_stage().len(), 3);
        for _ in 0..2 {
            for (rank, &i) in crowd.on_stage().iter().enumerate() {
                let moved = stage.positions(rank, 0, &rest, &mut scratch);
                if i == 0 {
                    assert_eq!(moved, &[[1., 2., 2.]]);
                } else {
                    assert!(std::ptr::eq(moved, rest.as_slice()));
                }
            }
        }
        stage.advance(0.3, &crowd);
        assert_eq!(stage.positions(0, 0, &rest, &mut scratch), &rest);
    }

    #[test]
    fn speech_follows_the_reference_and_combines_with_emotion_before_skinning() {
        let target = |name: &str, delta: Point| {
            Target::new(
                Morph { name: name.into(), deltas: Arc::from([(0, delta)]) },
                Some(NifTransform {
                    rotation: [[0., -1., 0.], [1., 0., 0.], [0., 0., 1.]],
                    translation: [13., -9., 5.],
                    scale: 2.,
                }),
            )
            .unwrap()
        };
        let mut stage = Stage::default();
        stage.parts.push(Some(Arc::from([
            target("Aah", [1., 0., 0.]),
            target("Happy", [0., 0., 2.]),
            target("Sad", [0., 5., 0.]),
            target("BlinkLeft", [3., 4., 5.]),
        ])));
        let mut a = Person::new([0.; 3], 0., 1., 0, 0);
        a.phase = 0.;
        a.reference = 2;
        let mut b = a.clone();
        b.reference = 3;
        let mut crowd = Crowd::new(vec![a, b]);
        crowd.restage([0.; 3]);
        let rest = [[4., 0., 5.]];
        let mut buf = Vec::new();
        let mut voice = eyelids(0.);
        voice[0] = 0.75;
        for speaker in [Some(2), Some(3), None] {
            stage.speaker =
                speaker.map(|id| (id, Expression { voice: Some(voice), emotion: 5, strength: 0.5 }));
            stage.advance(0., &crowd);
            for (rank, &index) in crowd.on_stage().iter().enumerate() {
                let moved = stage.positions(rank, 0, &rest, &mut buf);
                if speaker == Some(crowd.people()[index].reference) {
                    assert_eq!(moved, &[[4., 1.5, 7.]]);
                } else {
                    assert_eq!(moved, &rest);
                }
            }
        }
    }

    #[test]
    fn a_smile_outlives_its_line_then_fades_and_anger_chases_it() {
        let told = |emotion, strength| Expression { voice: None, emotion, strength };
        let run = |mood: &mut Mood, pose: &Expression, seconds: f32| {
            (0..(seconds * 60.) as usize).fold([0.; 7], |_, _| mood.follow(pose, None, 1. / 60.))
        };
        let mut mood = Mood::default();
        assert_eq!(mood.follow(&told(5, 1.), None, 0.), [0.; 7], "rien ne saute sur une image sans durée");
        assert!(run(&mut mood, &told(5, 1.), 1.)[HAPPY] > 0.95);
        let after = run(&mut mood, &told(0, 0.), 2.)[HAPPY];
        assert!((0.25..0.6).contains(&after), "il en reste un peu entre deux phrases : {after}");
        let mut angry = mood;
        let faces = run(&mut angry, &told(1, 1.), 3.);
        assert!(faces[ANGER] > 0.95 && faces[HAPPY] < 0.12, "{faces:?}");
        assert_eq!(run(&mut mood, &told(0, 0.), 60.), [0.; 7], "et le visage redevient neutre");
    }

    #[test]
    fn creases_travel_whole_in_one_number() {
        let mut life = Life::new(Look::default(), None);
        assert_eq!(life.creases(&Expression::default()), 0.0);
        life.moods = [1.0, 0., 0., 0., 0.5, 0., 0.];
        life.settle(1.0);
        let packed = life.creases(&Expression::default());
        assert_eq!(packed as u32 as f32, packed);
        let read = |shift: u32| (packed as u32 >> shift) & 63;
        assert_eq!([read(0), read(6), read(12), read(18)], [0, 63, 32, 28]);
        life.moods = [1.0; 7];
        assert!(life.creases(&Expression::default()) < 16_777_216.0, "au-delà, un nombre à virgule arrondit");
    }

    #[test]
    fn a_living_face_moves_its_eyes_apart_and_a_distant_one_does_not() {
        let shape = |channel, side| Target { driver: Driver::Voice(channel), deltas: Arc::from([(0, [1., 0., 0.])]), side };
        let mut stage = Stage::default();
        stage.parts = vec![Some(Arc::from([shape(LOOK_RIGHT, -2.1)])), Some(Arc::from([shape(LOOK_RIGHT, 2.1)]))];
        let mut who = Person::new([0.; 3], 0., 1., 0, 0);
        who.phase = 0.;
        let mut crowd = Crowd::new(vec![who]);
        crowd.restage([0.; 3]);
        stage.lives = vec![Some(Life::new(Look { at: [0.2, 0.], far: 50., blink: 0. }, None))];
        stage.advance(0.01, &crowd);
        let rest = [[0.; 3]];
        let mut work = Vec::new();
        let left = stage.positions(0, 0, &rest, &mut work)[0][0];
        let right = stage.positions(0, 1, &rest, &mut work)[0][0];
        assert!(left > right && right > 0.3, "les deux yeux convergent : {left} {right}");
        stage.lives = vec![None];
        stage.advance(0.01, &crowd);
        assert_eq!(stage.positions(0, 0, &rest, &mut work), rest);
        assert_eq!(stage.creases(0), 0.0);
    }

    #[test]
    fn a_recorded_blink_replaces_the_spontaneous_one() {
        let mut who = Person::new([0.; 3], 0., 1., 0, 0);
        who.phase = 0.;
        let mut crowd = Crowd::new(vec![who]);
        crowd.restage([0.; 3]);
        let mut stage = Stage::default();
        stage.advance(1.27, &crowd);
        assert_eq!(stage.weights[0].voice.unwrap()[16], 1.);
        stage.speaker = Some((0, Expression { voice: Some(eyelids(0.25)), ..Default::default() }));
        stage.advance(0., &crowd);
        assert_eq!(stage.weights[0].voice.unwrap()[16], 0.25);
        stage.speaker = None;
        stage.advance(0., &crowd);
        assert_eq!(stage.weights[0].voice.unwrap()[16], 1.);
    }

    #[test]
    #[ignore = "nécessite les données de Fallout New Vegas"]
    fn installed_face_closes_both_eyelids() {
        use crate::formats::esm;
        let data = std::env::var_os("FNV_DATA")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(crate::vfs::default_data_path);
        let vfs = VirtualFileSystem::mount(&data).unwrap();
        let esm = esm::load(&data.join(crate::DEFAULT_ESM)).unwrap();
        let id = esm.forms_by_name["docmitchell"];
        let actor = esm.resolved_actor(id).unwrap();
        let body = esm.races[&actor.race].body(actor.female);
        let key = model_key(id, false, body.head.as_deref().unwrap());
        let tints = super::super::SkinTints::new(std::iter::once(key.as_str()));
        let head = super::super::read_model(&vfs, &esm, &key, &tints).unwrap();
        let mut stage = Stage::default();
        stage.parts.push(tints.motion.get(&key, 0));
        stage.weights.push(Expression { voice: Some(eyelids(1.)), ..Default::default() });
        let rest = &head.submeshes[0].positions;
        let mut scratch = Vec::new();
        let closed = stage.positions(0, 0, rest, &mut scratch);
        let moved = rest.iter().zip(closed).filter(|(a, b)| a != b).count();
        assert_eq!(moved, 40, "vingt sommets par paupière");
        assert!(closed.iter().flatten().all(|x| x.is_finite()));

        let mut fine = super::super::SkinTints::new(std::iter::once(key.as_str()));
        fine.detail = 2;
        let model = super::super::read_model(&vfs, &esm, &key, &fine).unwrap();
        let dense = &model.submeshes[0].positions;
        assert!(dense.len() > rest.len());
        assert_eq!(&dense[..rest.len()], rest);
        stage.parts[0] = fine.motion.get(&key, 0);
        let mut work = Vec::new();
        let moved = stage.positions(0, 0, dense, &mut work);
        assert_eq!(&moved[..closed.len()], closed);
        assert_ne!(&moved[rest.len()..], &dense[rest.len()..]);
        stage.weights[0] = Expression::default();
        assert_eq!(stage.positions(0, 0, dense, &mut work), dense);
    }

    #[test]
    #[ignore = "nécessite les données de Fallout New Vegas"]
    fn installed_face_eyes_teeth_and_tongue_follow_their_own_channels() {
        use super::super::{SkinTints, read_model};
        use crate::formats::esm;
        let data = std::env::var_os("FNV_DATA")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(crate::vfs::default_data_path);
        let vfs = VirtualFileSystem::mount(&data).unwrap();
        let esm = esm::load(&data.join(crate::DEFAULT_ESM)).unwrap();
        let id = esm.forms_by_name["docmitchell"];
        let actor = esm.resolved_actor(id).unwrap();
        let body = esm.races[&actor.race].body(actor.female);
        let keys: Vec<_> =
            body.eyes.iter().chain(&body.mouth).flatten().map(|s| model_key(id, false, s)).collect();
        assert_eq!(keys.len(), 6);
        let tints = SkinTints::new(keys.iter().map(String::as_str));
        let mut stage = Stage::default();
        // L'intérieur de la bouche a bien un morphe Aah, mais ses
        // déplacements sont tous nuls. Seul BigAah l'ouvre ici.
        for channel in [0, 1, 25] {
            let mut voice = eyelids(0.);
            voice[channel] = 0.6;
            stage.weights.push(Expression { voice: Some(voice), ..Default::default() });
        }
        let mut buf = Vec::new();
        for (i, key) in keys.iter().enumerate() {
            let model = read_model(&vfs, &esm, key, &tints).unwrap();
            stage.parts.push(tints.motion.get(key, 0));
            let rest = &model.submeshes[0].positions;
            for (rank, expected) in
                [matches!(i, 3 | 5), matches!(i, 2 | 3 | 5), i < 2].into_iter().enumerate()
            {
                let moved = stage.positions(rank, i, rest, &mut buf);
                assert_eq!(moved != rest, expected, "pièce {i}, mouvement {rank}");
                assert!(moved.iter().flatten().all(|v| v.is_finite()));
            }
        }
    }
}
