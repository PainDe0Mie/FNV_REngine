//! Ce qui tombe, roule et se renverse : les objets que le jeu n'a pas cloués au décor.
//!
//! La Mojave pose 4 950 objets libres de bouger — boîtes de conserve, assiettes, capsules, pneus,
//! caddies, motos — au milieu de 92 258 objets fixes. `formats::nif` lit dans leur `bhkRigidBody`
//! ce qu'il faut pour les faire vivre : masse, frottement, rebond, et le régime que Havok leur
//! applique. Ce module s'occupe du reste.
//!
//! **Tout commence endormi, à la pose que le plugin a donnée.** Ce n'est pas une économie de
//! façade, c'est la seule façon correcte de procéder : les décorateurs du jeu ont posé chaque
//! assiette à la main sur son étagère, et rien ne garantit qu'une boîte approchée par un solveur
//! y tiendrait en équilibre. Réveiller les 4 950 objets au chargement ne ferait pas une Mojave
//! plus vivante, elle ferait une Mojave où toute la vaisselle a glissé par terre avant que le
//! joueur n'ait fait un pas. Le moteur d'origine ne fait pas autrement : son Havok laisse le
//! bric-à-brac inerte jusqu'à ce qu'on le touche.
//!
//! Il en découle une propriété qu'on peut vérifier, et qui l'a été : une carte fraîchement chargée
//! est celle d'avant la physique. Mesuré sur une capture de Goodsprings, l'écart entre les deux
//! vaut 198 pixels sur 921 600 — moins que les 1 620 pixels qui séparent **deux exécutions du même
//! binaire**, le rendu n'étant pas déterministe au bit près. Ce qui bouge ne bouge donc que parce
//! qu'on est allé le bousculer.
//!
//! La forme simulée est une boîte, pas la coque Havok. Les objets libres du jeu décrivent presque
//! tous leur collision par une `bhkConvexVerticesShape` que le moteur ne décode pas en triangles ;
//! et quand bien même, faire tourner une coque convexe contre une soupe de triangles coûterait
//! bien plus que ce que la scène y gagnerait. Une boîte a huit coins : elle se pose à plat, elle
//! bascule sur une arête, elle culbute. C'est tout ce qu'on demande à une assiette qui tombe.

use std::collections::HashMap;
use std::sync::Arc;

use rayon::prelude::*;

use crate::formats::nif::RigidBodyMotion;
use crate::game::collision::CollisionWorld;
use crate::game::player::UNITS_PER_METRE;
use crate::game::terrain::HeightField;

mod contacts;
mod walls;

use walls::{Touch, Walls};

/// Distance au joueur au-delà de laquelle un corps ne peut ni se réveiller ni rester éveillé.
///
/// Trente mètres : de quoi voir bouger ce qu'on vient de bousculer, et de quoi qu'une boîte
/// poussée du haut d'une colline finisse sa course sous les yeux du joueur plutôt qu'en plein vol.
const SIMULATION_REACH: f32 = 30.0 * UNITS_PER_METRE;

/// Rayon du point de contact palpé à chaque coin de la boîte.
///
/// Un vrai coin est un point, et un point ne rencontre jamais un triangle qu'à la précision des
/// flottants près. Une petite sphère lui donne l'épaisseur qu'il faut pour que le contact soit
/// franc — au prix d'un objet qui repose un centimètre au-dessus du sol, ce qui ne se voit pas.
const CONTACT_RADIUS: f32 = 0.01 * UNITS_PER_METRE;

/// Sous-pas de la simulation. Le solveur y est stable, et une image lente en enchaîne plusieurs
/// plutôt que d'avancer d'un grand pas dans lequel une boîte traverserait le sol.
const SUBSTEP: f32 = 1.0 / 120.0;

/// Nombre maximal de sous-pas par image : au-delà, le temps ralentit plutôt que la simulation
/// n'explose. Une image à 15 Hz reste jouable, une spirale de rattrapage non.
const MAX_SUBSTEPS: usize = 8;

/// Passes du solveur de contacts par sous-pas.
///
/// Une seule laisse une boîte s'enfoncer dans le coin où deux surfaces la prennent en tenaille ;
/// quatre suffisent, comme pour le dégagement du personnage.
const SOLVER_PASSES: usize = 4;

/// Part de l'enfoncement corrigée à chaque passe. Corriger tout d'un coup fait rebondir les objets
/// sur leur propre correction ; en corriger un peu à chaque passe les pose sans les faire vibrer.
const CORRECTION: f32 = 0.4;

/// En dessous de cette vitesse d'approche, un contact ne fait plus rebondir.
///
/// Sans ce seuil, une boîte posée à plat rebondit indéfiniment sur des vitesses infimes que la
/// pesanteur lui rend à chaque pas : elle grésille sur place au lieu de se taire.
const RESTITUTION_FLOOR: f32 = 0.5 * UNITS_PER_METRE;

/// Vitesses en deçà desquelles un corps est considéré immobile, et durée qu'il doit y rester avant
/// de s'endormir.
const SLEEP_SPEED: f32 = 0.15 * UNITS_PER_METRE;
const SLEEP_SPIN: f32 = 0.35;
const SLEEP_DELAY: f32 = 0.4;

/// Amortissements par seconde : l'air, et surtout le frottement de roulement que le modèle de
/// contact ne capture pas. Sans le second, une boîte de conserve roule sans fin sur un plat.
const LINEAR_DAMPING: f32 = 0.15;
const ANGULAR_DAMPING: f32 = 0.6;

/// Chute au-delà de laquelle on renonce : le corps est passé au travers de quelque chose, et
/// mieux vaut le rendre à sa pose d'origine que le laisser tomber indéfiniment.
const FALL_LIMIT: f32 = 20.0 * UNITS_PER_METRE;

/// Quantité de mouvement qu'une bousculade du joueur peut transmettre.
///
/// C'est ce qui distingue la capsule de Nuka-Cola de la moto : la première pèse 1 et part à la
/// vitesse du joueur, la seconde pèse 600 et bouge à peine. Un simple « le corps prend la vitesse
/// du joueur » les enverrait toutes deux au même endroit.
const PUSH_IMPULSE: f32 = 220.0 * UNITS_PER_METRE;

/// Le joueur tel que la physique le voit : une capsule qui avance.
#[derive(Debug, Clone, Copy)]
pub struct Walker {
    pub feet: [f32; 3],
    pub radius: f32,
    pub height: f32,
    pub velocity: [f32; 3],
}

/// Écart toléré entre deux positions de pose pour les tenir pour la même référence, en unités.
///
/// Les deux viennent du même flottant du plugin, recopié sans calcul : l'écart réel est nul. La
/// marge ne fait qu'absorber un arrondi éventuel, et reste cent fois plus petite que la distance
/// entre deux bouteilles voisines sur une étagère.
const RETIRE_TOLERANCE: f32 = 0.5;

/// Un objet libre de bouger, posé dans le monde.
struct Solid {
    /// Centre de la boîte dans le repère du fichier : le `.nif` n'y met pas son origine, et une
    /// boîte qui tournerait autour de l'origine du fichier pivoterait à côté d'elle-même.
    pivot: [f32; 3],
    /// Demi-dimensions dans le repère du fichier, échelle du placement déjà appliquée.
    half: [f32; 3],
    scale: f32,
    /// Rotation courante, en lignes comme partout ailleurs : `monde = R . local`.
    rotation: [[f32; 3]; 3],
    /// Centre de la boîte dans le monde.
    position: [f32; 3],
    velocity: [f32; 3],
    /// Vitesse de rotation, axe et norme en radians par seconde.
    spin: [f32; 3],
    inverse_mass: f32,
    /// Diagonale de l'inverse du tenseur d'inertie, dans le repère du corps.
    inverse_inertia: [f32; 3],
    friction: f32,
    restitution: f32,
    /// Rayon de la sphère qui contient la boîte quelle que soit son orientation.
    radius: f32,
    /// Pose d'origine, pour le filet de sécurité de `FALL_LIMIT`.
    origin: ([f32; 3], [[f32; 3]; 3]),
    /// Position de la référence telle que le plugin la pose : l'origine du fichier, pas le centre
    /// de la boîte. C'est par elle qu'on retrouve le corps d'une référence qu'on ramasse.
    placed: [f32; 3],
    /// Le corps a quitté le monde — il est dans le sac du joueur. Il garde son numéro, que le
    /// rendu partage, mais plus rien ne le bouge ni ne le réveille.
    retired: bool,
    awake: bool,
    supported: bool,
    /// Temps passé sous les seuils d'immobilité.
    still: f32,
    /// La surface de l'eau à sa verticale, s'il y en a une.
    water: Option<f32>,
    /// L'axe autour duquel il est rond, s'il l'est : une bouteille roule, une caisse bascule.
    round: Option<usize>,
    /// Le décor à sa portée, tant qu'il est éveillé.
    walls: Walls,
    stuff: Stuff,
}

