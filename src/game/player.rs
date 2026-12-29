//! Le personnage à la première personne : où sont ses pieds, ce qui l'y retient, et à quelle
//! vitesse il se déplace.
//!
//! Les vitesses ne sont pas inventées : elles viennent des `GMST` du plugin, comme dans le jeu
//! d'origine. La gravité, elle, n'y figure pas — c'est un réglage du monde Havok, et elle se
//! déduit de l'échelle du moteur (voir `UNITS_PER_METRE`).

use crate::formats::esm::EsmContents;
use crate::game::collision::CollisionWorld;

/// Combien d'unités du jeu font un mètre.
///
/// C'est l'échelle du monde Havok de Gamebryo : les corps rigides des `.nif` sont exprimés dans
/// une unité qui vaut très exactement 69,99 unités de jeu, et c'est elle qui relie les constantes
/// physiques réelles aux distances du plugin. Un humain d'1,80 m mesure donc environ 126 unités —
/// ce qui recoupe bien la taille des portes et des étages du décor.
pub const UNITS_PER_METRE: f32 = 69.99;

/// Hauteur des yeux au-dessus des pieds : 1,70 m à l'échelle du moteur.
const EYE_HEIGHT: f32 = 1.70 * UNITS_PER_METRE;

/// Hauteur du saut, en unités du jeu. Fallout 3 la publiait dans un `GMST` (`fJumpHeightMin`) que
/// New Vegas n'a pas conservé ; on garde sa valeur, qui donne le même saut mou et haut.
const JUMP_HEIGHT: f32 = 76.0;

/// Multiplicateur de course rapide. Celui-ci n'a aucun équivalent dans le jeu : c'est un confort
/// de moteur, pour traverser 500 000 unités de désert sans y passer la soirée.
const SPRINT_MULT: f32 = 3.0;

/// Rayon du corps : la demi-largeur d'épaules d'un adulte, 25 cm à l'échelle du moteur.
///
/// C'est le seul chiffre du personnage qui n'ait pas d'équivalent dans les données du jeu — la
/// capsule du joueur vit dans l'exécutable d'origine, pas dans le plugin. Le décor confirme qu'il
/// laisse le passage : le battant de `wastelandhomeextdoorint.nif` mesure 96 unités de large, sa
/// coque Havok 92, contre 35 pour le diamètre du personnage.
pub const BODY_RADIUS: f32 = 0.25 * UNITS_PER_METRE;

/// Hauteur du corps, du sol au sommet du crâne : les yeux sont dix centimètres plus bas.
pub const BODY_HEIGHT: f32 = EYE_HEIGHT + 0.10 * UNITS_PER_METRE;

/// Comment le point de vue se déplace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Marche au sol, soumise à la gravité.
    FirstPerson,
    /// Vol libre, sans gravité ni sol : le mode « god » de la touche `²`.
    God,
}

impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Mode::FirstPerson => "première personne",
            Mode::God => "god mode (vol libre)",
        }
    }
}

/// Les constantes de déplacement, telles que le jeu les déclare.
#[derive(Debug, Clone, Copy)]
pub struct Movement {
    /// Vitesse de marche, en unités par seconde (`fMoveBaseSpeed`).
    pub walk: f32,
    /// Vitesse de course (`fMoveBaseSpeed * fMoveRunMult`), le régime normal du joueur.
    pub run: f32,
    /// Accélération de la pesanteur, en unités par seconde carrée.
    pub gravity: f32,
    /// Vitesse verticale initiale d'un saut, calculée pour atteindre `JUMP_HEIGHT`.
    pub jump_speed: f32,
    pub eye_height: f32,
    /// Vitesse verticale du saut qui sort de l'eau : `fJumpSwimmingMult` fois la hauteur du saut.
    pub leap: f32,
}

impl Default for Movement {
    fn default() -> Self {
        Self::from_settings(&EsmContents::default())
    }
}

impl Movement {
    /// Lit les constantes dans les réglages du plugin, avec les valeurs de New Vegas en repli.
    pub fn from_settings(esm: &EsmContents) -> Self {
        let walk = esm.setting("fMoveBaseSpeed", 77.0).max(1.0);
        let gravity = 9.81 * UNITS_PER_METRE;
        Self {
            walk,
            run: walk * esm.setting("fMoveRunMult", 4.0).max(1.0),
            gravity,
            // Vitesse nécessaire pour culminer à `JUMP_HEIGHT` : v = racine(2 g h).
            jump_speed: (2.0 * gravity * JUMP_HEIGHT).sqrt(),
            eye_height: EYE_HEIGHT,
            leap: (2.0 * gravity * JUMP_HEIGHT * esm.setting("fJumpSwimmingMult", 2.0).clamp(0.5, 4.0)).sqrt(),
        }
    }
}

/// Ce que les touches demandent pour ce pas de simulation.
#[derive(Debug, Default, Clone, Copy)]
pub struct Input {
    /// Avancer (+1) ou reculer (-1), déjà normalisé avec `right` par l'appelant.
    pub forward: f32,
    /// Aller à droite (+1) ou à gauche (-1).
    pub right: f32,
    pub jump: bool,
    /// Course rapide (Maj).
    pub sprint: bool,
    /// Marche (Verr. Maj) : la vitesse lente du jeu, au lieu de la course par défaut.
    pub walk: bool,
    /// Part du pas passée en visée ou en garde, à l'allure de marche.
    pub raised: f32,
    /// Dans l'eau : monter (+1) ou descendre (-1).
    pub rise: f32,
    /// L'inclinaison du regard, en radians : sous l'eau, on nage où l'on regarde.
    pub pitch: f32,
    /// L'altitude de l'eau à la verticale du personnage, s'il y en a.
    pub water: Option<f32>,
}

/// La visée et la garde franchissent le seuil à mi-course. Compter la partie
/// du pas au-dessus du seuil, dans les deux sens, même à faible cadence.
pub fn raised_fraction(before: f32, after: f32) -> f32 {
    // Ranger l'arme la baisse d'un coup. Garder l'allure du début du pas.
    if after == 0.0 && before > 0.5 {
        return 1.0;
    }
    let low = before.min(after);
    let high = before.max(after);
    if high <= 0.5 { 0.0 } else if low >= 0.5 { 1.0 } else { (high - 0.5) / (high - low) }
}

impl Input {
    fn pace(&self, walk: f32, run: f32, boost: f32) -> f32 {
        if self.raised >= 1.0 {
            return walk;
        }
        let free = if self.walk { walk } else { run } * if self.sprint { boost } else { 1.0 };
        if self.raised == 0.0 { free } else { free + (walk - free) * self.raised }
    }
}

/// La nage. Le plugin n'a gardé aucun de ses réglages, hors la hauteur du saut : ces allures sont les
/// nôtres, en part de la course.
const SWIM_PACE: f32 = 0.5;
const SWIM_SLOW: f32 = 0.3;
const SWIM_HASTE: f32 = 1.6;
/// À quelle vitesse l'élan rejoint ce que demandent les touches, par seconde.
const SWIM_GRIP: f32 = 4.0;
/// Ce qui remonte un nageur immobile, en unités par seconde.
const BUOYANCY: f32 = 45.0;
/// L'œil d'un nageur en surface, au-dessus de l'eau.
const AFLOAT: f32 = 14.0;
/// L'eau à cette part de la hauteur des yeux fait perdre pied ; un peu moins haut, on le reprend.
const LOSES_FOOTING: f32 = 0.82;
const FINDS_FOOTING: f32 = 0.74;

/// Ce qui porte le personnage sous les pieds.
///
/// La distinction qui compte est entre les deux derniers. Dehors, sortir des cellules chargées
/// veut dire qu'on ne sait rien du sol : tomber serait tomber sans fin, donc on garde l'altitude.
/// Dans une pièce close, il n'y a pas davantage de relief — mais le plancher est là, sous la forme
/// d'un maillage comme un autre. Confondre les deux cas laissait le joueur flotter dans le saloon.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Ground {
    /// Le relief est connu ici, à cette altitude.
    Terrain(f32),
    /// Pas de relief, mais du décor solide : la gravité s'applique, la collision rattrape.
    Solid,
    /// Rien de chargé : le personnage conserve son altitude.
    Void,
}

