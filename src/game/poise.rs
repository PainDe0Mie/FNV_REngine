//! Les animations améliorées : ce que le corps ajoute de lui-même par-dessus les séquences du jeu.
//!
//! Une séquence `.kf` a été jouée une fois pour toutes, sur un sol plat, par quelqu'un que rien ne
//! dérange. Elle reste la base de tout ce qui bouge ici ; ce module la corrige après coup, dans la
//! pose déjà composée du squelette :
//!
//! - les **hanches** s'orientent dans le sens de la marche, et le buste reste face au regard : le jeu n'a
//!   de pas que droit devant, derrière et de côté ;
//! - le pied d'**appui** ne glisse pas : tant qu'il porte, il reste où il s'est posé ;
//! - les **pieds** se posent sur le sol qu'ils ont sous eux, et le bassin descend pour les y laisser
//!   arriver : pente, marche, trottoir ;
//! - le corps **penche** du côté où il accélère : départ, arrêt, virage ;
//! - le **buste** prend sa part du regard, et se lève ou se baisse avec l'arme ;
//! - un **coup** ébranle ce qu'il touche : le buste, la tête, ou les jambes ;
//! - une **chute** se reçoit sur les genoux ;
//! - la **main** se tend vers ce qu'on ouvre ou ramasse.
//!
//! Rien n'est tiré au sort ni lu dans le jeu : ce sont des réglages, choisis à l'œil. Option éteinte,
//! aucune de ces fonctions n'est appelée, et la pose est celle des fichiers au bit près.
//!
//! Les distances sont en unités du jeu (70 par mètre). Le repère du modèle regarde vers +Y, sa
//! droite est +X, le haut +Z.

use super::ragdoll::Surroundings;
use crate::formats::nif::{NifTransform, Skeleton};

type V3 = [f32; 3];
type Matrix = [[f32; 4]; 4];

const UP: V3 = [0.0, 0.0, 1.0];

/// Ce qu'un corps en mouvement sent de son élan : le temps qu'il met à s'y faire, en secondes.
const SETTLING: f32 = 0.28;
/// L'inclinaison par unité par seconde de changement d'allure, en radians, et son plafond. Une
/// course lancée d'un coup (370 u/s) penche de six degrés avant que le corps ne s'y fasse.
const LEAN: f32 = 0.000_3;
const MOST_LEAN: f32 = 0.11;
/// Ce qu'en prend le corps entier, qui bascule sur ses pieds ; le dos prend le reste. À parts égales,
/// les gens ployaient d'un bloc, comme des roseaux.
const TIPPING: f32 = 0.25;

/// Au-delà, un pied est au-dessus du vide ou contre un mur : il garde la pose de la séquence.
const STEP: f32 = 30.0;
/// D'où part la sonde, au-dessus des pieds : la hauteur du genou.
const KNEE: f32 = 38.0;
/// Jusqu'où descend et monte le bassin.
const SINK: (f32, f32) = (-STEP, STEP);
/// Un pied plus haut que cela au-dessus de sa position d'appui est en l'air.
const LIFTED: f32 = 9.0;
/// Un huitième de tour : au-delà, une autre séquence convient mieux.
const MOST_WARP: f32 = 0.82;
/// Sous cette hauteur, un pied peut porter le corps ; il lâche son appui quand il en est à cette distance.
/// La hauteur ne suffit pas : au pas, le pied qui avance rase le sol à moins de trois unités.
const BEARING: f32 = 3.5;
const TETHER: f32 = 12.0;
/// L'inclinaison la plus forte qu'une cheville suit.
const ANKLE: f32 = 0.5;

/// Ce que prennent du regard le buste, le cou et la tête, en lacet puis en tangage. Dans ces squelettes
/// les clavicules pendent au cou : ce qu'il prend, les épaules et les bras le suivent.
pub const RELAXED: [[f32; 3]; 2] = [[0.16, 0.2, 0.64], [0.15, 0.25, 0.6]];
/// Une arme à feu en main garde le cap du corps, et se lève exactement comme le regard.
pub const ARMED: [[f32; 3]; 2] = [[0.0, 0.15, 0.85], [0.8, 0.2, 0.0]];
/// En garde, seule la tête suit : le dos est déjà penché, et le plier vers le torse d'en face cassait
/// les gens en deux.
pub const GUARDED: [[f32; 3]; 2] = [[0.0, 0.15, 0.85], [0.0, 0.2, 0.8]];

/// Le geste de la main : aller, tenir, revenir, en secondes.
const REACH: [f32; 3] = [0.16, 0.14, 0.32];

/// Une chute plus brève est une marche d'escalier.
const FALLING: f32 = 0.25;

/// Un os et tout ce qu'il porte, lui d'abord.
type Branch = Vec<usize>;

/// Deux os et leur extrémité : cuisse, mollet, pied ; bras, avant-bras, main.
struct Limb {
    upper: Branch,
    lower: Branch,
    end: Branch,
}

/// Les os que ce module fait bouger, recensés une fois par squelette.
pub struct Anatomy {
    hips: Branch,
    spine: Vec<Branch>,
    neck: Branch,
    head: Branch,
    /// La gauche, puis la droite.
    legs: [Limb; 2],
    arms: [Limb; 2],
    /// La hauteur d'une cheville en appui.
    ankle: f32,
}

impl Anatomy {
    /// Cuisse, mollet et pied, à gauche puis à droite.
    pub fn leg_bones(&self) -> [[usize; 3]; 2] {
        std::array::from_fn(|side| [&self.legs[side].upper, &self.legs[side].lower, &self.legs[side].end].map(|branch| branch[0]))
    }

