//! La chute d'un corps : la poupée de chiffon que le jeu confie à Havok, refaite ici.
//!
//! Le squelette dit de quoi elle est faite ([`Ragdoll`]) : pour un homme, dix-huit capsules, leurs
//! masses, et dix-sept articulations avec leurs butées. Ce module les laisse tomber, depuis la pose
//! et la vitesse que le corps avait en mourant, jusqu'à ce que plus rien ne bouge.
//!
//! **La méthode est celle des positions** (Müller et ses coauteurs, *Detailed Rigid Body Simulation
//! with Extended Position Based Dynamics*, 2020) : on déplace les corps, on remet chaque articulation
//! en place, on sort chaque membre du décor, et la vitesse se déduit du chemin réellement parcouru.
//! Rien n'y accumule d'énergie, ce qui est la première qualité demandée à un mort : une chaîne de dix-huit
//! corps résolue par impulsions tremble ou explose au premier membre coincé.
//!
//! **Un membre se souvient du bon côté.** Une coque du jeu est une surface sans épaisseur : une main
//! passée sous le plancher d'une unité ne sait plus de quel côté elle doit ressortir. Chaque bout de
//! capsule garde donc son dernier point sûr, et tout ce qui se dresse entre ce point et lui le retient.
//!
//! **Endormie, elle ne coûte rien** : sa pose est figée, et ni ce module ni le rendu ne la recalculent.

use crate::formats::nif::ragdoll::{Hinge, Ragdoll};
use crate::formats::nif::{NifTransform, Skeleton};
use crate::game::collision::CollisionWorld;
use crate::game::player::UNITS_PER_METRE;
use crate::game::terrain::HeightField;

type V3 = [f32; 3];
type Quat = [f32; 4];

/// La pesanteur, celle des objets libres.
const GRAVITY: f32 = 9.81 * UNITS_PER_METRE;
/// Un sous-pas. Avec une seule passe par sous-pas, c'est lui qui fait la raideur des articulations :
/// huit par image à 60 Hz laissent moins d'une demi-unité de jeu à l'épaule.
const SUBSTEP: f32 = 1.0 / 480.0;
/// Au-delà, le temps du corps ralentit plutôt que l'image.
const MAX_SUBSTEPS: usize = 16;

/// Les plafonds de vitesse des corps : 32 radians par seconde est écrit dans chaque `bhkRigidBody` du
/// squelette ; la vitesse de 1 068 qui l'accompagne vaut pour des unités du jeu, ici comme pour les
/// objets libres.
const MAX_SPEED: f32 = 1_068.0;
const MAX_SPIN: f32 = 32.0;
/// L'amortissement que porte chaque corps du squelette : 0,1 en translation, 0,05 en rotation.
const LINEAR_DAMPING: f32 = 0.1;
const ANGULAR_DAMPING: f32 = 0.05;
/// Ce que chaque articulation retient de la rotation d'un os sur l'autre, par seconde. Le fichier
/// donne un couple de frottement (100 pour l'homme, 20 pour les bêtes) dans une unité de Havok qu'on
/// ne sait pas rapporter à la nôtre : c'est une approximation, réglée à l'œil.
const JOINT_DAMPING: f32 = 6.0;
/// Frottement contre le décor : la moyenne géométrique des 0,3 d'un membre et de 0,8 pour le sol.
const GRIP: f32 = 0.8;

/// Une articulation déjà au-delà de sa butée au moment de la mort — qui meurt assis plie la hanche de
/// 90° quand elle n'en permet que 45 — y revient en ce temps-là, au lieu d'y sauter.
const EASE: f32 = 0.7;
/// Et le retour à la butée ne tourne jamais plus vite que cela, en radians par seconde.
const LIMIT_RATE: f32 = 25.0;

/// Le plus petit moment d'inertie d'un membre vaut au moins cette part du plus grand. Une correction
/// d'angle passe par le tenseur entier, et un os vingt fois plus léger autour de son axe que dans sa
/// longueur la rend de travers : l'articulation suivante la reprend, et le pied de l'Eyebot vibre à
/// trente radians par seconde sans jamais s'arrêter.
const EVEN: f32 = 0.3;

/// En deçà de ces vitesses, le corps ne bouge plus à l'œil ; il s'endort s'il y reste.
const SLEEP_SPEED: f32 = 7.0;
const SLEEP_SPIN: f32 = 0.6;
const SLEEP_DELAY: f32 = 0.35;
/// Passé ce temps, une chute qui s'éternise — un bras qui pend et se balance — est freinée de plus en
/// plus, et finit toujours par s'endormir.
const PATIENCE: f32 = 3.0;
/// Un corps tombé dans un trou sans fond s'arrête quand même.
const LAST_CALL: f32 = 20.0;

/// La marge autour d'un corps dans laquelle on relève les triangles du décor.
const MARGIN: f32 = 48.0;
/// De combien il peut s'éloigner avant qu'on les relève à nouveau.
const RENEW: f32 = 24.0;
/// Un bout de membre à cette distance de son dernier point sûr est passé pour de bon.
const LOST: f32 = 40.0;

/// Le décor contre lequel tombe un corps : les coques, et le relief quand il y en a un.
#[derive(Clone, Copy)]
pub struct Surroundings<'a> {
    pub solid: &'a CollisionWorld,
    pub ground: Option<&'a HeightField>,
    /// Le seuil d'une porte ouverte sur un autre lieu. Le décor s'y arrête : un mort que sa course y
    /// emporte tomberait dans le vide.
    pub sill: Option<[[V3; 3]; 2]>,
}

/// Un bout de capsule, palpé contre le décor.
#[derive(Debug, Clone)]
struct Probe {
    /// Dans le repère du corps, depuis son centre de masse.
    local: V3,
    radius: f32,
    /// Son dernier point sûr, dans le monde.
    anchor: V3,
}

#[derive(Debug, Clone)]
struct Body {
    /// L'os qu'il mène.
    bone: usize,
    /// Le centre de masse, dans le repère de l'os et à l'échelle du monde.
    center: V3,
    position: V3,
    turn: Quat,
    velocity: V3,
    spin: V3,
    inverse_mass: f32,
    inverse_inertia: V3,
    friction: f32,
    probes: Vec<Probe>,
    /// Sa première capsule, pour les membres entre eux.
    core: ([V3; 2], f32),
    /// Rayon de la sphère qui le contient, autour de son centre de masse.
    reach: f32,
    before: (V3, Quat),
}

/// Ce que tient une articulation, et de combien elle dépassait sa butée en mourant.
#[derive(Debug, Clone)]
struct Link {
    child: usize,
    parent: usize,
    /// Le point commun, depuis le centre de masse de chacun.
    pivot: [V3; 2],
    hinge: Hinge,
    excess: [f32; 3],
}

/// Un corps qui tombe, ou qui est tombé.
#[derive(Debug, Clone)]
pub struct Doll {
    bodies: Vec<Body>,
    links: Vec<Link>,
    /// Les paires de membres qui peuvent se heurter, et la distance qu'elles gardent.
    pairs: Vec<(usize, usize, f32)>,
    /// Les poses locales des os que la poupée ne mène pas, figées à la mort.
    locals: Vec<NifTransform>,
    /// L'os que mène chaque corps, par rang d'os.
    driver: Vec<Option<usize>>,
    scale: f32,
    age: f32,
    still: f32,
    asleep: bool,
    /// Le temps depuis le dernier relevé de la pose, et ce relevé. Voir [`Doll::marks_time`].
    watch: f32,
    seen: Vec<(V3, Quat)>,
    /// Les triangles proches, et d'où on les a relevés.
    walls: Vec<[V3; 3]>,
    /// Une boule par morceau du corps : voir [`Doll::gather`].
    gathered: Vec<(V3, f32)>,
    /// Le morceau auquel tient chaque corps : 0 pour le tronc, puis un par membre arraché. Vide tant
    /// que le corps est entier.
    piece: Vec<usize>,
}

