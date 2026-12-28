//! Les morts de la scène : ceux qui tombent, et ceux qui sont déjà au sol.
//!
//! Un habitant qui meurt sous nos yeux part en poupée de chiffon ([`crate::game::ragdoll`]) depuis la
//! pose et l'élan qu'il avait, poussé par le coup reçu ([`Cast::shove`]). Celui qui était déjà mort —
//! un cadavre du décor, une partie qu'on charge — est au sol d'emblée : dans la pose que le plugin lui
//! a donnée ([`crate::formats::esm::laid`]), ou, faute de pose, dans celle où une chute jouée hors de
//! vue l'a laissé.
//!
//! La poupée vit dans le monde, la peau dans le repère du modèle : à chaque image d'une chute,
//! l'habitant est reposé au sol sous son bassin, et la pose se lit de là. C'est ce qui le laisse
//! fouillable là où il est. Une fois endormie, sa pose est gardée telle quelle, et ni la simulation ni la
//! déformation de la peau ne tournent plus.
//!
//! Au-delà de la scène animée (2 048 unités), un mort n'est encore qu'une statue couchée d'un bloc.

use std::collections::HashMap;

use rayon::prelude::*;

use super::{Cast, Rig, arsenal, maim};
use crate::formats::esm::vats;
use crate::formats::esm::laid::Laid;
use crate::formats::nif::NifTransform;
use crate::game::people::Presence;
use crate::game::ragdoll::{Doll, Surroundings};
use crate::game::script::Wounds;
use crate::render::shaders::placement_rotation;

/// Combien de temps un coup attend la mort qu'il a causée : les dégâts, la mort et la scène se suivent
/// à une ou deux images près.
const MEMORY: f32 = 0.25;
/// Mort depuis moins longtemps que cela, un corps tombe sous nos yeux ; au-delà, il est déjà au sol.
const FRESH: f32 = 0.5;
/// Combien de chutes hors de vue se terminent par image, et de combien de pas chacune avance. Une
/// chute entière coûte une quinzaine de millisecondes : c'est trop pour une image, et personne ne
/// l'attend.
const UNSEEN: usize = 2;
const UNSEEN_STEPS: usize = 8;
/// Combien d'images on redessine encore un corps qui vient de s'endormir : la peau de l'image d'avant
/// sert à mesurer son mouvement.
const TAIL: u32 = 3;
/// Une arme lâchée : trois kilos de métal, épais de trois doigts. Les armes du jeu pèsent d'une à
/// vingt livres ; les distinguer ne se verrait pas.
const WEAPON_MASS: f32 = 3.0;
const WEAPON_GIRTH: f32 = 2.0;

/// Un mort et sa poupée.
pub(super) struct Corpse {
    pub(super) doll: Doll,
    /// Sa pose dans le repère du modèle, prop compris : voir `Cast::poses`.
    pub(super) pose: Vec<NifTransform>,
    /// De combien le bassin est au-dessus de la place de l'habitant, et jusqu'où vont ses membres.
    rise: f32,
    pub(super) extent: f32,
    /// La chute se joue hors de vue : on montre encore la statue.
    pub(super) unseen: bool,
    /// Combien d'images on l'a dessiné depuis qu'il dort.
    pub(super) drawn: u32,
    /// Les membres qu'il a perdus.
    pub(super) cut: maim::Cut,
}

/// La scène telle qu'on l'a dessinée : de quoi savoir d'où tombe un corps, et à quelle vitesse.
#[derive(Default)]
pub(super) struct Shot {
    /// La place et la pose de chaque habitant en scène.
    people: Vec<(usize, NifTransform, Vec<NifTransform>)>,
    dt: f32,
}

impl Shot {
    /// Sa pose et sa place, telles qu'on les a dessinées.
    pub(super) fn pose(&self, person: usize) -> Option<&Vec<NifTransform>> {
        self.people.iter().find(|(who, ..)| *who == person).map(|(_, _, pose)| pose)
    }

