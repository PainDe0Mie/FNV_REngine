//! Les postes : les repères (`IDLM`) où le jeu veut qu'on se tienne pour faire quelque chose.
//!
//! Le plugin en décrit 211 et en pose 1 424 : devant un feu de fût pour s'y chauffer, au bord d'un champ
//! pour ratisser, contre un mur pour fumer, le long d'une ronde pour scruter l'horizon. Le repère dit où
//! se tenir et vers où regarder ; ce qu'on y fait est dans `Marker` et se joue du côté du rendu.
//!
//! On y vient de deux façons : celui qui vaque en choisit un comme il choisirait une chaise, et celui dont
//! la ronde ou le voyage y mène s'y arrête.

use super::*;

/// À quelle distance du repère on y est, en unités : deux doigts.
const NEARBY: f32 = 2.0;
/// Un but de ronde est un poste quand le repère est sous les pieds de celui qui s'y arrête.
const UNDERFOOT: f32 = 2.0 * ARRIVED;
/// Jusqu'où finir à pied hors du plan de marche, comme pour s'asseoir.
const OFF_PLAN: f32 = ARRIVED * (FOOTHOLD_STEPS as f32 + 3.0);
/// Le temps laissé à un geste pour finir avant de partir. Le plus long des gestes de repère dure onze
/// secondes ; au-delà, c'est qu'il ne finira pas.
const PARTING: f32 = 12.0;
/// Deux étages séparent des repères que la distance au sol confondrait.
const SAME_FLOOR: f32 = 100.0;

/// Un repère posé.
#[derive(Debug, Clone, PartialEq)]
pub struct Post {
    /// Le repère du plugin (`IDLM`), qui dit quoi y faire.
    pub marker: u32,
    pub entry: [f32; 3],
    /// Vers où regarder, dans la convention de [`Person::yaw`].
    pub yaw: f32,
    /// Combien de temps une ronde s'y arrête (`XPRD`), si c'en est une étape. Zéro : elle passe.
    pub pause: Option<f32>,
    /// Les squelettes dont ses gestes sont faits : un humain ne se couche pas comme un chien.
    pub rigs: Vec<usize>,
    /// Quelqu'un l'occupe, ou y va.
    pub taken: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Stage {
    Coming,
    /// Il y est, pour tant de secondes encore.
    Standing(f32),
    /// Il laisse finir son geste, sans attendre plus que cela.
    Leaving(f32),
}

/// Quelqu'un à son poste, ou en route pour lui.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Watch {
    pub(super) post: usize,
    stage: Stage,
}

impl Person {
    /// Il est à son poste et y fait ce qu'il doit.
    pub(super) fn standing_post(&self) -> Option<usize> {
        self.watch.filter(|w| matches!(w.stage, Stage::Standing(_))).map(|w| w.post)
    }

    pub(super) fn is_coming_to_post(&self) -> bool {
        self.watch.is_some_and(|w| w.stage == Stage::Coming)
    }

    /// Il a fini, et n'attend que son geste pour partir.
    pub fn is_leaving_post(&self) -> bool {
        self.watch.is_some_and(|w| matches!(w.stage, Stage::Leaving(_)))
    }

    /// Quitte son poste sans hâte. Rend `false` s'il n'en avait pas, ou pas encore.
    pub(super) fn leave_post(&mut self) -> bool {
        match &mut self.watch {
            Some(watch) if watch.stage != Stage::Coming => {
                if !matches!(watch.stage, Stage::Leaving(_)) {
                    watch.stage = Stage::Leaving(PARTING);
                }
                true
            }
            _ => false,
        }
    }
}

impl Crowd {
    /// Donne les postes de la zone, et le squelette que porte chaque corps.
    pub fn set_posts(&mut self, posts: Vec<Post>, rigs: Vec<usize>) {
        self.posts = posts;
        self.rigs = rigs;
    }

    /// Le repère où se tient l'habitant de ce rang, une fois arrivé.
    pub fn post_of(&self, number: usize) -> Option<u32> {
        let person = &self.people[number];
        let turned = |post: &Post| (post.yaw - person.yaw).cos() > 0.95;
        let post = &self.posts[person.standing_post()?];
        (person.meeting.is_none() && turned(post)).then_some(post.marker)
    }

    fn suits(&self, number: usize, post: usize) -> bool {
        let post = &self.posts[post];
        !post.taken && self.rigs.get(self.people[number].body).is_some_and(|rig| post.rigs.contains(rig))
    }

    /// Les postes libres dans le rayon où il vaque.
    pub(super) fn free_posts(&self, number: usize) -> Vec<usize> {
        let Errand::Sandbox { home, radius, habit: Habit::Free } = self.people[number].errand else { return Vec::new() };
        (0..self.posts.len())
            .filter(|&rank| {
                let at = self.posts[rank].entry;
                distance(at, home) <= radius && (at[2] - home[2]).abs() <= radius && self.suits(number, rank)
            })
            .collect()
    }