impl Doll {
    /// Lâche un corps. `pose` et `earlier` sont les repères de ses os dans le **monde**, à l'image de
    /// sa mort et à celle d'avant, `dt` secondes plus tôt : leur écart donne la vitesse de chaque
    /// membre. `None` si le squelette n'a pas de poupée.
    pub fn new(
        ragdoll: &Ragdoll, skeleton: &Skeleton, pose: &[NifTransform], earlier: Option<(&[NifTransform], f32)>,
    ) -> Option<Doll> {
        let first = ragdoll.limbs.first()?;
        let scale = pose.get(first.bone)?.scale.abs().max(1e-3);
        let mut driver = vec![None; skeleton.bones.len()];
        let mut bodies = Vec::with_capacity(ragdoll.limbs.len());
        for (number, limb) in ragdoll.limbs.iter().enumerate() {
            let frame = pose.get(limb.bone)?;
            *driver.get_mut(limb.bone)? = Some(number);
            let sized = |v: V3| scaled(sub(v, limb.center), scale);
            let mut probes = Vec::new();
            for capsule in &limb.capsules {
                let [a, b] = capsule.ends.map(sized);
                let radius = capsule.radius * scale;
                let long = length(sub(b, a));
                let mut feel = |local: V3| probes.push(Probe { local, radius, anchor: frame.apply_point(add(limb.center, scaled(local, 1.0 / scale))) });
                feel(a);
                // Une bille se palpe une fois, un fémur trois : son milieu passerait à travers un angle.
                if long > 0.5 * radius {
                    feel(b);
                }
                if long > 3.0 * radius {
                    feel(scaled(add(a, b), 0.5));
                }
            }
            let core = limb.capsules.first().map_or(([[0.0; 3]; 2], 0.0), |c| (c.ends.map(sized), c.radius * scale));
            let reach = probes.iter().map(|p| length(p.local) + p.radius).fold(1.0, f32::max);
            let position = frame.apply_point(limb.center);
            let turn = unit4(frame.to_quaternion());
            let (velocity, spin) = earlier
                .and_then(|(bones, dt)| bones.get(limb.bone).map(|b| (b, dt)))
                .filter(|&(_, dt)| dt > 1e-4)
                .map_or(([0.0; 3], [0.0; 3]), |(b, dt)| {
                    let speed = scaled(sub(position, b.apply_point(limb.center)), 1.0 / dt);
                    let spin = scaled(rotation_vector(product(turn, conjugate(unit4(b.to_quaternion())))), 1.0 / dt);
                    (capped(speed, MAX_SPEED * 0.5), capped(spin, MAX_SPIN * 0.5))
                });
            let mass = limb.mass.max(0.5);
            let broad = limb.inertia.iter().copied().fold(0.0, f32::max) * scale * scale;
            bodies.push(Body {
                bone: limb.bone,
                center: scaled(limb.center, scale),
                position,
                turn,
                velocity,
                spin,
                inverse_mass: 1.0 / mass,
                inverse_inertia: limb.inertia.map(|i| 1.0 / (i * scale * scale).max(broad * EVEN).max(mass * 2.0)),
                friction: (limb.friction.clamp(0.05, 1.0) * GRIP).sqrt(),
                probes,
                core,
                reach,
                before: (position, turn),
            });
        }
        let links: Vec<Link> = ragdoll
            .joints
            .iter()
            .filter(|j| j.child < bodies.len() && j.parent < bodies.len())
            .map(|joint| {
                let center = |limb: usize| ragdoll.limbs[limb].center;
                let bone = |limb: usize| &pose[ragdoll.limbs[limb].bone];
                let hers = scaled(sub(joint.pivot[0], center(joint.child)), scale);
                let his = match joint.pivot[1][0].is_nan() {
                    // L'attache ne se lit pas : c'est l'origine de l'os enfant, là où elle est.
                    true => bone(joint.parent).inverse().apply_point(bone(joint.child).translation),
                    false => joint.pivot[1],
                };
                let mut link = Link {
                    child: joint.child,
                    parent: joint.parent,
                    pivot: [hers, scaled(sub(his, center(joint.parent)), scale)],
                    hinge: joint.hinge,
                    excess: [0.0; 3],
                };
                link.excess = link.overshoot(&bodies[joint.child], &bodies[joint.parent]);
                link
            })
            .collect();
        let pairs = strangers(&bodies, &links);
        let world: Vec<NifTransform> = pose.iter().take(skeleton.bones.len()).copied().collect();
        let locals = skeleton
            .bones
            .iter()
            .zip(&world)
            .map(|(bone, frame)| match bone.parent.and_then(|p| world.get(p)) {
                Some(parent) => NifTransform::combine(&parent.inverse(), frame),
                None => *frame,
            })
            .collect();
        Some(Doll { bodies, links, pairs, locals, driver, scale, age: 0.0, still: 0.0, asleep: false, watch: 0.0, seen: Vec::new(), walls: Vec::new(), gathered: Vec::new(), piece: Vec::new() })
    }

    /// Un corps que le plugin a posé tombé : figé dans sa pose, sans rien simuler.
    pub fn laid(ragdoll: &Ragdoll, skeleton: &Skeleton, pose: &[NifTransform]) -> Option<Doll> {
        let mut doll = Doll::new(ragdoll, skeleton, pose, None)?;
        doll.asleep = true;
        Some(doll)
    }

    /// Détache un os et lui donne un corps à lui : l'arme que la main lâche. `ends` est l'axe de
    /// l'objet dans le repère de l'os. `iDeathDropWeaponChance` vaut 100 dans `FalloutNV.esm` : un
    /// mort lâche toujours son arme.
    pub fn drop_bone(&mut self, bone: usize, frame: &NifTransform, ends: [V3; 2], radius: f32, mass: f32) {
        if self.driver.get(bone).is_none_or(Option::is_some) {
            return;
        }
        // Elle garde l'élan de la main qui la tenait.
        let hand = self
            .bodies
            .iter()
            .min_by(|a, b| length(sub(a.position, frame.translation)).total_cmp(&length(sub(b.position, frame.translation))));
        let (velocity, spin) = hand.map_or(([0.0; 3], [0.0; 3]), |hand| (hand.velocity, hand.spin));
        let scale = self.scale;
        let center = scaled(add(ends[0], ends[1]), 0.5);
        let local = ends.map(|e| scaled(sub(e, center), scale));
        let (radius, long) = (radius * scale, length(sub(local[1], local[0])));
        let probe = |local: V3| Probe { local, radius, anchor: frame.apply_point(add(center, scaled(local, 1.0 / scale))) };
        // Une tige : elle culbute autour de son milieu, et tourne à peine moins mal sur elle-même.
        let across = mass * (long * long / 12.0 + radius * radius);
        let axis = scaled(sub(local[1], local[0]), 1.0 / long.max(1e-3));
        let inertia: V3 = std::array::from_fn(|a| across * (1.0 - 0.8 * axis[a] * axis[a]));
        let position = frame.apply_point(center);
        let turn = unit4(frame.to_quaternion());
        self.driver[bone] = Some(self.bodies.len());
        self.bodies.push(Body {
            bone,
            center: scaled(center, scale),
            position,
            turn,
            velocity,
            spin,
            inverse_mass: 1.0 / mass,
            inverse_inertia: inertia.map(|i| 1.0 / i),
            friction: (0.5f32 * GRIP).sqrt(),
            probes: vec![probe(local[0]), probe(local[1]), probe([0.0; 3])],
            core: (local, radius),
            reach: long * 0.5 + radius,
            before: (position, turn),
        });
    }