/// De quoi un corps est fait : son modèle, et ses matières Havok, un bit par numéro.
#[derive(Debug, Clone, Default)]
pub struct Stuff {
    pub model: Arc<str>,
    pub matters: u32,
}

/// La matière des bouteilles dans les fichiers du jeu, qui n'est pas celle des vitres (3).
const BOTTLE: u32 = 24;
const CAN: u32 = 25;
const GLASS: u32 = 3;

impl Stuff {
    /// Se brise-t-il sous un coup ? Tout ce que le jeu fait en matière de bouteille, et ce qu'il fait en
    /// verre si son nom dit que c'en est : il range aussi ses boîtes de comprimés parmi le verre. Les
    /// objets de quête restent entiers, on en a besoin.
    pub fn brittle(&self) -> bool {
        const VESSELS: [&str; 11] = ["bottle", "glass", "plate", "mug", "jar", "vodka", "lamp", "bulb", "whiskey", "cocktail", "jug"];
        const KEPT: [&str; 4] = ["questitems", "snowglobes", "bottlecap", "hotplate"];
        let name = self.model.to_ascii_lowercase();
        !KEPT.iter().any(|kept| name.contains(kept))
            && (self.matters & 1 << BOTTLE != 0 || self.matters & 1 << GLASS != 0 && VESSELS.iter().any(|v| name.contains(v)))
    }

    /// Flotte-t-il ? Le bois, le caoutchouc, et ce qui est creux et fermé : bouteilles, canettes, fûts.
    /// Les masses du jeu n'y aident pas, elles ne suivent aucun volume.
    pub fn floats(&self) -> bool {
        const LIGHT: u32 = 1 << 6 | 1 << 9 | 1 << 12 | 1 << BOTTLE | 1 << CAN | 1 << 30 | 1 << 31;
        self.matters & LIGHT != 0 || self.model.to_ascii_lowercase().contains("barrel")
    }

    /// La matière à voir et à entendre sous une balle.
    pub fn matter(&self) -> u8 {
        match self.matters {
            0 => 0,
            m if m & (1 << BOTTLE) != 0 || self.brittle() => GLASS as u8,
            m if m & (1 << CAN) != 0 => 5,
            m => (m.trailing_zeros() as u8).min(31),
        }
    }
}

/// Le côté d'une case de la grille des corps.
const CASE: f32 = 256.0;
type Case = (i32, i32);

fn case_of(at: [f32; 3]) -> Case {
    ((at[0] / CASE).floor() as i32, (at[1] / CASE).floor() as i32)
}

/// L'ouverture d'une porte, en deux triangles.
pub type Pane = [[[f32; 3]; 3]; 2];

/// Les corps libres de la zone chargée.
#[derive(Default)]
pub struct PhysicsWorld {
    bodies: Vec<Solid>,
    gravity: f32,
    /// Corps dont la pose a changé à la dernière image : c'est la seule liste que le rendu relit.
    moved: Vec<u32>,
    /// Ceux qui bougent. Tous les autres ne coûtent rien, pas même d'être parcourus.
    active: Vec<usize>,
    /// Les corps par case, rangés à leur centre, et le plus grand de leurs rayons.
    grid: HashMap<Case, Vec<u32>>,
    widest: f32,
    /// Voisins et paires à examiner. Réutilisés d'une image à l'autre.
    nearby: Vec<usize>,
    pairs: Vec<(usize, usize)>,
    /// Le numéro que le renderer donne au premier corps : chaque lieu a les siens.
    first: u32,
    /// Des débris, qui se traversent entre eux.
    solitary: bool,
    /// Voir [`Self::bar`].
    sill: Option<Pane>,
    /// Les numéros rendus par [`Self::discard`].
    spare: Vec<u32>,
}

impl PhysicsWorld {
    pub fn new(gravity: f32) -> Self {
        Self { gravity, ..Self::default() }
    }

    /// Retient les objets à cette ouverture, ou les laisse passer. Une porte ouverte sur un autre lieu
    /// n'a rien derrière elle dans celui-ci : une boîte poussée au travers y tomberait sans fin.
    pub fn bar(&mut self, sill: Option<Pane>) {
        if self.sill != sill {
            self.sill = sill;
            self.active.iter().for_each(|&index| self.bodies[index].walls.clear());
        }
    }

    /// Inscrit une référence libre de bouger et renvoie son numéro.
    ///
    /// `bounds` est la boîte du maillage **visible** dans le repère du fichier. C'est elle et non
    /// la coque Havok qui sert de forme, faute d'avoir les triangles d'une coque convexe — et
    /// parce qu'un objet doit s'arrêter là où on le voit s'arrêter.
    pub fn add(
        &mut self,
        motion: &RigidBodyMotion,
        bounds: ([f32; 3], [f32; 3]),
        position: [f32; 3],
        rotation: [[f32; 3]; 3],
        scale: f32,
    ) -> u32 {
        let scale = if scale.abs() < 1e-4 { 1.0 } else { scale.abs() };
        let (min, max) = bounds;
        let pivot: [f32; 3] = std::array::from_fn(|a| (min[a] + max[a]) * 0.5);
        // Une dimension nulle — un panneau plat, une plaque — donnerait une inertie infinie sur
        // son axe. Un demi-pouce de plancher suffit à l'éviter sans se voir.
        let half: [f32; 3] =
            std::array::from_fn(|a| ((max[a] - min[a]) * 0.5 * scale).max(0.5));

        let mass = motion.mass.max(0.1);
        let full: [f32; 3] = std::array::from_fn(|a| half[a] * 2.0);
        let inertia = |a: usize, b: usize| mass * (full[a] * full[a] + full[b] * full[b]) / 12.0;
        let radius = (half[0] * half[0] + half[1] * half[1] + half[2] * half[2]).sqrt();

        let centre = add(position, rotate(&rotation, scaled(pivot, scale)));
        let number = self.spare.pop().unwrap_or(self.bodies.len() as u32);
        self.grid.entry(case_of(centre)).or_default().push(number);
        self.widest = self.widest.max(radius);
        let solid = Solid {
            pivot,
            half,
            scale,
            rotation,
            position: centre,
            velocity: [0.0; 3],
            spin: [0.0; 3],
            inverse_mass: 1.0 / mass,
            inverse_inertia: [
                1.0 / inertia(1, 2),
                1.0 / inertia(0, 2),
                1.0 / inertia(0, 1),
            ],
            friction: motion.friction.clamp(0.0, 1.0),
            restitution: motion.restitution.clamp(0.0, 0.95),
            radius,
            origin: (centre, rotation),
            placed: position,
            retired: false,
            awake: false,
            supported: false,
            still: 0.0,
            water: None,
            round: None,
            walls: Walls::default(),
            stuff: Stuff::default(),
        };
        match self.bodies.get_mut(number as usize) {
            Some(old) => *old = solid,
            None => self.bodies.push(solid),
        }
        number
    }

    /// Ajoute un corps là où une matrice de modèle le met.
    pub fn add_at(&mut self, motion: &RigidBodyMotion, bounds: ([f32; 3], [f32; 3]), at: &[[f32; 4]; 4]) -> u32 {
        let scale = (0..3).map(|k| at[0][k] * at[0][k]).sum::<f32>().sqrt().max(1e-6);
        let rotation = std::array::from_fn(|row| std::array::from_fn(|column| at[column][row] / scale));
        self.add(motion, bounds, [at[3][0], at[3][1], at[3][2]], rotation, scale)
    }

    /// Enlève un corps et rend son numéro à qui le voudra : réservé à ce que rien d'autre ne connaît.
    pub fn discard(&mut self, body: u32) {
        if self.bodies.get(body as usize).is_none_or(|solid| solid.retired) {
            return;
        }
        self.retire(body);
        self.active.retain(|&index| index != body as usize);
        if let Some(case) = self.grid.get_mut(&case_of(self.bodies[body as usize].position)) {
            case.retain(|&other| other != body);
        }
        self.spare.push(body);
    }

    /// Les corps de ce monde ne se touchent pas entre eux.
    pub fn ignore_each_other(&mut self) {
        self.solitary = true;
    }