    /// `None` pour un corps qui ne se tient pas debout sur deux jambes. `standing` est sa pose de repos,
    /// composée.
    pub fn new(skeleton: &Skeleton, standing: &[NifTransform]) -> Option<Anatomy> {
        let branch = |name: &str| Some(skeleton.descendants(name)).filter(|branch| !branch.is_empty());
        let limb = |side: &str, names: [&str; 3]| {
            let [upper, lower, end] = names.map(|name| branch(&format!("Bip01 {side} {name}")));
            Some(Limb { upper: upper?, lower: lower?, end: end? })
        };
        let leg = |side| limb(side, ["Thigh", "Calf", "Foot"]);
        let arm = |side| limb(side, ["UpperArm", "Forearm", "Hand"]);
        let anatomy = Anatomy {
            hips: branch("Bip01 NonAccum").or_else(|| branch("Bip01 Pelvis"))?,
            spine: ["Bip01 Spine", "Bip01 Spine1", "Bip01 Spine2"].into_iter().filter_map(branch).collect(),
            neck: branch("Bip01 Neck")?,
            head: branch("Bip01 Head")?,
            legs: [leg("L")?, leg("R")?],
            arms: [arm("L")?, arm("R")?],
            ankle: 0.0,
        };
        let height = |limb: &Limb| standing[limb.end[0]].translation[2];
        let ankle = height(&anatomy.legs[0]).min(height(&anatomy.legs[1]));
        let shoulder = standing[anatomy.arms[0].upper[0]].translation[2];
        let hips = standing[anatomy.legs[0].upper[0]].translation[2];
        // Un chien a les mêmes noms d'os, et ses épaules à la hauteur de ses hanches.
        let upright = shoulder - hips > 0.3 * (hips - ankle);
        (upright && !anatomy.spine.is_empty()).then_some(Anatomy { ankle, ..anatomy })
    }

    /// La tête au-dessus des épaules, dans cette pose.
    pub fn eyes_over_shoulders(&self, world: &[NifTransform]) -> f32 {
        let height = |branch: &Branch| world[branch[0]].translation[2];
        height(&self.head) - 0.5 * (height(&self.arms[0].upper) + height(&self.arms[1].upper))
    }

    /// Tourne et lève le regard. `shares` : ce qu'en prennent le buste, le cou et la tête, pour le lacet
    /// puis pour le tangage ; chaque trio vaut un. `right` est la droite du corps.
    pub fn turn_gaze(&self, world: &mut [NifTransform], [turn, pitch]: [f32; 2], right: V3, shares: [[f32; 3]; 2]) {
        let each = self.spine.len() as f32;
        let chest = self.spine.iter().map(|branch| (branch, shares[0][0] / each, shares[1][0] / each));
        let above = [(&self.neck, shares[0][1], shares[1][1]), (&self.head, shares[0][2], shares[1][2])];
        for (branch, yaw, tilt) in chest.chain(above) {
            swing(world, branch, &turned(UP, turn * yaw).then(&turned(right, pitch * tilt)));
        }
    }
}

/// Un ressort amorti vers une consigne.
#[derive(Debug, Clone, Copy)]
pub(super) struct Spring<const N: usize> {
    pub at: [f32; N],
    pub speed: [f32; N],
}

impl<const N: usize> Default for Spring<N> {
    fn default() -> Self {
        Spring { at: [0.0; N], speed: [0.0; N] }
    }
}

impl<const N: usize> Spring<N> {
    /// `pace` est sa pulsation ; `damping` vaut un pour qu'il n'oscille pas.
    pub fn pull(&mut self, goal: [f32; N], pace: f32, damping: f32, dt: f32) {
        // Une image longue se découpe : un pas trop grand ferait diverger le ressort.
        let steps = (dt * pace / 0.25).ceil().clamp(1.0, 16.0);
        let dt = (dt / steps).min(0.25 / pace);
        for _ in 0..steps as usize {
            for i in 0..N {
                let pull = (goal[i] - self.at[i]) * pace * pace - 2.0 * damping * pace * self.speed[i];
                self.speed[i] += pull * dt;
                self.at[i] += self.speed[i] * dt;
            }
        }
    }
}

/// Le sol sous chaque pied, la gauche d'abord : sa hauteur dans le monde et sa normale.
pub type Ground = [Option<(f32, V3)>; 2];

/// Ce que le sol dit à un pied.
#[derive(Debug, Clone, Copy)]
struct Sole {
    /// Où il était à la dernière image, dans le monde : c'est là qu'on sonde.
    at: V3,
    /// Le sol sous lui, et d'où on l'a sondé : un pied qui ne bouge pas n'a rien à redemander.
    found: Option<(f32, V3)>,
    from: V3,
    /// Images écoulées depuis ce sondage.
    age: u8,
    /// Où la séquence l'avait mis à l'image d'avant : c'est son allure qui dit s'il porte.
    was: Option<V3>,
    /// Où il s'est posé, tant qu'il porte ; et s'il a dû lâcher cet appui avant de se lever.
    pin: Option<[f32; 2]>,
    lost: bool,
    /// De combien l'appui le retient, dans le monde.
    slide: [f32; 2],
    /// Sa hauteur au-dessus du plan des pieds, et sa pente, adoucies.
    height: f32,
    normal: V3,
}

impl Default for Sole {
    fn default() -> Self {
        Sole { at: [0.0; 3], found: None, from: [f32::MAX; 3], age: 0, was: None, pin: None, lost: false, slide: [0.0; 2], height: 0.0, normal: UP }
    }
}

impl Sole {
    /// Retient un pied qui porte. La séquence, jouée à l'allure du corps, le laisse à peu près en place
    /// quand on marche droit devant ; en biais, en virage ou pendant un fondu, il patinait.
    fn hold(&mut self, bears: bool, dt: f32) {
        let at = [self.at[0], self.at[1]];
        if !bears {
            (self.pin, self.lost) = (None, false);
        } else if !self.lost {
            // L'appui reprend le décalage qui s'efface encore : le pied ne saute pas en se posant.
            let pin = *self.pin.get_or_insert([at[0] + self.slide[0], at[1] + self.slide[1]]);
            let slide = [pin[0] - at[0], pin[1] - at[1]];
            if slide[0].hypot(slide[1]) < TETHER {
                self.slide = slide;
                return;
            }
            (self.pin, self.lost) = (None, true);
        }
        self.slide = self.slide.map(|v| v * (-dt * 11.0).exp());
    }
}