/// Le personnage : sa position au sol et son état vertical.
pub struct Player {
    /// Position des pieds, en unités du jeu.
    pub feet: [f32; 3],
    /// Vitesse verticale, positive vers le haut.
    pub vertical_speed: f32,
    /// `true` quand les pieds touchent le sol — ce qui autorise le saut.
    pub on_ground: bool,
    pub mode: Mode,
    /// Il nage : l'eau le porte, et il va où il regarde.
    pub swimming: bool,
    drift: [f32; 3],
    /// Ce qui le projette, à l'horizontale.
    push: [f32; 2],
    /// La montée a commencé par un saut à pied, sans autre impulsion depuis.
    jumping: bool,
}

/// Ce que le sol retient par seconde de qui est projeté : il s'arrête en une demi-seconde.
const SCRAPE: f32 = 6.0;

impl Player {
    pub fn new(feet: [f32; 3], mode: Mode) -> Self {
        Self { feet, vertical_speed: 0.0, on_ground: false, mode, swimming: false, drift: [0.0; 3], push: [0.0; 2], jumping: false }
    }

    /// Position de la caméra : les yeux, au-dessus des pieds.
    pub fn eye(&self, movement: &Movement) -> [f32; 3] {
        [self.feet[0], self.feet[1], self.feet[2] + movement.eye_height]
    }

    /// Hauteur de l'œil assis, dès l'activation ou la reprise d'une partie.
    pub fn seated_eye(&self, movement: &Movement) -> [f32; 3] {
        [self.feet[0], self.feet[1], self.feet[2] + movement.eye_height * 0.62]
    }

    /// Passe en marche ou en vol libre.
    ///
    /// `eye` est la position actuelle de la caméra : en repassant en marche, le personnage
    /// reprend pied juste dessous, puis retombe si le sol est plus bas. Sans ça, quitter le vol
    /// libre à mi-hauteur téléporterait le point de vue là où il était avant de décoller.
    ///
    /// Renvoie `false` si le mode demandé était déjà le sien — la console s'en sert pour ne pas
    /// annoncer un changement qui n'a pas eu lieu.
    pub fn set_mode(&mut self, mode: Mode, eye: [f32; 3], movement: &Movement) -> bool {
        if self.mode == mode {
            return false;
        }
        self.mode = mode;
        self.jumping = false;
        self.swimming = false;
        self.feet = [eye[0], eye[1], eye[2] - movement.eye_height];
        self.vertical_speed = 0.0;
        self.on_ground = false;
        true
    }

    /// Dégage le personnage du décor solide et le pose dessus s'il y a lieu.
    ///
    /// Le relief ne suffit pas à choisir une altitude d'apparition : un plancher, une véranda ou
    /// une passerelle passent au-dessus du terrain qu'ils recouvrent, et y apparaître reviendrait
    /// à commencer la partie coincé entre les lattes. Renvoie de combien il a fallu le remonter.
    pub fn settle(&mut self, solid: &CollisionWorld) -> f32 {
        let contact = solid.resolve(self.feet, BODY_RADIUS, BODY_HEIGHT);
        let lift = contact.position[2] - self.feet[2];
        self.feet = contact.position;
        self.on_ground |= contact.grounded;
        lift
    }

    /// Lui fait passer une porte ouverte, avec tout son élan.
    pub fn carry(&mut self, seam: &crate::render::windows::Seam) {
        self.feet = seam.carry(self.feet);
        self.drift = seam.outward(self.drift);
        let [x, y, _] = seam.outward([self.push[0], self.push[1], 0.0]);
        self.push = [x, y];
    }

    /// Le projette à cette vitesse, en unités par seconde.
    pub fn throw(&mut self, velocity: [f32; 3]) {
        self.jumping = false;
        self.push = [velocity[0], velocity[1]];
        self.vertical_speed = self.vertical_speed.max(velocity[2]);
        self.on_ground = false;
    }

    /// Avance la simulation d'un pas et renvoie la nouvelle position des yeux.
    ///
    /// `solid` est le décor qui l'arrête — murs, rochers, meubles. Il passe **après** le relief :
    /// le terrain dit où est le sol, le décor a ensuite le dernier mot sur la position, car un
    /// plancher de bâtiment se trouve presque toujours au-dessus du terrain qu'il recouvre.
    pub fn step(
        &mut self,
        ground: Ground,
        solid: &CollisionWorld,
        yaw: f32,
        input: Input,
        movement: &Movement,
        dt: f32,
    ) -> [f32; 3] {
        let depth = input.water.filter(|_| ground != Ground::Void).map_or(0.0, |level| level - self.feet[2]);
        if !self.swimming && depth > movement.eye_height * LOSES_FOOTING && self.vertical_speed <= 0.0 {
            self.swimming = true;
            // Le plongeon s'amortit dans l'eau.
            self.drift = [0.0, 0.0, self.vertical_speed * 0.4];
        }
        if let (true, Some(level)) = (self.swimming && depth > 0.0, input.water) {
            self.jumping = false;
            return self.stroke(level, ground, solid, yaw, input, movement, dt);
        }
        self.swimming = false;

        // L'eau freine dès le genou.
        let wading = 1.0 - 0.4 * ((depth - 30.0) / 60.0).clamp(0.0, 1.0);
        let speed = input.pace(movement.walk, movement.run, SPRINT_MULT) * wading;

        // Le déplacement suit le lacet seul : lever les yeux vers le ciel ne doit pas faire
        // décoller, contrairement à la caméra libre qui avance dans l'axe du regard.
        let (sin_yaw, cos_yaw) = yaw.sin_cos();
        let dx = (cos_yaw * input.forward + sin_yaw * input.right) * speed * dt;
        let dy = (sin_yaw * input.forward - cos_yaw * input.right) * speed * dt;
        // Ne pas avancer d'abord à hauteur constante puis à la verticale.
        // Une diagonale qui franchit une pente ne la touche pas forcément.
        let standing = self.on_ground;
        let lift = input.jump && standing;
        self.jumping = lift || (self.jumping && !standing && self.vertical_speed > 0.);
        let mut follow = standing && !lift;
        self.vertical_speed = match ground {
            Ground::Void => 0.0,
            _ => (if lift { movement.jump_speed } else { self.vertical_speed }) - movement.gravity * dt,
        };
        let mut dz = self.vertical_speed * dt;
        // Pendant la montée d'un saut, employer la vitesse moyenne du pas.
        // Celle de fin de pas raccourcit le saut, surtout à basse cadence.
        if self.jumping && ground != Ground::Void {
            dz += 0.5 * movement.gravity * dt * dt;
        }
        // Une unité de marge pour l'arrondi des coordonnées loin de l'origine.
        const STRIDE: f32 = BODY_RADIUS - 1.;
        // La poussée suit la chute ou le saut. Conserver les arrondis des
        // anciennes impulsions libres, même aux grandes coordonnées.
        let far = self.push[0].hypot(self.push[1]) * dt;
        let from = [self.feet[0] + dx, self.feet[1] + dy];
        let mut end = from;
        if far >= 1e-3 {
            let count = (far / (BODY_RADIUS * 0.5)).ceil().min(64.);
            for _ in 0..count as u32 {
                for k in 0..2 {
                    end[k] += self.push[k] * dt / count;
                }
            }
        }
        let recoil = [end[0] - from[0], end[1] - from[1]];
        let (dx, dy) = (dx + recoil[0], dy + recoil[1]);
        let distance2 = dx * dx + dy * dy + dz * dz;
        let steps = if distance2 >= STRIDE * STRIDE && solid.body_count() != 0 {
            1 + (distance2.sqrt() / STRIDE).min(63.) as u32
        } else {
            1
        };
        let start = self.feet;
        let mut origin = start;
        for i in 1..=steps {
            // N'ajouter à l'origine que les corrections dues aux contacts.
            // Le dernier pas reste exact même pour les longues chutes.
            let t = i as f32 / steps as f32;
            self.feet = [origin[0] + dx * t, origin[1] + dy * t, origin[2] + dz * t];
            if i == steps {
                if far >= 1e-3 {
                    for k in 0..2 {
                        self.feet[k] = end[k] + (origin[k] - start[k]);
                    }
                }
                self.on_ground = false;
                if let Ground::Terrain(height) = ground
                    && self.feet[2] <= height
                {
                    self.feet[2] = height;
                    self.vertical_speed = 0.;
                    self.on_ground = true;
                }
            } else if let Ground::Terrain(height) = ground {
                // Ne pas heurter un obstacle enfoui pendant la chute. La
                // hauteur relevée au départ ne doit pas non plus nous soulever.
                self.feet[2] = self.feet[2].max(height.min(start[2]));
            }
            let contact = solid.resolve(self.feet, BODY_RADIUS, BODY_HEIGHT);
            for k in 0..3 {
                origin[k] += contact.position[k] - self.feet[k];
            }
            self.feet = contact.position;
            if self.vertical_speed > 0. && contact.ceiling {
                // Il reste éventuellement à glisser sous le plafond.
                self.vertical_speed = 0.;
                origin[2] = self.feet[2];
                dz = 0.;
            } else if i < steps && contact.grounded && self.vertical_speed < -movement.gravity * dt {
                // S'il quitte le bord avant la fin du pas, le joueur retombe
                // avec la seule gravité du temps restant après le choc.
                follow = true;
                self.vertical_speed = -movement.gravity * dt * (1. - t);
                dz = self.vertical_speed * dt;
                origin[2] = self.feet[2] - dz * t;
            } else if i < steps && follow && self.vertical_speed < 0. && !contact.grounded {
                // Suivre également la rampe si l'appui vient d’être retrouvé.
                // Une rampe peut descendre de plus d'un rayon en une image,
                // même si chaque pas a toujours un appui à portée des pieds.
                let [x, y, z] = self.feet;
                let bottom = z - STRIDE;
                let floor = if let Ground::Terrain(h) = ground { h.max(bottom) } else { bottom };
                if floor < z && let Some(h) = solid.support([x, y, bottom], BODY_RADIUS)
                    && floor < h && h <= z
                {
                    origin[2] += h - z;
                }
            } else if i == steps && contact.grounded && self.vertical_speed <= 0. {
                self.on_ground = true;
                self.vertical_speed = 0.;
            }
        }

        if far >= 1e-3 {
            let grip = if standing { (1. - SCRAPE * dt).max(0.) } else { 1. };
            for k in 0..2 {
                // Un mur peut freiner la poussée, jamais l'inverser ni la renforcer.
                let d = recoil[k];
                let kept = (d + (origin[k] - start[k])).clamp(d.min(0.), d.max(0.));
                let next = kept / dt * grip;
                // À grande coordonnée, l’arrondi peut annuler le freinage.
                self.push[k] = if standing && next.abs() >= self.push[k].abs() {
                    self.push[k] * grip
                } else {
                    next
                };
            }
        }

        // L'appui précédent ne donne pas droit à un saut depuis le vide.
        // Mais si la pente continue sous les pieds, la suivre en descente.
        if follow && self.vertical_speed < 0. {
            let [x, y, z] = self.feet;
            let bottom = z - STRIDE;
            let height = match ground {
                Ground::Terrain(h) if h >= z => Some(h),
                Ground::Terrain(h) if bottom < h => solid.land_support(self.feet, h, BODY_RADIUS),
                _ => solid.support([x, y, bottom], BODY_RADIUS),
            };
            // Deux sondes du même plan peuvent différer d’un arrondi.
            // Garder l’appui déjà acquis, sans remonter le personnage.
            if let Some(height) = height && bottom < height
                && (height <= z || standing && height - z <= CollisionWorld::SUPPORT_EPSILON)
            {
                self.feet[2] = height.min(z);
                self.vertical_speed = 0.;
                self.on_ground = true;
            }
        }

        self.jumping &= self.vertical_speed > 0.;
        self.eye(movement)
    }

