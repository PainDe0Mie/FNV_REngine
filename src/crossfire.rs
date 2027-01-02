//! Se battre par une porte ouverte.
//!
//! Avec l'option « Charger les intérieurs », une porte ouverte relie deux lieux qui gardent chacun leur
//! repère, leurs habitants et leurs murs. Les balles du joueur la passaient déjà, mais en face personne ne
//! le voyait : il vidait une pièce depuis le seuil sans qu'on lui réponde.
//!
//! Chaque combattant se bat dans le repère de **son** lieu. Un adversaire d'en face y est porté par le
//! seuil : sa distance et sa direction sont justes, puisque le seuil ne fait que tourner et déplacer. Seule
//! la vue demande un détour : le regard va jusqu'à la porte contre les murs d'ici, puis de la porte au but
//! contre ceux de là-bas. Qui ne voit plus son adversaire marche vers la porte, et la passe.
//!
//! Pour jouer l'autre côté, [`App::on_far_side`] y transporte le joueur le temps d'un calcul. Ce que l'on
//! voit et entend reste dans le repère d'ici : [`App::felt`] y ramène les points.

use crate::App;
use crate::formats::esm::Standing;
use crate::game::collision::CollisionWorld;
use crate::hostiles::flat;
use crate::render::doorway::Doorway;
use crate::render::windows::Seam;
use crate::render::world::Cast;

type V3 = [f32; 3];

/// D'où celui qui poursuit passe la porte, en unités devant elle. Son plan de marche s'arrête souvent à un
/// mètre du battant.
const DOORSTEP: f32 = 75.0;
/// De combien il en ressort.
const BEYOND: f32 = 24.0;
/// Il attend que ceux d'en face lui laissent cette place : un corps et demi.
const ELBOW_ROOM: f32 = 46.0;
/// Le temps qu'une porte reste ouverte derrière le joueur pour ceux qui le poursuivent, en secondes : à la
/// course, de quoi venir du fond d'une grande salle.
pub(crate) const HELD_OPEN: f32 = 12.0;

/// La porte ouverte, vue d'un de ses deux côtés.
pub(crate) struct Crossing<'a> {
    pub(crate) door: Doorway,
    /// D'ici à l'autre lieu.
    pub(crate) onward: Seam,
    /// Où l'on ressort.
    exit: Doorway,
    pub(crate) cell: u32,
    near: &'a CollisionWorld,
    far: &'a CollisionWorld,
}

/// Le rayon va-t-il jusqu'au bout sans rien toucher de solide ?
fn clear(solid: &CollisionWorld, from: V3, way: V3, far: f32) -> bool {
    solid.ray(from, way, far).is_none_or(|hit| hit >= far - 16.0)
}

impl Crossing<'_> {
    /// Rien de solide entre ces deux points, tous deux dans le repère d'ici et chacun d'un côté de la porte.
    pub(crate) fn sees(&self, a: V3, b: V3) -> bool {
        // Le regard va dans les deux sens : on part de celui qui est devant la porte.
        let (from, to) = if self.door.side(a) >= 0.0 { (a, b) } else { (b, a) };
        let way: V3 = std::array::from_fn(|k| to[k] - from[k]);
        let far = way.iter().map(|v| v * v).sum::<f32>().sqrt();
        if far < 1.0 {
            return true;
        }
        let way = way.map(|v| v / far);
        let Some(reach) = self.door.pierced(from, way).filter(|&reach| reach <= far) else { return false };
        let sill = std::array::from_fn(|k| from[k] + way[k] * reach);
        clear(self.near, from, way, reach) && clear(self.far, self.onward.carry(sill), self.onward.outward(way), far - reach)
    }

    /// Où se placer pour passer la porte.
    fn doorstep(&self) -> V3 {
        std::array::from_fn(|k| self.door.foot[k] + self.door.normal[k] * BEYOND)
    }

    /// Où ressort celui qui la passe, parti de `feet`. `None` s'il en est encore trop loin.
    fn through(&self, feet: V3) -> Option<V3> {
        let along = self.door.along(feet);
        let level = (feet[2] - self.door.foot[2]).abs() < 60.0;
        if !(0.0..DOORSTEP).contains(&self.door.side(feet)) || along.abs() > self.door.half + 20.0 || !level {
            return None;
        }
        let half = (self.door.half.min(self.exit.half) - 18.0).max(0.0);
        let (across, along) = (self.door.across(), along.clamp(-half, half));
        let sill = self.onward.carry(std::array::from_fn(|k| self.door.foot[k] + across[k] * along));
        Some(std::array::from_fn(|k| sill[k] + self.exit.normal[k] * BEYOND))
    }
}