    pub(super) fn placed(&self, person: usize) -> Option<&NifTransform> {
        self.people.iter().find(|(who, ..)| *who == person).map(|(_, placed, _)| placed)
    }

    /// Les os de cet habitant dans le monde.
    fn world(&self, person: usize) -> Option<Vec<NifTransform>> {
        let (_, placed, pose) = self.people.iter().find(|(who, ..)| *who == person)?;
        Some(pose.iter().map(|bone| NifTransform::combine(placed, bone)).collect())
    }
}

/// Un coup reçu.
#[derive(Debug, Clone, Copy)]
struct Shove {
    point: [f32; 3],
    momentum: [f32; 3],
    age: f32,
}

#[derive(Default)]
pub(super) struct Morgue {
    pub(super) corpses: HashMap<usize, Corpse>,
    /// L'image précédente, et celle d'avant.
    pub(super) last: Shot,
    before: Shot,
    shoves: HashMap<u32, Shove>,
    /// Ceux dont la chute vient de finir : voir [`Cast::take_rested`].
    rested: Vec<usize>,
    /// Une scène a déjà été montée : la première l'est en une fois, pendant qu'on arrive.
    opened: bool,
}

impl Morgue {
    /// La pose d'un mort dont on montre la poupée.
    pub(super) fn pose(&self, person: usize) -> Option<&Vec<NifTransform>> {
        self.shown(person).map(|corpse| &corpse.pose)
    }

    /// Sa sphère, à partir de sa place.
    pub(super) fn sphere(&self, person: usize, at: [f32; 3]) -> Option<([f32; 3], f32)> {
        self.shown(person).map(|corpse| ([at[0], at[1], at[2] + corpse.rise], corpse.extent))
    }

    fn shown(&self, person: usize) -> Option<&Corpse> {
        self.corpses.get(&person).filter(|corpse| !corpse.unseen)
    }

    /// Ce corps ne bouge plus, et sa peau est déjà celle qu'il faut.
    pub(super) fn is_still(&self, person: usize) -> bool {
        self.shown(person).is_some_and(|corpse| corpse.drawn > TAIL)
    }

    /// Range l'image qui vient d'être dessinée.
    pub(super) fn remember(&mut self, people: Vec<(usize, NifTransform, Vec<NifTransform>)>, dt: f32) {
        for (person, ..) in &people {
            if let Some(corpse) = self.corpses.get_mut(person).filter(|c| c.doll.is_asleep()) {
                corpse.drawn += 1;
            }
        }
        if dt > 0.0 {
            self.before = std::mem::replace(&mut self.last, Shot { people, dt });
        }
    }

    /// Oublie ce mort : il s'est relevé, ou on l'a posé ailleurs.
    pub(super) fn forget(&mut self, person: usize) {
        self.corpses.remove(&person);
    }
}

/// La place d'une instance, telle que la compose [`NifTransform`].
pub(in crate::render) fn frame_of(matrix: &[[f32; 4]; 4], scale: f32) -> NifTransform {
    NifTransform {
        translation: [matrix[3][0], matrix[3][1], matrix[3][2]],
        rotation: std::array::from_fn(|r| std::array::from_fn(|c| matrix[c][r] / scale)),
        scale,
    }
}