    /// Dit de quoi est fait un corps. Une bouteille ou une boîte de conserve, aussi large que
    /// profonde, y gagne d'être ronde : elle roule.
    pub fn describe(&mut self, body: u32, stuff: Stuff) {
        const ROUND: [&str; 9] = ["bottle", "can0", "tincan", "barrel", "drum", "tire", "glass", "vodka", "jar"];
        let Some(solid) = self.bodies.get_mut(body as usize) else { return };
        let name = stuff.model.to_ascii_lowercase();
        if stuff.matters & (1 << BOTTLE | 1 << CAN) != 0 || ROUND.iter().any(|round| name.contains(round)) {
            let half = solid.half;
            let even = |axis: usize| {
                let (a, b) = (half[(axis + 1) % 3], half[(axis + 2) % 3]);
                (a - b).abs() / a.max(b)
            };
            solid.round = (0..3).min_by(|&a, &b| even(a).total_cmp(&even(b))).filter(|&axis| even(axis) < 0.08);
        }
        solid.stuff = stuff;
    }

    pub fn stuff(&self, body: u32) -> Option<&Stuff> {
        self.bodies.get(body as usize).map(|solid| &solid.stuff)
    }

    pub fn velocity(&self, body: u32) -> [f32; 3] {
        self.bodies.get(body as usize).map_or([0.0; 3], |solid| solid.velocity)
    }

    /// Les numéros de rendu de ces corps commencent à `first`.
    pub fn number_from(&mut self, first: u32) {
        self.first = first;
    }

    /// Le numéro sous lequel le renderer connaît ce corps.
    pub fn handle(&self, body: u32) -> u32 {
        self.first + body
    }

    /// Les corps dont la sphère peut toucher celle-ci.
    fn around(&self, at: [f32; 3], reach: f32, out: &mut Vec<usize>) {
        out.clear();
        let far = reach + self.widest;
        let (low, high) = (case_of([at[0] - far, at[1] - far, 0.0]), case_of([at[0] + far, at[1] + far, 0.0]));
        for x in low.0..=high.0 {
            for y in low.1..=high.1 {
                for &index in self.grid.get(&(x, y)).into_iter().flatten() {
                    let body = &self.bodies[index as usize];
                    let span = reach + body.radius;
                    if !body.retired && distance2(body.position, at) <= span * span {
                        out.push(index as usize);
                    }
                }
            }
        }
        // Le même ordre que celui des numéros, quelle que soit la case : deux parties identiques
        // doivent tomber pareil.
        out.sort_unstable();
    }

    /// Change un corps de case, s'il a quitté la sienne.
    fn refile(&mut self, index: usize, from: Case) {
        let to = case_of(self.bodies[index].position);
        if from == to {
            return;
        }
        if let Some(old) = self.grid.get_mut(&from) {
            old.retain(|&other| other != index as u32);
        }
        self.grid.entry(to).or_default().push(index as u32);
    }

    fn rouse(&mut self, index: usize) {
        self.bodies[index].awake = true;
        self.bodies[index].still = 0.0;
        if !self.active.contains(&index) {
            self.active.push(index);
        }
    }

    /// Le premier corps que rencontre un rayon, et à quelle distance. Dans sa boîte, pas dans sa
    /// sphère : une planche ne s'arrête pas là où il n'y a que de l'air.
    pub fn ray(&self, origin: [f32; 3], direction: [f32; 3], range: f32) -> Option<(u32, f32)> {
        let mut best: Option<(u32, f32)> = None;
        for (index, body) in self.bodies.iter().enumerate().filter(|(_, body)| !body.retired) {
            let to = sub(body.position, origin);
            let along = dot(to, direction);
            if along < -body.radius || along - body.radius > best.map_or(range, |hit| hit.1) || dot(to, to) - along * along > body.radius * body.radius {
                continue;
            }
            if let Some(far) = body.pierced_by(origin, direction).filter(|&far| far <= best.map_or(range, |hit| hit.1)) {
                best = Some((index as u32, far));
            }
        }
        best
    }

    /// Lance un corps qu'on vient de poser : un éclat, un lambeau.
    pub fn throw(&mut self, body: u32, velocity: [f32; 3], spin: [f32; 3]) {
        let index = body as usize;
        if index < self.bodies.len() {
            self.rouse(index);
            self.bodies[index].velocity = velocity;
            self.bodies[index].spin = spin;
        }
    }

    pub fn mass(&self, body: u32) -> f32 {
        self.bodies.get(body as usize).map_or(0.0, |body| 1.0 / body.inverse_mass)
    }

    pub fn is_awake(&self, body: u32) -> bool {
        self.bodies.get(body as usize).is_some_and(|body| body.awake)
    }

    /// Oublie tous les corps, et leurs numéros avec eux.
    pub fn clear(&mut self) {
        *self = Self { gravity: self.gravity, first: self.first, solitary: self.solitary, ..Self::default() };
    }

    /// Ce corps a-t-il quitté le monde : ramassé, brisé ou caché ?
    pub fn is_retired(&self, body: u32) -> bool {
        self.bodies.get(body as usize).is_none_or(|body| body.retired)
    }

    pub fn gravity(&self) -> f32 {
        self.gravity
    }

    pub fn body_count(&self) -> usize {
        self.bodies.len()
    }

    /// Point en coordonnées monde, impulsion en masse × unités de jeu par seconde.
    /// Le tir fournit un point sur la sphère de visée, parfois hors de la boîte :
    /// borner le levier évite qu'une balle tangente donne un couple démesuré.
    pub fn impulse(&mut self, body: u32, point: [f32; 3], momentum: [f32; 3]) -> bool {
        let index = body as usize;
        let Some(target) = self.bodies.get(index) else { return false };
        let strength = dot(momentum, momentum);
        if target.retired || !strength.is_finite() || strength <= 0.0 || !point.iter().all(|x| x.is_finite()) {
            return false;
        }
        let lever = target.lever(point);
        if !target.awake {
            self.wake_above(index);
        }
        self.rouse(index);
        push(&mut self.bodies[index], lever, momentum);
        true
    }

    /// Suivre les appuis vers le haut, avant que le support ne soit déplacé ou retiré.
    /// Le tas reste endormi au chargement et le parcours ne dépend pas de l'ordre des références.
    fn wake_above(&mut self, index: usize) {
        let mut pending = vec![index];
        let mut close = Vec::new();
        while let Some(lower) = pending.pop() {
            self.around(self.bodies[lower].position, self.bodies[lower].radius + 1.0, &mut close);
            for &upper in &close {
                let b = &self.bodies[upper];
                if !b.awake && b.rests_on(&self.bodies[lower]) {
                    self.rouse(upper);
                    pending.push(upper);
                }
            }
        }
    }

    /// Retire du monde le corps d'une référence posée à `placed`, et rend son numéro.
    ///
    /// La référence est retrouvée par sa position **d'origine**, et non par celle où la physique
    /// l'a menée : c'est la seule que le plugin et le réticule connaissent. Un corps qu'on a
    /// bousculé jusqu'à l'autre bout de la pièce se ramasse donc quand même — c'est sa position
    /// courante, elle, qui décide où le réticule le trouve, et elle n'a rien à faire ici.
    pub fn retire_at(&mut self, placed: [f32; 3]) -> Option<u32> {
        let index = self
            .bodies
            .iter()
            .position(|b| !b.retired && distance2(b.placed, placed) < RETIRE_TOLERANCE * RETIRE_TOLERANCE)?;
        self.retire(index as u32);
        Some(index as u32)
    }

    /// Retire un corps du monde pour de bon.
    pub fn retire(&mut self, body: u32) {
        let index = body as usize;
        if self.bodies.get(index).is_none_or(|body| body.retired) {
            return;
        }
        self.wake_above(index);
        self.bodies[index].retired = true;
        self.sleep(index);
    }

    /// Retire un corps du monde, ou l'y remet, endormi, là où le plugin le pose.
    pub fn set_present(&mut self, body: u32, present: bool) {
        let index = body as usize;
        if index >= self.bodies.len() {
            return;
        }
        if !present && !self.bodies[index].retired {
            self.wake_above(index);
        }
        self.sleep(index);
        let from = case_of(self.bodies[index].position);
        let body = &mut self.bodies[index];
        body.retired = !present;
        if present {
            (body.position, body.rotation) = body.origin;
            self.refile(index, from);
        }
    }

    pub fn awake_count(&self) -> usize {
        self.active.iter().filter(|&&index| self.bodies[index].awake).count()
    }

    /// Les corps dont la pose a changé à la dernière image.
    pub fn moved(&self) -> &[u32] {
        &self.moved
    }

    /// Matrice d'instance d'un corps, dans la convention de `shaders::create_instance_raw` :
    /// colonnes en mémoire, et l'origine du **fichier** en translation, pas le centre de la boîte.
    pub fn model_matrix(&self, body: u32) -> [[f32; 4]; 4] {
        let solid = &self.bodies[body as usize];
        let r = &solid.rotation;
        let s = solid.scale;
        // L'origine du fichier est à `position - R . (pivot . échelle)`.
        let origin = sub(solid.position, rotate(r, scaled(solid.pivot, s)));
        [
            [r[0][0] * s, r[1][0] * s, r[2][0] * s, 0.0],
            [r[0][1] * s, r[1][1] * s, r[2][1] * s, 0.0],
            [r[0][2] * s, r[1][2] * s, r[2][2] * s, 0.0],
            [origin[0], origin[1], origin[2], 1.0],
        ]
    }