    /// Un pas de nage, sous une eau à l'altitude `level`.
    #[allow(clippy::too_many_arguments)]
    fn stroke(
        &mut self, level: f32, ground: Ground, solid: &CollisionWorld, yaw: f32, input: Input, movement: &Movement, dt: f32,
    ) -> [f32; 3] {
        // La nage a pris le relais. Ne pas rejouer le choc en reprenant pied.
        self.push = [0.; 2];
        let highest = level - (movement.eye_height - AFLOAT);
        let surfaced = self.feet[2] > highest - 4.0;
        let (sin_yaw, cos_yaw) = yaw.sin_cos();
        let (mut sin_pitch, mut cos_pitch) = input.pitch.sin_cos();
        // En surface, on y reste tant qu'on ne regarde pas franchement vers le bas.
        if surfaced && sin_pitch > -0.35 {
            (sin_pitch, cos_pitch) = (0.0, 1.0);
        }
        let ahead = cos_pitch * input.forward;
        let mut way = [
            cos_yaw * ahead + sin_yaw * input.right,
            sin_yaw * ahead - cos_yaw * input.right,
            sin_pitch * input.forward + input.rise,
        ];
        let length = way.iter().map(|v| v * v).sum::<f32>().sqrt();
        let pace = input.pace(movement.run * SWIM_SLOW, movement.run * SWIM_PACE, SWIM_HASTE);
        way = way.map(|v| v / length.max(1.0) * pace);
        if length < 0.01 {
            way[2] = BUOYANCY;
        }
        if surfaced && way[2] >= 0.0 {
            way[2] = (highest - self.feet[2]) * 4.0;
        }
        let grip = (SWIM_GRIP * dt).min(1.0);
        let before = self.feet;
        for axis in 0..3 {
            self.drift[axis] += (way[axis] - self.drift[axis]) * grip;
            self.feet[axis] += self.drift[axis] * dt;
        }
        self.feet[2] = self.feet[2].min(highest.max(before[2]));

        let mut footing = false;
        if let Ground::Terrain(altitude) = ground
            && self.feet[2] <= altitude
        {
            self.feet[2] = altitude;
            footing = true;
        }
        // Une chute garde une partie de sa vitesse sous l'eau. Comme à pied,
        // intercaler des contacts avant de passer de l'autre côté d'une dalle.
        let goal = self.feet;
        let mut delta = [0, 1, 2].map(|k| goal[k] - before[k]);
        // Le rattrapage d'un sol plus haut ne traverse pas le décor enfoui.
        if footing && delta[2] > 0. {
            delta[2] = 0.;
        }
        const STRIDE: f32 = BODY_RADIUS - 1.;
        let distance2 = delta.iter().map(|d| d * d).sum::<f32>();
        if distance2 >= STRIDE * STRIDE && solid.body_count() != 0 {
            let steps = 1 + (distance2.sqrt() / STRIDE).min(63.) as u32;
            for left in (1..steps).rev() {
                // Seule la correction déplace la destination, sans cumuler les arrondis.
                let t = left as f32 / steps as f32;
                let at = [0, 1, 2].map(|k| self.feet[k] - delta[k] * t);
                let held = solid.resolve(at, BODY_RADIUS, BODY_HEIGHT);
                for k in 0..3 {
                    self.feet[k] += held.position[k] - at[k];
                }
            }
        }
        let contact = solid.resolve(self.feet, BODY_RADIUS, BODY_HEIGHT);
        let pushed = (contact.position[0] - goal[0]).hypot(contact.position[1] - goal[1]);
        self.feet = contact.position;
        footing |= contact.grounded;
        if footing {
            self.drift[2] = self.drift[2].max(0.0);
        }
        (self.vertical_speed, self.on_ground) = (0.0, false);
        // Contre un ponton ou une berge raide, Espace hisse hors de l'eau.
        if surfaced && input.rise > 0.0 && (pushed > 0.2 || footing) {
            (self.swimming, self.vertical_speed) = (false, movement.leap);
        } else if footing && level - self.feet[2] < movement.eye_height * FINDS_FOOTING {
            (self.swimming, self.on_ground) = (false, true);
        }
        self.eye(movement)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DT: f32 = 1.0 / 60.0;

    /// Un décor posé droit, sans rotation.
    const IDENTITY: [[f32; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

    /// Un marcheur, ses constantes, et un monde sans rien de solide : la plupart de ces essais
    /// ne portent que sur la gravité et le clavier.
    fn walker(z: f32) -> (Player, Movement, CollisionWorld) {
        (
            Player::new([0.0, 0.0, z], Mode::FirstPerson),
            Movement::default(),
            CollisionWorld::default(),
        )
    }

    #[test]
    fn falling_onto_terrain_does_not_hit_a_buried_wall() {
        let (mut player, movement, mut solid) = walker(8.);
        let wall = [[20., -256., -1.], [20., 256., -1.], [20., 0., -256.]];
        let id = solid.add_shape(&wall, &[[0, 1, 2]]).unwrap();
        solid.place(id, [0.; 3], IDENTITY, 1.);
        let dt = 0.1;
        player.vertical_speed = -900. + movement.gravity * dt;
        player.step(Ground::Terrain(0.), &solid, 0., Input { forward: 1., ..Input::default() }, &movement, dt);
        assert!(player.on_ground && player.vertical_speed == 0.);
        assert_eq!(player.feet, [movement.run * dt, 0., 0.]);
    }

    /// Le personnage lâché en l'air doit se poser sur le sol, et y rester.
    #[test]
    fn falls_onto_the_ground_and_stays_there() {
        let (mut player, movement, solid) = walker(500.0);
        for _ in 0..120 {
            player.step(Ground::Terrain(100.0), &solid, 0.0, Input::default(), &movement, DT);
        }
        assert!(player.on_ground, "le personnage doit avoir atterri");
        assert!((player.feet[2] - 100.0).abs() < 1e-3, "altitude {}", player.feet[2]);
        assert_eq!(player.vertical_speed, 0.0);
    }

    /// Un saut doit culminer à peu près à la hauteur annoncée. La marge tient au pas de temps
    /// discret : le sommet tombe rarement pile sur une image.
    /// Projeté, on s'arrête : ni glissade sans fin, ni arrêt net.
    #[test]
    fn a_thrown_player_flies_then_stops() {
        let (mut player, movement, solid) = walker(0.0);
        player.throw([400.0, 0.0, 140.0]);
        let mut go = |frames: u32| {
            for _ in 0..frames {
                player.step(Ground::Terrain(0.0), &solid, 0.0, Input::default(), &movement, DT);
            }
            player.feet[0]
        };
        let landed = go(120);
        assert!((60.0..500.0).contains(&landed), "{landed}");
        assert!(go(60) - landed < 1.0);
    }

    #[test]
    fn a_vertical_blow_ends_the_running_jump() {
        let (mut player, movement, solid) = walker(0.);
        player.on_ground = true;
        let dt = 1. / 30.;
        let jump = Input { jump: true, ..Input::default() };
        player.step(Ground::Terrain(0.), &solid, 0., jump, &movement, dt);
        // Une poussée purement verticale peut avoir la vitesse d'un saut.
        player.throw([0., 0., movement.jump_speed]);
        let z = player.feet[2];
        player.step(Ground::Terrain(0.), &solid, 0., Input::default(), &movement, dt);
        assert_eq!(player.feet[2], z + (movement.jump_speed - movement.gravity * dt) * dt);
    }

    #[test]
    fn a_leap_out_of_water_keeps_the_swimming_impulse() {
        let (mut player, movement, solid) = walker(0.);
        player.swimming = true;
        let level = movement.eye_height - AFLOAT;
        let rise = Input { rise: 1., water: Some(level), ..Input::default() };
        let dt = 1. / 30.;
        player.step(Ground::Terrain(0.), &solid, 0., rise, &movement, dt);
        assert!(!player.swimming && player.vertical_speed == movement.leap);
        player.step(Ground::Terrain(0.), &solid, 0., Input::default(), &movement, dt);
        assert_eq!(player.feet[2], (movement.leap - movement.gravity * dt) * dt);
    }

    #[test]
    fn a_running_jump_reaches_the_same_ledge_on_slow_and_fast_frames() {
        for h in [90., 98.] {
            // Le bout arrondi du corps peut finir de franchir le premier bord.
            let ledge = [
                [160., -256., 0.], [160., 256., 0.], [160., 256., h], [160., -256., h],
                [672., -256., h], [672., 256., h],
            ];
            let mut solid = CollisionWorld::default();
            let id = solid.add_shape(&ledge, &[[0, 1, 2], [0, 2, 3], [3, 2, 5], [3, 5, 4]]).unwrap();
            solid.place(id, [0.; 3], IDENTITY, 1.);
            for fps in [30, 60, 90, 120, 144, 240] {
                let (mut player, movement, _) = walker(0.);
                player.on_ground = true;
                for i in 0..fps {
                    let go = Input { forward: 1., jump: i == 0, ..Input::default() };
                    player.step(Ground::Terrain(0.), &solid, 0., go, &movement, 1. / fps as f32);
                }
                let [x, _, z] = player.feet;
                let reached = x > 160. + BODY_RADIUS && (z - h).abs() < 0.01;
                assert!(player.on_ground && reached == (h == 90.), "{fps} Hz, bord à {h}, pieds {:?}", player.feet);
            }
        }
    }

    #[test]
    fn a_jump_reaches_about_its_nominal_height() {
        let (mut player, movement, solid) = walker(0.0);
        player.step(Ground::Terrain(0.0), &solid, 0.0, Input::default(), &movement, DT);
        assert!(player.on_ground);

        let jump = Input { jump: true, ..Input::default() };
        let mut apex: f32 = 0.0;
        player.step(Ground::Terrain(0.0), &solid, 0.0, jump, &movement, DT);
        for _ in 0..200 {
            player.step(Ground::Terrain(0.0), &solid, 0.0, Input::default(), &movement, DT);
            apex = apex.max(player.feet[2]);
        }
        assert!((apex - JUMP_HEIGHT).abs() < 5.0, "sommet du saut à {apex}");
        assert!(player.on_ground, "le saut doit retomber");
    }

    /// Dans une pièce close il n'y a pas de relief, et le personnage doit quand même tomber : son
    /// plancher est un maillage, et c'est la collision qui l'arrête. Confondre ce cas avec « rien
    /// n'est chargé » le laissait flotter à mi-hauteur du Prospector Saloon.
    #[test]
    fn without_terrain_but_over_solid_ground_one_still_falls() {
        let (mut player, movement, solid) = walker(500.0);
        for _ in 0..30 {
            player.step(Ground::Solid, &solid, 0.0, Input::default(), &movement, DT);
        }
        assert!(player.feet[2] < 500.0, "altitude {} : la gravité doit s'appliquer", player.feet[2]);
        assert!(player.vertical_speed < 0.0, "il doit être en train de tomber");
    }

    /// Hors des cellules chargées, en revanche, on ne sait rien du sol : tomber serait tomber sans
    /// fin. Le personnage garde alors son altitude.
    #[test]
    fn with_nothing_loaded_one_keeps_ones_altitude() {
        let (mut player, movement, solid) = walker(500.0);
        for _ in 0..30 {
            player.step(Ground::Void, &solid, 0.0, Input::default(), &movement, DT);
        }
        assert_eq!(player.feet[2], 500.0);
        assert_eq!(player.vertical_speed, 0.0);
    }

    /// Sauter n'est possible qu'appuyé sur le sol : sinon on monte indéfiniment en gardant la
    /// touche enfoncée.
    #[test]
    fn cannot_jump_while_airborne() {
        let (mut player, movement, solid) = walker(1000.0);
        let jump = Input { jump: true, ..Input::default() };
        for _ in 0..30 {
            player.step(Ground::Terrain(0.0), &solid, 0.0, jump, &movement, DT);
        }
        assert!(player.feet[2] < 1000.0, "altitude {}", player.feet[2]);
    }

    #[test]
    fn dropping_off_an_edge_does_not_allow_a_second_takeoff() {
        let (mut player, movement, solid) = walker(256.);
        player.step(Ground::Terrain(256.), &solid, 0., Input::default(), &movement, DT);
        assert!(player.on_ground);
        for _ in 0..15 {
            player.step(Ground::Terrain(0.), &solid, 0., Input::default(), &movement, DT);
        }
        let falling = player.vertical_speed;
        assert!(falling < 0.);
        player.step(Ground::Terrain(0.), &solid, 0., Input { jump: true, ..Input::default() }, &movement, DT);
        assert!(player.vertical_speed < falling && !player.on_ground, "saut dans le vide");
    }

    #[test]
    fn a_landing_mid_stride_follows_the_rest_of_the_ramp() {
        let (mut player, movement, mut solid) = walker(BODY_RADIUS * 0.25 + 1.);
        let ramp = [[-512., -512., 384.], [512., -512., -384.], [0., 512., 0.]];
        let id = solid.add_shape(&ramp, &[[0, 1, 2]]).unwrap();
        solid.place(id, [0.; 3], IDENTITY, 1.);
        player.vertical_speed = -1440.;
        let run = Input { forward: 1., sprint: true, ..Input::default() };
        // Il touche la rampe dès le premier des quatre sous-pas.
        player.step(Ground::Solid, &solid, 0., run, &movement, 1. / 30.);
        let z = BODY_RADIUS * 0.25 - 0.75 * player.feet[0];
        assert!((player.feet[2] - z).abs() < 0.01 && player.on_ground, "{:?} au lieu de {z}", player.feet);
        player.step(Ground::Solid, &solid, 0., Input { jump: true, ..run }, &movement, 1. / 30.);
        assert!(player.vertical_speed > 0. && !player.on_ground);
    }

    #[test]
    fn sprinting_down_a_continuous_ramp_keeps_the_next_jump() {
        let (mut player, movement, mut solid) = walker(BODY_RADIUS * 0.25);
        let ramp = [[-512., -512., 384.], [512., -512., -384.], [0., 512., 0.]];
        let id = solid.add_shape(&ramp, &[[0, 1, 2]]).unwrap();
        solid.place(id, [0.; 3], IDENTITY, 1.);
        let dt = 1. / 30.;
        let run = Input { forward: 1., sprint: true, ..Input::default() };
        player.step(Ground::Solid, &solid, 0., Input::default(), &movement, dt);
        assert!(player.on_ground);
        player.step(Ground::Solid, &solid, 0., run, &movement, dt);
        // À 30 Hz, deux pas de 15,4 unités descendent chacun de 11,55.
        let z = BODY_RADIUS * 0.25 - 0.75 * player.feet[0];
        assert!((player.feet[2] - z).abs() < 0.01 && player.on_ground, "{:?} au lieu de {z}", player.feet);
        player.step(Ground::Solid, &solid, 0., Input { jump: true, ..run }, &movement, dt);
        assert!(player.vertical_speed > 0. && !player.on_ground);
    }

    #[test]
    fn inching_down_a_ramp_keeps_its_footing() {
        let (mut player, movement, mut solid) = walker(BODY_RADIUS * (1.25_f32.sqrt() - 1.));
        let ramp = [[-512., -512., 256.], [512., -512., -256.], [0., 512., 0.]];
        let id = solid.add_shape(&ramp, &[[0, 1, 2]]).unwrap();
        solid.place(id, [0.; 3], IDENTITY, 1.);
        let dt = 1. / 144.;
        player.step(Ground::Solid, &solid, 0., Input::default(), &movement, dt);
        assert!(player.on_ground);
        // La pente descend autant que la gravité fait baisser les pieds.
        let forward = 2. * movement.gravity * dt / movement.run;
        let creep = Input { forward, ..Input::default() };
        for _ in 0..144 {
            player.step(Ground::Solid, &solid, 0., creep, &movement, dt);
            assert!(player.on_ground, "appui perdu à {:?}", player.feet);
        }
        assert!(player.feet[0] > 9.);
    }

    #[test]
    fn one_press_jumps_while_running_downhill() {
        for sprint in [false, true] {
            for mesh in [false, true] {
                let (mut player, movement, mut solid) = walker(0.);
                if mesh {
                    let ramp = [[-500., -500., 50.], [500., -500., -50.], [0., 500., 0.]];
                    let id = solid.add_shape(&ramp, &[[0, 1, 2]]).unwrap();
                    solid.place(id, [0.; 3], IDENTITY, 1.);
                }
                let step = |p: &mut Player, forward, jump| {
                    let g = if mesh { Ground::Solid } else { Ground::Terrain(-0.1 * p.feet[0]) };
                    p.step(g, &solid, 0., Input { forward, jump, sprint, ..Input::default() }, &movement, DT);
                };
                step(&mut player, 0., false);
                assert!(player.on_ground);
                step(&mut player, 1., false);
                step(&mut player, 1., false);
                step(&mut player, 1., true);
                assert!(player.vertical_speed > 0., "saut perdu en descente, sprint {sprint} sol maillé {mesh}");
            }
        }
    }

    #[test]
    fn a_slightly_overhanging_wall_does_not_cancel_a_jump() {
        let (mut player, movement, mut solid) = walker(0.);
        // X = -Z / 64. La capsule doit glisser le long de la paroi.
        let wall = [[4., -512., -256.], [4., 512., -256.], [-8., 0., 512.]];
        let id = solid.add_shape(&wall, &[[0, 1, 2]]).unwrap();
        solid.place(id, [0.; 3], IDENTITY, 1.);
        player.feet[0] = -20.;
        player.on_ground = true;
        let dt = 1. / 60.;
        let input = Input { forward: 1., jump: true, ..Input::default() };
        player.step(Ground::Terrain(0.), &solid, 0., input, &movement, dt);
        assert!(player.feet[0] < -BODY_RADIUS, "la paroi a été traversée");
        assert!(player.vertical_speed > 0. && !player.on_ground, "saut coupé à {:?}", player.feet);
        for _ in 0..15 {
            player.step(Ground::Terrain(0.), &solid, 0., Input::default(), &movement, dt);
        }
        assert!(player.feet[2] > 45., "hauteur atteinte après le saut {}", player.feet[2]);
    }

    #[test]
    fn a_side_panel_cannot_hide_a_support_in_the_same_shape() {
        for joined in [false, true] {
            let (mut player, movement, mut solid) = walker(0.);
            let b = -BODY_RADIUS * (2.0_f32.sqrt() - 1.);
            // La rampe porte les pieds à z = -x. La tablette latérale
            // ne touche que la sonde enfoncée, jamais le joueur à l'arrivée.
            let mesh = [
                [-256., -256., 256. + b], [256., -256., b - 256.], [0., 256., b],
                [-256., 5.5, -3.25], [256., 5.5, -3.25], [0., 128., -3.25],
            ];
            let faces = [[0, 1, 2], [3, 4, 5]];
            for part in faces.chunks(if joined { 2 } else { 1 }) {
                let id = solid.add_shape(&mesh, part).unwrap();
                solid.place(id, [0.; 3], IDENTITY, 1.);
            }
            player.on_ground = true;
            let dt = 4. / movement.run;
            player.step(Ground::Solid, &solid, 0., Input { forward: 1., ..Input::default() }, &movement, dt);
            assert!(player.on_ground && (player.feet[2] + 4.).abs() < 0.01,
                "même coque={joined}, pieds {:?}, appui {}", player.feet, player.on_ground);
        }
    }

    #[test]
    fn stepping_down_a_low_sill_keeps_the_next_jump() {
        for (slope, from, dt) in [(0.0f32, 0., DT), (-0.5, 1.5, 1. / 30.)] {
            let start = 4. + slope * from + BODY_RADIUS * ((1. + slope * slope).sqrt() - 1.);
            let (mut player, movement, mut solid) = walker(start);
            player.feet[0] = from;
            let step = [
                [0., -64., 4.], [0., 64., 4.], [-128., 0., 4. - 128. * slope],
                [0., -64., 0.], [128., 0., 128. * slope], [0., 64., 0.],
            ];
            let id = solid.add_shape(&step, &[[0, 1, 2], [3, 4, 5], [0, 3, 5], [0, 5, 1]]).unwrap();
            solid.place(id, [0.; 3], IDENTITY, 1.);
            player.step(Ground::Solid, &solid, 0., Input::default(), &movement, dt);
            assert!(player.on_ground);
            player.step(Ground::Solid, &solid, 0., Input { forward: 1., ..Input::default() }, &movement, dt);
            // Le pied roule sur l'arête avant d'atteindre la dalle du bas.
            let x = from + movement.run * dt;
            let z = 4. + (BODY_RADIUS * BODY_RADIUS - x * x).sqrt() - BODY_RADIUS;
            assert!(player.on_ground && (player.feet[2] - z).abs() < 0.01, "{:?} au lieu de {z}", player.feet);
            player.step(Ground::Solid, &solid, 0., Input { jump: true, ..Input::default() }, &movement, dt);
            assert!(player.vertical_speed > 0.);
        }
    }

    #[test]
    fn falling_past_a_steep_edge_does_not_snap_through_it_to_the_land() {
        let (mut player, movement, mut solid) = walker(12.);
        player.feet[0] = 13. - movement.run * SPRINT_MULT * DT;
        let edge = [[0., -64., 12.], [0., 64., 12.], [-128., 0., 12.], [0., -64., 0.], [0., 64., 0.]];
        let id = solid.add_shape(&edge, &[[0, 1, 2], [0, 3, 4], [0, 4, 1]]).unwrap();
        solid.place(id, [0.; 3], IDENTITY, 1.);
        let terrain = Ground::Terrain(0.);
        player.step(terrain, &solid, 0., Input::default(), &movement, DT);
        assert!(player.on_ground);
        let run = Input { forward: 1., sprint: true, ..Input::default() };
        player.step(terrain, &solid, 0., run, &movement, DT);
        assert!(!player.on_ground && player.vertical_speed < 0.);
        assert!(player.feet[2] > 11. && player.feet[2] < 12.);
        player.step(terrain, &solid, 0., Input::default(), &movement, DT);
        assert!((player.feet[0] - 13.).abs() < 0.01);
    }

    #[test]
    fn a_clear_diagonal_keeps_its_endpoint_above_a_ramp_and_below_a_roof() {
        for sign in [1., -1.] {
            let (mut player, movement, mut solid) = walker(0.);
            let plane = [[-512., -512., -256. * sign], [512., -512., 256. * sign], [0., 512., 0.]];
            let id = solid.add_shape(&plane, &[[0, 1, 2]]).unwrap();
            solid.place(id, [0.; 3], IDENTITY, 1.);
            // Le joueur commence à une unité de l'appui ou du plafond et
            // s'en éloigne tout le long de la diagonale, sans jamais le toucher.
            let dt = 1. / 24.;
            let gap = BODY_RADIUS * (1.25_f32.sqrt() - 1.) + 1.;
            let z = if sign > 0. { gap } else { -BODY_HEIGHT - gap };
            player.feet[2] = z;
            player.vertical_speed = 12. * sign / dt + movement.gravity * dt;
            player.step(Ground::Solid, &solid, 0., Input { forward: 1., ..Input::default() }, &movement, dt);
            assert!((player.feet[0] - movement.run * dt).abs() < 0.01, "déviation en X {:?}", player.feet);
            assert!((player.feet[2] - z - 12. * sign).abs() < 0.01, "déviation en Z {:?}", player.feet);
            assert!(!player.on_ground && player.vertical_speed * sign > 0.);
        }
    }

    #[test]
    fn a_falling_push_clears_the_front_and_lands_on_the_crate() {
        let (mut player, movement, mut solid) = walker(60.);
        let vertices = [
            [0., -128., -32.], [0., 128., -32.], [0., 128., 18.],
            [0., -128., 18.], [128., -128., 18.], [128., 128., 18.],
        ];
        let id = solid.add_shape(&vertices, &[[0, 1, 2], [0, 2, 3], [3, 2, 5], [3, 5, 4]]).unwrap();
        solid.place(id, [0.; 3], IDENTITY, 1.);
        player.feet[0] = -44.;
        let dt = 0.1;
        player.throw([900., 0., 0.]);
        player.vertical_speed = -600. + movement.gravity * dt;
        // À l'aplomb du bord, les pieds sont à 30,67. L'arrivée est sur le couvercle.
        player.step(Ground::Solid, &solid, 0., Input::default(), &movement, dt);
        let [x, _, z] = player.feet;
        assert!((x - 46.).abs() < 0.01 && (z - 18.).abs() < 0.01, "{:?}", player.feet);
        assert!(player.on_ground && player.vertical_speed == 0.);
    }

    #[test]
    fn crossing_the_lip_after_landing_does_not_restore_the_fall_speed() {
        for lower in [false, true] {
            let (mut player, movement, mut solid) = walker(20.);
            let deck = [[-256., -256., 0.], [0., -256., 0.], [0., 256., 0.]];
            let id = solid.add_shape(&deck, &[[0, 1, 2]]).unwrap();
            solid.place(id, [0.; 3], IDENTITY, 1.);
            if lower {
                let slab = [[-256., -256., -20.], [256., -256., -20.], [0., 256., -20.]];
                let id = solid.add_shape(&slab, &[[0, 1, 2]]).unwrap();
                solid.place(id, [0.; 3], IDENTITY, 1.);
            }
            // La trajectoire touche le plateau à x = -18,33 avant de le quitter.
            let dt = 0.1;
            player.feet[0] = -44.;
            player.vertical_speed = -720. + movement.gravity * dt;
            let run = Input { forward: 1., sprint: true, ..Input::default() };
            player.step(Ground::Solid, &solid, 0., run, &movement, dt);
            assert!(player.feet[0] > BODY_RADIUS && !player.on_ground, "{:?}", player.feet);
            assert!((-movement.gravity * dt..=0.).contains(&player.vertical_speed), "vz={}", player.vertical_speed);
            assert!(player.feet[2] >= -movement.gravity * dt * dt, "{:?}", player.feet);
            player.step(Ground::Solid, &solid, 0., Input { jump: true, ..Input::default() }, &movement, DT);
            assert!(!player.on_ground && player.vertical_speed < 0.);
        }
    }

    #[test]
    fn a_push_dies_away_far_from_the_origin() {
        for hz in [60, 144, 240] {
            let (mut player, movement, solid) = walker(0.);
            player.feet[0] = -70_000.;
            player.throw([225., 0., 78.75]);
            let mut run = || {
                for _ in 0..hz {
                    player.step(Ground::Terrain(0.), &solid, 0., Input::default(), &movement, 1. / hz as f32);
                }
                player.feet[0]
            };
            run();
            let x = run();
            assert!(x > -69_950.);
            assert_eq!(run(), x, "glissade à {hz} Hz");
        }
    }

    #[test]
    fn a_free_push_keeps_its_endpoint_when_crossing_the_origin() {
        let (mut player, movement, solid) = walker(0.);
        let dt = 0.1;
        let speed = 1800_f32;
        player.feet[0] = -144.;
        player.throw([speed, 0., 0.]);
        let mut target = player.feet[0] + movement.run * SPRINT_MULT * dt;
        let count = (speed * dt / (BODY_RADIUS * 0.5)).ceil();
        for _ in 0..count as u32 {
            target += speed * dt / count;
        }
        let run = Input { forward: 1., sprint: true, ..Input::default() };
        player.step(Ground::Terrain(0.), &solid, 0., run, &movement, dt);
        assert_eq!(player.feet[0], target);
    }

    /// Le déplacement suit le lacet et ignore le regard vertical.
    #[test]
    fn walks_along_the_yaw() {
        let (mut player, movement, solid) = walker(0.0);
        let forward = Input { forward: 1.0, ..Input::default() };
        player.step(Ground::Terrain(0.0), &solid, std::f32::consts::FRAC_PI_2, forward, &movement, DT);
        assert!(player.feet[0].abs() < 1e-3, "lacet 90 degrés : on avance vers +Y");
        assert!(player.feet[1] > 0.0);
    }

    #[test]
    fn a_sprint_slows_only_for_the_time_spent_aiming() {
        for hz in [30, 60, 144, 240] {
            let dt = 1. / hz as f32;
            for (start, end) in [(0., 1.), (1., 0.)] {
                let (mut player, movement, solid) = walker(0.);
                let mut level: f32 = start;
                for _ in 0..hz / 2 {
                    let before = level;
                    level += (end - level).clamp(-dt / 0.2, dt / 0.2);
                    let input = Input { forward: 1., sprint: true, raised: raised_fraction(before, level), ..Input::default() };
                    player.step(Ground::Terrain(0.), &solid, 0., input, &movement, dt);
                }
                let slow = if end == 1. { 0.4 } else { 0.1 };
                let expected = slow * movement.walk + (0.5 - slow) * movement.run * SPRINT_MULT;
                assert!((player.feet[0] - expected).abs() < 0.01, "{hz} Hz, {start} à {end}");
            }
        }
        assert_eq!(raised_fraction(0.25, 0.75), 0.5);
        assert_eq!(raised_fraction(0.75, 0.0), 1.0);
    }

    /// La course est le régime par défaut, la marche demande une touche.
    #[test]
    fn running_is_the_default_pace() {
        let movement = Movement::default();
        assert!(movement.run > movement.walk);

        let (mut running, _, solid) = walker(0.0);
        let mut walking = Player::new([0.0; 3], Mode::FirstPerson);
        let forward = Input { forward: 1.0, ..Input::default() };
        running.step(Ground::Terrain(0.0), &solid, 0.0, forward, &movement, DT);
        walking.step(Ground::Terrain(0.0), &solid, 0.0, Input { walk: true, ..forward }, &movement, DT);
        assert!(running.feet[0] > walking.feet[0]);
    }

    /// Hors des cellules chargées, il n'y a pas de sol : le personnage flotte plutôt que de
    /// tomber sans fin.
    #[test]
    fn without_ground_the_altitude_is_kept() {
        let (mut player, movement, solid) = walker(4200.0);
        for _ in 0..120 {
            player.step(Ground::Void, &solid, 0.0, Input::default(), &movement, DT);
        }
        assert_eq!(player.feet[2], 4200.0);
    }

    /// Un mur en travers du chemin doit arrêter la marche, et non se laisser traverser.
    #[test]
    fn a_wall_stops_the_walk() {
        let (mut player, movement, mut solid) = walker(0.0);
        // Un panneau vertical à trois cents unités devant, large et haut de reste.
        let vertices = [
            [300.0, -400.0, 0.0],
            [300.0, 400.0, 0.0],
            [300.0, 400.0, 400.0],
            [300.0, -400.0, 400.0],
        ];
        let shape = solid.add_shape(&vertices, &[[0, 1, 2], [0, 2, 3]]).unwrap();
        solid.place(shape, [0.0; 3], IDENTITY, 1.0);

        let forward = Input { forward: 1.0, ..Input::default() };
        // Deux secondes de course : de quoi parcourir mille unités s'il n'y avait rien.
        for _ in 0..120 {
            player.step(Ground::Terrain(0.0), &solid, 0.0, forward, &movement, DT);
        }
        assert!(
            player.feet[0] < 300.0 - BODY_RADIUS + 1.0,
            "le mur doit arrêter la marche, pieds à x = {}",
            player.feet[0]
        );
        assert!(player.feet[0] > 200.0, "et l'arrêt doit se faire contre lui, pas avant");
    }

    fn door_at(solid: &mut CollisionWorld, x: f32) {
        let door = [[0., -256., 0.], [0., 256., 0.], [0., 0., 256.]];
        let shape = solid.add_shape(&door, &[[0, 1, 2]]).unwrap();
        solid.place(shape, [x, 0., 0.], IDENTITY, 1.);
    }

    #[test]
    fn a_long_stride_slides_up_the_ramp_without_crossing_the_door() {
        let movement = Movement::default();
        let mut solid = CollisionWorld::default();
        // Porte à x = 64 et rampe à z = 64 + y/4. Le joueur glisse le long de la porte.
        door_at(&mut solid, 64.);
        let ramp = [[-512., -256., 0.], [512., -256., 0.], [0., 512., 192.]];
        let shape = solid.add_shape(&ramp, &[[0, 1, 2]]).unwrap();
        solid.place(shape, [0.; 3], IDENTITY, 1.);
        for sign in [1., -1.] {
            for (dt, sprint, shove) in [
                (1. / 30., true, false), (0.1, false, false), (0.1, true, false),
                (DT, true, false), (DT, true, true),
            ] {
                let start = 64. - sign * BODY_RADIUS;
                let mut player = Player::new([start, 0., 64.], Mode::FirstPerson);
                player.settle(&solid);
                if shove {
                    player.throw([sign * 360., 0., 0.]);
                }
                let input = Input { forward: sign * 0.8, right: -0.6, sprint, ..Input::default() };
                player.step(Ground::Solid, &solid, 0., input, &movement, dt);
                let [x, y, z] = player.feet;
                assert!((x - start).abs() < 0.01, "porte franchie de {start} à {x} en {dt} s");
                let speed = movement.run * if sprint { SPRINT_MULT } else { 1. };
                assert!((y - 0.6 * speed * dt).abs() < 0.01, "glissement perdu : {y}");
                assert!(player.on_ground && player.vertical_speed == 0.);
                assert!((64.0..65.0).contains(&(z - 0.25 * y)), "pieds hors de la pente : {z}");
            }
        }
    }

    #[test]
    fn a_shorter_stride_can_round_to_the_door_plane() {
        let (mut player, movement, mut solid) = walker(0.);
        door_at(&mut solid, 250_000.);
        let start = 250_000. - BODY_RADIUS;
        player.feet[0] = start;
        let dt = 0.018935;
        let distance = movement.run * SPRINT_MULT * dt;
        assert!(distance < BODY_RADIUS && start + distance == 250_000.);
        let input = Input { forward: 1., sprint: true, ..Input::default() };
        player.step(Ground::Terrain(0.), &solid, 0., input, &movement, dt);
        assert_eq!(player.feet[0], start);
    }

    #[test]
    fn distant_scenery_does_not_change_the_end_of_a_sprint() {
        let (mut player, movement, mut solid) = walker(0.);
        player.feet[0] = 250_000.;
        door_at(&mut solid, 0.);
        let input = Input { forward: 1., sprint: true, ..Input::default() };
        player.step(Ground::Terrain(0.), &solid, 0., input, &movement, 0.1);
        assert_eq!(player.feet[0], 250_000. + movement.run * SPRINT_MULT * 0.1);
    }

    /// Un plancher au-dessus du terrain porte le personnage : la chute s'y arrête, et il peut y
    /// sauter. Sans quoi on tomberait au travers de tous les étages du jeu.
    #[test]
    fn a_floor_above_the_terrain_carries_the_walker() {
        let (mut player, movement, mut solid) = walker(400.0);
        let vertices = [
            [-300.0, -300.0, 200.0],
            [300.0, -300.0, 200.0],
            [300.0, 300.0, 200.0],
            [-300.0, 300.0, 200.0],
        ];
        let shape = solid.add_shape(&vertices, &[[0, 1, 2], [0, 2, 3]]).unwrap();
        solid.place(shape, [0.0; 3], IDENTITY, 1.0);

        for _ in 0..120 {
            player.step(Ground::Terrain(0.0), &solid, 0.0, Input::default(), &movement, DT);
        }
        assert!(player.on_ground, "le personnage doit reposer sur le plancher");
        assert!(
            (player.feet[2] - 200.0).abs() < 1.0,
            "et à sa hauteur, pas au sol du terrain : z = {}",
            player.feet[2]
        );
        assert_eq!(player.vertical_speed, 0.0, "la chute doit s'être arrêtée");
    }

    #[test]
    fn a_fall_onto_a_thin_platform_stops_on_either_winding() {
        for face in [[0, 1, 2], [2, 1, 0]] {
            let vertices = [[-512., -512., 200.], [512., -512., 200.], [0., 512., 200.]];
            let mut solid = CollisionWorld::default();
            let shape = solid.add_shape(&vertices, &[face]).unwrap();
            solid.place(shape, [0.; 3], IDENTITY, 1.);
            for dt in [0.1, 1. / 30., DT, 1. / 144.] {
                for ground in [Ground::Solid, Ground::Terrain(0.)] {
                    let (mut player, movement, _) = walker(1224.);
                    for _ in 0..(2. / dt) as usize {
                        player.step(ground, &solid, 0., Input::default(), &movement, dt);
                        assert!(player.feet[2] >= 199.99, "plancher traversé à {dt} s, {face:?}");
                    }
                    assert!(player.on_ground && (player.feet[2] - 200.).abs() < 0.01);
                    assert_eq!(player.vertical_speed, 0.);
                }
            }
        }
    }

    #[test]
    fn a_low_ceiling_stops_a_jump_without_holding_the_player_up() {
        let ceiling = BODY_HEIGHT + 4.;
        let vertices = [[-512., -512., ceiling], [512., -512., ceiling], [0., 512., ceiling]];
        for face in [[0, 1, 2], [2, 1, 0]] {
            let (mut player, movement, mut solid) = walker(0.);
            let shape = solid.add_shape(&vertices, &[face]).unwrap();
            solid.place(shape, [0.; 3], IDENTITY, 1.);
            let step = |p: &mut Player, jump| {
                p.step(Ground::Terrain(0.), &solid, 0., Input { jump, ..Input::default() }, &movement, 0.1);
            };
            step(&mut player, false);
            step(&mut player, true);
            assert!((player.feet[2] - 4.).abs() < 0.01, "plafond traversé : {:?}", player.feet);
            assert_eq!(player.vertical_speed, 0.);
            step(&mut player, false);
            assert!(player.on_ground && player.feet[2] == 0.);
        }
    }

    /// Fait nager dix secondes au plus au-dessus d'un fond à zéro, l'eau à `level`.
    fn swim(player: &mut Player, movement: &Movement, level: f32, seconds: f32, input: Input) {
        let input = Input { water: Some(level), ..input };
        for _ in 0..(seconds / DT) as usize {
            player.step(Ground::Terrain(0.0), &CollisionWorld::default(), 0.0, input, movement, DT);
        }
    }

    #[test]
    fn diving_onto_a_thin_floor_stops_above_either_side() {
        for face in [[0, 1, 2], [0, 2, 1]] {
            let (mut player, movement, mut solid) = walker(3.);
            let v = [[-128., -128., 0.], [0., 128., 0.], [128., -128., 0.]];
            let shape = solid.add_shape(&v, &[face]).unwrap();
            solid.place(shape, [0.; 3], IDENTITY, 1.);
            player.vertical_speed = -1200.;
            let input = Input { water: Some(128.), ..Input::default() };
            player.step(Ground::Solid, &solid, 0., input, &movement, 0.1);
            assert!(player.swimming && player.feet[2].abs() < 0.01);
            assert_eq!(player.drift[2], 0.);
        }
    }

    #[test]
    fn swimming_up_a_bank_ignores_a_buried_wall() {
        let (mut player, movement, mut solid) = walker(0.);
        let wall = [[20., -256., 23.75], [20., 256., 23.75], [20., 0., -256.]];
        let id = solid.add_shape(&wall, &[[0, 1, 2]]).unwrap();
        solid.place(id, [0.; 3], IDENTITY, 1.);
        player.swimming = true;
        let speed = movement.run * SWIM_PACE * SWIM_HASTE;
        player.drift[0] = speed;
        let input = Input { water: Some(300.), forward: 1., sprint: true, ..Input::default() };
        player.step(Ground::Terrain(24.), &solid, 0., input, &movement, 0.1);
        assert_eq!(player.feet, [speed * 0.1, 0., 24.]);
    }

    #[test]
    fn falling_into_deep_water_one_floats_with_the_eyes_out() {
        let (mut player, movement, _) = walker(900.0);
        swim(&mut player, &movement, 600.0, 12.0, Input::default());
        assert!(player.swimming && !player.on_ground);
        let eye = player.eye(&movement)[2];
        assert!((eye - 600.0 - AFLOAT).abs() < 2.0, "l'œil est à {eye}");
        let far = player.feet[0];
        swim(&mut player, &movement, 600.0, 2.0, Input { forward: 1.0, pitch: -0.2, ..Input::default() });
        assert!(player.feet[0] - far > 150.0 && (player.eye(&movement)[2] - eye).abs() < 2.0, "il nage en surface");
    }

    #[test]
    fn one_dives_where_one_looks_and_comes_back_up() {
        let (mut player, movement, _) = walker(500.0);
        swim(&mut player, &movement, 600.0, 3.0, Input::default());
        let top = player.feet[2];
        swim(&mut player, &movement, 600.0, 2.0, Input { forward: 1.0, pitch: -1.0, ..Input::default() });
        assert!(player.feet[2] < top - 120.0, "il plonge");
        swim(&mut player, &movement, 600.0, 10.0, Input { rise: -1.0, ..Input::default() });
        assert!(player.feet[2].abs() < 1.0 && player.swimming, "il touche le fond sans marcher");
        swim(&mut player, &movement, 600.0, 6.0, Input { rise: 1.0, ..Input::default() });
        assert!((player.feet[2] - top).abs() < 2.0, "il remonte sans sortir de l'eau : {}", player.feet[2]);
    }

    #[test]
    fn a_push_in_deep_water_does_not_wait_for_the_bank() {
        let (mut player, movement, solid) = walker(0.);
        swim(&mut player, &movement, 300., 1., Input::default());
        assert!(player.swimming);
        player.throw([900., 0., 315.]);
        swim(&mut player, &movement, 300., 2., Input::default());
        let x = player.feet[0];
        let water = Input { water: Some(300.), ..Input::default() };
        player.step(Ground::Terrain(250.), &solid, 0., water, &movement, DT);
        assert!(player.on_ground && !player.swimming);
        player.step(Ground::Terrain(250.), &solid, 0., water, &movement, DT);
        assert_eq!(player.feet[0], x);
    }

    #[test]
    fn shallow_water_is_walked_and_slows() {
        let (mut player, movement, _) = walker(0.0);
        let run = Input { forward: 1.0, ..Input::default() };
        swim(&mut player, &movement, 60.0, 1.0, run);
        assert!(!player.swimming && player.on_ground);
        assert!(player.feet[0] < movement.run * 0.95 && player.feet[0] > movement.run * 0.6);
        // Le fond remonte sous un nageur : il reprend pied.
        player.feet[2] = 200.0;
        swim(&mut player, &movement, 300.0, 2.0, Input::default());
        assert!(player.swimming);
        swim(&mut player, &movement, 80.0, 2.0, Input::default());
        assert!(!player.swimming && player.on_ground);
    }

    #[test]
    fn space_hoists_the_swimmer_onto_a_pier() {
        let (mut player, movement, mut solid) = walker(200.0);
        let (deck, face) = (330.0, 60.0);
        let vertices = [
            [face, -300.0, 0.0], [face, 300.0, 0.0], [face, 300.0, deck], [face, -300.0, deck],
            [face + 2000.0, 300.0, deck], [face + 2000.0, -300.0, deck],
        ];
        let shape = solid.add_shape(&vertices, &[[0, 1, 2], [0, 2, 3], [3, 2, 4], [3, 4, 5]]).unwrap();
        solid.place(shape, [0.0; 3], IDENTITY, 1.0);
        let mut input = Input { water: Some(300.0), forward: 1.0, ..Input::default() };
        for frame in 0..360 {
            input.rise = if frame > 180 { 1.0 } else { 0.0 };
            player.step(Ground::Terrain(0.0), &solid, 0.0, input, &movement, DT);
            if frame == 180 {
                assert!(player.swimming && player.feet[0] < face, "le ponton l'arrête");
            }
        }
        assert!(player.on_ground && (player.feet[2] - deck).abs() < 2.0, "pieds à {:?}", player.feet);
    }

    /// Quitter le vol libre repose les pieds sous la caméra, pas là où on avait décollé.
    #[test]
    fn leaving_god_mode_lands_under_the_camera() {
        let movement = Movement::default();
        let mut player = Player::new([0.0, 0.0, 0.0], Mode::God);
        let eye = [10.0, 20.0, 3000.0];
        assert!(player.set_mode(Mode::FirstPerson, eye, &movement));
        assert_eq!(player.mode, Mode::FirstPerson);
        assert_eq!(player.feet[0], 10.0);
        assert!((player.eye(&movement)[2] - 3000.0).abs() < 1e-3);
        // Redemander le mode courant ne doit rien déplacer : la console s'en sert pour ne pas
        // annoncer un changement, et un « oui » ici téléporterait les pieds à chaque appel.
        assert!(!player.set_mode(Mode::FirstPerson, [0.0; 3], &movement));
        assert_eq!(player.feet[0], 10.0);
    }
}
