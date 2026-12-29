//! La place que prend un corps, et ce qui empêche deux corps de prendre la même.
//!
//! Chaque squelette du jeu porte la boîte de son personnage (`BSBound`) : 46 unités de large et 35
//! d'épaisseur pour un humain, 135 sur 95 pour un Securitron, 59 sur 126 pour un chien. On en fait un
//! segment épaissi, couché dans la longueur de la bête : on longe un brahmane sans buter sur les coins
//! d'une boîte.
//!
//! Une seule règle : un pas ne rapproche jamais de quelqu'un en deçà du contact. Celui qui s'y trouve
//! déjà — une porte l'a posé là, un script a déplacé l'autre — peut donc toujours s'éloigner.

use super::{CollisionWorld, Crowd, Navigation, Person, Presence};
use crate::game::player::{BODY_HEIGHT, BODY_RADIUS};
use crate::game::script::Limp;

/// Au-delà, la boîte est celle d'un décor plutôt que d'un corps : l'écran de M. House en a une de 350
/// unités de côté, qui tiendrait le joueur trop loin pour lui parler.
const WIDEST: f32 = 100.0;
/// Après ce temps passé à buter sans avancer, un habitant force le passage, et pendant combien de temps.
const JAMMED: f32 = 2.0;
const FORCED: f32 = 2.0;
/// Même chose pour le joueur, qui pousse d'abord : nul ne doit pouvoir le murer dans une chambre.
const PATIENCE: f32 = 3.0;
/// L'allure à laquelle le joueur écarte quelqu'un, et la carrure qu'il ne pousse plus.
const SHOVE: f32 = 35.0;
const TOO_HEAVY: f32 = 30.0;

/// L'encombrement d'un corps, dans le repère de son modèle, qui regarde son +Y.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bulk {
    /// Le milieu de la boîte, en avant de l'origine.
    ahead: f32,
    /// Ses demi-côtés, en largeur puis en longueur.
    half: [f32; 2],
    height: f32,
}

impl Default for Bulk {
    /// Celui du squelette humain.
    fn default() -> Self {
        Bulk::of_box([0.0, 0.0, 66.2, 23.1, 17.6, 66.2])
    }
}

impl Bulk {
    /// Depuis le centre et les demi-côtés d'un `BSBound`.
    pub fn of_box([_, ahead, middle, across, along, tall]: [f32; 6]) -> Bulk {
        Bulk { ahead, half: [across.clamp(1.0, WIDEST), along.clamp(1.0, WIDEST)], height: middle + tall }
    }

    /// Le rayon du segment.
    fn girth(&self) -> f32 {
        self.half[0].min(self.half[1])
    }
}

/// Le point du segment d'un corps le plus proche de `point`, vu de dessus.
fn nearest(who: &Person, bulk: &Bulk, point: [f32; 3]) -> [f32; 2] {
    let (sin, cos) = who.yaw.sin_cos();
    let ahead = bulk.ahead * who.scale;
    let middle = [who.position[0] + sin * ahead, who.position[1] + cos * ahead];
    let slack = (bulk.half[1] - bulk.half[0]) * who.scale;
    let axis = if slack > 0.0 { [sin, cos] } else { [cos, -sin] };
    let along = ((point[0] - middle[0]) * axis[0] + (point[1] - middle[1]) * axis[1]).clamp(-slack.abs(), slack.abs());
    [middle[0] + axis[0] * along, middle[1] + axis[1] * along]
}

fn apart(a: [f32; 3], b: [f32; 2]) -> f32 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