    /// Sphère englobante d'un corps, pour le culling du rendu.
    pub fn bounding_sphere(&self, body: u32) -> ([f32; 3], f32) {
        let solid = &self.bodies[body as usize];
        (solid.position, solid.radius)
    }

    /// Avance la simulation, réveille ce que le joueur bouscule, et endort le reste.
    ///
    /// Rien n'est simulé au-delà de `SIMULATION_REACH`, et rien n'est même regardé de ce qui dort :
    /// une grille donne ceux que le joueur frôle et les voisins de ceux qui bougent. Mesuré à
    /// Goodsprings, un objet éveillé coûtait 0,58 ms par image quand chacun de ses coins rouvrait les
    /// coques du décor à chaque passe ; il en garde maintenant les triangles proches ([`Walls`]).
    pub fn step<'a>(&mut self, dt: f32, walker: Walker, solid: &CollisionWorld, ground: impl Into<Option<&'a HeightField>>) {
        self.moved.clear();
        if dt <= 0.0 {
            return;
        }
        let ground = ground.into();

        let mut close = std::mem::take(&mut self.nearby);
        let middle = [walker.feet[0], walker.feet[1], walker.feet[2] + walker.height * 0.5];
        self.around(middle, walker.height * 0.5 + walker.radius, &mut close);
        for &index in &close {
            self.shove(index, &walker);
        }
        self.nearby = close;

        let reach2 = SIMULATION_REACH * SIMULATION_REACH;
        for index in self.active.clone() {
            if distance2(self.bodies[index].position, walker.feet) > reach2 {
                self.sleep(index);
                self.moved.push(index as u32);
            }
        }
        self.active.retain(|&index| self.bodies[index].awake);
        self.active.sort_unstable();
        if self.active.is_empty() {
            return;
        }

        let steps = ((dt / SUBSTEP).ceil() as usize).clamp(1, MAX_SUBSTEPS);
        let h = (dt / steps as f32).min(SUBSTEP);
        let gravity = self.gravity;
        for _ in 0..steps {
            self.substep(h, solid, ground, gravity);
        }
        self.moved.extend(self.active.iter().map(|&index| index as u32));
        self.active.retain(|&index| self.bodies[index].awake);
    }

    /// Dit à chaque corps éveillé où est la surface de l'eau à sa verticale.
    pub fn flood(&mut self, level: impl Fn(f32, f32) -> Option<f32>) {
        for &index in &self.active {
            let body = &mut self.bodies[index];
            body.water = level(body.position[0], body.position[1]);
        }
    }

    /// Sort du monde les corps éveillés, le temps de travailler dessus chacun sur son fil.
    fn each_active(&mut self, work: impl Fn(&mut Solid) + Sync) {
        /// En deçà, réveiller les fils coûte plus que ce qu'ils portent.
        const CROWD: usize = 12;
        if self.active.len() < CROWD {
            for &index in &self.active {
                let body = &mut self.bodies[index];
                if body.awake {
                    work(body);
                }
            }
            return;
        }
        // `active` est trié et sans doublon : une seule traversée donne à chacun son emprunt.
        let mut out: Vec<&mut Solid> = Vec::with_capacity(self.active.len());
        let (mut rest, mut before) = (&mut self.bodies[..], 0);
        for &index in &self.active {
            let (head, tail) = std::mem::take(&mut rest).split_at_mut(index + 1 - before);
            let body = &mut head[index - before];
            if body.awake {
                out.push(body);
            }
            (rest, before) = (tail, index + 1);
        }
        out.par_iter_mut().with_min_len(4).for_each(|body| work(body));
    }

    fn substep(&mut self, h: f32, world: &CollisionWorld, ground: Option<&HeightField>, gravity: f32) {
        self.active.sort_unstable();
        let homes: Vec<(usize, Case)> = self.active.iter().map(|&i| (i, case_of(self.bodies[i].position))).collect();
        let sill = self.sill;
        self.each_active(|body| body.integrate(h, world, sill, gravity));
        for (index, from) in homes {
            self.refile(index, from);
        }

        // Ne comparer que les corps actifs à leurs voisins. Figer les paires avant
        // de résoudre les chocs évite de compter deux fois un corps juste réveillé.
        let (mut pairs, mut close) = (std::mem::take(&mut self.pairs), std::mem::take(&mut self.nearby));
        pairs.clear();
        for &i in &self.active {
            let a = &self.bodies[i];
            if !a.awake || self.solitary {
                continue;
            }
            self.around(a.position, a.radius + 1.0, &mut close);
            for &j in &close {
                let b = &self.bodies[j];
                if i != j && (i < j || !b.awake) && a.near(b) {
                    pairs.push((i.min(j), i.max(j)));
                }
            }
        }
        self.nearby = close;

        // Sans paire, rien ne peut déplacer un autre corps entre deux passes.
        // Chacun enchaîne les siennes et s'arrête dès qu'il ne touche plus rien.
        let (rounds, per_body) = if pairs.is_empty() { (1, SOLVER_PASSES) } else { (SOLVER_PASSES, 1) };
        for _ in 0..rounds {
            self.each_active(|body| {
                for _ in 0..per_body {
                    if !body.solve_contacts(ground) {
                        break;
                    }
                }
            });
            for &(i, j) in &pairs {
                let (left, right) = self.bodies.split_at_mut(j);
                let (a, b) = (&mut left[i], &mut right[0]);
                let before = (a.awake, b.awake);
                contacts::solve(a, b);
                for (k, woke) in [(i, !before.0 && a.awake), (j, !before.1 && b.awake)] {
                    if woke {
                        self.wake_above(k);
                        self.rouse(k);
                    }
                }
            }
            self.active.sort_unstable();
        }
        self.pairs = pairs;
        for index in self.active.clone() {
            if self.bodies[index].awake {
                self.finish_step(index, h);
            }
        }
    }

    /// Réveille et pousse un corps que la capsule du joueur traverse.
    fn shove(&mut self, index: usize, walker: &Walker) {
        let body = &self.bodies[index];
        // Point de l'axe de la capsule le plus proche du centre du corps.
        let low = walker.feet[2] + walker.radius;
        let high = walker.feet[2] + walker.height.max(walker.radius * 2.0) - walker.radius;
        let axis = [walker.feet[0], walker.feet[1], body.position[2].clamp(low, high)];

        let gap = sub(body.position, axis);
        let span = body.radius + walker.radius;
        if dot(gap, gap) >= span * span {
            return;
        }

        // La poussée est **horizontale**, quelle qu'ait été la géométrie du recouvrement : le
        // joueur est une capsule debout, et ce qu'on rencontre en marchant, on le rencontre par
        // son flanc. Suivre l'écart en trois dimensions enfoncerait dans le sol tout ce qui est
        // plus bas que la mi-hauteur du personnage — c'est-à-dire l'essentiel du bric-à-brac.
        let flat = [gap[0], gap[1], 0.0];
        let direction = match dot(flat, flat) > 1e-4 {
            true => normalise(flat),
            // Objet exactement sous les pieds : c'est la marche du joueur qui décide, et s'il ne
            // marche pas, rien ne le pousse.
            false => {
                let step = [walker.velocity[0], walker.velocity[1], 0.0];
                match dot(step, step) > 1e-4 {
                    true => normalise(step),
                    false => return,
                }
            }
        };

        // La vitesse d'approche du joueur, et rien de plus : marcher le long d'une caisse ne doit
        // pas la faire décoller. Un joueur immobile pousse quand même un peu, sans quoi un objet
        // dans lequel on s'est arrêté resterait planté dans le personnage.
        let approach = dot(walker.velocity, direction).max(0.0) + SLEEP_SPEED * 2.0;
        // Ne pas ajouter à chaque image la vitesse complète du joueur à un objet
        // qui file déjà devant lui. Pousser à hauteur du pied fait aussi basculer la boîte.
        let closing = approach.min(PUSH_IMPULSE * body.inverse_mass) - dot(body.velocity, direction);
        if closing > 0.0 {
            let momentum = (closing / body.inverse_mass).min(PUSH_IMPULSE);
            self.impulse(index as u32, axis, scaled(direction, momentum));
        }
    }

    fn finish_step(&mut self, index: usize, dt: f32) {
        let body = &mut self.bodies[index];
        // Passé sous le monde : le corps a traversé quelque chose, on le rend à sa pose d'origine
        // plutôt que de le laisser tomber pour l'éternité.
        if body.origin.0[2] - body.position[2] > FALL_LIMIT {
            let from = case_of(body.position);
            (body.position, body.rotation) = body.origin;
            self.refile(index, from);
            self.sleep(index);
            return;
        }

        let slow = dot(body.velocity, body.velocity) < SLEEP_SPEED * SLEEP_SPEED
            && dot(body.spin, body.spin) < SLEEP_SPIN * SLEEP_SPIN;
        // Un corps ne s'endort qu'appuyé sur quelque chose : lent en plein vol, c'est le sommet
        // d'une trajectoire, pas un objet posé.
        body.still = match slow && body.supported {
            true => body.still + dt,
            false => 0.0,
        };
        if body.still >= SLEEP_DELAY {
            self.sleep(index);
        }
    }

    fn sleep(&mut self, index: usize) {
        let body = &mut self.bodies[index];
        body.awake = false;
        body.still = 0.0;
        body.supported = false;
        body.velocity = [0.0; 3];
        body.spin = [0.0; 3];
        body.walls.clear();
    }
}