    /// Détache tout ce qui pend sous l'os `root`, et le lance à la vitesse `flung`. Renvoie l'os qui
    /// mène le membre, ou `None` quand rien n'y pend : le squelette n'a pas prévu qu'il tombe seul.
    ///
    /// `whole` à faux : le membre n'est plus que des lambeaux, et ses corps s'en vont avec lui.
    pub fn sever(&mut self, skeleton: &Skeleton, root: usize, flung: Option<V3>, whole: bool) -> Option<usize> {
        // Ce qui pend sous la coupe. Un parent précède toujours ses enfants : une passe suffit.
        let mut below = vec![false; skeleton.bones.len()];
        for (number, bone) in skeleton.bones.iter().enumerate() {
            below[number] = number == root || bone.parent.is_some_and(|p| below[p]);
        }
        if self.piece.is_empty() {
            self.piece = vec![0; self.bodies.len()];
        }
        self.piece.resize(self.bodies.len(), 0);
        // L'arme lâchée pend encore sous la main pour le squelette, mais ne tient plus à elle.
        let mut held: Vec<bool> = self.piece.iter().map(|&piece| piece != 0).collect();
        for link in &self.links {
            held[link.child] = true;
            held[link.parent] = true;
        }
        let gone: Vec<bool> = self.bodies.iter().zip(&held).map(|(body, &held)| held && below[body.bone]).collect();
        let limb: Vec<usize> = (0..self.bodies.len()).filter(|&b| gone[b]).collect();
        let lead = limb.iter().copied().min_by_key(|&b| self.bodies[b].bone)?;
        // Tout le corps ne s'arrache pas de lui-même.
        if gone[0] {
            return None;
        }
        self.links.retain(|l| gone[l.child] == gone[l.parent]);
        let from = self.piece[lead];
        let number = self.piece.iter().max().map_or(1, |most| most + 1);
        for &b in &limb {
            if self.piece[b] == from {
                self.piece[b] = number;
            }
        }
        let bone = self.bodies[lead].bone;
        if !whole {
            // Ses corps restent dans la liste, dont les rangs servent partout, mais ne pèsent ni ne
            // touchent plus rien : posés sur le bassin, ils n'étirent pas non plus sa sphère.
            let heart = self.heart();
            self.links.retain(|l| !gone[l.child]);
            for &b in &limb {
                let body = &mut self.bodies[b];
                (body.position, body.before.0) = (heart, heart);
                (body.velocity, body.spin) = ([0.0; 3], [0.0; 3]);
                body.probes.clear();
                body.reach = 0.0;
                body.inverse_mass = 0.0;
            }
        }
        self.pairs = strangers(&self.bodies, &self.links);
        let real = |b: usize| self.bodies[b].inverse_mass > 0.0;
        self.pairs.retain(|&(a, b, _)| real(a) && real(b));
        self.gathered.clear();
        if let Some(flung) = flung.filter(|_| whole) {
            for &b in limb.iter().filter(|&&b| self.piece[b] == number) {
                self.bodies[b].velocity = capped(add(self.bodies[b].velocity, flung), MAX_SPEED);
            }
            // Il part en tournoyant, d'autant plus qu'il part vite.
            let axis = unit(cross(flung, [0.3, 0.2, 1.0]));
            let body = &mut self.bodies[lead];
            body.spin = capped(add(body.spin, scaled(axis, length(flung) * 0.06)), MAX_SPIN);
        }
        self.wake();
        Some(bone)
    }