/// Les os d'un cadavre du plugin dans le monde. `None` si sa pose n'est pas celle de ce squelette.
fn laid_pose(laid: &Laid, rig: &Rig, scale: f32) -> Option<Vec<NifTransform>> {
    let ragdoll = &rig.ragdoll;
    if laid.limbs.len() != ragdoll.limbs.len() {
        return None;
    }
    let of = |(translation, turn): &([f32; 3], [f32; 3])| NifTransform {
        translation: *translation,
        rotation: placement_rotation(*turn),
        scale: 1.0,
    };
    let root = ragdoll.limbs.first()?.bone;
    let placed = NifTransform { translation: laid.position, rotation: placement_rotation(laid.rotation), scale };
    let pelvis = NifTransform::combine(&placed, &of(laid.limbs.first()?));
    // Les os au-dessus du bassin le suivent : rien de visible n'y tient d'ordinaire.
    let above = NifTransform::combine(&pelvis, &rig.rest[root].inverse());
    let mut local: Vec<NifTransform> = rig.skeleton.bones.iter().map(|bone| bone.rest).collect();
    for (limb, entry) in ragdoll.limbs.iter().zip(&laid.limbs).skip(1) {
        local[limb.bone] = of(entry);
    }
    let mut world: Vec<NifTransform> = Vec::with_capacity(local.len());
    for (number, bone) in rig.skeleton.bones.iter().enumerate() {
        world.push(match bone.parent.and_then(|p| world.get(p)) {
            _ if number == root => pelvis,
            Some(parent) => NifTransform::combine(parent, &local[number]),
            None => NifTransform::combine(&above, &local[number]),
        });
    }
    Some(world)
}

/// Lâche une arme dont voici les sommets, dans le repère de la main.
pub(in crate::render) fn drop_weapon<'a>(
    doll: &mut Doll, rig: &Rig, pose: &[NifTransform], points: impl Iterator<Item = &'a [f32; 3]>,
) {
    let Some(bone) = rig.skeleton.find(super::arsenal::WEAPON_BONE) else { return };
    let Some(frame) = pose.get(bone) else { return };
    let (mut low, mut high) = ([f32::MAX; 3], [f32::MIN; 3]);
    for point in points {
        for a in 0..3 {
            (low[a], high[a]) = (low[a].min(point[a]), high[a].max(point[a]));
        }
    }
    if low[0] > high[0] {
        return;
    }
    let long = (0..3).max_by(|&a, &b| (high[a] - low[a]).total_cmp(&(high[b] - low[b]))).unwrap_or(1);
    let mut ends = [std::array::from_fn(|a| (low[a] + high[a]) * 0.5); 2];
    ends[0][long] = low[long] + WEAPON_GIRTH;
    ends[1][long] = (high[long] - WEAPON_GIRTH).max(ends[0][long]);
    doll.drop_bone(bone, frame, ends, WEAPON_GIRTH, WEAPON_MASS);
}

impl Cast {
    /// Pousse un habitant là où un coup le touche : `momentum` est une quantité de mouvement, en masse ×
    /// unités par seconde. Un mort bouge aussitôt ; un vivant n'en garde rien, sauf s'il en meurt.
    ///
    /// Des plombs d'une même décharge, c'est le plus fort qui compte : les additionner enverrait un
    /// homme au plafond.
    pub fn shove(&mut self, reference: u32, point: [f32; 3], momentum: [f32; 3]) {
        let force = |v: [f32; 3]| v.iter().map(|x| x * x).sum::<f32>();
        if self.resident(reference).is_none() || self.morgue.shoves.get(&reference).is_some_and(|s| force(s.momentum) >= force(momentum)) {
            return;
        }
        self.morgue.shoves.insert(reference, Shove { point, momentum, age: 0.0 });
    }

    /// Est-il encore debout à l'écran, quoi qu'en disent les scripts ?
    pub fn stands(&self, reference: u32) -> bool {
        self.resident(reference).is_some_and(|person| matches!(self.crowd.people()[person].presence, Presence::Here))
    }

    /// Ceux que les scripts disent morts l'étaient déjà : ils sont au sol, sans rejouer leur chute. À
    /// appeler quand une partie vient d'être chargée.
    pub fn lay_the_dead(&mut self) {
        self.crowd.lay_the_dead();
        self.morgue = Morgue::default();
        self.dirty = true;
    }