impl Solid {
    /// La poussée d'Archimède et la traînée, à la mesure de ce qui trempe.
    fn swim(&mut self, dt: f32, gravity: f32) {
        /// Poussée d'un corps immergé, en pesanteurs : ce qui flotte s'enfonce d'un peu plus de moitié.
        const BUOYANT: f32 = 1.8;
        const HEAVY: f32 = 0.35;
        const DRAG: f32 = 3.0;
        let Some(level) = self.water else { return };
        let tall: f32 = (0..3).map(|k| (self.rotation[2][k] * self.half[k]).abs()).sum::<f32>().max(0.1);
        let sunk = ((level - self.position[2] + tall) / (2.0 * tall)).clamp(0.0, 1.0);
        if sunk == 0.0 {
            return;
        }
        let floats = self.stuff.floats();
        self.velocity[2] += gravity * sunk * dt * if floats { BUOYANT } else { HEAVY };
        let kept = (1.0 - DRAG * sunk * dt).max(0.0);
        self.velocity = scaled(self.velocity, kept);
        self.spin = scaled(self.spin, kept);
        // Porté par l'eau, il a le droit de s'endormir comme sur un sol.
        self.supported |= floats;
    }

    fn integrate(&mut self, dt: f32, world: &CollisionWorld, sill: Option<Pane>, gravity: f32) {
        let body = self;
        body.supported = false;
        body.velocity[2] -= gravity * dt;
        body.swim(dt, gravity);
        let turn = |h| orthonormalise(&integrate_rotation(&body.rotation, body.spin, h));
        let mut rotation = turn(dt);
        let travel = scaled(body.velocity, dt);
        let mut fraction = 1.0_f32;
        // Un coin peut traverser entièrement une table entre deux poses. Balayer
        // les coins rapides et les arrêter du bon côté, à portée du solveur.
        let reach = CONTACT_RADIUS * 0.5;
        let far = dot(travel, travel).sqrt();
        body.walls.gather(world, sill, body.position, body.radius, far);
        let motion = far + body.radius * dot(body.spin, body.spin).sqrt() * dt;
        if motion > reach {
            for corner in body.local_corners() {
                let offset = rotate(&body.rotation, corner);
                let from = add(body.position, offset);
                let delta = add(travel, sub(rotate(&rotation, corner), offset));
                let len = dot(delta, delta).sqrt();
                if len > reach && let Some(hit) = body.walls.clear_way(from, add(from, delta)) {
                    fraction = fraction.min((hit - reach / len).max(0.0));
                }
            }
            if fraction < 1.0 {
                rotation = turn(dt * fraction);
            }
        }
        body.position = add(body.position, scaled(travel, fraction));
        body.rotation = rotation;

        let linear = (1.0 - LINEAR_DAMPING * dt).max(0.0);
        let angular = (1.0 - ANGULAR_DAMPING * dt).max(0.0);
        for a in 0..3 {
            body.velocity[a] *= linear;
            body.spin[a] *= angular;
        }
    }

    /// Une passe du solveur : contacts avec le décor, impulsions, puis dégagement du plus profond.
    ///
    /// Deux coins à la même profondeur sur un plan forment un seul appui. Les traiter
    /// l'un après l'autre donnait toujours le premier coup au même coin et faisait
    /// basculer une pile de boîtes pourtant centrée. Pour le dégagement, garder
    /// l'enfoncement maximal au lieu d'ajouter ceux des quatre coins d'une face.
    fn solve_contacts(&mut self, ground: Option<&HeightField>) -> bool {
        thread_local!(static TOUCHES: std::cell::RefCell<Vec<Touch>> = const { std::cell::RefCell::new(Vec::new()) });
        TOUCHES.with_borrow_mut(|touches| {
            self.touches(&self.walls, ground, touches);
            let mut deepest: Option<([f32; 3], f32)> = None;
            let mut patch: Option<([f32; 3], f32, [f32; 3], f32)> = None;
            for &Touch { point, normal, depth } in touches.iter() {
                self.supported |= normal[2] > 0.5;
                if let Some((n, d, sum, count)) = &mut patch
                    && dot(*n, normal) > 0.9999 && (*d - depth).abs() < 0.001
                {
                    *sum = add(*sum, point);
                    *count += 1.0;
                } else {
                    if let Some((n, _, sum, count)) = patch {
                        contacts::respond(self, None, scaled(sum, 1.0 / count), n);
                    }
                    patch = Some((normal, depth, point, 1.0));
                }
                if deepest.is_none_or(|(_, d)| depth > d) {
                    deepest = Some((normal, depth));
                }
            }
            if let Some((n, _, sum, count)) = patch {
                contacts::respond(self, None, scaled(sum, 1.0 / count), n);
            }
            if let Some((normal, depth)) = deepest {
                self.position = add(self.position, scaled(normal, depth * CORRECTION));
            }
            !touches.is_empty()
        })
    }

    /// Où palper le décor : les huit coins, ou le tour des deux bouts d'un objet rond.
    fn feelers(&self) -> impl Iterator<Item = [f32; 3]> {
        const SIDES: usize = 10;
        let (half, round) = (self.half, self.round);
        let corners = self.local_corners();
        (0..if round.is_some() { 2 * SIDES } else { 8 }).map(move |i| {
            let Some(axis) = round else { return corners[i] };
            let (sin, cos) = ((i / 2) as f32 * std::f32::consts::TAU / SIDES as f32).sin_cos();
            let mut at = [0.0; 3];
            at[axis] = if i % 2 == 0 { -half[axis] } else { half[axis] };
            at[(axis + 1) % 3] = cos * half[(axis + 1) % 3];
            at[(axis + 2) % 3] = sin * half[(axis + 2) % 3];
            at
        })
    }

    /// À quelle distance un rayon entre dans la boîte.
    fn pierced_by(&self, origin: [f32; 3], direction: [f32; 3]) -> Option<f32> {
        let inward = |v: [f32; 3]| -> [f32; 3] {
            std::array::from_fn(|i| self.rotation[0][i] * v[0] + self.rotation[1][i] * v[1] + self.rotation[2][i] * v[2])
        };
        let (from, way) = (inward(sub(origin, self.position)), inward(direction));
        let (mut enter, mut leave) = (0.0f32, f32::INFINITY);
        for i in 0..3 {
            if way[i].abs() < 1e-6 {
                if from[i].abs() > self.half[i] {
                    return None;
                }
                continue;
            }
            let (s, t) = ((-self.half[i] - from[i]) / way[i], (self.half[i] - from[i]) / way[i]);
            (enter, leave) = (enter.max(s.min(t)), leave.min(s.max(t)));
        }
        (enter <= leave).then_some(enter)
    }

    fn local_corners(&self) -> [[f32; 3]; 8] {
        std::array::from_fn(|i| {
            std::array::from_fn(|a| if i >> a & 1 == 0 { -self.half[a] } else { self.half[a] })
        })
    }
}

/// Applique une impulsion au centre de masse et au levier qui va avec.
fn push(body: &mut Solid, lever: [f32; 3], impulse: [f32; 3]) {
    for a in 0..3 {
        body.velocity[a] += impulse[a] * body.inverse_mass;
    }
    let torque = apply_inertia(body, cross(lever, impulse));
    for a in 0..3 {
        body.spin[a] += torque[a];
    }
}