/// Ramène `to` au contact d'un corps, sans repousser celui qui en était déjà plus près. `was` et `now`
/// sont les points de ce corps les plus proches du départ et de l'arrivée. `None` : rien ne le gêne.
fn held(from: [f32; 3], to: [f32; 3], was: [f32; 2], now: [f32; 2], contact: f32) -> Option<[f32; 3]> {
    let limit = contact.min(apart(from, was));
    let far = apart(to, now);
    if far >= limit - 1e-3 {
        return None;
    }
    let away = match far > 1e-3 {
        true => [(to[0] - now[0]) / far, (to[1] - now[1]) / far],
        false => {
            let back = apart(from, now).max(1e-3);
            [(from[0] - now[0]) / back, (from[1] - now[1]) / back]
        }
    };
    Some([now[0] + away[0] * limit, now[1] + away[1] * limit, to[2]])
}

impl Person {
    /// Il est là, debout ou assis : on ne passe pas au travers. Un mort ou un assommé s'enjambe.
    fn is_solid(&self) -> bool {
        self.presence == Presence::Here && self.limp != Some(Limp::Down)
    }

    /// Il gagne ou quitte un siège : ces pas-là se font contre les meubles, et parfois contre un voisin
    /// de table.
    fn is_sitting_down(&self) -> bool {
        self.sitting.is_some() || self.heading_to.is_some() || self.rejoin.is_some()
    }
}

/// Le joueur, tel que les habitants le rencontrent.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Visitor {
    feet: Option<[f32; 3]>,
    /// Celui contre qui il pousse, et depuis combien de temps.
    against: Option<(usize, f32)>,
}

impl Crowd {
    /// La place que prend chaque tenue, par rang. Sans elle, tous ont la carrure d'un humain.
    pub fn set_bulks(&mut self, bulks: Vec<Bulk>) {
        self.bulks = bulks;
    }

    fn bulk(&self, who: &Person) -> Bulk {
        self.bulks.get(who.body).copied().unwrap_or_default()
    }

    /// Où sont les pieds du joueur, ou rien s'il n'est pas là : en vol libre, il ne gêne personne.
    pub fn set_visitor(&mut self, feet: Option<[f32; 3]>) {
        self.visitor.feet = feet;
    }

    /// Le pas du joueur de `from` à `to`, arrêté par ceux qu'il rencontre. Il glisse le long d'eux, et
    /// pousse doucement ceux qui tiennent debout sans rien faire.
    pub fn hold_off(&mut self, nav: &Navigation, solid: &CollisionWorld, from: [f32; 3], to: [f32; 3], dt: f32) -> [f32; 3] {
        let mut at = to;
        let mut met = None;
        for number in 0..self.people.len() {
            let who = &self.people[number];
            let bulk = self.bulk(who);
            let level = at[2] - who.position[2];
            let near = (WIDEST * 2.0) * who.scale.max(1.0) + BODY_RADIUS;
            if (who.position[0] - at[0]).abs() > near || (who.position[1] - at[1]).abs() > near
                || level > bulk.height * who.scale || level < -BODY_HEIGHT || !who.is_solid()
            {
                continue;
            }
            let contact = bulk.girth() * who.scale + BODY_RADIUS;
            let Some(stopped) = held(from, at, nearest(who, &bulk, from), nearest(who, &bulk, at), contact) else { continue };
            // Il a assez attendu : celui-là le laisse passer, jusqu'à ce qu'il l'ait franchi.
            if self.visitor.against.is_some_and(|(other, time)| other == number && time >= PATIENCE) {
                met = Some((number, true));
                continue;
            }
            at = stopped;
            met = Some((number, false));
        }
        let wanted = [to[0] - from[0], to[1] - from[1]];
        let step = wanted[0].hypot(wanted[1]);
        self.visitor.against = match (met, self.visitor.against) {
            (Some((number, true)), _) => Some((number, PATIENCE)),
            // Glisser le long de quelqu'un n'est pas être bloqué par lui.
            (Some((number, false)), before) if step > 0.0 && apart(at, [from[0], from[1]]) < 0.3 * step => {
                let time = before.filter(|b| b.0 == number).map_or(0.0, |b| b.1);
                self.shove(nav, solid, number, [wanted[0] / step, wanted[1] / step], dt);
                Some((number, time + dt))
            }
            _ => None,
        };
        at
    }

