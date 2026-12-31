//! Des yeux qui vivent.
//!
//! La tête suivait déjà le joueur, mais les yeux restaient vissés au milieu de l'orbite : on parlait à un
//! masque. Un regard, lui, saute. Il passe d'un œil à l'autre de la personne en face, descend à la bouche, se
//! détourne un instant pendant qu'on cherche ses mots, et arrive avant la tête quand quelqu'un entre.
//!
//! Le jeu a tout ce qu'il faut pour les bouger : chaque œil a quatre morphes (`LookLeft`, `LookRight`, `LookUp`,
//! `LookDown`) et la tête a les deux derniers, qui portent les paupières. Il ne s'en sert presque pas : dans 1 496
//! voix enregistrées, la direction la plus demandée ne dépasse jamais 13 % de sa course.
//!
//! Les durées sont tirées d'un petit générateur propre à chacun : deux gardes côte à côte ne regardent pas
//! ailleurs au même instant, et une même partie rejoue la même chose.

/// L'angle que donne un morphe à plein, en radians : gauche ou droite, haut, bas. Ajusté sur les six yeux de
/// Doc, Trudy et Easy Pete : 21 à 25 degrés, 14 à 15, 19 à 25.
pub(super) const SIDE: f32 = 0.40;
pub(super) const UP: f32 = 0.25;
pub(super) const DOWN: f32 = 0.36;
/// Où sont les yeux par rapport à l'os de la tête, en unités, dans un repère debout : devant, puis au-dessus.
pub(crate) const EYES: [f32; 3] = [0.0, 6.0, 7.1];
/// Un œil va vite : quatre cents degrés par seconde. Un petit saut tient dans une image.
const PACE: f32 = 7.0;
/// Au-delà, c'est à la tête de tourner : l'œil ne se tord pas pour suivre quelqu'un dans son dos.
const REACH: f32 = 0.85;
/// Au-delà de treize mètres, un œil ne couvre plus un pixel : on ne l'anime plus.
pub(crate) const SEEN: f32 = 900.0;

/// Ce que fait celui dont on anime les yeux.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Mind {
    /// Il vaque.
    #[default]
    Idle,
    /// Il marche : il regarde où il va.
    Walking,
    /// Il écoute, ou attend une réponse.
    Listening,
    Speaking,
    /// Il vise : ses yeux ne quittent pas l'adversaire.
    Aiming,
}