/// Multiplie un vecteur du monde par l'inverse du tenseur d'inertie.
///
/// Le tenseur est diagonal dans le repère du **corps** : on y ramène le vecteur, on divise axe par
/// axe, et on le renvoie dans le monde. C'est ce qui fait qu'une planche bascule plus volontiers
/// dans le sens de sa longueur que dans celui de son épaisseur.
fn apply_inertia(body: &Solid, v: [f32; 3]) -> [f32; 3] {
    let local: [f32; 3] = std::array::from_fn(|a| {
        body.rotation[0][a] * v[0] + body.rotation[1][a] * v[1] + body.rotation[2][a] * v[2]
    });
    let scaled: [f32; 3] = std::array::from_fn(|a| local[a] * body.inverse_inertia[a]);
    rotate(&body.rotation, scaled)
}

/// Fait tourner une matrice d'une vitesse angulaire pendant `dt`.
///
/// L'approximation au premier ordre `R' = R + (w x R) dt` suffit aux vitesses du jeu et ne demande
/// pas de quaternion ; ce qu'elle coûte, c'est une orthonormalisation derrière — sans quoi la
/// matrice se déforme d'image en image et finit par étirer l'objet.
fn integrate_rotation(r: &[[f32; 3]; 3], spin: [f32; 3], dt: f32) -> [[f32; 3]; 3] {
    let mut out = *r;
    for column in 0..3 {
        let axis = [r[0][column], r[1][column], r[2][column]];
        let delta = cross(spin, axis);
        for row in 0..3 {
            out[row][column] += delta[row] * dt;
        }
    }
    out
}

/// Redresse une matrice de rotation qui a dérivé, par Gram-Schmidt sur ses colonnes.
fn orthonormalise(r: &[[f32; 3]; 3]) -> [[f32; 3]; 3] {
    let column = |m: &[[f32; 3]; 3], c: usize| [m[0][c], m[1][c], m[2][c]];
    let x = normalise(column(r, 0));
    let y = column(r, 1);
    let y = normalise(sub(y, scaled(x, dot(y, x))));
    let z = cross(x, y);
    [[x[0], y[0], z[0]], [x[1], y[1], z[1]], [x[2], y[2], z[2]]]
}

/// Normale du relief sur une demi-maille. Au bord, la pente du côté chargé
/// reste connue grâce à la hauteur du sol déjà calculée pour le contact.
fn ground_normal(ground: &HeightField, at: [f32; 3], height: f32) -> [f32; 3] {
    const STEP: f32 = 64.0;
    let sample = |dx: f32, dy: f32| ground.height_at(at[0] + dx, at[1] + dy);
    let slope = |lo: Option<f32>, hi: Option<f32>| match (lo, hi) {
        (Some(lo), Some(hi)) => (hi - lo) / (2.0 * STEP),
        (Some(lo), None) => (height - lo) / STEP,
        (None, Some(hi)) => (hi - height) / STEP,
        (None, None) => 0.0,
    };
    normalise([
        -slope(sample(-STEP, 0.0), sample(STEP, 0.0)),
        -slope(sample(0.0, -STEP), sample(0.0, STEP)),
        1.0,
    ])
}

// --- Petite algèbre, en lignes comme le reste du moteur -------------------------------------

fn rotate(r: &[[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|a| r[a][0] * v[0] + r[a][1] * v[1] + r[a][2] * v[2])
}

fn add(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|i| a[i] + b[i])
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|i| a[i] - b[i])
}