    /// Fait tomber les morts de la scène, avant de la dessiner.
    ///
    /// `maimed` : ceux d'entre eux à qui il manque un membre, voir [`maim`].
    pub fn tumble(
        &mut self, eye: [f32; 3], dt: f32, around: Surroundings, laid: &HashMap<u32, Laid>, maimed: &[(u32, Wounds, &[vats::Part])],
    ) {
        if self.crowd.is_empty() {
            return;
        }
        self.dirty |= self.crowd.restage(eye);
        let stage: Vec<usize> = self.crowd.on_stage().to_vec();
        let people = self.crowd.people();
        self.morgue.corpses.retain(|&person, _| !matches!(people[person].presence, Presence::Here));

        for &person in &stage {
            if self.morgue.corpses.contains_key(&person) {
                continue;
            }
            let Presence::Fallen(since) = self.crowd.people()[person].presence else { continue };
            if let Some(corpse) = self.lay_out(person, since, laid) {
                // La peau, l'arme et la statue changent de main.
                self.dirty = true;
                self.morgue.corpses.insert(person, corpse);
            }
        }

        self.carve(maimed);

        // Les coups : ceux qui touchent un corps le poussent, les autres s'oublient.
        let mut shoves = std::mem::take(&mut self.morgue.shoves);
        shoves.retain(|&reference, shove| {
            shove.age += dt;
            let corpse = self.resident(reference).and_then(|person| self.morgue.corpses.get_mut(&person)).filter(|c| !c.unseen);
            if let Some(corpse) = corpse {
                corpse.doll.push(shove.point, shove.momentum);
                corpse.drawn = 0;
                return false;
            }
            shove.age < MEMORY
        });
        self.morgue.shoves = shoves;

        // Chacun de son côté : deux douzaines de chutes à la fois ne coûtent que celle d'un cœur.
        let opening = !self.morgue.opened && !stage.is_empty();
        self.morgue.opened |= opening;
        let mut unseen = 0;
        let mut moving: Vec<(&usize, &mut Corpse)> = self
            .morgue
            .corpses
            .iter_mut()
            .filter(|(_, corpse)| !corpse.doll.is_asleep())
            .filter(|(_, corpse)| {
                unseen += usize::from(corpse.unseen);
                !corpse.unseen || opening || unseen <= UNSEEN
            })
            .collect();
        let watched: Vec<usize> = moving.iter().filter(|(_, corpse)| !corpse.unseen).map(|&(&person, _)| person).collect();
        moving.par_iter_mut().for_each(|(_, corpse)| match (corpse.unseen, opening) {
            (false, _) => {
                corpse.doll.step(dt, around);
            }
            (true, true) => corpse.doll.settle(around),
            (true, false) => corpse.doll.hurry(UNSEEN_STEPS, around),
        });
        let moved: Vec<usize> = moving.into_iter().map(|(&person, _)| person).collect();
        for person in moved {
            self.lay_down(person);
        }
        let resting = |person: &usize| self.morgue.corpses.get(person).is_some_and(|corpse| corpse.doll.is_asleep());
        let rested: Vec<usize> = watched.into_iter().filter(resting).collect();
        self.morgue.rested.extend(rested);
        // Ceux que le plugin a posés n'ont rien à simuler, mais une pose à relever.
        let fresh: Vec<usize> =
            self.morgue.corpses.iter().filter(|(_, corpse)| corpse.pose.is_empty()).map(|(&person, _)| person).collect();
        for person in fresh {
            self.lay_down(person);
        }
    }

    /// La poupée d'un mort qui entre en scène.
    fn lay_out(&self, person: usize, since: f32, laid: &HashMap<u32, Laid>) -> Option<Corpse> {
        let who = &self.crowd.people()[person];
        let rig = self.rig_of(person);
        let (doll, unseen) = match self.morgue.last.world(person).filter(|_| since < FRESH) {
            Some(pose) => {
                let before = self.morgue.before.world(person);
                let earlier = before.as_deref().map(|pose| (pose, self.morgue.last.dt));
                let mut doll = Doll::new(&rig.ragdoll, &rig.skeleton, &pose, earlier)?;
                self.let_go(person, rig, &pose, &mut doll);
                (doll, false)
            }
            None => {
                let near = |laid: &&Laid| (0..3).all(|a| (laid.position[a] - who.position[a]).abs() < 1.0);
                let posed = laid.get(&who.reference).filter(near).and_then(|laid| laid_pose(laid, rig, who.scale));
                match posed {
                    Some(pose) => (Doll::laid(&rig.ragdoll, &rig.skeleton, &pose)?, false),
                    None => (self.drop_dead(person, rig)?, true),
                }
            }
        };
        Some(Corpse { doll, pose: Vec::new(), rise: 0.0, extent: 0.0, unseen, drawn: 0, cut: Default::default() })
    }