    /// L'y met d'emblée, à l'arrivée du joueur.
    pub(super) fn already_at(&mut self, number: usize, post: usize) {
        self.release(number);
        self.posts[post].taken = true;
        let stay = self.sandbox_stay(number);
        let person = &mut self.people[number];
        (person.position, person.yaw, person.ground) = (self.posts[post].entry, self.posts[post].yaw, None);
        person.path.clear();
        person.at = 0;
        person.watch = Some(Watch { post, stage: Stage::Standing(stay) });
    }

    /// Combien de temps on reste à un repère choisi en vaquant : la moitié du temps passé sur une chaise,
    /// comme le veulent `fSandboxDurationMultIdleMarker` (1,5) et `fSandboxDurationMultFurniture` (3).
    fn sandbox_stay(&self, number: usize) -> f32 {
        10.0 + (shuffle(self.people[number].seed ^ 0x1D1E) % 2000) as f32 / 100.0
    }

    /// Se met en route vers un poste, s'il y a un chemin.
    pub(super) fn head_for_post(&mut self, number: usize, post: usize, nav: &Navigation) -> bool {
        let Some(path) = self.people[number].way_to(nav, self.posts[post].entry) else { return false };
        self.posts[post].taken = true;
        let person = &mut self.people[number];
        person.seed = shuffle(person.seed);
        person.path = path;
        person.at = 0;
        person.watch = Some(Watch { post, stage: Stage::Coming });
        true
    }

    /// Sa ronde vient d'atteindre un but : si c'est un repère, il s'y arrête.
    pub(super) fn halt_at_post(&mut self, number: usize) {
        let person = &mut self.people[number];
        if !std::mem::take(&mut person.halted) || person.watch.is_some() {
            return;
        }
        let Errand::Patrol { markers, .. } = &person.errand else { return };
        // Au bout d'un voyage, on reste ; en ronde, le temps que le repère demande.
        let last = markers.len() == 1;
        let at = person.position;
        let near = (0..self.posts.len())
            .filter(|&rank| {
                let entry = self.posts[rank].entry;
                distance(entry, at) <= UNDERFOOT && (entry[2] - at[2]).abs() <= SAME_FLOOR && self.suits(number, rank)
            })
            .min_by(|&a, &b| distance(self.posts[a].entry, at).total_cmp(&distance(self.posts[b].entry, at)));
        let Some(post) = near else { return };
        let stay = match self.posts[post].pause {
            _ if last => f32::INFINITY,
            Some(pause) if pause > 0.0 => pause,
            _ => return,
        };
        self.posts[post].taken = true;
        self.people[number].watch = Some(Watch { post, stage: Stage::Standing(stay) });
    }