/// Une main qui se tend.
#[derive(Debug, Clone, Copy)]
struct Reach {
    point: V3,
    right: bool,
    time: f32,
}

impl Reach {
    /// La part du geste, de 0 à 1.
    fn weight(&self) -> f32 {
        let [out, hold, back] = REACH;
        let level = (self.time / out).min((out + hold + back - self.time) / back).clamp(0.0, 1.0);
        level * level * (3.0 - 2.0 * level)
    }

    fn over(&self) -> bool {
        self.time >= REACH.iter().sum()
    }
}

/// Ce que le joueur a réglé.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tuning {
    /// L'ampleur de l'élan, puis celle des coups reçus. Un : celle d'origine de ce module.
    pub lean: f32,
    pub blows: f32,
    /// Les pieds cherchent le sol et y restent.
    pub feet: bool,
}

impl Tuning {
    /// L'ampleur de chaque choix du menu.
    pub const LEVELS: [f32; 4] = [0.0, 0.5, 1.0, 1.6];
    /// Une donnée du jeu telle quelle : seul le regard et la main tendue s'y ajoutent.
    pub const PLAIN: Tuning = Tuning { lean: 0.0, blows: 0.0, feet: false };
}

impl Default for Tuning {
    fn default() -> Self {
        Tuning { lean: 1.0, blows: 1.0, feet: true }
    }
}

/// Ce que fait le corps en ce moment, vu d'ici.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bearing {
    /// Debout sur ses pieds : ni assis, ni couché, ni en l'air.
    pub afoot: bool,
    /// Ses mains tiennent une arme.
    pub armed: bool,
    /// Vers où marche la séquence en cours, en radians depuis l'avant, positif à gauche.
    pub stride: Option<f32>,
    pub tuning: Tuning,
}

/// L'état d'un corps d'une image à l'autre.
#[derive(Debug, Clone, Default)]
pub struct Poise {
    last: Option<V3>,
    velocity: V3,
    /// L'allure à laquelle le corps s'est fait.
    used_to: [f32; 2],
    lean: Spring<2>,
    /// De combien les hanches quittent l'axe du corps pour suivre la marche.
    warp: f32,
    soles: [Sole; 2],
    hips: f32,
    /// La part des pieds au sol, qui s'efface quand il s'assoit ou saute.
    afoot: f32,
    /// L'ébranlement du buste, en radians autour des trois axes du modèle, et celui de la tête.
    shaken: Spring<3>,
    dazed: Spring<3>,
    /// Les genoux qui plient, en unités.
    sunk: Spring<1>,
    falling: f32,
    reach: Option<Reach>,
    /// Le coup reçu depuis la dernière image, dans le monde.
    blow: Option<(V3, V3, f32)>,
    /// Ce que vise le corps, et depuis combien de temps on ne le lui a pas redit.
    aim: Option<(V3, f32)>,
}

impl Poise {
    /// Un coup porté en `point` dans cette direction, de force 0 à 1.
    pub fn jolt(&mut self, point: V3, direction: V3, strength: f32) {
        if self.blow.is_none_or(|(.., other)| strength >= other) {
            self.blow = Some((point, direction, strength.clamp(0.0, 1.0)));
        }
    }

    /// Tend la main vers un point du monde.
    pub fn reach(&mut self, point: V3, right: bool) {
        self.reach = Some(Reach { point, right, time: 0.0 });
    }

    /// De combien il se tient plus bas que sa position, en unités du monde : ce que le sol lui a pris.
    pub fn sag(&self) -> f32 {
        -self.hips * self.afoot
    }

    /// Il tient ce point en joue.
    pub fn aim_at(&mut self, point: V3) {
        self.aim = Some((point, 0.0));
    }

    pub fn aim(&self) -> Option<V3> {
        self.aim.map(|(point, _)| point)
    }

    /// Cherche le sol sous chaque pied : sa hauteur et sa pente. Un pied immobile garde sa réponse un quart
    /// de seconde ; la plupart des habitants sont debout sans bouger.
    pub fn feel(&mut self, around: Surroundings, feet: V3) {
        const SAME: f32 = 1.5;
        for sole in &mut self.soles {
            let [x, y, _] = sole.at;
            let from = [x, y, feet[2] + KNEE];
            sole.age = sole.age.saturating_add(1);
            // Chacun à son tour : tous ensemble, ils feraient une image longue sur quinze.
            let patience = 12 + (x.abs() as u32 % 8) as u8;
            if sole.age < patience && (0..3).all(|a| (from[a] - sole.from[a]).abs() < SAME) {
                continue;
            }
            (sole.from, sole.age) = (from, 0);
            // Rien n'a encore été posé, ou il vient d'arriver ici.
            sole.found = ((x - feet[0]).hypot(y - feet[1]) <= 100.0)
                .then(|| around.solid.ray_surface(from, [0.0, 0.0, -1.0], KNEE + STEP, around.ground))
                .flatten()
                .map(|(far, normal, _)| (from[2] - far, if normal[2] < 0.0 { normal.map(|v| -v) } else { normal }));
        }
    }

    /// Le sol sous ses pieds, déjà connu. `None` : personne ne l'a cherché.
    pub fn ground(&mut self, found: Option<Ground>) {
        for (sole, found) in self.soles.iter_mut().zip(found.unwrap_or_default()) {
            (sole.found, sole.from) = (found, [f32::MAX; 3]);
        }
    }