/// Ce que le visage doit montrer d'un regard.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Look {
    /// L'œil dans la tête : à droite, puis en haut, en radians.
    pub at: [f32; 2],
    /// À quelle distance il fixe, en unités ; zéro quand il est dans le vague.
    pub far: f32,
    /// De quoi fermer les paupières le temps d'un grand saut.
    pub blink: f32,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Sight {
    at: Option<[f32; 2]>,
    /// Où il regarde autour de ce qu'il fixe : en unités sur la personne, ou en radians à côté d'elle.
    spot: Spot,
    /// Ce qu'il reste à cette fixation, en secondes.
    left: f32,
    blink: f32,
    /// Il s'intéresse au joueur, et pour combien de temps encore.
    curious: bool,
    mood: f32,
    mind: Mind,
    seen: bool,
    seed: u32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Spot {
    /// Un point du visage d'en face, en unités.
    On([f32; 2]),
    /// À côté, en radians.
    Aside([f32; 2]),
}

impl Default for Spot {
    fn default() -> Self {
        Spot::On([0.0; 2])
    }
}

impl Sight {
    pub(crate) fn new(reference: u32) -> Self {
        Sight { seed: reference.wrapping_mul(2_654_435_761) | 1, ..Default::default() }
    }

    /// Un nombre entre zéro et un.
    fn draw(&mut self) -> f32 {
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 17;
        self.seed ^= self.seed << 5;
        (self.seed >> 8) as f32 / (1u32 << 24) as f32
    }

    fn within(&mut self, low: f32, high: f32) -> f32 {
        low + (high - low) * self.draw()
    }

    /// Garde-t-il la tête tournée vers le joueur ? Tout le saloon le fixait sans fin : on lève les yeux vers
    /// qui passe, puis on retourne à ses affaires. De tout près, on s'en détache moins.
    pub(crate) fn curious(&mut self, far: f32, dt: f32) -> bool {
        self.mood -= dt;
        if self.mood <= 0.0 {
            self.curious = !self.curious;
            let close = far < 170.0;
            self.mood = match (self.curious, close) {
                (true, true) => self.within(6.0, 14.0),
                (true, false) => self.within(2.5, 6.0),
                (false, true) => self.within(2.0, 4.5),
                (false, false) => self.within(6.0, 16.0),
            };
        }
        self.curious
    }

    /// `seen` : la personne qu'il regarde, depuis ses yeux et dans le repère de sa tête (droite, devant, haut).
    pub(crate) fn step(&mut self, seen: Option<[f32; 3]>, mind: Mind, dt: f32) -> Look {
        let seen = seen.and_then(|[x, y, z]| {
            let far = x.hypot(y).hypot(z);
            let at = [x.atan2(y), z.atan2(x.hypot(y))];
            (far > 1.0 && at[0].abs() < REACH).then_some((at, far))
        });
        let change = self.mind != mind || self.seen != seen.is_some();
        self.left -= dt;
        self.blink = (self.blink - dt).max(0.0);
        if self.left <= 0.0 || change {
            (self.mind, self.seen) = (mind, seen.is_some());
            self.choose(seen.is_some(), mind);
        }
        let aim = match (seen, self.spot) {
            (Some((at, far)), Spot::On(spot)) => [at[0] + spot[0] / far.max(20.0), at[1] + spot[1] / far.max(20.0)],
            (Some((at, _)), Spot::Aside(turn)) => [at[0] + turn[0], at[1] + turn[1]],
            (None, Spot::Aside(turn)) => turn,
            (None, Spot::On(_)) => [0.0; 2],
        };
        let goal = [aim[0].clamp(-SIDE, SIDE), aim[1].clamp(-DOWN * 0.9, UP * 0.9)];
        let from = self.at.unwrap_or(goal);
        let gap = [goal[0] - from[0], goal[1] - from[1]];
        let length = gap[0].hypot(gap[1]);
        // On cligne volontiers des yeux en les déplaçant beaucoup.
        if length > 0.24 && self.blink == 0.0 && dt > 0.0 && self.draw() < 0.35 {
            self.blink = BLINK;
        }
        let part = if length > PACE * dt { PACE * dt / length } else { 1.0 };
        let at = [from[0] + gap[0] * part, from[1] + gap[1] * part];
        self.at = Some(at);
        let age = BLINK - self.blink;
        Look {
            at,
            far: seen.map_or(0.0, |(_, far)| far),
            blink: if self.blink > 0.0 { (age / 0.06).min((BLINK - age) / 0.10).clamp(0.0, 1.0) } else { 0.0 },
        }
    }

    /// Choisit la fixation suivante. On regarde plus la personne quand on l'écoute que quand on lui parle, et
    /// l'on revient toujours à elle après s'être détourné.
    fn choose(&mut self, seen: bool, mind: Mind) {
        let away = matches!(self.spot, Spot::Aside(_));
        if !seen {
            let (wide, low, calm) = if mind == Mind::Walking { (0.10, -0.12, 1.4) } else { (0.24, -0.06, 1.0) };
            let turn = (self.draw() + self.draw() - 1.0) * wide;
            let tilt = low + (self.draw() - 0.5) * 0.12;
            self.spot = Spot::Aside([turn, tilt]);
            self.left = self.within(0.5, 2.8) * calm;
            return;
        }
        let shy = match mind {
            Mind::Speaking => 0.26,
            Mind::Listening => 0.12,
            Mind::Aiming => 0.0,
            Mind::Idle | Mind::Walking => 0.22,
        };
        if !away && self.draw() < shy {
            let side = if self.draw() < 0.5 { -1.0 } else { 1.0 };
            // On cherche ses mots en bas ou de côté, rarement au ciel.
            let turn = side * self.within(0.13, 0.30);
            let tilt = self.within(-0.13, 0.07);
            self.spot = Spot::Aside([turn, tilt]);
            self.left = self.within(0.35, 1.2);
            return;
        }
        let r = self.draw();
        // Les yeux sont à deux unités de part et d'autre du nez, la bouche cinq plus bas.
        self.spot = Spot::On(match r {
            _ if mind == Mind::Aiming => [0.0; 2],
            r if r < 0.42 => [-2.2, 0.0],
            r if r < 0.84 => [2.2, 0.0],
            _ => [0.0, -5.0],
        });
        self.left = if mind == Mind::Listening { self.within(0.6, 2.4) } else { self.within(0.4, 1.7) };
    }
}

const BLINK: f32 = 0.20;

/// Ce que l'œil dont le centre est à `side` unités du nez demande aux morphes, pour ce regard.
pub(super) fn turn_of(look: &Look, side: f32) -> f32 {
    // Les deux yeux convergent sur ce qu'ils fixent : parallèles, ils avaient l'air de regarder à travers.
    look.at[0] - if look.far > 0.0 { side / look.far.max(20.0) } else { 0.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DT: f32 = 1.0 / 60.0;

    #[test]
    fn a_gaze_jumps_between_points_of_a_face_and_comes_back() {
        let mut sight = Sight::new(0x104c0c);
        let ahead = Some([0.0, 100.0, 0.0]);
        let (mut away, mut jumps, mut last) = (0, 0, [0.0; 2]);
        for i in 0..60 * 120 {
            let look = sight.step(ahead, Mind::Speaking, DT);
            assert!(look.at[0].abs() <= SIDE && look.at[1] <= UP && look.at[1] >= -DOWN);
            let moved = (look.at[0] - last[0]).hypot(look.at[1] - last[1]);
            assert!(i == 0 || moved <= PACE * DT + 1e-4, "un œil ne se téléporte pas");
            jumps += usize::from(moved > 0.01);
            away += usize::from(look.at[0].abs() > 0.1);
            last = look.at;
        }
        assert!(jumps > 60, "{jumps} sauts en deux minutes");
        let share = away as f32 / (60.0 * 120.0);
        assert!((0.04..0.40).contains(&share), "il regarde ailleurs {share} du temps");
    }

    #[test]
    fn someone_who_aims_never_looks_away() {
        let mut sight = Sight::new(7);
        for _ in 0..3000 {
            let look = sight.step(Some([10.0, 200.0, 0.0]), Mind::Aiming, DT);
            assert!((look.at[0] - 0.05).abs() < 0.01);
        }
    }

    #[test]
    fn eyes_stay_in_their_sockets_when_someone_is_behind() {
        let mut sight = Sight::new(9);
        for _ in 0..3000 {
            assert!(sight.step(Some([80.0, -40.0, 0.0]), Mind::Listening, DT).at[0].abs() <= 0.25);
        }
        // Et ils arrivent avant la tête quand il passe à portée.
        for _ in 0..30 {
            sight.step(Some([50.0, 100.0, 0.0]), Mind::Aiming, DT);
        }
        assert!(sight.step(Some([50.0, 100.0, 0.0]), Mind::Aiming, DT).at[0] > 0.35);
    }

    #[test]
    fn two_eyes_meet_on_what_they_watch() {
        let look = Look { at: [0.0; 2], far: 60.0, blink: 0.0 };
        assert!(turn_of(&look, -2.1) > 0.03 && turn_of(&look, 2.1) < -0.03);
        assert_eq!(turn_of(&Look::default(), 2.1), 0.0);
    }

    #[test]
    fn neighbours_do_not_look_away_together_and_nothing_moves_without_time() {
        let trace = |id| {
            let mut sight = Sight::new(id);
            (0..900).map(|_| sight.curious(400.0, DT)).collect::<Vec<_>>()
        };
        assert_eq!(trace(5), trace(5));
        assert_ne!(trace(5), trace(6));
        let mut sight = Sight::new(5);
        let first = sight.step(None, Mind::Idle, 0.0).at;
        assert_eq!(sight.step(None, Mind::Idle, 0.0).at, first);
    }
}