fn scaled(v: [f32; 3], k: f32) -> [f32; 3] {
    std::array::from_fn(|i| v[i] * k)
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn normalise(v: [f32; 3]) -> [f32; 3] {
    let length = dot(v, v).sqrt();
    match length > 1e-6 {
        true => scaled(v, 1.0 / length),
        false => [0.0, 0.0, 1.0],
    }
}

fn distance2(a: [f32; 3], b: [f32; 3]) -> f32 {
    let d = sub(a, b);
    dot(d, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    const IDENTITY: [[f32; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    const GRAVITY: f32 = 9.81 * UNITS_PER_METRE;

    fn motion(mass: f32) -> RigidBodyMotion {
        RigidBodyMotion { mass, friction: 0.5, restitution: 0.4, system: 4, dynamic: true }
    }

    /// Une boîte de dix unités de côté, posée à `z`.
    fn crate_at(world: &mut PhysicsWorld, z: f32, mass: f32) -> u32 {
        world.add(&motion(mass), ([-5.0; 3], [5.0; 3]), [0.0, 0.0, z], IDENTITY, 1.0)
    }

    fn walker_at(feet: [f32; 3], velocity: [f32; 3]) -> Walker {
        Walker { feet, radius: 17.0, height: 120.0, velocity }
    }

    /// Un sol plat à l'altitude zéro, sous toute la zone de test.
    fn flat_ground() -> HeightField {
        use crate::formats::esm::LAND_GRID;
        let mut ground = HeightField::default();
        for gx in -1..=1 {
            for gy in -1..=1 {
                ground.insert((gx, gy), &[[0.0; LAND_GRID]; LAND_GRID]);
            }
        }
        ground
    }

    #[test]
    fn a_sloping_ground_keeps_its_normal_near_all_four_edges() {
        use crate::formats::esm::CELL_SIZE;
        let heights = std::array::from_fn(|r| {
            std::array::from_fn(|c| 64. * c as f32 - 32. * r as f32)
        });
        let mut field = HeightField::default();
        field.insert((-1, -1), &heights);
        let expected = normalise([-0.5, 0.25, 1.]);
        for x in [-CELL_SIZE + 32., -CELL_SIZE / 2., -32.] {
            for y in [-CELL_SIZE + 32., -CELL_SIZE / 2., -32.] {
                let h = field.height_at(x, y).unwrap();
                // Le coin de la caisse a déjà pénétré le sol.
                assert_eq!(ground_normal(&field, [x, y, h - 5.], h), expected);
            }
        }
    }

    /// Une porte qui s'ouvre, se ferme ou disparaît doit libérer le passage aussitôt, sans attendre
    /// que l'objet s'éloigne. Ce qui bouge ailleurs ne provoque aucun relevé.
    #[test]
    fn a_door_that_moves_is_seen_by_the_objects_around_it() {
        let mut solid = CollisionWorld::default();
        let panel = [[0.0, -50.0, -50.0], [0.0, 50.0, -50.0], [0.0, 0.0, 50.0]];
        let shape = solid.add_shape(&panel, &[[0, 1, 2]]).unwrap();
        let turn = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        let door = solid.place(shape, [20.0, 0.0, 0.0], turn, 1.0);
        let far = solid.place(shape, [9000.0, 0.0, 0.0], turn, 1.0);
        let mut walls = walls::Walls::default();
        let mut way = |solid: &CollisionWorld| {
            walls.gather(solid, None, [0.0; 3], 5.0, 1.0);
            walls.clear_way([0.0; 3], [40.0, 0.0, 0.0])
        };
        assert_eq!(way(&solid), Some(0.5));
        solid.shift(far, [9100.0, 0.0, 0.0], turn);
        assert_eq!(way(&solid), Some(0.5));
        solid.shift(door, [10.0, 0.0, 0.0], turn);
        assert_eq!(way(&solid), Some(0.25));
        solid.set_present(door, false);
        assert_eq!(way(&solid), None);
        solid.set_present(door, true);
        assert_eq!(way(&solid), Some(0.25));
        solid.shift(door, [500.0, 0.0, 0.0], turn);
        assert_eq!(way(&solid), None);
        solid.shift(door, [20.0, 0.0, 0.0], turn);
        assert_eq!(way(&solid), Some(0.5));
    }

    /// Une caisse qu'un script fait paraître se pose où le plugin la met, et n'arrête rien avant.
    #[test]
    fn a_body_comes_on_stage_where_it_was_placed() {
        let mut world = PhysicsWorld::new(GRAVITY);
        let id = crate_at(&mut world, 5.0, 2.0);
        world.bodies[0].position = [90.0, 0.0, 5.0];
        world.set_present(id, false);
        assert!(!world.impulse(id, [90.0, 2.0, 5.0], [60.0, 0.0, 0.0]));
        world.set_present(id, true);
        assert_eq!((world.bodies[0].position, world.awake_count()), ([0.0, 0.0, 5.0], 0));
        assert!(world.impulse(id, [0.0, 2.0, 5.0], [60.0, 0.0, 0.0]));
        world.set_present(99, true);
    }

    #[test]
    fn an_off_centre_shot_turns_only_the_body_that_was_hit() {
        let mut world = PhysicsWorld::new(0.0);
        let id = crate_at(&mut world, 5.0, 2.0);
        let hit = [0.0, 2.0, 5.0];
        let impulse = [60.0, 0.0, 0.0];
        assert!(!world.impulse(99, hit, impulse));
        assert!(!world.impulse(id, [f32::NAN; 3], impulse));
        assert!(!world.impulse(id, hit, [0.0; 3]));
        assert!(!world.impulse(id, hit, [f32::INFINITY; 3]));
        assert_eq!(world.awake_count(), 0);
        assert!(world.impulse(id, hit, impulse));
        assert_eq!(world.bodies[0].velocity, [30.0, 0.0, 0.0]);
        assert!(world.bodies[0].spin[2] < 0.0);
        world.retire_at([0.0, 0.0, 5.0]);
        assert!(!world.impulse(id, hit, impulse));
        assert_eq!(world.awake_count(), 0);
    }

    #[test]
    fn a_collision_transfers_momentum_once_and_respects_both_masses() {
        for reverse in [false, true] {
            let mut world = PhysicsWorld::new(0.0);
            let (a, b) = if reverse {
                let b = crate_at(&mut world, 100.0, 3.0);
                (crate_at(&mut world, 110.5, 1.0), b)
            } else {
                (crate_at(&mut world, 110.5, 1.0), crate_at(&mut world, 100.0, 3.0))
            };
            world.impulse(a, [0.0, 0.0, 110.5], [0.0, 0.0, -120.0]);
            let away = walker_at([120.0, 0.0, 0.0], [0.0; 3]);
            world.step(SUBSTEP, away, &CollisionWorld::default(), &HeightField::default());
            let before = -120.0 * (1.0 - LINEAR_DAMPING * SUBSTEP);
            let va = world.bodies[a as usize].velocity[2];
            let vb = world.bodies[b as usize].velocity[2];
            assert!((va + 3.0 * vb - before).abs() < 0.01);
            assert!((va - vb + 0.4 * before).abs() < 0.01);
            assert_eq!(world.moved(), &[a.min(b), a.max(b)]);
        }
    }

    #[test]
    fn a_bottle_floats_and_a_gun_sinks() {
        let fall = |matter: u32| {
            let mut world = PhysicsWorld::new(686.0);
            let body = crate_at(&mut world, 160.0, 1.0);
            world.describe(body, Stuff { model: "x.nif".into(), matters: 1 << matter });
            world.throw(body, [0.0; 3], [0.0; 3]);
            for _ in 0..600 {
                world.flood(|_, _| Some(100.0));
                world.step(1.0 / 60.0, walker_at([900.0, 0.0, 0.0], [0.0; 3]), &CollisionWorld::default(), &flat_ground());
            }
            (world.bounding_sphere(body).0[2], world.is_awake(body))
        };
        let (height, awake) = fall(BOTTLE);
        assert!((height - 100.0).abs() < 4.0 && !awake, "la bouteille se pose sur l'eau : {height}");
        assert!(fall(5).0 < 12.0, "l'arme va au fond");
    }

    #[test]
    fn a_neighbouring_stack_is_not_supported_by_the_same_plate() {
        let mut world = PhysicsWorld::new(GRAVITY);
        let c = std::f32::consts::FRAC_1_SQRT_2;
        let rotation = [[c, -c, 0.0], [c, c, 0.0], [0.0, 0.0, 1.0]];
        let bounds = ([-24.0, -1.0, -1.0], [24.0, 1.0, 1.0]);
        for p in [[0., 0., 5.], [-2., 2., 3.], [0., 0., 3.], [0., 0., 1.]] {
            world.add(&motion(1.0), bounds, p, rotation, 1.0);
        }
        world.retire_at([0., 0., 1.]);
        assert!(world.bodies[0].awake && world.bodies[2].awake);
        assert!(!world.bodies[1].awake);
    }

    #[test]
    fn a_sliding_contact_exchanges_tangential_momentum_only_with_friction() {
        for grip in [0.0, 0.8] {
            let mut world = PhysicsWorld::new(0.0);
            crate_at(&mut world, 5.0, 1.0);
            crate_at(&mut world, 15.0, 1.0);
            world.bodies[0].friction = grip;
            world.impulse(1, [0., 0., 15.], [30., 0., -90.]);
            let (a, b) = world.bodies.split_at_mut(1);
            contacts::solve(&mut a[0], &mut b[0]);
            let gained = a[0].velocity[0];
            assert_eq!(gained > 0.0, grip != 0.0);
            assert!((gained + b[0].velocity[0] - 30.0).abs() < 1e-5);
        }
    }

    #[test]
    fn an_isolated_box_keeps_every_ground_correction() {
        let mut world = PhysicsWorld::new(0.0);
        let id = crate_at(&mut world, 4.0, 1.0);
        world.rouse(id as usize);
        let away = walker_at([120.0, 0.0, 0.0], [0.0; 3]);
        world.step(SUBSTEP, away, &CollisionWorld::default(), &flat_ground());
        let expected = (0..SOLVER_PASSES).fold(4.0, |z, _| z + (5.0 - z) * CORRECTION);
        assert_eq!(world.bounding_sphere(id).0[2], expected);
    }

    #[test]
    fn a_fast_fall_stops_on_a_thin_table() {
        let mut walls = CollisionWorld::default();
        let verts = [[-80., -80., 20.], [80., -80., 20.], [80., 80., 20.], [-80., 80., 20.]];
        let shape = walls.add_shape(&verts, &[[0, 1, 2], [0, 2, 3]]).unwrap();
        walls.place(shape, [0.0; 3], IDENTITY, 1.0);
        let mut world = PhysicsWorld::new(GRAVITY);
        let id = crate_at(&mut world, 121.0, 1.0);
        world.impulse(id, [0., 0., 121.], [0., 0., -300.]);
        let away = walker_at([120.0, 0.0, 0.0], [0.0; 3]);
        let ground = flat_ground();
        for _ in 0..180 {
            world.step(1.0 / 60.0, away, &walls, &ground);
        }
        let z = world.bounding_sphere(id).0[2];
        assert!((z - (25.0 + CONTACT_RADIUS)).abs() < 0.2, "la boîte finit à {z}");
        assert_eq!(world.awake_count(), 0);
    }


    #[test]
    fn a_displaced_item_is_collected_at_its_visible_position() {
        use crate::game::activate::{Activatable, Reachables};
        let mut targets = Reachables::new(&crate::formats::esm::EsmContents::default());
        targets.add(Activatable {
            leaf: None,
            centre: None,
            form: 7,
            position: [0.0, 0.0, 5.0],
            name: "Boîte".into(),
            kind: *b"MISC",
            teleport: None,
            open_sound: 0, close_sound: 0, verb: None,
            item: 9,
            count: 1,
        });
        let mut physics = PhysicsWorld::new(GRAVITY);
        let body = crate_at(&mut physics, 5.0, 1.0);
        targets.bind_body(body, 7);
        let ground = flat_ground();
        let walls = CollisionWorld::default();
        for tick in 0..240 {
            let walker = if tick == 0 {
                walker_at([0.0, 0.0, 0.0], [240.0, 0.0, 0.0])
            } else {
                walker_at([-125.0, 0.0, 0.0], [0.0; 3])
            };
            physics.step(1.0 / 60.0, walker, &walls, &ground);
            for &id in physics.moved() {
                targets.move_body(id, physics.bounding_sphere(id).0);
            }
        }
        let [x, y, z] = physics.bounding_sphere(body).0;
        let under = |x, y| {
            targets.aim([x, y, z + 75.0], [0.0, 0.0, -1.0], &|_| false).map(|t| t.form)
        };
        assert!(x.hypot(y) > 14.0);
        assert_eq!(under(x, y), Some(7));
        assert_eq!(under(0.0, 0.0), None);
        let origin = targets.get(7).unwrap().position;
        assert_eq!(physics.retire_at(origin), Some(body));
        assert_eq!(physics.retire_at(origin), None);
    }

    /// Rien ne bouge tant que personne n'y touche : c'est la propriété qui garantit qu'une carte
    /// fraîchement chargée est celle que les décorateurs du jeu ont composée.
    #[test]
    fn nothing_stirs_until_someone_touches_it() {
        let mut world = PhysicsWorld::new(GRAVITY);
        let body = crate_at(&mut world, 500.0, 10.0);
        let before = world.model_matrix(body);

        let far = walker_at([100_000.0, 0.0, 0.0], [0.0; 3]);
        for _ in 0..120 {
            world.step(1.0 / 60.0, far, &CollisionWorld::default(), &flat_ground());
        }

        assert_eq!(world.awake_count(), 0);
        assert_eq!(world.model_matrix(body), before, "un corps endormi ne bouge pas d'un cheveu");
    }

    #[test]
    fn returning_from_a_fall_reports_the_restored_pose_once() {
        let mut world = PhysicsWorld::new(GRAVITY);
        let body = crate_at(&mut world, 0.0, 1.0);
        let start = world.model_matrix(body);
        let ground = HeightField::default();
        let walls = CollisionWorld::default();
        world.step(1.0 / 60.0, walker_at([0.0; 3], [30.0, 0.0, 0.0]), &walls, &ground);
        assert_ne!(world.model_matrix(body), start);

        let away = walker_at([-150.0, 0.0, 0.0], [0.0; 3]);
        for _ in 0..300 {
            world.step(1.0 / 60.0, away, &walls, &ground);
            if world.awake_count() == 0 {
                break;
            }
        }
        assert_eq!(world.model_matrix(body), start);
        assert_eq!(world.moved(), &[body]);
        world.step(1.0 / 60.0, away, &walls, &ground);
        assert!(world.moved().is_empty());
    }

    #[test]
    fn removing_the_middle_crate_drops_only_what_it_carried() {
        let mut world = PhysicsWorld::new(GRAVITY);
        let base = crate_at(&mut world, 5.0, 10.0);
        let middle = crate_at(&mut world, 15.0, 10.0);
        let top = crate_at(&mut world, 25.0, 1.0);
        let other = crate_at(&mut world, 50.0, 1.0);
        let away = walker_at([120.0, 0.0, 0.0], [0.0; 3]);
        let (walls, ground) = (CollisionWorld::default(), flat_ground());
        world.step(1.0 / 60.0, away, &walls, &ground);
        assert!(world.moved().is_empty());
        assert_eq!(world.retire_at([0.0, 0.0, 15.0]), Some(middle));
        let mut last_pose = None;
        for _ in 0..180 {
            world.step(1.0 / 60.0, away, &walls, &ground);
            assert!(!world.moved().contains(&middle));
            assert!(!world.moved().contains(&other));
            if world.moved().contains(&top) {
                last_pose = Some(world.model_matrix(top));
            }
        }
        let z = |id| world.bounding_sphere(id).0[2];
        assert!((z(top) - 15.0).abs() < 0.2, "caisse du haut à {}", z(top));
        assert!((z(base) - 5.0).abs() < 0.2);
        assert_eq!(last_pose, Some(world.model_matrix(top)));
        assert_eq!(world.awake_count(), 0);
        assert!(world.moved().is_empty());
    }

    #[test]
    fn falling_crates_settle_on_one_another_in_either_insertion_order() {
        for heights in [[5.0, 19.0, 32.0], [32.0, 19.0, 5.0]] {
            let mut world = PhysicsWorld::new(GRAVITY);
            let ids = heights.map(|z| crate_at(&mut world, z, 2.0));
            for &id in &ids {
                world.rouse(id as usize);
            }
            let away = walker_at([120.0, 0.0, 0.0], [0.0; 3]);
            let (walls, ground) = (CollisionWorld::default(), flat_ground());
            for _ in 0..300 {
                world.step(1.0 / 60.0, away, &walls, &ground);
            }
            for (i, id) in ids.into_iter().enumerate() {
                let [x, y, z] = world.bounding_sphere(id).0;
                let level = if heights[0] == 5.0 { i } else { 2 - i };
                assert!((z - (5 + level * 10) as f32).abs() < 0.3, "niveau {level} à {z}");
                assert!(x.hypot(y) < 0.5, "glissement de la pile : {x}, {y}");
            }
            assert_eq!(world.awake_count(), 0);
        }
    }

    /// Une boîte réveillée en l'air tombe, puis s'arrête sur le relief et finit par s'endormir.
    #[test]
    fn a_woken_crate_falls_and_settles_on_the_ground() {
        let mut world = PhysicsWorld::new(GRAVITY);
        let body = crate_at(&mut world, 400.0, 10.0);
        let ground = flat_ground();
        // Le joueur passe à côté de la caisse, à hauteur de torse : c'est son flanc qui la touche.
        let walker = walker_at([0.0, -20.0, 340.0], [0.0, 40.0, 0.0]);

        // Une seule bousculade, puis le joueur s'écarte : le reste est de la chute libre.
        world.step(1.0 / 60.0, walker, &CollisionWorld::default(), &ground);
        assert_eq!(world.awake_count(), 1, "le joueur dans la boîte doit la réveiller");

        let away = walker_at([0.0, 0.0, 0.0], [0.0; 3]);
        for _ in 0..600 {
            world.step(1.0 / 60.0, away, &CollisionWorld::default(), &ground);
            if world.awake_count() == 0 {
                assert_eq!(world.moved(), &[body], "le rendu doit recevoir la pose de repos");
                break;
            }
        }

        let height = world.bounding_sphere(body).0[2];
        assert!(
            (height - 5.0).abs() < 2.0,
            "le centre d'une boîte de dix unités posée au sol est à cinq unités, pas {height}"
        );
        assert_eq!(world.awake_count(), 0, "posée et immobile, elle doit s'être endormie");
    }

    /// La quantité de mouvement du joueur est plafonnée : une capsule s'envole, une moto non.
    #[test]
    fn a_shove_moves_the_light_far_more_than_the_heavy() {
        let ground = flat_ground();
        let walk = walker_at([0.0, 0.0, 0.0], [200.0, 0.0, 0.0]);

        let mut light = PhysicsWorld::new(GRAVITY);
        let cap = crate_at(&mut light, 5.0, 1.0);
        let mut heavy = PhysicsWorld::new(GRAVITY);
        let bike = crate_at(&mut heavy, 5.0, 600.0);

        for _ in 0..30 {
            light.step(1.0 / 60.0, walk, &CollisionWorld::default(), &ground);
            heavy.step(1.0 / 60.0, walk, &CollisionWorld::default(), &ground);
        }

        let travel = |w: &PhysicsWorld, b: u32| w.bounding_sphere(b).0[0].abs();
        assert!(
            travel(&light, cap) > travel(&heavy, bike) * 4.0,
            "le léger doit partir bien plus loin que le lourd : {} contre {}",
            travel(&light, cap),
            travel(&heavy, bike)
        );
    }

    /// Un objet ramassé quitte la simulation : le joueur peut se tenir où il était, plus rien ne
    /// le réveille. Et on le retrouve par sa pose d'origine, même après l'avoir bousculé.
    #[test]
    fn a_picked_up_body_no_longer_moves() {
        let mut world = PhysicsWorld::new(GRAVITY);
        let ground = flat_ground();
        let body = crate_at(&mut world, 5.0, 1.0);
        let walk = walker_at([0.0, 0.0, 0.0], [200.0, 0.0, 0.0]);
        for _ in 0..10 {
            world.step(1.0 / 60.0, walk, &CollisionWorld::default(), &ground);
        }
        assert_eq!(world.retire_at([0.0, 0.0, 5.0]), Some(body), "retrouvé par sa pose d'origine");
        assert_eq!(world.retire_at([0.0, 0.0, 5.0]), None, "on ne ramasse pas deux fois le même");
        assert_eq!(world.retire_at([300.0, 0.0, 5.0]), None);

        let at = world.model_matrix(body);
        for _ in 0..60 {
            world.step(1.0 / 60.0, walk, &CollisionWorld::default(), &ground);
        }
        assert_eq!(world.awake_count(), 0);
        assert_eq!(world.model_matrix(body), at, "un corps retiré ne bouge plus");
    }

    /// Un corps réveillé qu'on laisse loin du joueur se rendort, quoi qu'il fasse : c'est ce qui
    /// borne le coût de la simulation à ce qui se passe autour du joueur.
    #[test]
    fn distance_puts_a_body_back_to_sleep() {
        let mut world = PhysicsWorld::new(GRAVITY);
        crate_at(&mut world, 4000.0, 10.0);
        let ground = flat_ground();

        world.step(1.0 / 60.0, walker_at([0.0, 0.0, 4000.0], [50.0, 0.0, 0.0]), &CollisionWorld::default(), &ground);
        assert_eq!(world.awake_count(), 1);

        world.step(1.0 / 60.0, walker_at([100_000.0, 0.0, 0.0], [0.0; 3]), &CollisionWorld::default(), &ground);
        assert_eq!(world.awake_count(), 0, "hors de portée, la simulation s'arrête");
        assert_eq!(world.moved(), &[0]);
    }

    /// La rotation intégrée puis redressée reste une rotation : sans quoi les objets s'étirent.
    #[test]
    fn spinning_never_stretches_the_body() {
        let mut r = IDENTITY;
        for _ in 0..10_000 {
            r = orthonormalise(&integrate_rotation(&r, [3.0, -1.5, 0.7], 1.0 / 120.0));
        }
        for column in 0..3 {
            let axis = [r[0][column], r[1][column], r[2][column]];
            assert!((dot(axis, axis).sqrt() - 1.0).abs() < 1e-3, "colonne {column} dénormalisée");
        }
        let x = [r[0][0], r[1][0], r[2][0]];
        let y = [r[0][1], r[1][1], r[2][1]];
        assert!(dot(x, y).abs() < 1e-3, "les axes doivent rester perpendiculaires");
    }
}