    /// Laisse passer le temps. `matrix` pose le corps dans le monde.
    fn advance(&mut self, matrix: &Matrix, bearing: Bearing, dt: f32) {
        let feet = [matrix[3][0], matrix[3][1], matrix[3][2]];
        let moved = self.last.map_or([0.0; 3], |last| sub(feet, last));
        self.last = Some(feet);
        let flat = moved[0].hypot(moved[1]);
        // Une porte franchie, une console : le corps n'a pas couru jusque-là.
        if flat > 60.0 + 900.0 * dt || moved[2].abs() > 200.0 {
            *self = Poise { last: self.last, aim: self.aim, ..Default::default() };
            return;
        }
        let before = self.velocity;
        self.velocity = scale(moved, 1.0 / dt);

        // Une marche d'escalier hisse le corps en une image. Les pieds et le bassin restent où ils
        // étaient, et rejoignent.
        let hop = moved[2].abs() > 7.0 && moved[2].abs() < STEP && moved[2].abs() > 1.3 * flat + 60.0 * dt;
        if hop && self.falling < FALLING {
            self.hips -= moved[2];
            self.soles.iter_mut().for_each(|sole| sole.height -= moved[2]);
        }
        let aloft = self.soles.iter().all(|sole| sole.found.is_none_or(|(z, _)| feet[2] - z > 10.0));
        match aloft && self.velocity[2] < -120.0 && !hop {
            true => self.falling += dt,
            false => {
                if self.falling > FALLING {
                    self.sunk.speed[0] -= (before[2].abs() * 0.45).min(260.0);
                }
                self.falling = 0.0;
            }
        }

        // Il penche vers là où son allure change.
        let ease = 1.0 - (-dt / SETTLING).exp();
        let sway: [f32; 2] = std::array::from_fn(|i| {
            let gap = self.velocity[i] - self.used_to[i];
            self.used_to[i] += gap * ease;
            gap
        });
        let goal = local(matrix, [sway[0], sway[1], 0.0]);
        let size = goal[0].hypot(goal[1]);
        let most = if bearing.afoot { (size * LEAN).min(MOST_LEAN) * bearing.tuning.lean / size.max(1e-3) } else { 0.0 };
        self.lean.pull([goal[0] * most, goal[1] * most], 9.0, 1.0, dt);

        let felt = bearing.tuning.blows;
        if let Some((point, direction, strength)) = self.blow.take().filter(|_| felt > 0.0) {
            let hit = local(matrix, sub(point, feet));
            let way = normalize(local(matrix, direction));
            let force = (2.0 + 5.0 * strength) * felt;
            // Le buste part avec le coup ; de côté, il pivote.
            let push = cross(UP, way);
            let spin = ((hit[0] * way[1] - hit[1] * way[0]) / 14.0).clamp(-1.0, 1.0);
            match hit[2] {
                z if z > 104.0 => add_to(&mut self.dazed.speed, scale(push, force * 1.6)),
                z if z < 58.0 => self.sunk.speed[0] -= (45.0 + 90.0 * strength) * felt,
                _ => {}
            }
            let body = if hit[2] < 58.0 { 0.35 } else { 1.0 };
            add_to(&mut self.shaken.speed, [push[0] * force * body, push[1] * force * body, spin * force * 0.8]);
            // Une rafale ne plie personne en deux.
            let cap = |v: &mut [f32; 3], most: f32| *v = v.map(|v| v.clamp(-most, most));
            cap(&mut self.shaken.speed, 9.0 * felt.max(1.0));
            cap(&mut self.dazed.speed, 11.0 * felt.max(1.0));
        }
        self.shaken.pull([0.0; 3], 13.0, 0.55, dt);
        self.dazed.pull([0.0; 3], 16.0, 0.5, dt);
        self.sunk.pull([0.0], 11.0, 0.75, dt);
        self.sunk.at[0] = self.sunk.at[0].clamp(-20.0, 3.0);

        let grounded = bearing.afoot && bearing.tuning.feet && self.falling < 0.12 && self.soles.iter().any(|sole| sole.found.is_some());
        self.afoot = (self.afoot + if grounded { dt } else { -dt } / 0.2).clamp(0.0, 1.0);
        let moving = flat / dt > 12.0;
        for sole in &mut self.soles {
            let (height, normal) = match sole.found {
                Some((z, normal)) if (z - feet[2]).abs() < STEP => (z - feet[2], normal),
                _ => (0.0, UP),
            };
            let ease = 1.0 - (-dt * if moving { 22.0 } else { 14.0 }).exp();
            sole.height += (height - sole.height) * ease;
            sole.normal = normalize(std::array::from_fn(|i| sole.normal[i] + (normal[i] - sole.normal[i]) * ease));
        }
        // Ce que les deux pieds ont en commun déplace tout le corps : un habitant marche sur le maillage
        // de navigation, qui passe de 4 à 17 unités au-dessus du trottoir à Freeside. Pour le reste,
        // le bassin descend jusqu'à ce que le pied le plus bas touche ; en marchant, à moitié : ce
        // pied est derrière, et la séquence le lève déjà.
        let (one, two) = (self.soles[0].height, self.soles[1].height);
        let (low, high) = (one.min(two), one.max(two));
        let common = if low > 0.0 { low } else { high.min(0.0) };
        let wanted = (common + (low - common) * if moving { 0.6 } else { 1.0 }).clamp(SINK.0, SINK.1);
        // En marche il suit la pente, pas chaque pas : à la vitesse du pied, il pompait de 4,5 unités
        // sur un sol caillouteux, plus que la marche du jeu elle-même.
        self.hips += (wanted - self.hips) * (1.0 - (-dt * if moving { 2.5 } else { 9.0 }).exp());

        let [vx, vy, _] = local(matrix, [self.velocity[0], self.velocity[1], 0.0]);
        let astray = match bearing.stride.filter(|_| moving && bearing.afoot && bearing.tuning.feet) {
            Some(stride) => {
                use std::f32::consts::{PI, TAU};
                let off = ((-vx).atan2(vy) - stride + PI).rem_euclid(TAU) - PI;
                // Plus loin, le corps recule ou change de pas : la séquence suivante est déjà en route.
                if off.abs() < 1.2 { off.clamp(-MOST_WARP, MOST_WARP) } else { 0.0 }
            }
            None => 0.0,
        };
        self.warp += (astray - self.warp) * (1.0 - (-dt * 9.0).exp());

        if let Some(reach) = &mut self.reach {
            reach.time += dt;
        }
        self.reach = self.reach.filter(|reach| !reach.over());
        if let Some((_, age)) = &mut self.aim {
            *age += dt;
        }
        self.aim = self.aim.filter(|&(_, age)| age < 0.4);
    }