impl App {
    /// La porte ouverte par où l'on passe du lieu où l'on est, s'il en est un côté.
    pub(crate) fn crossing(&self) -> Option<Crossing<'_>> {
        let (here, there) = self.passage.as_ref()?.ends(self.scene.here)?;
        let ((cell, door), (other, exit)) = (here, there);
        Some(Crossing { door, onward: door.seam(&exit), exit, cell: other, near: self.scene.walls(cell), far: self.scene.walls(other) })
    }

    /// Fait `work` comme si l'on était de l'autre côté de la porte ouverte : le lieu et le joueur y sont.
    pub(crate) fn on_far_side(&mut self, work: impl FnOnce(&mut Self)) {
        let Some((cell, seam)) = self.crossing().map(|crossing| (crossing.cell, crossing.onward)) else { return };
        let (here, feet) = (self.scene.here, self.player.feet);
        self.scene.here = cell;
        self.player.feet = seam.carry(feet);
        work(self);
        self.scene.here = here;
        self.player.feet = feet;
    }

    /// Ceux d'en face, là où le seuil les met dans le repère d'ici.
    pub(crate) fn across(&self) -> Vec<(u32, V3)> {
        let Some(crossing) = self.crossing() else { return Vec::new() };
        let back = crossing.onward.reversed();
        let cast = self.scene.cast_at(crossing.cell);
        let all = cast.map(Cast::residents).unwrap_or_default().into_iter();
        // Une scène qu'on ne regarde pas met quelques images à voir partir quelqu'un.
        all.filter(|&(who, _)| self.scene.machine.is_at(who, crossing.cell)).map(|(who, at)| (who, back.carry(at))).collect()
    }

    /// Rien de solide entre ces deux points. `across` : ils sont de part et d'autre de la porte.
    pub(crate) fn sees_past(&self, from: V3, to: V3, across: bool) -> bool {
        match across {
            true => self.crossing().is_some_and(|crossing| crossing.sees(from, to)),
            false => self.in_sight(from, to),
        }
    }

    /// Le joueur est-il en face du lieu dont on s'occupe ?
    pub(crate) fn player_across(&self) -> bool {
        self.way_back().is_some()
    }

    /// Un point du lieu dont on s'occupe, là où le joueur le voit et l'entend.
    pub(crate) fn felt(&self, at: V3) -> V3 {
        self.way_back().map_or(at, |back| back.carry(at))
    }

    /// La même chose d'une direction.
    pub(crate) fn felt_way(&self, way: V3) -> V3 {
        self.way_back().map_or(way, |back| back.outward(way))
    }

    /// Joue un son du lieu dont on s'occupe.
    pub(crate) fn sound_at(&mut self, sound: u32, at: V3) {
        let at = self.felt(at);
        self.audio.play_at(sound, at);
    }

    /// La scène où se tient `who` : celle d'ici, ou celle que montre la porte ouverte. Avec elle, le chemin
    /// d'ici à son repère.
    pub(crate) fn cast_by(&mut self, who: u32) -> Option<(&mut Cast, Option<Seam>)> {
        let beyond = self.crossing().map(|crossing| (crossing.cell, crossing.onward));
        match beyond {
            Some((cell, seam)) if !self.scene.machine.is_at(who, self.scene.here) && self.scene.machine.is_at(who, cell) => {
                Some((self.scene.cast_of(cell)?, Some(seam)))
            }
            _ => Some((self.scene.cast_here()?, None)),
        }
    }

    /// `actor`, qui poursuit quelqu'un de l'autre côté, marche vers la porte. Arrivé, il attend son tour de
    /// passer : voir [`App::let_through`].
    pub(crate) fn head_for_door(&mut self, actor: u32, feet: V3) {
        let Some(crossing) = self.crossing() else { return };
        let (goal, exit, cell, [x, y, _]) = (crossing.doorstep(), crossing.through(feet), crossing.cell, crossing.exit.normal);
        if let Some(cast) = self.scene.cast_here() {
            cast.hunt(actor, Some(goal));
        }
        if let Some(position) = exit {
            self.hostiles.leaving.push((actor, Standing { place: cell, position, yaw: x.atan2(y) }));
        }
    }

    /// Fait passer ceux qui sont arrivés à la porte, s'ils ont la place de l'autre côté.
    pub(crate) fn let_through(&mut self) {
        for (actor, at) in std::mem::take(&mut self.hostiles.leaving) {
            let taken = |feet: V3| flat(feet, at.position) < ELBOW_ROOM && (feet[2] - at.position[2]).abs() < 100.0;
            let player = self.scene.here == at.place && taken(self.player.feet);
            let others = self.scene.cast_at(at.place).map(Cast::residents).unwrap_or_default();
            if player || others.iter().any(|&(who, feet)| who != actor && self.scene.machine.can_target(who) && taken(feet)) {
                continue;
            }
            // Un lieu plein n'a pas de corps pour lui : il reste de son côté.
            self.house(actor, &at);
            if !self.scene.cast_at(at.place).is_some_and(|cast| cast.knows(actor)) {
                continue;
            }
            println!("[Combat] {actor:08X} passe la porte vers {:08X}, en {:.0?}.", at.place, at.position);
            for place in self.passage.iter().flat_map(|passage| passage.sides()).map(|(cell, _)| cell).collect::<Vec<_>>() {
                if let Some(cast) = self.scene.cast_of(place) {
                    cast.hunt(actor, None);
                }
            }
            self.change_place(actor, at);
        }
    }

    /// Quelqu'un d'en face en veut-il à quelqu'un d'ici ?
    pub(crate) fn pursued(&self) -> bool {
        let Some(cell) = self.crossing().map(|crossing| crossing.cell) else { return false };
        let machine = &self.scene.machine;
        let player = machine.player_form();
        machine.fighters().into_iter().any(|(who, foe)| foe == player && machine.can_act(who) && machine.is_at(who, cell))
    }

    /// Les objets libres et les débris d'en face, qu'une balle, un souffle ou une grenade a mis en mouvement.
    /// Le joueur n'y est pas : personne ne les pousse.
    pub(crate) fn tick_loose_beyond(&mut self, dt: f32) {
        self.on_far_side(|app| {
            let eye = app.player.feet;
            if let Some(renderer) = app.renderer.as_mut() {
                app.scene.tick_loose_unattended(renderer, eye, dt);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Un mur debout face à l'axe x, de `from` à `to` le long de y, haut de 300 unités.
    fn wall(world: &mut CollisionWorld, x: f32, from: f32, to: f32) {
        let corners = [[x, from, 0.0], [x, to, 0.0], [x, to, 300.0], [x, from, 300.0]];
        let shape = world.add_shape(&corners, &[[0, 1, 2], [0, 2, 3]]).unwrap();
        world.place(shape, [0.0; 3], [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]], 1.0);
    }

    /// La rue est vers les x positifs. La pièce, de l'autre côté du monde, tourne le dos à la rue : on y
    /// entre vers les y positifs.
    fn doors() -> (Doorway, Doorway) {
        let street = Doorway { foot: [0.0; 3], normal: [1.0, 0.0, 0.0], half: 45.0, height: 140.0 };
        let room = Doorway { foot: [9000.0, 500.0, 70.0], normal: [0.0, 1.0, 0.0], half: 40.0, height: 140.0 };
        (street, room)
    }

    fn crossing<'a>((door, exit): (Doorway, Doorway), near: &'a CollisionWorld, far: &'a CollisionWorld) -> Crossing<'a> {
        Crossing { door, onward: door.seam(&exit), exit, cell: 1, near, far }
    }

    /// Le mur de la façade, percé de sa porte.
    fn front() -> CollisionWorld {
        let mut world = CollisionWorld::default();
        wall(&mut world, 0.0, -500.0, -45.0);
        wall(&mut world, 0.0, 45.0, 500.0);
        world
    }

    #[test]
    fn one_sees_through_the_opening_and_not_through_the_wall() {
        let (near, far) = (front(), CollisionWorld::default());
        let crossing = crossing(doors(), &near, &far);
        let (outside, inside) = ([300.0, 0.0, 100.0], [-300.0, 10.0, 100.0]);
        assert!(crossing.sees(outside, inside) && crossing.sees(inside, outside), "on se voit ou pas, des deux côtés");
        assert!(!crossing.sees(outside, [-300.0, 400.0, 100.0]), "à côté de la porte");
        assert!(!crossing.sees(outside, [-300.0, 0.0, 500.0]), "au-dessus du linteau");
    }

    /// Les murs de la pièce arrêtent le regard là où ils sont, dans son repère à elle.
    #[test]
    fn what_stands_in_the_room_hides_what_is_behind_it() {
        let near = front();
        let mut far = CollisionWorld::default();
        let doors = doors();
        // Un placard à deux cents unités du seuil.
        let corners = [[8900.0, 700.0, 0.0], [9100.0, 700.0, 0.0], [9100.0, 700.0, 300.0], [8900.0, 700.0, 300.0]];
        let shape = far.add_shape(&corners, &[[0, 1, 2], [0, 2, 3]]).unwrap();
        far.place(shape, [0.0; 3], [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]], 1.0);
        let crossing = crossing(doors, &near, &far);
        assert!(crossing.sees([300.0, 0.0, 100.0], [-150.0, 0.0, 100.0]), "devant le placard");
        assert!(!crossing.sees([300.0, 0.0, 100.0], [-300.0, 0.0, 100.0]), "derrière");
    }

    #[test]
    fn a_pursuer_steps_out_on_the_other_side_clear_of_the_jamb() {
        let (near, far) = (front(), CollisionWorld::default());
        let crossing = crossing(doors(), &near, &far);
        let out = crossing.through([60.0, 55.0, 4.0]).expect("il est à la porte");
        assert!((out[1] - 524.0).abs() < 0.01 && out[2] == 70.0, "devant la porte, sur le sol de la pièce : {out:?}");
        assert!((out[0] - 9000.0).abs() <= 22.01, "pas dans le montant : {out:?}");
        assert!(crossing.through(crossing.doorstep()).is_some(), "là où on l'envoie, il passe");
        for away in [[200.0, 0.0, 0.0], [60.0, 90.0, 0.0], [-20.0, 0.0, 0.0], [60.0, 0.0, 120.0]] {
            assert!(crossing.through(away).is_none(), "{away:?}");
        }
    }
}