    /// Écarte quelqu'un d'un pas dans cette direction, si le plan de marche l'y porte.
    fn shove(&mut self, nav: &Navigation, solid: &CollisionWorld, number: usize, toward: [f32; 2], dt: f32) {
        let who = &self.people[number];
        let settled = who.is_sitting_down() || who.watch.is_some() || who.gesturing || who.hunting.is_some() || who.limp.is_some();
        if settled || self.bulk(who).girth() * who.scale > TOO_HEAVY {
            return;
        }
        let (at, ground) = (who.position, who.ground);
        let next = [at[0] + toward[0] * SHOVE * dt, at[1] + toward[1] * SHOVE * dt, at[2]];
        let Some((triangle, height)) = who.ground.or_else(|| nav.locate(at)).and_then(|from| nav.step(from, next)) else { return };
        let who = &mut self.people[number];
        (who.ground, who.position) = (Some(triangle), [next[0], next[1], height]);
        self.stop_at_wall(nav, solid, number, at, ground, dt);
    }

    /// La NAVM ne connaît ni les battants fermés, ni les objets que déplacent les scripts.
    /// Elle garde la main sur le sol. La capsule ne corrige que le mouvement horizontal.
    pub(super) fn stop_at_wall(&mut self, nav: &Navigation, solid: &CollisionWorld, number: usize, from: [f32; 3], ground: Option<u32>, dt: f32) {
        let who = &self.people[number];
        let to = who.position;
        let distance = apart(to, [from[0], from[1]]);
        if distance < 1e-4 || dt <= 0.0 || !who.is_solid() || who.sitting.is_some() || who.is_off_plan() || solid.body_count() == 0 {
            return;
        }
        let bulk = self.bulk(who);
        let radius = (bulk.girth() * who.scale).max(1.0);
        // Laisser passer un seuil sans que l'escalier ne devienne un mur.
        let lift = (radius * 0.6).min(12.0);
        let height = (bulk.height * who.scale - lift).max(2.0 * radius);
        // Même en courant, la capsule n'avance jamais de son rayon d'un coup.
        let count = (distance / (0.75 * radius)).ceil().max(1.0);
        // Garde-fou pour un saut de position aberrant, qui ne doit pas monopoliser une image.
        if !(1.0..=128.0).contains(&count) {
            let who = &mut self.people[number];
            (who.ground, who.position, who.speed) = (ground, from, 0.0);
            return;
        }
        let step = [(to[0] - from[0]) / count, (to[1] - from[1]) / count];
        let mut at = from;
        let mut touched = false;
        let contact = |p: [f32; 3]| {
            let clear = solid.resolve([p[0], p[1], p[2] + lift], radius, height).position;
            [clear[0] - p[0], clear[1] - p[1]]
        };
        let inward = |push: [f32; 2]| -(push[0] * step[0] + push[1] * step[1]);
        for part in 1..=count as usize {
            let before = at;
            at[0] += step[0];
            at[1] += step[1];
            at[2] = from[2] + (to[2] - from[2]) * (part as f32 / count);
            let mut push = contact(at);
            // Une porte peut se refermer sur le personnage. Si le pas l'emmène déjà
            // de l'autre côté, c'est la normale de départ qui doit l'arrêter.
            // Un pas mesure au plus trois quarts du rayon. Une traversée laisserait
            // donc au moins un quart du rayon dans la paroi, de part et d'autre.
            let deep = |v: [f32; 2]| v[0] * v[0] + v[1] * v[1] >= radius * radius / 16.0;
            let leaving = inward(push) < 0.0 && deep(push);
            if leaving {
                push = contact(before);
                if !deep(push) { continue; }
            }
            if inward(push) > 0.0 {
                // Ne retirer que la part du pas qui entre dans le mur, sans expulser le corps.
                let share = inward(push) / (push[0] * push[0] + push[1] * push[1]);
                let share = if leaving { share } else { share.min(1.0) };
                at[0] += push[0] * share;
                at[1] += push[1] * share;
                touched = true;
            }
        }
        if !touched {
            return;
        }
        let who = &mut self.people[number];
        let remaining = apart(at, [from[0], from[1]]);
        let landing = match ground {
            Some(triangle) => nav.step(triangle, at).map(|(t, z)| (Some(t), [at[0], at[1], z])),
            None => {
                at[2] = from[2] + (to[2] - from[2]) * (remaining / distance);
                Some((nav.locate(at), at))
            }
        };
        (who.ground, who.position) = landing.filter(|_| remaining > 1e-3).unwrap_or((ground, from));
        let dx = who.position[0] - from[0];
        let dy = who.position[1] - from[1];
        who.sliding = who.speed;
        who.speed = who.speed.min(dx.hypot(dy) / dt);
        if who.hunting.is_some() && who.speed > 0.0 {
            who.drift = (who.yaw - dx.atan2(dy) + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI;
        }
    }

    /// Reprend le pas que cet habitant vient de faire depuis `from` : il contourne ceux qu'il croise, et
    /// le joueur, au lieu de les traverser.
    pub(super) fn jostle(&mut self, nav: &Navigation, number: usize, from: [f32; 3], ground: Option<u32>, dt: f32) {
        let who = &self.people[number];
        let to = who.position;
        let wanted = [to[0] - from[0], to[1] - from[1]];
        let step = wanted[0].hypot(wanted[1]);
        if step < 1e-4 || dt <= 0.0 || who.is_sitting_down() || who.presence != Presence::Here {
            return;
        }
        if who.forcing > 0.0 {
            self.people[number].forcing -= dt;
            return;
        }
        let girth = self.bulk(who).girth() * who.scale;
        // Une bête peut barrer la route de front, mais pas mordre à travers sa cible.
        let own = girth.min(WIDEST * 0.5);
        let mut at = to;
        let mut obstacles: Vec<(Option<usize>, f32)> = Vec::new();
        for (other, neighbour) in self.people.iter().enumerate() {
            let (dx, dy, dz) = (neighbour.position[0] - to[0], neighbour.position[1] - to[1], neighbour.position[2] - to[2]);
            if other == number || dx * dx + dy * dy > (4.0 * WIDEST).powi(2) || dz.abs() > BODY_HEIGHT || !neighbour.is_solid() || neighbour.sitting.is_some() {
                continue;
            }
            obstacles.push((Some(other), self.bulk(neighbour).girth() * neighbour.scale + own));
        }
        if self.visitor.feet.is_some_and(|feet| (feet[2] - to[2]).abs() < BODY_HEIGHT) {
            obstacles.push((None, BODY_RADIUS + own));
        }
        let spot = |other: Option<usize>, point: [f32; 3]| match other {
            Some(other) => nearest(&self.people[other], &self.bulk(&self.people[other]), point),
            None => self.visitor.feet.map_or([f32::INFINITY; 2], |feet| [feet[0], feet[1]]),
        };
        let mut touched = false;
        for &(other, contact) in &obstacles {
            let now = spot(other, at);
            let Some(stopped) = held(from, at, spot(other, from), now, contact) else { continue };
            touched = true;
            // Le pas perdu se rend de côté. De front, chacun prend sa droite : deux marcheurs qui se
            // font face s'écartent ainsi l'un de l'autre.
            let ahead = [wanted[0] / step, wanted[1] / step];
            let side = ahead[0] * (now[1] - from[1]) - ahead[1] * (now[0] - from[0]);
            let turn = if side < -0.35 * contact { -1.0 } else { 1.0 };
            let lost = (step - apart(stopped, [from[0], from[1]])).max(0.0);
            let away = [(from[0] - now[0]), (from[1] - now[1])];
            let far = away[0].hypot(away[1]).max(1e-3);
            // La tangente du contact qui passe à droite de l'obstacle, ou à gauche s'il est à droite.
            let tangent = [-away[1] / far * turn, away[0] / far * turn];
            let slid = [stopped[0] + tangent[0] * lost, stopped[1] + tangent[1] * lost, stopped[2]];
            at = held(from, slid, spot(other, from), spot(other, slid), contact).unwrap_or(slid);
        }
        // Éviter l'un ne doit pas jeter dans l'autre : à plusieurs, on attend.
        let clear = obstacles.iter().all(|&(other, contact)| held(from, at, spot(other, from), spot(other, at), contact - 0.5).is_none());
        if !touched {
            self.people[number].jam = 0.0;
            return;
        }
        let landing = match (clear, ground) {
            (false, _) => None,
            (true, None) => Some((self.people[number].ground, at)),
            (true, Some(triangle)) => nav.step(triangle, at).map(|(t, height)| (Some(t), [at[0], at[1], height])),
        };
        let who = &mut self.people[number];
        (who.ground, who.position) = landing.unwrap_or((ground, from));
        let gained = ((who.position[0] - from[0]) * wanted[0] + (who.position[1] - from[1]) * wanted[1]) / (step * step);
        // Les pieds suivent ce que le corps a vraiment parcouru.
        who.speed = who.speed.min(apart(who.position, [from[0], from[1]]) / dt);
        who.jam = if gained < 0.3 { who.jam + dt } else { (who.jam - dt).max(0.0) };
        // Au combat, on reste au contact de sa proie. Ailleurs, une quête ne doit pas attendre qu'un
        // passant bouge d'un couloir trop étroit.
        if who.jam > JAMMED && who.hunting.is_none() {
            (who.jam, who.forcing) = (0.0, FORCED);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DT: f32 = 1.0 / 60.0;

    fn someone(x: f32, y: f32, yaw: f32) -> Person {
        let mut who = Person::new([x, y, 0.0], yaw, 1.0, 0, (x * 7.0 + y) as u32);
        who.reference = 1 + (x.abs() + y.abs()) as u32;
        who
    }

    /// Le joueur marche ainsi pendant ce temps ; rend où il finit et le plus près qu'il ait été.
    fn walk(crowd: &mut Crowd, mut at: [f32; 3], step: [f32; 2], seconds: f32) -> ([f32; 3], f32) {
        let nav = Navigation::build(&[]);
        let mut closest = f32::INFINITY;
        for _ in 0..(seconds / DT) as usize {
            let to = [at[0] + step[0] * DT, at[1] + step[1] * DT, at[2]];
            at = crowd.hold_off(&nav, &CollisionWorld::default(), at, to, DT);
            closest = closest.min(apart(at, [crowd.people[0].position[0], crowd.people[0].position[1]]));
        }
        (at, closest)
    }

    #[test]
    fn the_player_stops_against_someone_and_slides_around() {
        let mut crowd = Crowd::new(vec![someone(0.0, 0.0, 0.0)]);
        let (at, _) = walk(&mut crowd, [0.0, -200.0, 0.0], [0.0, 200.0], 2.0);
        assert!((-36.0..-34.0).contains(&at[1]), "{at:?}");
        // De biais, on passe.
        let mut crowd = Crowd::new(vec![someone(0.0, 0.0, 0.0)]);
        let (at, closest) = walk(&mut crowd, [15.0, -200.0, 0.0], [0.0, 200.0], 3.0);
        assert!(at[1] > 100.0 && closest > 34.0, "{at:?} {closest}");
    }

    #[test]
    fn nobody_walls_the_player_in() {
        let nav = Navigation::build(&[]);
        // Posé sur quelqu'un, on s'éloigne sans être projeté.
        let mut crowd = Crowd::new(vec![someone(0.0, 0.0, 0.0)]);
        assert_eq!(crowd.hold_off(&nav, &CollisionWorld::default(), [5.0, 0.0, 0.0], [5.0, 0.0, 0.0], DT), [5.0, 0.0, 0.0]);
        assert_eq!(crowd.hold_off(&nav, &CollisionWorld::default(), [5.0, 0.0, 0.0], [8.0, 0.0, 0.0], DT), [8.0, 0.0, 0.0]);
        // Et à force de pousser, on franchit une porte bouchée.
        let (at, _) = walk(&mut crowd, [0.0, -60.0, 0.0], [0.0, 200.0], PATIENCE + 1.5);
        assert!(at[1] > 40.0, "{at:?}");
    }

    #[test]
    fn a_body_on_the_floor_or_on_another_storey_is_no_obstacle() {
        let mut fallen = someone(0.0, 0.0, 0.0);
        fallen.presence = Presence::Fallen(3.0);
        assert!(walk(&mut Crowd::new(vec![fallen]), [0.0, -60.0, 0.0], [0.0, 200.0], 1.0).0[1] > 100.0);
        assert!(walk(&mut Crowd::new(vec![someone(0.0, 0.0, 0.0)]), [0.0, -60.0, 300.0], [0.0, 200.0], 1.0).0[1] > 100.0);
    }

    #[test]
    fn a_long_beast_is_longer_than_wide() {
        // Le chien : 59 de large, 126 de long.
        let dog = Bulk::of_box([0.0, 0.0, 35.4, 29.6, 62.8, 35.5]);
        let mut crowd = Crowd::new(vec![someone(0.0, 0.0, 0.0)]);
        crowd.set_bulks(vec![dog]);
        let (front, _) = walk(&mut crowd, [0.0, -200.0, 0.0], [0.0, 200.0], 2.0);
        assert!((front[1] + 62.8 + BODY_RADIUS).abs() < 1.0, "{front:?}");
        let mut crowd = Crowd::new(vec![someone(0.0, 0.0, 0.0)]);
        crowd.set_bulks(vec![dog]);
        let (side, _) = walk(&mut crowd, [-200.0, 0.0, 0.0], [200.0, 0.0], 2.0);
        assert!((side[0] + 29.6 + BODY_RADIUS).abs() < 1.0, "{side:?}");
    }

    /// Deux marcheurs lancés l'un vers l'autre : rend le plus près qu'ils aient été.
    fn cross(crowd: &mut Crowd, seconds: f32) -> f32 {
        let nav = Navigation::build(&[]);
        let mut closest = f32::INFINITY;
        for _ in 0..(seconds / DT) as usize {
            for (number, along) in [(0, 1.0), (1, -1.0)] {
                let from = crowd.people[number].position;
                crowd.people[number].position[1] += along * 85.0 * DT;
                crowd.people[number].speed = 85.0;
                crowd.jostle(&nav, number, from, None, DT);
            }
            let other = crowd.people[1].position;
            closest = closest.min(apart(crowd.people[0].position, [other[0], other[1]]));
        }
        closest
    }

    #[test]
    fn two_walkers_step_around_each_other() {
        let mut crowd = Crowd::new(vec![someone(0.0, -200.0, 0.0), someone(0.0, 200.0, std::f32::consts::PI)]);
        let closest = cross(&mut crowd, 6.0);
        assert!(closest > 34.0, "{closest}");
        assert!(crowd.people[0].position[1] > 100.0 && crowd.people[1].position[1] < -100.0, "{:?} {:?}", crowd.people[0].position, crowd.people[1].position);
    }

    #[test]
    fn a_hunter_stays_in_front_of_the_player() {
        let nav = Navigation::build(&[]);
        let mut crowd = Crowd::new(vec![someone(0.0, -200.0, 0.0)]);
        crowd.people[0].hunting = Some([0.0; 3]);
        crowd.set_visitor(Some([0.0; 3]));
        let mut closest = f32::INFINITY;
        for _ in 0..600 {
            crowd.stir(&nav, [0.0; 3], 12.0, 85.0, DT);
            crowd.people[0].hunt_pace = 200.0;
            closest = closest.min(apart(crowd.people[0].position, [0.0, 0.0]));
        }
        assert!((34.0..60.0).contains(&closest), "{closest}");
    }
}