    /// Corrige la pose composée du corps. `matrix` le pose dans le monde ; `dt` nul la corrige sans
    /// laisser passer de temps.
    pub fn apply(&mut self, body: &Anatomy, world: &mut [NifTransform], matrix: &Matrix, bearing: Bearing, dt: f32) {
        if dt > 0.0 {
            self.advance(matrix, bearing, dt);
        }
        let size = length([matrix[0][0], matrix[0][1], matrix[0][2]]).max(1e-3);
        if self.warp.abs() > 1e-3 {
            swing(world, &body.hips, &turned(UP, self.warp));
            let back = turned(UP, -self.warp / body.spine.len() as f32);
            body.spine.iter().for_each(|branch| swing(world, branch, &back));
        }
        let ankles = [0, 1].map(|side| world[body.legs[side].end[0]]);

        // Le corps d'un bloc, autour du sol, puis le buste.
        let [x, y] = self.lean.at;
        let tilt = x.hypot(y);
        if tilt > 1e-4 {
            let axis = normalize(cross(UP, [x, y, 0.0]));
            let hips = world[body.hips[0]].translation;
            let ground = [hips[0], hips[1], 0.0];
            about(world, &body.hips, ground, &turned(axis, tilt * TIPPING));
            for branch in &body.spine {
                swing(world, branch, &turned(axis, tilt * (1.0 - TIPPING) / body.spine.len() as f32));
            }
        }
        for (branches, spring) in [(&body.spine[..], &self.shaken), (std::slice::from_ref(&body.head), &self.dazed)] {
            let angle = length(spring.at);
            if angle > 1e-4 {
                let turn = turned(scale(spring.at, 1.0 / angle), angle.min(0.6) / branches.len() as f32);
                branches.iter().for_each(|branch| swing(world, branch, &turn));
            }
        }

        // Les pieds, sur le sol.
        let share = self.afoot;
        let drop = (self.hips / size + self.sunk.at[0]).clamp(SINK.0, SINK.1) * share;
        for &bone in &body.hips {
            world[bone].translation[2] += drop;
        }
        for (side, ankle) in ankles.into_iter().enumerate() {
            let sole = &mut self.soles[side];
            let [x, y, z] = ankle.translation;
            sole.at = point(matrix, [x, y, 0.0]);
            if dt > 0.0 {
                let was = sole.was.replace(sole.at).unwrap_or(sole.at);
                let [vx, vy, _] = scale(sub(sole.at, was), 1.0 / dt);
                // Le pied qui porte reste derrière le corps qui avance ; l'autre va deux fois plus vite que lui.
                let [bx, by, _] = self.velocity;
                let pace = bx.hypot(by);
                let bears = match pace > 12.0 {
                    true => (vx * bx + vy * by) / pace < 0.6 * pace,
                    false => vx.hypot(vy) < 40.0,
                };
                sole.hold(share > 0.5 && bears && z - body.ankle < BEARING, dt);
            }
            if share > 0.0 {
                let [dx, dy, _] = local(matrix, [sole.slide[0], sole.slide[1], 0.0]).map(|v| v / size * share);
                bend(world, &body.legs[side], [x + dx, y + dy, z + sole.height / size * share], [0.0, 1.0, 0.0]);
            }
            let planted = 1.0 - ((z - body.ankle) / LIFTED).clamp(0.0, 1.0);
            let slope = cross(UP, local(matrix, sole.normal));
            let steep = length(slope).clamp(0.0, 1.0).asin().min(ANKLE);
            let mut foot = ankle.rotation;
            if steep > 1e-3 {
                foot = combine(&turned(normalize(slope), steep * planted * share), foot);
            }
            orient(world, &body.legs[side].end, foot);
        }

        if let Some(reach) = self.reach {
            self.stretch(body, world, matrix, reach, bearing);
        }
    }

    /// La main vers ce qu'elle va toucher. L'autre, si la droite tient une arme.
    fn stretch(&self, body: &Anatomy, world: &mut [NifTransform], matrix: &Matrix, reach: Reach, bearing: Bearing) {
        let arm = &body.arms[usize::from(reach.right && !bearing.armed)];
        let base = [matrix[3][0], matrix[3][1], matrix[3][2]];
        let size = length([matrix[0][0], matrix[0][1], matrix[0][2]]).max(1e-3);
        let goal = scale(local(matrix, sub(reach.point, base)), 1.0 / size);
        let (shoulder, hand) = (world[arm.upper[0]].translation, world[arm.end[0]].translation);
        let span = length(sub(world[arm.lower[0]].translation, shoulder)) + length(sub(hand, world[arm.lower[0]].translation));
        let way = sub(goal, shoulder);
        let far = length(way);
        // Dans son dos, il ne se retourne pas pour si peu.
        if far < 1e-3 || way[1] < 0.2 * far {
            return;
        }
        // Trop loin, le bras se tend dans la direction ; le coude garde un pli.
        let goal: V3 = std::array::from_fn(|i| shoulder[i] + way[i] / far * far.min(span * 0.93));
        let weight = reach.weight();
        let target = std::array::from_fn(|i| hand[i] + (goal[i] - hand[i]) * weight);
        bend(world, arm, target, [0.0, -0.4, -1.0]);
    }
}