    /// Un mort qu'on n'a pas vu mourir, debout à sa place et près de tomber.
    fn drop_dead(&self, person: usize, rig: &Rig) -> Option<Doll> {
        /// De quoi quitter l'équilibre, en unités par seconde, et vers où : la référence en décide, pour
        /// que le même mort soit toujours tombé du même côté.
        const NUDGE: f32 = 45.0;
        let who = &self.crowd.people()[person];
        let (matrix, _) = self.standing(person);
        let placed = frame_of(&matrix, who.scale.abs().max(1e-3));
        let pose: Vec<NifTransform> = self.standing_pose(person).iter().map(|bone| NifTransform::combine(&placed, bone)).collect();
        let mut doll = Doll::new(&rig.ragdoll, &rig.skeleton, &pose, None)?;
        self.let_go(person, rig, &pose, &mut doll);
        let turn = (who.reference.wrapping_mul(0x9E37_79B9) >> 16) as f32 / 65_536.0 * std::f32::consts::TAU;
        let mass: f32 = rig.ragdoll.limbs.iter().map(|limb| limb.mass).sum();
        let heart = doll.heart();
        doll.push([heart[0], heart[1], heart[2] + 30.0], [turn.sin() * NUDGE * mass, turn.cos() * NUDGE * mass, 0.0]);
        Some(doll)
    }

    /// Lui fait lâcher ce qu'il tenait.
    fn let_go(&self, person: usize, rig: &Rig, pose: &[NifTransform], doll: &mut Doll) {
        if let Some(drawn) = self.drawn.get(&person).filter(|drawn| drawn.shown && arsenal::in_hand(self.animators.get(person))) {
            drop_weapon(doll, rig, pose, drawn.kit.parts.iter().flat_map(|&part| &self.parts[part].positions));
        }
    }

    /// Les morts que leur chute vient de laisser quelque part : leur référence, leur place et leur cap.
    /// Pas ceux qui étaient déjà au sol : ceux-là retomberont au même endroit.
    pub fn take_rested(&mut self) -> Vec<(u32, [f32; 3], f32)> {
        let rested = std::mem::take(&mut self.morgue.rested);
        rested.iter().filter_map(|&person| self.crowd.people().get(person)).map(|who| (who.reference, who.position, who.yaw)).collect()
    }

    /// Relève la pose d'une poupée, et repose l'habitant au sol sous elle.
    fn lay_down(&mut self, person: usize) {
        let Some(corpse) = self.morgue.corpses.get(&person) else { return };
        if corpse.unseen && !corpse.doll.is_asleep() {
            return;
        }
        let at = corpse.doll.foot();
        self.crowd.lay(person, at);
        let who = &self.crowd.people()[person];
        let (matrix, _) = self.standing(person);
        let placed = frame_of(&matrix, who.scale.abs().max(1e-3));
        let mut pose = corpse.doll.pose(&self.rig_of(person).skeleton, &placed);
        pose.push(self.prop_frame(person, &pose));
        corpse.cut.extend(&self.rig_of(person).skeleton, &mut pose);
        let (rise, extent) = (corpse.doll.heart()[2] - at[2], corpse.doll.extent());
        let revealed = corpse.unseen;
        if let Some(corpse) = self.morgue.corpses.get_mut(&person) {
            (corpse.pose, corpse.rise, corpse.extent, corpse.unseen) = (pose, rise, extent, false);
        }
        self.dirty |= revealed;
    }
}