    /// Gagne son poste, s'y tient, le quitte. Rend `true` tant qu'il est occupé à cela, et qu'il ne doit
    /// donc pas suivre son chemin ordinaire.
    pub(super) fn keep_post(&mut self, number: usize, nav: &Navigation, pace: f32, dt: f32) -> bool {
        let person = &mut self.people[number];
        let Some(Watch { post, stage }) = person.watch else { return false };
        let place = &self.posts[post];
        let far = distance(person.position, place.entry);
        let next = match stage {
            Stage::Coming if person.at < person.path.len() => {
                person.wait = 0.0;
                person.walk(nav, pace, dt);
                // L'arrivée au bord du plan n'est pas celle d'une ronde.
                person.halted = false;
                Some(stage)
            }
            // Le chemin s'est perdu, ou un mur l'en sépare.
            _ if far > OFF_PLAN => None,
            Stage::Coming if far > NEARBY => {
                person.step_off_plan(place.entry, pace, dt);
                Some(stage)
            }
            Stage::Coming => {
                person.ground = None;
                person.drift = 0.0;
                Some(Stage::Standing(self.sandbox_stay(number)))
            }
            Stage::Standing(left) => {
                person.speed = 0.0;
                person.turn_to(place.yaw, dt);
                Some(if left <= dt { Stage::Leaving(PARTING) } else { Stage::Standing(left - dt) })
            }
            Stage::Leaving(left) => {
                person.speed = 0.0;
                (person.gesturing && left > 0.0).then_some(Stage::Leaving(left - dt))
            }
        };
        let person = &mut self.people[number];
        match next {
            Some(stage) => person.watch = Some(Watch { post, stage }),
            None => {
                self.release(number);
                let person = &mut self.people[number];
                (person.path, person.at) = (Vec::new(), 0);
                person.wait = 0.3 + person.phase;
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::formats::esm::{NavMesh, NavTriangle};

    fn floor() -> Navigation {
        Navigation::build(&[&NavMesh {
            cell: 1, worldspace: 0, grid: None,
            vertices: vec![[-900.0, -900.0, 0.0], [900.0, -900.0, 0.0], [900.0, 900.0, 0.0], [-900.0, 900.0, 0.0]],
            triangles: vec![
                NavTriangle { corners: [0, 1, 2], neighbours: [-1, -1, 1] },
                NavTriangle { corners: [0, 2, 3], neighbours: [0, -1, -1] },
            ],
        }])
    }

    fn post(x: f32, pause: Option<f32>, rig: usize) -> Post {
        Post { marker: 77, entry: [x, 0.0, 0.0], yaw: 1.5, pause, rigs: vec![rig], taken: false }
    }

    /// Un habitant au corps 0, porté par le squelette 0, avec cette occupation.
    fn someone(errand: Errand, posts: Vec<Post>) -> Crowd {
        let mut who = Person::new([0.0; 3], 0.0, 1.0, 0, 1);
        who.reference = 7;
        who.duties = vec![Duty { package: 1, hour: None, duration: 0.0, errand }];
        let mut crowd = Crowd::new(vec![who]);
        crowd.set_posts(posts, vec![0]);
        crowd
    }

    /// Fait vivre la pièce jusqu'à ce que `done` tienne, et rend le temps qu'il a fallu.
    fn until(crowd: &mut Crowd, nav: &Navigation, limit: f32, done: impl Fn(&Crowd) -> bool) -> f32 {
        let dt = 1.0 / 30.0;
        let mut time = 0.0;
        while !done(crowd) {
            crowd.stir(nav, [0.0; 3], 12.0, 85.0, dt);
            time += dt;
            assert!(time < limit, "toujours rien après {limit} s");
        }
        time
    }

    #[test]
    fn a_stroller_goes_to_a_marker_and_finishes_what_he_does_there() {
        let nav = floor();
        let around = Errand::Sandbox { home: [0.0; 3], radius: 500.0, habit: Habit::Free };
        let mut crowd = someone(around, vec![post(300.0, None, 0), post(-300.0, None, 3)]);
        // Le repère du chien n'est pas pour lui.
        crowd.stir(&nav, [0.0; 3], 12.0, 85.0, 0.01);
        assert_eq!(crowd.free_posts(0).len() + crowd.posts.iter().filter(|p| p.taken).count(), 1);
        crowd.release(0);
        assert!(crowd.head_for_post(0, 0, &nav) && crowd.posts[0].taken);
        assert_eq!(crowd.post_of(0), None);
        until(&mut crowd, &nav, 15.0, |c| c.post_of(0) == Some(77));
        assert!(distance(crowd.people[0].position, [300.0, 0.0, 0.0]) <= NEARBY);

        // Son temps est passé, mais il a encore le balai en main.
        crowd.set_gesturing(0, true);
        let stayed = until(&mut crowd, &nav, 40.0, |c| c.people[0].is_leaving_post());
        assert!((9.0..31.0).contains(&stayed), "{stayed}");
        (0..30).for_each(|_| { crowd.stir(&nav, [0.0; 3], 12.0, 85.0, 1.0 / 30.0); });
        assert!(crowd.people[0].is_leaving_post() && crowd.posts[0].taken);
        crowd.set_gesturing(0, false);
        crowd.stir(&nav, [0.0; 3], 12.0, 85.0, 0.01);
        assert!(crowd.people[0].watch.is_none() && !crowd.posts[0].taken);
    }

    #[test]
    fn a_round_halts_where_the_marker_asks_and_a_journey_ends_there() {
        let nav = floor();
        let round = |markers: Vec<[f32; 3]>| Errand::Patrol { markers, next: 0, forward: true, loops: true };
        let stops = [[300.0, 0.0, 0.0], [-300.0, 0.0, 0.0]];
        let mut crowd = someone(round(stops.to_vec()), vec![post(300.0, Some(15.0), 0), post(-300.0, Some(0.0), 0)]);
        until(&mut crowd, &nav, 15.0, |c| c.people[0].watch.is_some());
        let halt = until(&mut crowd, &nav, 30.0, |c| c.people[0].watch.is_none());
        assert!((14.9..15.2).contains(&halt), "{halt}");
        // Une pause de zéro : il passe.
        until(&mut crowd, &nav, 20.0, |c| c.people[0].position[0] < -270.0);
        (0..60).for_each(|_| { crowd.stir(&nav, [0.0; 3], 12.0, 85.0, 1.0 / 30.0); });
        assert!(crowd.people[0].watch.is_none());

        // Envoyé à un repère, il y reste, jusqu'à ce qu'on le rappelle.
        let mut crowd = someone(round(vec![stops[0]]), vec![post(300.0, Some(3.0), 0)]);
        until(&mut crowd, &nav, 15.0, |c| c.post_of(0).is_some());
        (0..3000).for_each(|_| { crowd.stir(&nav, [0.0; 3], 12.0, 85.0, 1.0 / 30.0); });
        assert_eq!(crowd.post_of(0), Some(77));
        crowd.hunt(7, Some([0.0; 3]), 200.0);
        assert!(!crowd.posts[0].taken && crowd.post_of(0).is_none());
    }
}