/// Plie un membre pour que son bout arrive en `target`. Le genou ou le coude garde le côté où la pose
/// l'avait mis ; `side` le donne quand le membre est droit.
fn bend(world: &mut [NifTransform], limb: &Limb, target: V3, side: V3) {
    let [root, joint, end] = [&limb.upper, &limb.lower, &limb.end].map(|branch| world[branch[0]].translation);
    let (upper, lower) = (length(sub(joint, root)), length(sub(end, joint)));
    let way = sub(target, root);
    if upper < 1e-3 || lower < 1e-3 || length(way) < 1e-3 {
        return;
    }
    let far = length(way).clamp((upper - lower).abs() + 0.1, (upper + lower) * 0.9995);
    let along = normalize(way);
    let across = |v: V3, axis: V3| {
        let depth = dot(v, axis);
        std::array::from_fn::<f32, 3, _>(|i| v[i] - axis[i] * depth)
    };
    // Le pli de la pose, mêlé au côté naturel à mesure que le membre se tend.
    let bent = across(sub(joint, root), normalize(sub(end, root)));
    let natural = normalize(across(side, along));
    let trust = (length(bent) / (0.08 * upper)).min(1.0);
    let pole = across(bent, along);
    let pole = normalize(std::array::from_fn(|i| pole[i] / length(bent).max(1e-3) * trust + natural[i] * (1.0 - trust)));
    let cos = ((upper * upper + far * far - lower * lower) / (2.0 * upper * far)).clamp(-1.0, 1.0);
    let sin = (1.0 - cos * cos).sqrt();
    let knee: V3 = std::array::from_fn(|i| root[i] + (along[i] * cos + pole[i] * sin) * upper);
    about(world, &limb.upper, root, &between(sub(joint, root), sub(knee, root)));
    let (joint, end) = (world[limb.lower[0]].translation, world[limb.end[0]].translation);
    let goal = std::array::from_fn(|i| root[i] + along[i] * far);
    about(world, &limb.lower, joint, &between(sub(end, joint), sub(goal, joint)));
}

/// Donne à une branche l'orientation `rotation`, sans la déplacer.
fn orient(world: &mut [NifTransform], branch: &Branch, rotation: [[f32; 3]; 3]) {
    let now = world[branch[0]];
    let back = NifTransform { translation: [0.0; 3], scale: 1.0, ..now }.inverse();
    let turn = NifTransform::combine(&NifTransform { rotation, ..NifTransform::identity() }, &back);
    about(world, branch, now.translation, &turn);
}

/// Tourne une branche sur l'articulation de son premier os.
fn swing(world: &mut [NifTransform], branch: &Branch, turn: &NifTransform) {
    about(world, branch, world[branch[0]].translation, turn);
}

/// Tourne une branche autour d'un point : `T(p) . R . T(-p)`.
fn about(world: &mut [NifTransform], branch: &Branch, pivot: V3, turn: &NifTransform) {
    let turn = about_point(pivot, turn);
    for &bone in branch {
        world[bone] = NifTransform::combine(&turn, &world[bone]);
    }
}

/// Une rotation posée sur un pivot.
pub(super) fn about_point(pivot: V3, turn: &NifTransform) -> NifTransform {
    NifTransform { translation: sub(pivot, turn.apply_point(pivot)), ..*turn }
}

fn combine(turn: &NifTransform, rotation: [[f32; 3]; 3]) -> [[f32; 3]; 3] {
    NifTransform::combine(turn, &NifTransform { rotation, ..NifTransform::identity() }).rotation
}

/// Une rotation autour d'un axe unitaire.
pub(super) fn turned(axis: V3, angle: f32) -> NifTransform {
    let (sin, cos) = (angle * 0.5).sin_cos();
    NifTransform::from_quaternion([cos, axis[0] * sin, axis[1] * sin, axis[2] * sin], [0.0; 3], 1.0)
}

/// La plus courte rotation qui mène une direction sur une autre.
fn between(from: V3, to: V3) -> NifTransform {
    let (from, to) = (normalize(from), normalize(to));
    let axis = cross(from, to);
    let half = 1.0 + dot(from, to);
    if half < 1e-4 {
        return NifTransform::identity();
    }
    NifTransform::from_quaternion([half, axis[0], axis[1], axis[2]], [0.0; 3], 1.0)
}

trait Then {
    fn then(&self, next: &NifTransform) -> NifTransform;
}

impl Then for NifTransform {
    /// `next` d'abord, puis celle-ci.
    fn then(&self, next: &NifTransform) -> NifTransform {
        NifTransform::combine(self, next)
    }
}

/// Un point du modèle, dans le monde.
fn point(matrix: &Matrix, p: V3) -> V3 {
    std::array::from_fn(|i| matrix[0][i] * p[0] + matrix[1][i] * p[1] + matrix[2][i] * p[2] + matrix[3][i])
}

/// Une direction du monde, dans le repère du modèle, sans changer sa longueur.
fn local(matrix: &Matrix, v: V3) -> V3 {
    std::array::from_fn(|axis| dot(normalize([matrix[axis][0], matrix[axis][1], matrix[axis][2]]), v))
}

fn sub(a: V3, b: V3) -> V3 {
    std::array::from_fn(|i| a[i] - b[i])
}

fn scale(v: V3, by: f32) -> V3 {
    v.map(|x| x * by)
}