    /// À quelle distance ce rayon touche un membre, et l'os que mène ce membre.
    pub fn ray(&self, origin: V3, way: V3, range: f32) -> Option<(f32, usize)> {
        let far = add(origin, scaled(way, range));
        self.bodies
            .iter()
            .filter(|b| b.inverse_mass > 0.0 && !b.probes.is_empty())
            .filter_map(|body| {
                let (on_ray, on_body) = closest_between(&[origin, far], &body.segment());
                // Les vêtements dépassent un peu de la capsule.
                let radius = body.core.1 * 1.15 + 1.0;
                let off = length(sub(on_ray, on_body));
                let along = dot(sub(on_ray, origin), way) - (radius * radius - off * off).max(0.0).sqrt();
                (off <= radius).then_some((along.max(0.0), body.bone))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
    }

    /// Pousse le corps : une quantité de mouvement (masse × unités par seconde) appliquée en `point`.
    ///
    /// Le membre le plus proche en prend le quart, le reste emporte le corps entier : c'est ce qui
    /// distingue un homme projeté par une décharge d'un homme dont seul le bras part en arrière.
    pub fn push(&mut self, point: V3, momentum: V3) {
        const LOCAL: f32 = 0.25;
        if !momentum.iter().chain(&point).all(|v| v.is_finite()) || self.bodies.is_empty() {
            return;
        }
        let real: Vec<usize> = (0..self.bodies.len()).filter(|&b| self.bodies[b].inverse_mass > 0.0).collect();
        let nearest = real
            .iter()
            .map(|&i| (i, closest_on(&self.bodies[i].segment(), point)))
            .min_by(|a, b| length(sub(a.1, point)).total_cmp(&length(sub(b.1, point))));
        if let Some((struck, at)) = nearest {
            // Seul le morceau touché part : la jambe arrachée ne suit pas le tronc qu'on pousse.
            let piece = |b: usize| self.piece.get(b).copied().unwrap_or(0);
            let whole: Vec<usize> = real.into_iter().filter(|&b| piece(b) == piece(struck)).collect();
            let total: f32 = whole.iter().map(|&b| 1.0 / self.bodies[b].inverse_mass).sum();
            let shared = scaled(momentum, (1.0 - LOCAL) / total);
            for b in whole {
                self.bodies[b].velocity = capped(add(self.bodies[b].velocity, shared), MAX_SPEED);
            }
            let body = &mut self.bodies[struck];
            let blow = scaled(momentum, LOCAL);
            body.velocity = capped(add(body.velocity, scaled(blow, body.inverse_mass)), MAX_SPEED);
            let twist = body.answer(cross(sub(at, body.position), blow));
            body.spin = capped(add(body.spin, twist), MAX_SPIN);
        }
        self.wake();
    }

    fn wake(&mut self) {
        self.asleep = false;
        self.still = 0.0;
        self.watch = 0.0;
        self.seen.clear();
        self.age = self.age.min(PATIENCE * 0.5);
    }

    pub fn is_asleep(&self) -> bool {
        self.asleep
    }

    /// Où est le corps : son bassin.
    pub fn heart(&self) -> V3 {
        self.bodies.first().map_or([0.0; 3], |b| b.position)
    }

    /// Le sol sous son bassin : là où est le corps, pour qui veut le fouiller.
    pub fn foot(&self) -> V3 {
        let [x, y, z] = self.heart();
        let low = self.bodies.first().map_or(0.0, |b| {
            b.probes.iter().map(|p| spun(b.turn, p.local)[2] - p.radius).fold(0.0, f32::min)
        });
        [x, y, z + low]
    }

    /// Jusqu'où vont ses membres, depuis son bassin.
    pub fn extent(&self) -> f32 {
        /// Les mains, les pieds et les cheveux dépassent de leur capsule.
        const FLESH: f32 = 15.0;
        let heart = self.heart();
        self.bodies.iter().filter(|b| b.inverse_mass > 0.0).map(|b| length(sub(b.position, heart)) + b.reach).fold(0.0, f32::max) + FLESH
    }

    /// Le point le plus bas de ses membres.
    #[cfg(test)]
    pub fn floor(&self) -> f32 {
        self.bodies
            .iter()
            .flat_map(|b| b.probes.iter().map(|p| add(b.position, spun(b.turn, p.local))[2] - p.radius))
            .fold(f32::INFINITY, f32::min)
    }

    /// Fait tomber le corps d'une image, et dit s'il bouge encore.
    pub fn step(&mut self, dt: f32, around: Surroundings) -> bool {
        if self.asleep || dt <= 0.0 {
            return !self.asleep;
        }
        self.gather(around.solid, dt);
        let near = self.near_each(dt, around.sill);
        self.keep_in_sight(&near);
        let steps = ((dt / SUBSTEP).ceil() as usize).clamp(1, MAX_SUBSTEPS);
        let h = (dt / steps as f32).min(SUBSTEP);
        for _ in 0..steps {
            self.substep(h, &near, around.ground);
        }
        self.age += h * steps as f32;
        self.doze(h * steps as f32);
        !self.asleep
    }

    /// Le laisse tomber d'un coup jusqu'au repos, sans que personne le voie : il était déjà mort.
    pub fn settle(&mut self, around: Surroundings) {
        while !self.asleep {
            self.hurry(60, around);
        }
    }

    /// Avance une chute que personne ne voit de `frames` images d'un coup.
    pub fn hurry(&mut self, frames: usize, around: Surroundings) {
        const FRAME: f32 = 1.0 / 60.0;
        for _ in 0..frames {
            if !self.step(FRAME, around) {
                return;
            }
        }
        self.asleep |= self.age > PATIENCE * 2.0;
    }

    /// La pose du squelette dans le repère du modèle, dont `placed` est la place dans le monde.
    ///
    /// Un os ne prend à son corps que son orientation : sa longueur reste celle du squelette. Les
    /// articulations ont un peu de jeu pendant un choc, et la peau s'étirerait d'autant.
    pub fn pose(&self, skeleton: &Skeleton, placed: &NifTransform) -> Vec<NifTransform> {
        let home = placed.inverse();
        let mut world: Vec<NifTransform> = Vec::with_capacity(skeleton.bones.len());
        let mut led = vec![false; skeleton.bones.len()];
        for (number, bone) in skeleton.bones.iter().enumerate() {
            let above = bone.parent.and_then(|p| world.get(p)).copied();
            let mut frame = match &above {
                Some(parent) => NifTransform::combine(parent, &self.locals[number]),
                None => self.locals[number],
            };
            let carried = bone.parent.is_some_and(|p| led[p]);
            if let Some(body) = self.driver[number].map(|b| &self.bodies[b]) {
                let free = !carried || self.links.iter().all(|l| self.bodies[l.child].bone != number);
                let translation = match free {
                    true => sub(body.position, spun(body.turn, body.center)),
                    false => frame.translation,
                };
                frame = NifTransform::from_quaternion(body.turn, translation, frame.scale);
            }
            led[number] = carried || self.driver[number].is_some();
            world.push(frame);
        }
        world.iter().map(|frame| NifTransform::combine(&home, frame)).collect()
    }

    // --- La simulation ---------------------------------------------------------------------------

    /// Relève les triangles autour du corps, quand il s'est éloigné d'où on l'avait fait.
    fn gather(&mut self, solid: &CollisionWorld, dt: f32) {
        let pieces = self.piece.iter().max().map_or(1, |most| most + 1);
        let piece = |b: usize| self.piece.get(b).copied().unwrap_or(0);
        let ball = |number: usize| {
            let mut parts = (0..self.bodies.len()).filter(|&b| piece(b) == number).map(|b| &self.bodies[b]).peekable();
            let middle = parts.peek().map_or([0.0; 3], |b| b.position);
            parts.fold((middle, 0.0f32), |(at, far), b| (at, far.max(length(sub(b.position, at)) + b.reach + length(b.velocity) * dt)))
        };
        let balls: Vec<(V3, f32)> = (0..pieces).map(ball).collect();
        let held = |(now, then): (&(V3, f32), &(V3, f32))| length(sub(now.0, then.0)) + now.1 <= then.1 - (MARGIN - RENEW);
        if self.gathered.len() == balls.len() && balls.iter().zip(&self.gathered).all(held) {
            return;
        }
        self.walls.clear();
        self.gathered = balls.into_iter().map(|(at, far)| (at, far + MARGIN)).collect();
        for &(at, far) in &self.gathered {
            solid.triangles_near(at, far, &mut self.walls);
        }
    }

    /// Un membre qu'un mur sépare de celui qui le porte est passé au travers : son dernier point sûr
    /// revient de ce côté-ci. Qui meurt adossé à une cloison a déjà la nuque ou un coude dedans : sans
    /// cela, il y tomberait à la renverse.
    fn keep_in_sight(&mut self, near: &[Vec<Facet>]) {
        for number in 0..self.links.len() {
            let (child, parent) = (self.links[number].child, self.links[number].parent);
            let from = self.bodies[parent].position;
            let body = &self.bodies[child];
            let caught: Vec<(usize, V3)> = body
                .probes
                .iter()
                .enumerate()
                .filter_map(|(rank, probe)| {
                    let to = add(body.position, spun(body.turn, probe.local));
                    let first = near[child].iter().filter_map(|f| f.crossed(from, to)).min_by(f32::total_cmp)?;
                    Some((rank, add(from, scaled(sub(to, from), first * 0.9))))
                })
                .collect();
            for (rank, anchor) in caught {
                self.bodies[child].probes[rank].anchor = anchor;
            }
        }
    }

    /// Les triangles que chaque membre peut toucher pendant cette image.
    fn near_each(&self, dt: f32, sill: Option<[[V3; 3]; 2]>) -> Vec<Vec<Facet>> {
        let facets: Vec<(Facet, V3, V3)> = self
            .walls
            .iter()
            .chain(sill.iter().flatten())
            .filter_map(|t| {
                let normal = cross(sub(t[1], t[0]), sub(t[2], t[0]));
                let area = length(normal);
                (area > 1e-6).then(|| {
                    let low = std::array::from_fn(|a| t[0][a].min(t[1][a]).min(t[2][a]));
                    let high = std::array::from_fn(|a| t[0][a].max(t[1][a]).max(t[2][a]));
                    (Facet { corners: *t, normal: scaled(normal, 1.0 / area) }, low, high)
                })
            })
            .collect();
        self.bodies
            .iter()
            .map(|body| {
                let strayed = body.probes.iter().map(|p| length(sub(p.anchor, body.position))).fold(0.0, f32::max);
                let reach = body.reach.max(strayed) + 2.0 + (length(body.velocity) + GRAVITY * dt) * dt * 1.5;
                let p = body.position;
                facets
                    .iter()
                    .filter(|(_, low, high)| (0..3).all(|a| p[a] + reach >= low[a] && p[a] - reach <= high[a]))
                    .map(|(facet, ..)| facet.clone())
                    .collect()
            })
            .collect()
    }

    fn substep(&mut self, h: f32, near: &[Vec<Facet>], ground: Option<&HeightField>) {
        for body in self.bodies.iter_mut().filter(|b| b.inverse_mass > 0.0) {
            body.before = (body.position, body.turn);
            body.velocity[2] -= GRAVITY * h;
            body.position = add(body.position, scaled(body.velocity, h));
            body.turn = turned(body.turn, scaled(body.spin, h));
        }

        let ease = (1.0 - self.age / EASE).max(0.0);
        for link in &self.links {
            let (child, parent) = two(&mut self.bodies, link.child, link.parent);
            link.hold_point(child, parent);
            link.hold_angles(child, parent, ease, LIMIT_RATE * h);
        }
        for &(a, b, apart) in &self.pairs {
            let (a, b) = two(&mut self.bodies, a, b);
            part_limbs(a, b, apart);
        }
        for (body, near) in self.bodies.iter_mut().zip(near) {
            body.leave_walls(near, ground);
        }

        let calm = 1.0 + 30.0 * (self.age - PATIENCE).max(0.0);
        let (slow, still) = ((1.0 - LINEAR_DAMPING * calm * h).max(0.0), (1.0 - ANGULAR_DAMPING * calm * h).max(0.0));
        for body in &mut self.bodies {
            let (position, turn) = body.before;
            body.velocity = capped(scaled(sub(body.position, position), slow / h), MAX_SPEED);
            body.spin = capped(scaled(rotation_vector(product(body.turn, conjugate(turn))), still / h), MAX_SPIN);
        }
        for link in &self.links {
            let (child, parent) = two(&mut self.bodies, link.child, link.parent);
            let gap = sub(parent.spin, child.spin);
            let far = length(gap);
            if far < 1e-4 {
                continue;
            }
            let axis = scaled(gap, 1.0 / far);
            let (one, other) = (child.ease_about(axis), parent.ease_about(axis));
            let blow = scaled(axis, far * (JOINT_DAMPING * calm.min(5.0) * h).min(1.0) / (one + other));
            child.spin = add(child.spin, child.answer(blow));
            parent.spin = sub(parent.spin, parent.answer(blow));
        }
    }

    /// Le corps vibre-t-il sur place ? La langue du gecko, trois os aux articulations bloquées, garde
    /// une vitesse d'un sous-pas à l'autre sans aller nulle part : seule sa pose le dit.
    fn marks_time(&mut self, dt: f32) -> bool {
        const EVERY: f32 = 0.5;
        const MOVED: f32 = 1.5;
        const TURNED: f32 = 0.12;
        self.watch += dt;
        if self.watch < EVERY {
            return false;
        }
        self.watch = 0.0;
        let now: Vec<(V3, Quat)> = self.bodies.iter().map(|b| (b.position, b.turn)).collect();
        let same = self.seen.len() == now.len()
            && self.seen.iter().zip(&now).all(|(a, b)| {
                length(sub(a.0, b.0)) < MOVED && length(rotation_vector(product(b.1, conjugate(a.1)))) < TURNED
            });
        self.seen = now;
        same
    }

    /// Endort le corps quand plus rien n'y bouge.
    fn doze(&mut self, dt: f32) {
        // Une chute longue s'endort plus volontiers : ce qui tremble encore est un membre coincé.
        let lenient = 1.0 + 1.5 * (self.age - PATIENCE).max(0.0);
        let quiet = self
            .bodies
            .iter()
            .all(|b| length(b.velocity) < SLEEP_SPEED * lenient && length(b.spin) < SLEEP_SPIN * lenient);
        self.still = if quiet { self.still + dt } else { 0.0 };
        if self.still >= SLEEP_DELAY || self.marks_time(dt) || self.age >= LAST_CALL {
            self.asleep = true;
            self.walls = Vec::new();
            self.seen = Vec::new();
            self.gathered.clear();
            for body in &mut self.bodies {
                (body.velocity, body.spin) = ([0.0; 3], [0.0; 3]);
            }
        }
    }
}

/// Un triangle du décor et sa normale.
#[derive(Debug, Clone)]
struct Facet {
    corners: [V3; 3],
    normal: V3,
}

impl Facet {
    /// Le segment traverse-t-il le triangle ?
    fn between(&self, from: V3, to: V3) -> bool {
        self.crossed(from, to).is_some()
    }

    /// À quelle part de son chemin le segment traverse le triangle.
    fn crossed(&self, from: V3, to: V3) -> Option<f32> {
        let (above, below) = (dot(sub(from, self.corners[0]), self.normal), dot(sub(to, self.corners[0]), self.normal));
        if above * below >= 0.0 {
            return None;
        }
        let share = above / (above - below);
        let at = add(from, scaled(sub(to, from), share));
        let inside = (0..3).all(|k| {
            let (a, b) = (self.corners[k], self.corners[(k + 1) % 3]);
            dot(cross(sub(b, a), sub(at, a)), self.normal) >= -1e-3
        });
        inside.then_some(share)
    }
}

impl Body {
    fn segment(&self) -> [V3; 2] {
        self.core.0.map(|end| add(self.position, spun(self.turn, end)))
    }

    /// La rotation que produit un moment donné : l'inverse du tenseur d'inertie, dans le monde.
    fn answer(&self, moment: V3) -> V3 {
        let own = spun(conjugate(self.turn), moment);
        spun(self.turn, std::array::from_fn(|a| own[a] * self.inverse_inertia[a]))
    }

    /// La facilité à tourner autour d'un axe du monde.
    fn ease_about(&self, axis: V3) -> f32 {
        let own = spun(conjugate(self.turn), axis);
        (0..3).map(|a| own[a] * own[a] * self.inverse_inertia[a]).sum()
    }

    /// La facilité à céder dans une direction, poussé à ce levier.
    fn ease_at(&self, lever: V3, direction: V3) -> f32 {
        self.inverse_mass + self.ease_about(cross(lever, direction))
    }

    /// Déplace le corps d'une impulsion de position appliquée à ce levier.
    fn shift(&mut self, lever: V3, impulse: V3) {
        self.position = add(self.position, scaled(impulse, self.inverse_mass));
        self.turn = turned(self.turn, self.answer(cross(lever, impulse)));
    }

    /// Sort chaque bout du décor, avec le frottement du sol, puis retient s'il est du bon côté.
    fn leave_walls(&mut self, near: &[Facet], ground: Option<&HeightField>) {
        for number in 0..self.probes.len() {
            let Probe { local, radius, anchor } = self.probes[number].clone();
            for facet in near {
                let at = add(self.position, spun(self.turn, local));
                let side = dot(sub(anchor, facet.corners[0]), facet.normal);
                let outward = if side >= 0.0 { facet.normal } else { scaled(facet.normal, -1.0) };
                let height = dot(sub(at, facet.corners[0]), outward);
                if height >= radius {
                    continue;
                }
                let (normal, depth) = if height < 0.0 && facet.between(anchor, at) {
                    (outward, radius - height)
                } else {
                    let away = sub(at, closest_on_triangle(at, &facet.corners));
                    let far = length(away);
                    if far >= radius {
                        continue;
                    }
                    match far > 1e-3 {
                        true => (scaled(away, 1.0 / far), radius - far),
                        false => (outward, radius),
                    }
                };
                self.lean(local, radius, normal, depth);
            }
            if let Some(field) = ground {
                let at = add(self.position, spun(self.turn, local));
                if let Some(height) = field.height_at(at[0], at[1])
                    && at[2] - radius < height
                {
                    let normal = slope(field, at, height);
                    self.lean(local, radius, normal, (height - at[2]) * normal[2] + radius);
                }
            }
            let at = add(self.position, spun(self.turn, local));
            let far = length(sub(at, anchor));
            if far > LOST || !near.iter().any(|facet| facet.between(anchor, at)) {
                self.probes[number].anchor = at;
            }
        }
    }

    /// Un appui : ressortir de `depth` le long de `normal`, et ne glisser que si l'appui ne tient pas.
    fn lean(&mut self, local: V3, radius: f32, normal: V3, depth: f32) {
        if depth <= 0.0 {
            return;
        }
        let lever = sub(spun(self.turn, local), scaled(normal, radius));
        let weight = depth / self.ease_at(lever, normal);
        self.shift(lever, scaled(normal, weight));
        // Le chemin du point d'appui depuis le début du sous-pas, dans le plan du contact.
        let own = spun(conjugate(self.turn), sub(spun(self.turn, local), scaled(normal, radius)));
        let lever = spun(self.turn, own);
        let slid = sub(add(self.position, lever), add(self.before.0, spun(self.before.1, own)));
        let slid = sub(slid, scaled(normal, dot(slid, normal)));
        let far = length(slid);
        if far > 1e-5 {
            let way = scaled(slid, -1.0 / far);
            let hold = (far / self.ease_at(lever, way)).min(weight * self.friction);
            self.shift(lever, scaled(way, hold));
        }
    }
}

impl Link {
    fn hold_point(&self, child: &mut Body, parent: &mut Body) {
        let (hers, his) = (spun(child.turn, self.pivot[0]), spun(parent.turn, self.pivot[1]));
        let gap = sub(add(parent.position, his), add(child.position, hers));
        let far = length(gap);
        if far < 1e-5 {
            return;
        }
        let way = scaled(gap, 1.0 / far);
        let pull = scaled(way, far / (child.ease_at(hers, way) + parent.ease_at(his, way)));
        child.shift(hers, pull);
        parent.shift(his, scaled(pull, -1.0));
    }

    /// De combien chaque butée est dépassée, pour qu'un corps qui meurt assis n'éclate pas.
    fn overshoot(&self, child: &Body, parent: &Body) -> [f32; 3] {
        let beyond = |value: f32, [low, high]: [f32; 2]| (low - value).max(value - high).max(0.0);
        match self.hinge {
            Hinge::Limited { range, .. } => [beyond(self.bend(child, parent), range), 0.0, 0.0],
            Hinge::Ball { cone, flat, twist, .. } => {
                let [lean, level, roll] = self.swing(child, parent);
                [(lean - cone).max(0.0), beyond(level, flat), beyond(roll, twist)]
            }
            Hinge::Free => [0.0; 3],
        }
    }

    /// L'angle d'une charnière.
    fn bend(&self, child: &Body, parent: &Body) -> f32 {
        let Hinge::Limited { axis, to, from, .. } = self.hinge else { return 0.0 };
        let (axis, to, from) = (spun(parent.turn, axis[1]), spun(child.turn, to), spun(parent.turn, from));
        dot(cross(from, to), axis).atan2(dot(from, to))
    }

    /// Les trois angles d'une rotule : l'écart au cône, la hauteur au-dessus du plan, la torsion.
    fn swing(&self, child: &Body, parent: &Body) -> [f32; 3] {
        let Hinge::Ball { twist_axis, plane, .. } = self.hinge else { return [0.0; 3] };
        let (own, his) = (spun(child.turn, twist_axis[0]), spun(parent.turn, twist_axis[1]));
        let level = dot(own, spun(parent.turn, plane[1])).clamp(-1.0, 1.0).asin();
        let across = cross(own, his);
        let lean = length(across).atan2(dot(own, his));
        // Redressée sur l'axe du parent, la référence de l'enfant ne garde que sa torsion.
        let mark = spun(child.turn, plane[0]);
        let mark = match length(across) > 1e-4 {
            true => spun(from_vector(scaled(across, lean / length(across))), mark),
            false => mark,
        };
        let zero = spun(parent.turn, plane[1]);
        [lean, level, dot(cross(zero, mark), his).atan2(dot(zero, mark))]
    }

    /// Ramène l'articulation dans ses butées. `ease` va de 1, à la mort, à 0 : la part de l'excès
    /// d'origine encore permise.
    fn hold_angles(&self, child: &mut Body, parent: &mut Body, ease: f32, most: f32) {
        let excess = self.excess.map(|e| e * ease);
        let outside = |value: f32, [low, high]: [f32; 2], slack: f32| match value {
            v if v < low - slack => low - slack - v,
            v if v > high + slack => high + slack - v,
            _ => 0.0,
        };
        match self.hinge {
            Hinge::Limited { axis, range, .. } => {
                // Les deux axes d'abord : une charnière n'a que celui-là.
                let (own, his) = (spun(child.turn, axis[0]), spun(parent.turn, axis[1]));
                let across = cross(own, his);
                let sine = length(across);
                if sine > 1e-4 {
                    twist_apart(child, parent, scaled(across, sine.atan2(dot(own, his)) / sine));
                }
                let miss = outside(self.bend(child, parent), range, excess[0]).clamp(-most, most);
                twist_apart(child, parent, scaled(spun(parent.turn, axis[1]), miss));
            }
            Hinge::Ball { twist_axis, plane, cone, flat, twist } => {
                const STIFF: f32 = 0.05;
                let [lean, level, _] = self.swing(child, parent);
                let own = spun(child.turn, twist_axis[0]);
                let miss = outside(lean, [0.0, cone], excess[0]).clamp(-most, most);
                if miss != 0.0 {
                    twist_apart(child, parent, scaled(unit(cross(own, spun(parent.turn, twist_axis[1]))), -miss));
                }
                let miss = outside(level, flat, excess[1]).clamp(-most, most);
                // Un cône fermé dit déjà tout. Le cerveau de l'écorcheur a un cône nul et un plan qui
                // n'est pas tout à fait perpendiculaire à son axe : tenir les deux le fait trembler.
                if miss != 0.0 && cone > STIFF {
                    let own = spun(child.turn, twist_axis[0]);
                    twist_apart(child, parent, scaled(unit(cross(own, spun(parent.turn, plane[1]))), miss));
                }
                let roll = self.swing(child, parent)[2];
                let miss = outside(roll, twist, excess[2]).clamp(-most, most);
                if miss != 0.0 {
                    twist_apart(child, parent, scaled(spun(child.turn, twist_axis[0]), miss));
                }
            }
            Hinge::Free => {}
        }
    }
}

/// Tourne l'enfant de `turn` par rapport au parent, chacun selon ce qu'il pèse.
fn twist_apart(child: &mut Body, parent: &mut Body, turn: V3) {
    let angle = length(turn);
    if angle < 1e-6 {
        return;
    }
    let axis = scaled(turn, 1.0 / angle);
    let moment = scaled(axis, angle / (child.ease_about(axis) + parent.ease_about(axis)));
    child.turn = turned(child.turn, child.answer(moment));
    parent.turn = turned(parent.turn, scaled(parent.answer(moment), -1.0));
}

/// Écarte deux membres qui se chevauchent.
fn part_limbs(a: &mut Body, b: &mut Body, apart: f32) {
    let away = sub(a.position, b.position);
    let span = a.reach + b.reach;
    if dot(away, away) > span * span {
        return;
    }
    let (on_a, on_b) = closest_between(&a.segment(), &b.segment());
    let gap = sub(on_a, on_b);
    let far = length(gap);
    if far >= apart || far < 1e-3 {
        return;
    }
    let way = scaled(gap, 1.0 / far);
    let (hers, his) = (sub(on_a, a.position), sub(on_b, b.position));
    let push = scaled(way, (apart - far) / (a.ease_at(hers, way) + b.ease_at(his, way)));
    a.shift(hers, push);
    b.shift(his, scaled(push, -1.0));
}

/// Les paires de membres assez étrangers l'un à l'autre pour se heurter : ni attachés, ni attachés au
/// même. Deux membres qui se chevauchent déjà n'ont qu'à garder leur distance du moment.
fn strangers(bodies: &[Body], links: &[Link]) -> Vec<(usize, usize, f32)> {
    let tied = |a: usize, b: usize| links.iter().any(|l| (l.child, l.parent) == (a, b) || (l.child, l.parent) == (b, a));
    let mut pairs = Vec::new();
    for a in 0..bodies.len() {
        for b in a + 1..bodies.len() {
            if tied(a, b) || (0..bodies.len()).any(|c| tied(a, c) && tied(c, b)) {
                continue;
            }
            let (on_a, on_b) = closest_between(&bodies[a].segment(), &bodies[b].segment());
            let apart = (bodies[a].core.1 + bodies[b].core.1).min(length(sub(on_a, on_b)));
            pairs.push((a, b, apart));
        }
    }
    pairs
}

/// La normale du relief, par différences finies sur le quart de sa maille.
fn slope(field: &HeightField, at: V3, height: f32) -> V3 {
    const STEP: f32 = 32.0;
    let rise = |x: f32, y: f32| field.height_at(at[0] + x, at[1] + y).map_or(0.0, |z| z - height);
    unit([-rise(STEP, 0.0) / STEP, -rise(0.0, STEP) / STEP, 1.0])
}

fn two(bodies: &mut [Body], a: usize, b: usize) -> (&mut Body, &mut Body) {
    let (low, high) = bodies.split_at_mut(a.max(b));
    match a < b {
        true => (&mut low[a], &mut high[0]),
        false => (&mut high[0], &mut low[b]),
    }
}

// --- Géométrie -----------------------------------------------------------------------------------

fn closest_on([a, b]: &[V3; 2], point: V3) -> V3 {
    let along = sub(*b, *a);
    let t = dot(sub(point, *a), along) / dot(along, along).max(1e-9);
    add(*a, scaled(along, t.clamp(0.0, 1.0)))
}

/// Les deux points les plus proches de deux segments (Ericson, *Real-Time Collision Detection*, 5.1.9).
fn closest_between(one: &[V3; 2], other: &[V3; 2]) -> (V3, V3) {
    let (d1, d2, r) = (sub(one[1], one[0]), sub(other[1], other[0]), sub(one[0], other[0]));
    let (a, e, f) = (dot(d1, d1).max(1e-9), dot(d2, d2).max(1e-9), dot(d2, r));
    let (b, c) = (dot(d1, d2), dot(d1, r));
    let denominator = a * e - b * b;
    let mut s = if denominator > 1e-6 { ((b * f - c * e) / denominator).clamp(0.0, 1.0) } else { 0.0 };
    let mut t = (b * s + f) / e;
    if !(0.0..=1.0).contains(&t) {
        t = t.clamp(0.0, 1.0);
        s = ((b * t - c) / a).clamp(0.0, 1.0);
    }
    (add(one[0], scaled(d1, s)), add(other[0], scaled(d2, t)))
}

/// Le point d'un triangle le plus proche d'un autre (même ouvrage, 5.1.5).
fn closest_on_triangle(p: V3, [a, b, c]: &[V3; 3]) -> V3 {
    let (ab, ac, ap) = (sub(*b, *a), sub(*c, *a), sub(p, *a));
    let (d1, d2) = (dot(ab, ap), dot(ac, ap));
    if d1 <= 0.0 && d2 <= 0.0 {
        return *a;
    }
    let bp = sub(p, *b);
    let (d3, d4) = (dot(ab, bp), dot(ac, bp));
    if d3 >= 0.0 && d4 <= d3 {
        return *b;
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        return add(*a, scaled(ab, d1 / (d1 - d3)));
    }
    let cp = sub(p, *c);
    let (d5, d6) = (dot(ab, cp), dot(ac, cp));
    if d6 >= 0.0 && d5 <= d6 {
        return *c;
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        return add(*a, scaled(ac, d2 / (d2 - d6)));
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && d4 - d3 >= 0.0 && d5 - d6 >= 0.0 {
        return add(*b, scaled(sub(*c, *b), (d4 - d3) / ((d4 - d3) + (d5 - d6))));
    }
    let whole = 1.0 / (va + vb + vc);
    add(*a, add(scaled(ab, vb * whole), scaled(ac, vc * whole)))
}

// --- Petite algèbre : vecteurs, et quaternions rangés (w, x, y, z) comme dans `NifTransform` -----

fn add(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn scaled(v: V3, k: f32) -> V3 {
    [v[0] * k, v[1] * k, v[2] * k]
}

fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn length(v: V3) -> f32 {
    dot(v, v).sqrt()
}

fn unit(v: V3) -> V3 {
    scaled(v, 1.0 / length(v).max(1e-9))
}

fn capped(v: V3, most: f32) -> V3 {
    let far = length(v);
    if far > most { scaled(v, most / far) } else { v }
}

fn unit4(q: Quat) -> Quat {
    let norm = q.iter().map(|v| v * v).sum::<f32>().sqrt().max(1e-9);
    q.map(|v| v / norm)
}

fn conjugate(q: Quat) -> Quat {
    [q[0], -q[1], -q[2], -q[3]]
}

fn product(a: Quat, b: Quat) -> Quat {
    [
        a[0] * b[0] - a[1] * b[1] - a[2] * b[2] - a[3] * b[3],
        a[0] * b[1] + a[1] * b[0] + a[2] * b[3] - a[3] * b[2],
        a[0] * b[2] - a[1] * b[3] + a[2] * b[0] + a[3] * b[1],
        a[0] * b[3] + a[1] * b[2] - a[2] * b[1] + a[3] * b[0],
    ]
}

fn spun(q: Quat, v: V3) -> V3 {
    let axis = [q[1], q[2], q[3]];
    let twice = scaled(cross(axis, v), 2.0);
    add(add(v, scaled(twice, q[0])), cross(axis, twice))
}

/// La rotation d'un vecteur : son axe, et sa longueur pour angle.
fn from_vector(v: V3) -> Quat {
    let angle = length(v);
    if angle < 1e-6 {
        return unit4([1.0, v[0] * 0.5, v[1] * 0.5, v[2] * 0.5]);
    }
    let (sin, cos) = (angle * 0.5).sin_cos();
    [cos, v[0] / angle * sin, v[1] / angle * sin, v[2] / angle * sin]
}

/// L'inverse de [`from_vector`], par le chemin le plus court.
fn rotation_vector(q: Quat) -> V3 {
    let q = if q[0] < 0.0 { q.map(|v| -v) } else { q };
    let axis = [q[1], q[2], q[3]];
    let sine = length(axis);
    if sine < 1e-6 {
        return scaled(axis, 2.0);
    }
    scaled(axis, 2.0 * sine.atan2(q[0]) / sine)
}

fn turned(q: Quat, by: V3) -> Quat {
    unit4(product(from_vector(by), q))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::formats::nif::Bone;
    use crate::formats::nif::ragdoll::{Capsule, Joint, Limb};

    const FRAME: f32 = 1.0 / 60.0;

    /// Une chaîne de `count` bâtons de 20 unités, dressée le pied à `foot`.
    fn chain(count: usize, foot: f32, hinge: Hinge) -> (Ragdoll, Skeleton, Vec<NifTransform>) {
        let bones = (0..count)
            .map(|i| Bone {
                name: format!("os {i}"),
                parent: i.checked_sub(1),
                rest: NifTransform { translation: [0.0, 0.0, if i == 0 { foot } else { 20.0 }], ..NifTransform::identity() },
            })
            .collect();
        let skeleton = Skeleton { bones };
        let limbs = (0..count)
            .map(|bone| Limb {
                bone,
                mass: 5.0,
                inertia: [200.0, 200.0, 40.0],
                center: [0.0, 0.0, 10.0],
                friction: 0.3,
                capsules: vec![Capsule { ends: [[0.0, 0.0, 4.0], [0.0, 0.0, 16.0]], radius: 4.0 }],
            })
            .collect();
        let joints = (1..count)
            .map(|child| Joint { child, parent: child - 1, pivot: [[0.0; 3], [0.0, 0.0, 20.0]], hinge })
            .collect();
        let pose = skeleton.rest_pose();
        (Ragdoll { limbs, joints }, skeleton, pose)
    }

    fn ball() -> Hinge {
        let (z, x) = ([0.0, 0.0, 1.0], [1.0, 0.0, 0.0]);
        Hinge::Ball { twist_axis: [z; 2], plane: [x; 2], cone: 0.5, flat: [-0.4, 0.4], twist: [-0.2, 0.2] }
    }

    fn knee() -> Hinge {
        let (x, y) = ([1.0, 0.0, 0.0], [0.0, 1.0, 0.0]);
        Hinge::Limited { axis: [x; 2], to: y, from: y, range: [-0.2, 1.2] }
    }

    /// Un plancher carré à l'altitude zéro.
    fn floor() -> CollisionWorld {
        const H: f32 = 600.0;
        slab([[-H, -H, 0.0], [H, -H, 0.0], [H, H, 0.0], [-H, H, 0.0]])
    }

    fn slab(corners: [V3; 4]) -> CollisionWorld {
        let mut world = CollisionWorld::default();
        let shape = world.add_shape(&corners, &[[0, 1, 2], [0, 2, 3]]).unwrap();
        world.place(shape, [0.0; 3], [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]], 1.0);
        world
    }

    fn fall(doll: &mut Doll, around: Surroundings) -> f32 {
        let mut time = 0.0;
        while doll.step(FRAME, around) {
            time += FRAME;
            assert!(time < 30.0, "le corps ne s'endort jamais");
        }
        time
    }

    fn worst_gap(doll: &Doll) -> f32 {
        doll.links
            .iter()
            .map(|l| {
                let (c, p) = (&doll.bodies[l.child], &doll.bodies[l.parent]);
                length(sub(add(c.position, spun(c.turn, l.pivot[0])), add(p.position, spun(p.turn, l.pivot[1]))))
            })
            .fold(0.0, f32::max)
    }

    /// Abattu en courant vers une porte ouverte, il s'arrête au seuil : derrière, le plancher manque.
    #[test]
    fn a_body_carried_to_an_open_door_stays_on_its_side() {
        let solid = slab([[-600.0, -600.0, 0.0], [60.0, -600.0, 0.0], [60.0, 600.0, 0.0], [-600.0, 600.0, 0.0]]);
        let (a, b, c, d) = ([60.0, -60.0, -40.0], [60.0, 60.0, -40.0], [60.0, 60.0, 160.0], [60.0, -60.0, 160.0]);
        let drop = |sill: Option<[[V3; 3]; 2]>| {
            let (ragdoll, skeleton, pose) = chain(5, 1.0, ball());
            let mut doll = Doll::new(&ragdoll, &skeleton, &pose, None).unwrap();
            for body in &mut doll.bodies {
                body.velocity = [260.0, 0.0, 0.0];
            }
            let around = Surroundings { solid: &solid, ground: None, sill };
            for _ in 0..240 {
                doll.step(FRAME, around);
            }
            doll.bodies.iter().map(|b| b.position[2]).fold(f32::INFINITY, f32::min)
        };
        assert!(drop(None) < -50.0, "sans rien pour le retenir, il tombe");
        assert!(drop(Some([[a, b, c], [a, c, d]])) > 0.0, "il reste sur le plancher");
    }

    #[test]
    fn a_standing_body_falls_and_sleeps_on_the_floor() {
        for hinge in [ball(), knee()] {
            let (ragdoll, skeleton, pose) = chain(5, 1.0, hinge);
            let mut doll = Doll::new(&ragdoll, &skeleton, &pose, None).unwrap();
            doll.push([0.0, 0.0, 90.0], [600.0, 300.0, 0.0]);
            let solid = floor();
            let time = fall(&mut doll, Surroundings { solid: &solid, ground: None, sill: None });
            let top = doll.bodies.iter().map(|b| b.position[2]).fold(0.0, f32::max);
            assert!(top < 12.0, "encore debout : {top}");
            assert!(doll.floor() > -0.5, "enfoncé de {}", doll.floor());
            assert!(worst_gap(&doll) < 0.5, "disloqué de {}", worst_gap(&doll));
            assert!(time < 8.0, "{time} s");
        }
    }

    #[test]
    fn a_severed_limb_falls_on_its_own() {
        let (ragdoll, skeleton, pose) = chain(5, 1.0, ball());
        let mut doll = Doll::new(&ragdoll, &skeleton, &pose, None).unwrap();
        assert_eq!(doll.sever(&skeleton, 0, None, true), None, "tout le corps ne se quitte pas");
        assert_eq!(doll.sever(&skeleton, 3, Some([300.0, 0.0, 100.0]), true), Some(3));
        assert_eq!(doll.links.len(), 3);
        assert_eq!(doll.piece, [0, 0, 0, 1, 1]);
        let solid = floor();
        fall(&mut doll, Surroundings { solid: &solid, ground: None, sill: None });
        assert!(doll.floor() > -0.5 && worst_gap(&doll) < 0.5);
        assert!(doll.bodies[3].position[0] - doll.heart()[0] > 30.0, "{:?}", doll.bodies[3].position);
        // Le pousser ne pousse plus le corps.
        let heart = doll.heart();
        doll.push(doll.bodies[4].position, [3_000.0, 0.0, 0.0]);
        fall(&mut doll, Surroundings { solid: &solid, ground: None, sill: None });
        assert!(length(sub(doll.heart(), heart)) < 3.0);
    }

    #[test]
    fn a_burst_limb_weighs_nothing_any_more() {
        let (ragdoll, skeleton, pose) = chain(4, 1.0, ball());
        let mut doll = Doll::new(&ragdoll, &skeleton, &pose, None).unwrap();
        assert_eq!(doll.sever(&skeleton, 2, None, false), Some(2));
        doll.push([0.0, 0.0, 30.0], [600.0, 0.0, 0.0]);
        let solid = floor();
        fall(&mut doll, Surroundings { solid: &solid, ground: None, sill: None });
        assert_eq!(doll.links.len(), 1);
        assert!(doll.floor() > -0.5);
        // Un rayon passe là où il était.
        let above = add(doll.bodies[0].position, [0.0, 0.0, 200.0]);
        let struck = doll.ray(above, [0.0, 0.0, -1.0], 400.0).expect("le tronc est dessous");
        assert!(struck.1 < 2, "os {}", struck.1);
    }

    #[test]
    fn a_body_falls_the_way_it_is_pushed() {
        for way in [1.0f32, -1.0] {
            let (ragdoll, skeleton, pose) = chain(4, 1.0, ball());
            let mut doll = Doll::new(&ragdoll, &skeleton, &pose, None).unwrap();
            doll.push([0.0, 0.0, 60.0], [way * 1_500.0, 0.0, 0.0]);
            let solid = floor();
            fall(&mut doll, Surroundings { solid: &solid, ground: None, sill: None });
            assert!(doll.heart()[0] * way > 5.0, "poussé vers {way}, tombé en {:?}", doll.heart());
        }
    }

    /// Les butées tiennent pendant toute la chute, pas seulement au repos.
    #[test]
    fn a_joint_never_bends_past_its_stop() {
        let (ragdoll, skeleton, pose) = chain(5, 60.0, knee());
        let mut doll = Doll::new(&ragdoll, &skeleton, &pose, None).unwrap();
        doll.push([0.0, 0.0, 120.0], [2_000.0, 1_000.0, 0.0]);
        let solid = floor();
        let around = Surroundings { solid: &solid, ground: None, sill: None };
        while doll.step(FRAME, around) {
            for link in &doll.links {
                let bend = link.bend(&doll.bodies[link.child], &doll.bodies[link.parent]);
                assert!((-0.35..=1.35).contains(&bend), "plié à {bend}");
            }
        }
    }

    /// Lancé à pleine vitesse contre une coque sans épaisseur, aucun membre ne passe derrière.
    #[test]
    fn a_limb_thrown_at_a_thin_wall_stays_on_its_side() {
        let solid = slab([[60.0, -400.0, -400.0], [60.0, 400.0, -400.0], [60.0, 400.0, 400.0], [60.0, -400.0, 400.0]]);
        let (ragdoll, skeleton, pose) = chain(4, 0.0, ball());
        let mut doll = Doll::new(&ragdoll, &skeleton, &pose, None).unwrap();
        doll.push([0.0, 0.0, 40.0], [20_000.0, 0.0, 0.0]);
        let around = Surroundings { solid: &solid, ground: None, sill: None };
        for _ in 0..40 {
            doll.step(FRAME, around);
            let ends = doll.bodies.iter().flat_map(|b| b.probes.iter().map(|p| add(b.position, spun(b.turn, p.local))[0]));
            assert!(ends.fold(f32::MIN, f32::max) < 60.0, "un membre est passé derrière le mur");
        }
    }

    #[test]
    fn a_body_comes_to_rest_on_the_relief_too() {
        let (ragdoll, skeleton, mut pose) = chain(4, 41.0, ball());
        pose.iter_mut().for_each(|f| (f.translation[0], f.translation[1]) = (2_000.0, 2_000.0));
        let mut field = HeightField::default();
        field.insert((0, 0), &[[40.0; crate::formats::esm::LAND_GRID]; crate::formats::esm::LAND_GRID]);
        let solid = CollisionWorld::default();
        let mut doll = Doll::new(&ragdoll, &skeleton, &pose, None).unwrap();
        doll.push([2_000.0, 2_000.0, 100.0], [500.0, 0.0, 0.0]);
        fall(&mut doll, Surroundings { solid: &solid, ground: Some(&field), sill: None });
        assert!((39.5..42.0).contains(&doll.floor()), "{}", doll.floor());
    }

    /// Endormie, la poupée ne bouge plus d'un cheveu et n'a plus rien à calculer.
    #[test]
    fn a_sleeping_body_is_frozen_until_pushed_again() {
        let (ragdoll, skeleton, pose) = chain(3, 1.0, ball());
        let mut doll = Doll::new(&ragdoll, &skeleton, &pose, None).unwrap();
        let solid = floor();
        let around = Surroundings { solid: &solid, ground: None, sill: None };
        doll.push([0.0, 0.0, 50.0], [300.0, 0.0, 0.0]);
        fall(&mut doll, around);
        let before = doll.pose(&skeleton, &NifTransform::identity());
        assert!(!doll.step(FRAME, around) && doll.walls.is_empty());
        let after = doll.pose(&skeleton, &NifTransform::identity());
        assert!(after.iter().zip(&before).all(|(a, b)| a.translation == b.translation && a.rotation == b.rotation));
        doll.push(doll.heart(), [0.0, 900.0, 0.0]);
        assert!(doll.step(FRAME, around), "un mort qu'on touche encore bouge");
    }

    /// Avant la première image, la poupée rend exactement la pose dans laquelle elle est née.
    #[test]
    fn the_first_pose_is_the_dying_one() {
        let (ragdoll, skeleton, pose) = chain(4, 7.0, knee());
        let doll = Doll::new(&ragdoll, &skeleton, &pose, None).unwrap();
        let placed = NifTransform { translation: [3.0, -2.0, 5.0], ..NifTransform::identity() };
        for (given, wanted) in doll.pose(&skeleton, &placed).iter().zip(&pose) {
            let given = NifTransform::combine(&placed, given);
            assert!(length(sub(given.translation, wanted.translation)) < 1e-3, "{given:?} contre {wanted:?}");
        }
    }

    /// Un corps en mouvement garde sa vitesse en mourant.
    #[test]
    fn a_running_body_keeps_going() {
        let (ragdoll, skeleton, pose) = chain(4, 1.0, ball());
        let earlier: Vec<_> = pose
            .iter()
            .map(|f| NifTransform { translation: sub(f.translation, [0.0, 4.0, 0.0]), ..*f })
            .collect();
        let doll = Doll::new(&ragdoll, &skeleton, &pose, Some((&earlier, FRAME))).unwrap();
        assert!(doll.bodies.iter().all(|b| (b.velocity[1] - 240.0).abs() < 1.0));
    }

    /// Les vraies poupées du jeu, de l'homme au cazador : elles tombent, tiennent ensemble,
    /// s'endorment, et ne coûtent presque rien.
    #[test]
    #[ignore = "nécessite les données Steam de Fallout New Vegas"]
    fn installed_bodies_fall_and_sleep() {
        let vfs = crate::vfs::VirtualFileSystem::mount(crate::vfs::installed_data()).unwrap();
        let mut paths = vec![crate::render::world::SKELETON_MESH.to_string()];
        paths.extend(vfs.find(r"meshes\").into_iter().filter(|p| p.ends_with(r"\skeleton.nif") && p.contains(r"creatures\")));
        let solid = floor();
        let around = Surroundings { solid: &solid, ground: None, sill: None };
        let mut wrong = Vec::new();
        for path in &paths {
            let bytes = vfs.read(path).unwrap();
            let (ragdoll, skeleton) = (Ragdoll::read(&bytes).unwrap(), crate::formats::nif::parse_skeleton(&bytes).unwrap());
            let pose = skeleton.rest_pose();
            let Some(mut doll) = Doll::new(&ragdoll, &skeleton, &pose, None) else { continue };
            let lift = 2.0 - doll.floor();
            let pose: Vec<_> = pose
                .iter()
                .map(|f| NifTransform { translation: add(f.translation, [0.0, 0.0, lift]), ..*f })
                .collect();
            doll = Doll::new(&ragdoll, &skeleton, &pose, None).unwrap();
            let height = doll.bodies.iter().map(|b| b.position[2]).fold(0.0, f32::max);
            let mass: f32 = doll.bodies.iter().map(|b| 1.0 / b.inverse_mass).sum();
            doll.push(add(doll.heart(), [0.0, 0.0, 20.0]), [mass * 60.0, mass * 20.0, 0.0]);
            let (mut time, mut gap) = (0.0, 0.0f32);
            let clock = std::time::Instant::now();
            let mut frames = 0;
            while doll.step(FRAME, around) {
                (time, frames) = (time + FRAME, frames + 1);
                gap = gap.max(worst_gap(&doll));
            }
            let cost = clock.elapsed().as_secs_f32() * 1e6 / frames.max(1) as f32;
            let top = doll.bodies.iter().map(|b| b.position[2]).fold(0.0, f32::max);
            println!(
                "{:58} {:2} corps {mass:6.1} kg, {height:5.0} -> {top:4.0} de haut, {time:4.1} s, jeu {gap:4.1}, sol {:5.2}, {cost:4.0} µs par image",
                path.trim_start_matches(r"meshes\"), doll.bodies.len(), doll.floor()
            );
            if time > 8.0 || worst_gap(&doll) > 3.0 || doll.floor() < -1.5 || !top.is_finite() {
                wrong.push(path);
            }
        }
        assert!(wrong.is_empty(), "{wrong:?}");
    }
}