fn add_to(v: &mut V3, more: V3) {
    for i in 0..3 {
        v[i] += more[i];
    }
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

fn normalize(v: V3) -> V3 {
    let length = length(v);
    if length > 1e-6 { scale(v, 1.0 / length) } else { UP }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::animation;
    use crate::render::world::Rig;
    use crate::vfs::VirtualFileSystem;

    const FRAME: f32 = 1.0 / 60.0;
    const PLACED: Matrix = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [500.0, -300.0, 40.0, 1.0]];
    const STANDING: Bearing = Bearing { afoot: true, armed: false, stride: None, tuning: Tuning { lean: 1.0, blows: 1.0, feet: true } };

    fn standing() -> (Rig, Vec<NifTransform>) {
        let vfs = VirtualFileSystem::mount(crate::vfs::installed_data()).unwrap();
        let rig = Rig::load(&vfs).unwrap();
        let pose = rig.skeleton.to_world(&animation::local_pose(&rig.skeleton, &rig.idle, rig.idle.start));
        (rig, pose)
    }

    /// Joue `seconds` sur un sol à ces hauteurs sous chaque pied, et rend la dernière pose.
    fn play(poise: &mut Poise, body: &Anatomy, pose: &[NifTransform], ground: Option<[f32; 2]>, seconds: f32) -> Vec<NifTransform> {
        let mut last = pose.to_vec();
        for _ in 0..(seconds / FRAME) as usize {
            poise.ground(ground.map(|heights| heights.map(|z| Some((PLACED[3][2] + z, UP)))));
            last = pose.to_vec();
            poise.apply(body, &mut last, &PLACED, STANDING, FRAME);
        }
        last
    }

    fn gap(a: &[NifTransform], b: &[NifTransform]) -> f32 {
        a.iter().zip(b).map(|(a, b)| length(sub(a.translation, b.translation))).fold(0.0, f32::max)
    }

    #[test]
    #[ignore = "nécessite les données Steam de Fallout New Vegas"]
    fn installed_body_keeps_the_game_pose_on_flat_ground() {
        let (rig, pose) = standing();
        let body = rig.anatomy.as_ref().expect("un homme se tient debout");
        let flat = play(&mut Poise::default(), body, &pose, Some([0.0; 2]), 1.0);
        assert!(gap(&flat, &pose) < 0.2, "{} unités d'écart", gap(&flat, &pose));
    }

    #[test]
    #[ignore = "nécessite les données Steam de Fallout New Vegas"]
    fn installed_feet_reach_a_step_without_stretching() {
        let (rig, pose) = standing();
        let body = rig.anatomy.as_ref().unwrap();
        for ground in [[0.0, 12.0], [-14.0, 0.0], [-8.0, 6.0], [-24.0, -20.0], [16.0, 18.0]] {
            let stood = play(&mut Poise::default(), body, &pose, Some(ground), 1.5);
            for (side, leg) in body.legs.iter().enumerate() {
                let [hip, knee, ankle] = [&leg.upper, &leg.lower, &leg.end].map(|b| b[0]);
                let z = |world: &[NifTransform]| world[ankle].translation[2];
                assert!((z(&stood) - z(&pose) - ground[side]).abs() < 0.8, "{ground:?} pied {side} : {}", z(&stood) - z(&pose));
                for (a, b) in [(hip, knee), (knee, ankle)] {
                    let span = |world: &[NifTransform]| length(sub(world[a].translation, world[b].translation));
                    assert!((span(&stood) - span(&pose)).abs() < 0.05, "un os ne s'allonge pas");
                }
                // Le genou plie vers l'avant.
                let [h, k, a] = [hip, knee, ankle].map(|b| stood[b].translation);
                assert!(k[1] > (h[1] + a[1]) * 0.5 - 0.5, "genou retourné : {k:?}");
            }
        }
    }

    #[test]
    #[ignore = "nécessite les données Steam de Fallout New Vegas"]
    fn installed_body_leans_then_settles_and_a_blow_fades() {
        let (rig, pose) = standing();
        let body = rig.anatomy.as_ref().unwrap();
        let head = body.head[0];
        let mut poise = Poise::default();
        let mut placed = PLACED;
        let mut run = |poise: &mut Poise, placed: &mut Matrix, speed: f32, seconds: f32| {
            let mut most = 0.0f32;
            let mut last = 0.0f32;
            for _ in 0..(seconds / FRAME) as usize {
                placed[3][1] += speed * FRAME;
                let mut world = pose.clone();
                poise.apply(body, &mut world, placed, STANDING, FRAME);
                last = world[head].translation[1] - pose[head].translation[1];
                most = if last.abs() > most.abs() { last } else { most };
            }
            (most, last)
        };
        run(&mut poise, &mut placed, 0.0, 0.2);
        let (most, last) = run(&mut poise, &mut placed, 370.0, 3.0);
        assert!((2.0..12.0).contains(&most) && last.abs() < 0.5, "départ : {most}, puis {last}");
        let (most, last) = run(&mut poise, &mut placed, 0.0, 3.0);
        assert!((-12.0..-2.0).contains(&most) && last.abs() < 0.5, "arrêt : {most}, puis {last}");

        poise.jolt([placed[3][0], placed[3][1] + 10.0, placed[3][2] + 90.0], [0.0, -1.0, 0.0], 1.0);
        let (most, last) = run(&mut poise, &mut placed, 0.0, 3.0);
        assert!((-25.0..-3.0).contains(&most) && last.abs() < 0.5, "coup : {most}, puis {last}");
    }

    #[test]
    #[ignore = "nécessite les données Steam de Fallout New Vegas"]
    fn installed_hand_touches_what_it_reaches_for() {
        let (rig, pose) = standing();
        let body = rig.anatomy.as_ref().unwrap();
        let mut poise = Poise::default();
        play(&mut poise, body, &pose, Some([0.0; 2]), 0.2);
        // À portée de bras : plus loin, la main se tend sans toucher.
        let shoulder = pose[body.arms[1].upper[0]].translation;
        let goal = [shoulder[0] - 4.0, shoulder[1] + 22.0, shoulder[2] - 14.0];
        poise.reach(point(&PLACED, goal), true);
        let mut best = f32::MAX;
        for _ in 0..60 {
            let world = play(&mut poise, body, &pose, Some([0.0; 2]), FRAME * 1.5);
            best = best.min(length(sub(world[body.arms[1].end[0]].translation, goal)));
        }
        assert!(best < 1.0, "la main reste à {best} unités");
        assert!(poise.reach.is_none(), "le geste finit");
    }

    /// Un tour de tête reste entier quand le buste y prend part.
    #[test]
    #[ignore = "nécessite les données Steam de Fallout New Vegas"]
    fn installed_gaze_turns_by_the_whole_angle() {
        let (rig, pose) = standing();
        let body = rig.anatomy.as_ref().unwrap();
        for shares in [RELAXED, ARMED] {
            let mut world = pose.clone();
            body.turn_gaze(&mut world, [0.8, 0.0], [1.0, 0.0, 0.0], shares);
            let head = body.head[0];
            let turn = NifTransform::combine(&NifTransform { scale: 1.0, ..world[head] }, &NifTransform { scale: 1.0, ..pose[head] }.inverse());
            let front = turn.apply_normal([0.0, 1.0, 0.0]);
            assert!(((-front[0]).atan2(front[1]) - 0.8).abs() < 0.02, "{front:?}");
        }
    }
    /// En biais, le jeu joue la marche avant ou le pas de côté, et le pied d'appui ripe sur le sol.
    #[test]
    #[ignore = "nécessite les données Steam de Fallout New Vegas"]
    fn installed_bearing_foot_does_not_skate() {
        use crate::game::animator::{Build, Group};
        let (rig, _) = standing();
        let body = rig.anatomy.as_ref().unwrap();
        let clip = rig.moves.get(Build::Male, Group::Forward).unwrap();
        let skate = |angle: f32, feet: bool| {
            let bearing = Bearing { stride: Some(0.0), tuning: Tuning { feet, ..Default::default() }, ..STANDING };
            let (mut poise, mut placed, mut last) = (Poise::default(), PLACED, [None::<V3>; 2]);
            let (mut slid, mut borne, mut jump) = (0.0f32, 0.0f32, 0.0f32);
            let mut was = [None::<V3>; 2];
            for frame in 0..360 {
                let time = frame as f32 * FRAME;
                placed[3][0] -= clip.pace * angle.sin() * FRAME;
                placed[3][1] += clip.pace * angle.cos() * FRAME;
                let at = clip.animation.start + time % clip.animation.duration();
                let mut world = rig.skeleton.to_world(&animation::local_pose(&rig.skeleton, &clip.animation, at));
                let natural = [0, 1].map(|side| world[body.legs[side].end[0]].translation);
                let low = [0, 1].map(|side| {
                    // Au sol, et retenu par lui dans la séquence elle-même : il y recule à l'allure du corps.
                    let back = was[side].map_or(0.0, |was: V3| (was[1] - natural[side][1]) / FRAME);
                    natural[side][2] - body.ankle < BEARING && back > clip.pace * 0.6
                });
                was = natural.map(Some);
                poise.ground(Some([Some((PLACED[3][2], UP)); 2]));
                poise.apply(body, &mut world, &placed, bearing, FRAME);
                for side in 0..2 {
                    let foot = point(&placed, world[body.legs[side].end[0]].translation);
                    if let Some(last) = last[side].filter(|_| time > 1.0) {
                        let moved = (foot[0] - last[0]).hypot(foot[1] - last[1]);
                        jump = jump.max(moved);
                        if low[side] {
                            (slid, borne) = (slid + moved, borne + FRAME);
                        }
                    }
                    last[side] = Some(foot);
                }
            }
            (slid / borne, jump)
        };
        for angle in [0.0, 0.4, 0.75] {
            let ((before, stride), (after, jump)) = (skate(angle, false), skate(angle, true));
            println!("biais {angle} : le pied d'appui glisse de {before:.1} puis {after:.1} u/s ; plus grand pas {stride:.1} puis {jump:.1}");
            assert!(after < 6.0 && after < before * 0.6, "biais {angle} : {before} puis {after}");
            assert!(jump < stride * 1.6, "biais {angle} : le pied saute, {stride} puis {jump}");
        }
    }

    /// Sur une pente ou des cailloux, la tête de quelqu'un qui marche à allure constante ne bouge pas
    /// plus que la séquence ne le veut, même à une cadence d'images irrégulière.
    #[test]
    #[ignore = "nécessite les données Steam de Fallout New Vegas"]
    fn installed_steady_walk_does_not_sway() {
        use crate::game::animator::{Build, Group};
        let (rig, _) = standing();
        let body = rig.anatomy.as_ref().unwrap();
        for (group, slope, rough, most) in [
            (Group::Idle, 0.3, 0.0, 0.8),
            (Group::Forward, 0.0, 0.0, 0.1),
            (Group::Forward, 0.3, 0.0, 1.2),
            (Group::Forward, 0.0, 2.0, 2.8),
            (Group::FastForward, 0.3, 0.0, 1.2),
        ] {
            let clip = rig.moves.get(Build::Male, group).unwrap();
            let height = |x: f32, y: f32| slope * y + rough * ((x * 0.13).sin() + (y * 0.17).sin());
            let normal = |x: f32, y: f32| {
                normalize([-rough * 0.13 * (x * 0.13).cos(), -slope - rough * 0.17 * (y * 0.17).cos(), 1.0])
            };
            let mut poise = Poise::default();
            let (mut time, mut y) = (0.0f32, 0.0f32);
            let (mut low, mut high) = ([f32::MAX; 3], [f32::MIN; 3]);
            for frame in 0..700 {
                let dt = [0.008, 0.016, 0.011, 0.021][frame % 4];
                time += dt;
                y += if group == Group::Idle { 0.0 } else { clip.pace * dt };
                let mut placed = PLACED;
                placed[3] = [0.0, y, height(0.0, y), 1.0];
                let at = clip.animation.start + time % clip.animation.duration();
                let mut world = rig.skeleton.to_world(&animation::local_pose(&rig.skeleton, &clip.animation, at));
                let head = world[body.head[0]].translation;
                let ground = poise.soles.map(|sole| Some((height(sole.at[0], sole.at[1]), normal(sole.at[0], sole.at[1]))));
                poise.ground(Some(ground));
                poise.apply(body, &mut world, &placed, STANDING, dt);
                if time > 3.0 {
                    let added = sub(world[body.head[0]].translation, head);
                    low = std::array::from_fn(|i| low[i].min(added[i]));
                    high = std::array::from_fn(|i| high[i].max(added[i]));
                }
            }
            let sway = sub(high, low);
            assert!(length(sway) < most, "{group:?}, pente {slope}, cailloux {rough} : {sway:?}");
        }
    }
}
