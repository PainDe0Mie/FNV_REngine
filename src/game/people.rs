//! Qui habite la zone, et lesquels sont assez près pour qu'on les anime vraiment.
//!
//! Le worldspace compte sept cents habitants. Leur donner à tous une peau déformée image par image
//! demanderait 182 Mo de mémoire vidéo et dix mille lots de dessin supplémentaires — mesuré — pour
//! un résultat que personne ne verrait : à deux cents mètres, un figurant fait six pixels de haut.
//!
//! La règle est donc la même que pour la physique : on borne le travail à un voisinage du joueur.
//! Les habitants proches montent **sur scène**, où chacun reçoit sa propre géométrie et sa propre
//! horloge ; les autres restent la statue instanciée que le chargement a posée. Le coût par image
//! ne dépend alors plus du nombre d'habitants de la Mojave, mais de la taille de la scène.
//!
//! Le déplacement obéit à la même borne, en plus large : c'est ici que les paquets d'IA du plugin,
//! une fois traduits en occupations, font marcher les gens sur le plan de marche du module
//! [`crate::game::navigation`].

use std::collections::HashMap;

use crate::game::collision::CollisionWorld;
use crate::game::navigation::Navigation;
use crate::game::script::Limp;

pub use posts::Post;
use posts::Watch;

pub mod bulk;
pub mod footwork;
mod posts;
#[cfg(test)]
mod walls;

/// Rayon d'entrée en scène, en unités du jeu — soixante-dix mètres.
///
/// Au-delà de 2 048, la poitrine qui se soulève ne couvre plus un pixel, et l'on s'est longtemps arrêté là.
/// Mais les jambes de qui marche, si : à Goodsprings, trois habitants étaient animés et huit autres
/// glissaient, debout et raides. Dehors, le nombre reste petit, et c'est [`STAGE_SIZE`] qui borne le coût :
/// 7,0 ms par image avant comme après.
pub const STAGE_RADIUS: f32 = 5120.0;

/// Nombre maximal d'habitants animés en même temps.
///
/// Il borne à la fois le téléversement par image et le nombre d'emplacements de rendu réservés au
/// chargement. Il a longtemps valu douze, et c'était trop peu : le Vikki and Vance de Primm en
/// rassemble dix-neuf dans une salle, le Gomorrah trente-sept, et ceux d'au-delà restaient des statues bras ballants à
/// quelques mètres du joueur.
pub const STAGE_SIZE: usize = 32;

/// Marge de sortie : un habitant déjà en scène y reste jusqu'à un rayon un peu plus large.
///
/// Sans elle, celui qui se tient pile à la frontière entrerait et sortirait à chaque image, et
/// chaque bascule coûte un téléversement complet de sa géométrie — le contraire de ce qu'on
/// cherche en bornant la scène.
const STAGE_HYSTERESIS: f32 = 1.15;

/// Rayon dans lequel un habitant vaque à ses occupations, en unités du jeu — deux cellules.
///
/// Plus large que la scène : un patrouilleur doit avoir eu le temps de s'éloigner de sa marque
/// avant qu'on le voie, sinon tout le monde a l'air de se mettre en route à l'instant où le
/// joueur arrive. Mais borné quand même, parce que rien ne justifie de calculer les allées et
/// venues de sept cents personnes dont on ne verra jamais que douze.
pub const LIVE_RADIUS: f32 = 8192.0;

/// Distance en deçà de laquelle on considère un point du chemin atteint, en unités.
const ARRIVED: f32 = 24.0;
/// Jusqu'où l'on regarde devant soi avant de prendre un virage : quelques pas.
const PROBE: f32 = 24.0;

/// Jusqu'où, en pas de [`ARRIVED`], chercher le plan de marche autour d'une place : le maillage
/// du jeu contourne les meubles de loin — 120 unités pour la chaise de la tente au sud de
/// Goodsprings.
const FOOTHOLD_STEPS: usize = 8;

/// Jusqu'où une place peut être de quelqu'un qui vaque pour qu'on le trouve assis dessus en
/// arrivant, en unités : une dizaine de mètres, la salle d'un saloon.
const SEATED_REACH: f32 = 700.0;

/// Combien de temps reste au lit qui s'y couche : jusqu'à ce que son horaire change. Un nombre
/// fini, parce que l'infini désigne ceux qu'un script a installés.
const ALL_NIGHT: f32 = f32::MAX;

/// Un saut de plus d'une heure et demie de jeu, c'est le joueur qui a dormi ou attendu.
const SKIPPED: f32 = 1.5;

/// Vitesse de rotation sur place, en radians par seconde.
///
/// Un demi-tour prend donc un peu plus d'une seconde. Tourner instantanément se remarque
/// immédiatement : le personnage pivote d'un bloc à chaque virage du chemin.
const TURN_RATE: f32 = 2.8;

/// Écart de cap au-delà duquel on tourne sur place au lieu d'avancer, en radians.
const FACING: f32 = 0.6;

/// Le même écart pour qui marche déjà. Un coin de couloir se prend en ralentissant : s'arrêter
/// net à chaque virage de plus de 34 degrés, pivoter, puis repartir, c'était marcher comme un
/// automate. Au-delà de 86 degrés, on s'arrête quand même : c'est un demi-tour.
const CORNERING: f32 = 1.5;

/// Le temps pour atteindre l'allure de marche depuis l'arrêt, en secondes. Le corps passe du repos
/// au pas en un quart de seconde : à pleine vitesse dès la première image, les pieds glissaient.
const PICKUP: f32 = 0.45;
/// À moins de cela d'un siège ou du plan de marche, on y est.
const THERE: f32 = 1.5;
/// Un écart de cap que personne ne voit.
const ALIGNED: f32 = 0.05;
/// En deçà, on fait un pas de côté au lieu de se tourner.
const SIDESTEP: f32 = 10.0;
/// Le temps, en secondes, au bout duquel on s'assoit même mal placé.
const LATE: f32 = 6.0;
/// Deux sols plus éloignés que cela en hauteur sont deux étages.
const SAME_LEVEL: f32 = 64.0;
/// À quelle allure on descend sur le plan de marche quand on a été posé au-dessus, en unités par seconde.
const LEVELLING: f32 = 40.0;
/// À moins de cela du bord du plan de marche, un premier pas en sortirait.
const MARGIN: f32 = 8.0;
/// Pendant ce temps après l'arrivée du joueur, ce qu'un script installe l'était déjà.
const SETTLING: f32 = 0.5;

/// À quelle distance deux personnes se parlent, en unités : deux mètres (`fAIMinGreetingDistance`).
pub const TALKING: f32 = 150.0;

/// Un tête-à-tête que personne n'entretient s'arrête de lui-même : le joueur a changé de lieu, ou la
/// partie a été chargée au milieu d'une phrase.
const LAPSED: f32 = 0.5;

/// Quelqu'un qui s'est arrêté pour parler à un autre.
#[derive(Debug, Clone)]
struct Meeting {
    /// À qui, par référence, et où il est.
    with: u32,
    at: [f32; 3],
    /// Il va vers l'autre au lieu de l'attendre.
    comes: bool,
    /// Où il allait avant de se détourner.
    goal: Option<[f32; 3]>,
    left: f32,
}

/// Ce qu'un habitant fait de son temps.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum Errand {
    /// Rien : il tient sa marque. C'est le cas de la garde, du dialogue, et de tout paquet dont
    /// le lieu ne se résout pas.
    #[default]
    Still,
    /// Il vaque autour d'un point, dans un rayon donné.
    Sandbox { home: [f32; 3], radius: f32, habit: Habit },
    /// Il suit une route de marqueurs, et revient sur ses pas au bout si elle ne boucle pas.
    Patrol { markers: Vec<[f32; 3]>, next: usize, forward: bool, loops: bool },
}

/// Ce que cherche quelqu'un qui vaque.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Habit {
    /// Il se promène, et s'assoit de temps en temps.
    #[default]
    Free,
    /// C'est l'heure du repas : il s'attable dès qu'il y a une place.
    Eat,
    /// C'est la nuit : il se couche, et dort jusqu'à ce que son horaire change.
    Sleep,
}

impl Habit {
    fn suits(self, kind: SeatKind) -> bool {
        kind != SeatKind::Cross && (self == Habit::Sleep) == kind.is_bed()
    }
}

/// Une occupation et l'heure à laquelle elle vaut.
///
/// Un habitant en porte une pile, dans l'ordre de priorité que le plugin donne à ses paquets, et
/// fait la première dont l'horaire est ouvert.
#[derive(Debug, Clone)]
pub struct Duty {
    /// Le paquet dont elle vient, ou 0.
    pub package: u32,
    pub hour: Option<f32>,
    pub duration: f32,
    pub errand: Errand,
}

impl Duty {
    /// Même règle que `esm::Package::on_duty`, dont elle est la copie côté jeu.
    fn on_duty(&self, hour: f32) -> bool {
        let Some(start) = self.hour else { return true };
        if self.duration <= 0.0 || self.duration >= 24.0 {
            return true;
        }
        (hour - start).rem_euclid(24.0) < self.duration
    }
}

/// Une place où s'asseoir, d'après le repère du meuble (`BSFurnitureMarker`).
///
/// Le repère n'est pas le siège : c'est l'endroit où l'on se tient avant de s'asseoir, tourné
/// vers le siège. La séquence d'entrée fait le reste — mesuré sur `chair_forwardenter.kf`, la
/// racine avance de 54 unités pendant que le bassin descend de 67 à 37 et que le corps fait
/// demi-tour.
#[derive(Debug, Clone, PartialEq)]
pub struct Seat {
    /// Le meuble (sa référence), pour les scripts qui y font asseoir quelqu'un.
    pub furniture: u32,
    /// Où se tenir, en coordonnées monde.
    pub entry: [f32; 3],
    /// Vers où regarder en s'y tenant, dans la convention de [`Person::yaw`].
    pub yaw: f32,
    pub kind: SeatKind,
    /// Quelqu'un l'occupe, ou y va.
    pub taken: bool,
}

/// Par où l'on entre dans une place, ce qui choisit la séquence d'entrée.
///
/// Le numéro du repère (`furnituremarker11.nif` à `15`) le dit : sur la banquette du Prospector
/// Saloon (`DinerBooth02.nif`), le 11 est à son bout gauche et regarde vers la droite, le 12 au
/// bout droit et regarde vers la gauche, le 14 devant elle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SeatKind {
    Left,
    Right,
    Back,
    Forward,
    Stool,
    /// Un lit abordé par sa gauche ou par sa droite.
    BedLeft,
    BedRight,
    /// Un matelas ou un sac de couchage, au sol.
    MatLeft,
    MatRight,
    /// À même le sol.
    FloorLeft,
    FloorRight,
    /// Une croix de la Légion (`nv_crucifixfurniture.nif`). On n'y va pas de soi-même : seul un paquet qui
    /// envoie à cette croix-là y met quelqu'un.
    Cross,
}

impl SeatKind {
    pub const ALL: [SeatKind; 12] = [
        SeatKind::Left,
        SeatKind::Right,
        SeatKind::Back,
        SeatKind::Forward,
        SeatKind::Stool,
        SeatKind::BedLeft,
        SeatKind::BedRight,
        SeatKind::MatLeft,
        SeatKind::MatRight,
        SeatKind::FloorLeft,
        SeatKind::FloorRight,
        SeatKind::Cross,
    ];

    /// D'après le numéro du repère. Les autres (comptoir du barman, murs où s'adosser) ne sont
    /// pas encore tenus.
    pub fn of_marker(marker: u8) -> Option<SeatKind> {
        Self::ALL.into_iter().find(|kind| kind.marker() == marker)
    }

    /// Le numéro du repère, tel que les conditions des gestes le lisent
    /// (`GetFurnitureMarkerID`) : l'arbre du jeu associe 1 à `BedLeft_Enter.kf`, 4 à
    /// `FloorBedRightEnter.kf`, 6 à `FloorSleepRightEnter.kf`.
    pub fn marker(self) -> u8 {
        match self {
            SeatKind::BedLeft => 1,
            SeatKind::BedRight => 2,
            SeatKind::MatLeft => 3,
            SeatKind::MatRight => 4,
            SeatKind::FloorLeft => 5,
            SeatKind::FloorRight => 6,
            SeatKind::Cross => 10,
            SeatKind::Left => 11,
            SeatKind::Right => 12,
            SeatKind::Back => 13,
            SeatKind::Forward => 14,
            SeatKind::Stool => 15,
        }
    }

    /// On s'y couche.
    pub fn is_bed(self) -> bool {
        self.marker() <= 6
    }
}

/// Où en est quelqu'un qui s'assoit.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SitStage {
    /// Il s'assoit : la séquence d'entrée se joue.
    Entering,
    /// Assis.
    Seated,
    /// Il se lève : la séquence de sortie se joue.
    Leaving,
}

/// Un habitant sur un siège.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sitting {
    /// Rang de la place dans [`Crowd`].
    pub seat: usize,
    pub stage: SitStage,
    /// Temps passé dans cette étape, en secondes.
    pub time: f32,
    /// Combien de temps rester assis : un tirage pour qui s'assoit de lui-même, l'infini pour
    /// qui y est mis par un script, jusqu'à ce que le script l'en fasse lever.
    pub stay: f32,
}

/// Si un habitant est là, et en quel état : c'est ce que les scripts en ont décidé.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Presence {
    #[default]
    Here,
    /// Désactivé (`Disable`, ou désactivé au départ comme les geckos du tutoriel de Sunny
    /// Smiles) : ni dessiné, ni visé, ni mené.
    Absent,
    /// Mort, depuis tant de secondes : il ne bouge plus et s'effondre, puis reste au sol.
    Fallen(f32),
}

/// Un habitant, tel que le moteur le fait vivre.
#[derive(Debug, Clone)]
pub struct Person {
    /// Là, absent, ou mort. Voir [`Presence`].
    pub presence: Presence,
    /// Le siège qu'il occupe, s'il est assis.
    pub sitting: Option<Sitting>,
    /// La place vers laquelle il marche pour s'y asseoir.
    heading_to: Option<usize>,
    /// Le point du plan de marche qu'il regagne à pied, hors plan, après s'être levé.
    rejoin: Option<[f32; 3]>,
    /// Où il se tient, en coordonnées monde.
    pub position: [f32; 3],
    /// Vers où il regarde, en radians, comme la référence `ACHR` le donne.
    pub yaw: f32,
    /// Sa taille, en multiple de celle du modèle. Presque toujours 1, sauf les enfants.
    pub scale: f32,
    /// Tenue qu'il porte : rang dans le catalogue des corps.
    pub body: usize,
    /// Décalage de lecture de l'animation, propre à cet habitant.
    ///
    /// Deux gardes côte à côte qui respirent exactement ensemble se repèrent immédiatement, et
    /// c'est le premier défaut que trahit une foule animée par une seule séquence. Le décalage
    /// vient de leur identité, donc deux exécutions donnent la même scène.
    pub phase: f32,
    /// `true` pour une femme : les deux démarches du jeu sont dans deux fichiers.
    pub female: bool,
    /// Sa couleur de peau, pour celle que ses vêtements laissent voir.
    pub complexion: Option<[u8; 3]>,
    /// Sa référence (`ACHR`) : c'est par elle que les scripts le désignent.
    pub reference: u32,
    /// Ce qu'il a à faire, par ordre de priorité décroissante.
    pub duties: Vec<Duty>,
    /// Le paquet que ses conditions désignent. Sans condition, l'horaire suffit à choisir.
    package: Option<u32>,
    /// Une quête, un combat ou un script le mène : son emploi du temps attend.
    ordered: bool,
    /// Ce qu'il fait en ce moment — une copie vivante de l'occupation retenue, dont la patrouille
    /// avance le compteur.
    errand: Errand,
    /// Rang de l'occupation retenue, ou `usize::MAX` s'il n'y en a aucune.
    doing: usize,
    /// Le chemin qui reste jusqu'au but, et où on en est dedans.
    path: Vec<[f32; 3]>,
    at: usize,
    /// Sa vitesse actuelle, en unités par seconde : c'est elle qui fond la marche dans le repos.
    pub speed: f32,
    /// Allure demandée avant le glissement le long d'un mur, pour le pas suivant.
    sliding: f32,
    /// Temps de pause restant avant de repartir, en secondes.
    wait: f32,
    /// Le triangle du plan de marche sur lequel il se tient.
    ground: Option<u32>,
    /// Graine propre, pour que ses tirages soient les siens et restent reproductibles.
    seed: u32,
    /// Le point qu'il poursuit en combat, droit devant lui, plan de marche ou non.
    hunting: Option<[f32; 3]>,
    /// L'allure de cette poursuite, en unités par seconde.
    hunt_pace: f32,
    /// Par où il la mène.
    drive: footwork::Drive,
    /// L'écart entre son pas et son regard, en radians, la gauche en plus : nul quand il marche droit
    /// devant lui.
    pub drift: f32,
    /// Le cap sur lequel il finit son élan, une fois arrêté : voir [`Person::coast`].
    course: Option<f32>,
    /// Il s'est arrêté pour parler à quelqu'un.
    meeting: Option<Meeting>,
    /// Le repère où il se tient, ou celui où il va.
    watch: Option<Watch>,
    /// Il vient d'atteindre un but de sa ronde.
    halted: bool,
    /// Son corps joue un geste, qu'il finit avant de quitter son repère.
    pub gesturing: bool,
    /// Inconscient ou à terre, selon les scripts.
    pub limp: Option<Limp>,
    /// Part de l'allure normale que les jambes permettent encore.
    stride: f32,
    /// Il se relève : ses jambes ne sont pas encore à lui.
    pub rising: bool,
    /// Depuis combien de temps il bute sur quelqu'un, et pour combien de temps il passe outre.
    jam: f32,
    forcing: f32,
    /// Depuis combien de temps il finit de gagner son siège, hors du plan de marche.
    approach: f32,
    /// Un script l'a envoyé s'asseoir là : il y restera.
    told: bool,
    /// Vers où il regardait avant qu'on lui parle, s'il n'a rien d'autre à faire qu'y rester.
    back: Option<f32>,
}

impl Person {
    /// Fabrique un habitant, en tirant son décalage de lecture de sa place et de son identité.
    pub fn new(position: [f32; 3], yaw: f32, scale: f32, body: usize, identity: u32) -> Person {
        let seed = position
            .iter()
            .fold(identity, |acc, v| acc.wrapping_mul(2_654_435_761).wrapping_add(v.to_bits()));
        Person {
            presence: Presence::Here,
            sitting: None,
            heading_to: None,
            rejoin: None,
            position,
            yaw,
            scale,
            body,
            phase: (seed >> 8) as f32 / (1u32 << 24) as f32,
            female: false,
            complexion: None,
            reference: 0,
            duties: Vec::new(),
            package: None,
            ordered: false,
            errand: Errand::Still,
            doing: usize::MAX,
            path: Vec::new(),
            at: 0,
            speed: 0.0,
            sliding: 0.0,
            wait: 0.0,
            ground: None,
            seed,
            hunting: None,
            hunt_pace: 0.0,
            drive: footwork::Drive::default(),
            drift: 0.0,
            course: None,
            meeting: None,
            watch: None,
            halted: false,
            gesturing: false,
            limp: None,
            stride: 1.,
            rising: false,
            jam: 0.0,
            forcing: 0.0,
            approach: 0.0,
            told: false,
            back: None,
        }
    }

    /// Il fait ses derniers pas hors du plan de marche, vers un siège ou un repère, ou en revient.
    fn is_off_plan(&self) -> bool {
        self.rejoin.is_some() || self.at >= self.path.len() && self.goes_on()
    }

    /// Le bout de son chemin n'est pas celui de sa route : un siège ou un repère l'attend plus loin.
    fn goes_on(&self) -> bool {
        self.heading_to.is_some() || self.is_coming_to_post()
    }

    /// Retient vers où il regarde, s'il n'est là que pour s'y tenir : un barman se retourne vers ses
    /// clients quand on a fini de lui parler.
    fn remember_facing(&mut self) {
        let posted = matches!(self.errand, Errand::Still) && self.path.is_empty() && self.hunting.is_none();
        if posted && self.sitting.is_none() && self.back.is_none() {
            self.back = Some(self.yaw);
        }
    }

    /// Il est en train de marcher.
    pub fn is_walking(&self) -> bool {
        self.speed > 0.0
    }

    /// Celui à qui il parle, ou qu'il écoute.
    pub fn company(&self) -> Option<u32> {
        self.meeting.as_ref().map(|m| m.with)
    }

    /// Il s'assoit ou se lève : son corps bouge sans qu'il marche.
    pub fn is_settling(&self) -> bool {
        self.sitting.is_some_and(|s| s.stage != SitStage::Seated)
    }

    /// Lui donne une occupation sur-le-champ, à la place de son emploi du temps : c'est ce que
    /// fait une quête qui l'envoie quelque part. [`Crowd::resume`] le rend à sa journée.
    pub fn direct(&mut self, errand: Errand) {
        self.ordered = true;
        self.meeting = None;
        self.errand = errand;
        self.path.clear();
        self.at = 0;
        self.wait = 0.0;
    }

    /// Reprend l'occupation qui vaut à cette heure-là, et dit si elle a changé.
    fn reconsider(&mut self, hour: f32) -> bool {
        if self.ordered {
            return false;
        }
        let chosen = self
            .duties
            .iter()
            .position(|duty| match self.package {
                Some(package) => duty.package == package,
                None => duty.on_duty(hour),
            })
            .unwrap_or(usize::MAX);
        if chosen == self.doing {
            return false;
        }
        self.doing = chosen;
        let errand = self.duties.get(chosen).map_or(Errand::Still, |duty| duty.errand.clone());
        // Deux paquets de suite qui demandent la même chose : inutile de le faire lever.
        if errand == self.errand {
            return false;
        }
        self.errand = errand;
        self.path.clear();
        self.at = 0;
        if let Some(meeting) = &mut self.meeting {
            meeting.goal = None;
        }
        true
    }

    /// Le paquet qu'il suit, ou 0.
    pub fn package(&self) -> u32 {
        self.duties.get(self.doing).filter(|_| !self.ordered).map_or(0, |duty| duty.package)
    }

    /// Tourne vers un cap et règle l'allure du moment : rend le pas à faire, ou `None` s'il doit
    /// d'abord se tourner. `left` est ce qui reste jusqu'à l'arrêt : on ralentit en l'approchant.
    fn gait(&mut self, want: f32, pace: f32, left: f32, dt: f32) -> Option<f32> {
        let turn = self.turn_to(want, dt);
        let limit = if self.speed > 0.0 { CORNERING } else { FACING };
        if turn.abs() > limit {
            self.speed = 0.0;
            return None;
        }
        // De la pleine allure droit devant à un petit tiers au plus serré du virage.
        let corner = 1.0 - 0.7 * ((turn.abs() - 0.15) / (CORNERING - 0.15)).clamp(0.0, 1.0);
        let pace = pace * self.stride;
        if pace == 0. {
            self.speed = 0.;
            return None;
        }
        let gain = pace / PICKUP;
        let braking = (2.0 * gain * left.max(0.0)).sqrt().max(0.3 * pace);
        let goal = (pace * corner).min(braking);
        self.speed += (goal - self.speed).clamp(-2.0 * gain * dt, gain * dt);
        Some(self.speed * dt)
    }

    /// Tourne vers ce cap, en finissant doucement, et rend l'écart qui restait.
    fn turn_to(&mut self, want: f32, dt: f32) -> f32 {
        let turn = (want - self.yaw + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI;
        let rate = (0.25 + 5.0 * turn.abs()).min(TURN_RATE);
        self.yaw += turn.clamp(-rate * dt, rate * dt);
        turn
    }

    /// Un pas de poursuite vers `goal`, en ligne droite.
    ///
    /// Le plan de marche du jeu ne couvre pas tout : à Goodsprings, les geckos du puits n'ont
    /// aucun chemin jusqu'au joueur qui arrive par la colline. Une poursuite suit donc le plan
    /// tant qu'il la porte, et sinon glisse sa hauteur vers celle de la cible, comme le retour
    /// au plan d'un habitant qui se lève (voir `Crowd::stride`).
    fn hunt(&mut self, nav: &Navigation, goal: [f32; 3], pace: f32, dt: f32) {
        let to = [goal[0] - self.position[0], goal[1] - self.position[1]];
        let far = to[0].hypot(to[1]);
        let step = self.gait(to[0].atan2(to[1]), pace, f32::INFINITY, dt);
        let Some(step) = step.filter(|_| far > ARRIVED) else {
            self.speed = 0.0;
            return;
        };
        let step = step.min(far);
        let (sin, cos) = self.yaw.sin_cos();
        let next = [self.position[0] + sin * step, self.position[1] + cos * step, self.position[2]];
        // À la sortie du maillage, le sol à l'aplomb peut être celui d'un autre étage.
        // On ne raccroche qu'une marche à portée. Ailleurs la poursuite reste possible.
        let floor = self.ground.and_then(|from| nav.step(from, next))
            .or_else(|| nav.locate(next).and_then(|t| nav.step(t, next)));
        match floor {
            Some((triangle, height)) if (height - next[2]).abs() <= ARRIVED + step => {
                self.ground = Some(triangle);
                self.position = [next[0], next[1], height];
            }
            _ => {
                self.ground = None;
                let rise = if floor.is_some() { 0.0 } else { ((goal[2] - next[2]) * step / far).clamp(-step, step) };
                self.position = [next[0], next[1], next[2] + rise];
            }
        }
    }

    /// Avance d'un pas de temps à l'allure donnée, et dit s'il a bougé.
    fn walk(&mut self, nav: &Navigation, pace: f32, dt: f32) -> bool {
        self.drift = 0.0;
        if self.wait > 0.0 {
            self.wait -= dt;
            self.speed = 0.0;
            return false;
        }
        if !matches!(self.errand, Errand::Still) || !self.path.is_empty() {
            self.back = None;
        }
        if let Some(yaw) = self.back {
            self.speed = 0.0;
            if self.turn_to(yaw, dt).abs() < ALIGNED {
                self.back = None;
            }
            return false;
        }
        if self.at >= self.path.len() && !self.set_out(nav) {
            return false;
        }

        let goal = self.path[self.at];
        let to = [goal[0] - self.position[0], goal[1] - self.position[1]];
        let far = (to[0] * to[0] + to[1] * to[1]).sqrt();
        // Un virage se prend un peu avant son sommet, sauf si la suite mord alors sur le coin d'un comptoir :
        // le pas serait refusé, le même chemin recalculé, et l'on n'en repartirait plus.
        let clear = self.path.get(self.at + 1).is_none_or(|next| {
            let way = [next[0] - self.position[0], next[1] - self.position[1]];
            let probe = PROBE / way[0].hypot(way[1]).max(PROBE);
            let point = [self.position[0] + way[0] * probe, self.position[1] + way[1] * probe, self.position[2]];
            self.ground.is_none_or(|from| nav.step(from, point).is_some())
        });
        if far <= if clear { ARRIVED } else { 2.0 } {
            // Du sommet même, la suite est libre par construction ; d'un rien à côté, elle ne l'est pas.
            if let Some((triangle, height)) = self.ground.filter(|_| !clear).and_then(|from| nav.step(from, goal)) {
                (self.ground, self.position) = (Some(triangle), [goal[0], goal[1], height]);
            }
            self.at += 1;
            if self.at >= self.path.len() {
                self.arrive();
            }
            return true;
        }

        // Le modèle regarde son +Y : le lacet qui vise une direction est donc `atan2(x, y)`, et
        // non l'inverse. Voir `render::world::Cast::glance`, qui suit la même convention.
        //
        // Tant qu'il n'est pas à peu près face à son but, il tourne sur place : avancer de côté
        // ferait glisser un personnage qui marche droit devant lui.
        let want = to[0].atan2(to[1]);
        // Vers un siège ou un repère, le bout du plan n'est pas l'arrivée : il finit dans la même foulée.
        let last = self.at + 1 == self.path.len() && !self.goes_on();
        let left = if last { far - ARRIVED } else { f32::INFINITY };
        let Some(step) = self.gait(want, pace, left, dt) else { return true };
        let step = step.min(far);
        let toward = |yaw: f32| {
            let (sin, cos) = yaw.sin_cos();
            [self.position[0] + sin * step, self.position[1] + cos * step, self.position[2]]
        };

        // Le sol du plan de marche fait loi : c'est lui qui porte les escaliers et les
        // passerelles, que le champ de hauteurs du terrain ignore.
        let ahead = |yaw: f32| {
            let next = toward(yaw);
            self.ground.and_then(|from| nav.step(from, next)).map(|(triangle, height)| (triangle, [next[0], next[1], height]))
        };
        // Contre un bord, on le longe tant qu'on s'approche : à plus d'un quart de tour on s'éloignerait,
        // et l'on pourrait tourner en rond.
        let step = ahead(self.yaw).or_else(|| {
            let facing = (want - self.yaw).sin().abs() <= 0.1;
            [0.0, 0.5, -0.5, 1.0, -1.0, 1.5, -1.5].into_iter().filter(|_| facing).find_map(|aside| ahead(want + aside))
        });
        match step {
            Some((triangle, next)) => {
                self.ground = Some(triangle);
                // Posé un peu au-dessus du plan, il y descend en marchant, pas d'un coup.
                let rise = (1.5 * (next[0] - self.position[0]).hypot(next[1] - self.position[1])).max(LEVELLING * dt);
                let height = self.position[2] + (next[2] - self.position[2]).clamp(-rise, rise);
                self.position = [next[0], next[1], height];
            }
            // Le virage pris en marchant l'emmenait au bord du plan : il finit de tourner sur place.
            None if (want - self.yaw).sin().abs() > 0.1 => self.speed = 0.0,
            // Le pas sort du plan de marche : on ne le fait pas, et on se donne un autre but.
            None => {
                self.path.clear();
                self.at = 0;
                self.wait = 0.5;
                self.speed = 0.0;
            }
        }
        true
    }

    /// Le chemin jusqu'à quelqu'un. Lui comme l'autre peuvent se tenir contre un meuble, dans un trou du
    /// plan de marche : on part du bord et l'on y arrive.
    fn way_to(&self, nav: &Navigation, at: [f32; 3]) -> Option<Vec<[f32; 3]>> {
        let edge = |point, yaw| nav.locate(point).map(|_| point).or_else(|| foothold(nav, point, yaw));
        nav.route(edge(self.position, self.yaw)?, edge(at, 0.0)?)
    }

    /// Va vers celui à qui il parle, ou l'attend en se tournant vers lui.
    fn attend(&mut self, nav: &Navigation, pace: f32, dt: f32) {
        let Some(meeting) = &self.meeting else { return };
        let to = [meeting.at[0] - self.position[0], meeting.at[1] - self.position[1]];
        if meeting.comes && to[0].hypot(to[1]) > TALKING && self.at < self.path.len() {
            self.wait = 0.0;
            self.walk(nav, pace, dt);
            return;
        }
        self.coast(nav, dt);
        self.turn_to(to[0].atan2(to[1]), dt);
    }

    /// Finit son pas quand on l'arrête en marche : on ne se fige pas une jambe en l'air. Il garde son cap,
    /// même s'il se tourne déjà vers quelqu'un. Un marcheur s'arrête en huit unités, un coureur en
    /// soixante-dix : à 354 unités par seconde, il se plantait d'une image à l'autre.
    fn coast(&mut self, nav: &Navigation, dt: f32) {
        /// Ce qu'il perd d'allure par seconde, ce qui s'y ajoute selon l'élan, et l'allure sous laquelle il
        /// est arrêté.
        const LOSS: f32 = 300.0;
        const HASTE: f32 = 2.5;
        const HALT: f32 = 12.0;
        let course = *self.course.get_or_insert(self.yaw - self.drift);
        self.drift = (self.yaw - course + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI;
        self.speed = (self.speed - (LOSS + HASTE * self.speed) * dt).max(0.0);
        let (sin, cos) = course.sin_cos();
        let step = self.speed * dt;
        let next = [self.position[0] + sin * step, self.position[1] + cos * step, self.position[2]];
        match self.ground.and_then(|from| nav.step(from, next)) {
            Some((triangle, height)) if self.speed > HALT => {
                (self.ground, self.position) = (Some(triangle), [next[0], next[1], height]);
            }
            _ => (self.speed, self.drift, self.course) = (0.0, 0.0, None),
        }
    }

    /// Prend congé, et retourne où il allait.
    fn part(&mut self, nav: &Navigation) {
        let Some(meeting) = self.meeting.take() else { return };
        if meeting.comes {
            self.path = meeting.goal.and_then(|goal| nav.route(self.position, goal)).unwrap_or_default();
            self.at = 0;
        }
        // On ne se quitte pas d'un bloc à la dernière syllabe.
        self.wait = 0.5 + self.phase;
    }

    /// Se met en route vers un nouveau but, et dit s'il en a trouvé un.
    fn set_out(&mut self, nav: &Navigation) -> bool {
        self.path.clear();
        self.at = 0;
        if self.ground.is_none() {
            self.ground = floor_under(nav, self.position);
        }
        let Some(_) = self.ground else {
            self.errand = Errand::Still;
            return false;
        };

        self.seed = shuffle(self.seed);
        let goal = match &mut self.errand {
            Errand::Still => None,
            Errand::Sandbox { home, radius, .. } => nav.stroll(*home, *radius, self.seed),
            Errand::Patrol { markers, next, forward, loops } => {
                let goal = markers.get(*next).copied();
                match (*forward, *loops) {
                    // Une route bouclée se parcourt toujours dans le même sens ; une route
                    // ouverte se refait à l'envers, faute de quoi le patrouilleur reviendrait à
                    // son point de départ en traversant tout ce qu'il a déjà parcouru.
                    (true, true) => *next = (*next + 1) % markers.len().max(1),
                    (true, false) if *next + 1 < markers.len() => *next += 1,
                    (true, false) => *forward = false,
                    (false, _) if *next > 0 => *next -= 1,
                    (false, _) => *forward = true,
                }
                goal
            }
        };

        let Some(goal) = goal else {
            // Rien à viser : on ne réessaie pas à chaque image.
            self.wait = 2.0;
            return false;
        };
        match nav.route(self.position, goal) {
            Some(path) if !path.is_empty() => {
                self.path = path;
                true
            }
            // Le but est hors d'atteinte — de l'autre côté d'un îlot du plan de marche. On souffle
            // avant d'en tirer un autre plutôt que de recommencer un A* à chaque image.
            _ => {
                self.wait = 3.0;
                false
            }
        }
    }

    /// Quelques pas en ligne droite, hors du plan de marche. Les tout derniers se font sans se tourner :
    /// personne ne fait demi-tour pour un pied.
    fn step_off_plan(&mut self, target: [f32; 3], pace: f32, dt: f32) {
        let to = [target[0] - self.position[0], target[1] - self.position[1]];
        let far = to[0].hypot(to[1]);
        self.wait = 0.0;
        if far < 1e-3 {
            return;
        }
        let want = to[0].atan2(to[1]);
        let step = if far <= SIDESTEP {
            self.drift = (self.yaw - want + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI;
            self.speed = 0.4 * pace * self.stride;
            self.speed * dt
        } else {
            self.drift = 0.0;
            let Some(step) = self.gait(want, pace, far, dt) else { return };
            step
        };
        let step = step.min(far);
        // De près, droit au but : à suivre son nez, il passerait à côté.
        let (x, y) = if far <= ARRIVED { (to[0] / far, to[1] / far) } else { self.yaw.sin_cos() };
        self.position = [
            self.position[0] + x * step,
            self.position[1] + y * step,
            self.position[2] + (target[2] - self.position[2]) * step / far,
        ];
    }

    /// Arrivé au bout de son chemin : il souffle un peu avant de repartir.
    fn arrive(&mut self) {
        self.halted = true;
        self.path.clear();
        self.at = 0;
        if self.goes_on() {
            return;
        }
        self.speed = 0.0;
        // De deux à six secondes, selon l'habitant : une foule qui repart toute en même temps se
        // voit autant qu'une foule qui respire à l'unisson.
        self.wait = 2.0 + self.phase * 4.0;
    }
}

/// La population de la zone, et le petit groupe qu'on anime réellement.
pub struct Crowd {
    people: Vec<Person>,
    /// Habitants en scène, par rang dans `people`, **triés**.
    ///
    /// Le tri n'est pas cosmétique : c'est lui qui permet de comparer la scène d'une image à
    /// l'autre sans dépendre de l'ordre dans lequel le tri par distance les a sortis, et donc de
    /// ne réinstaller la géométrie que quand la distribution change vraiment.
    on_stage: Vec<usize>,
    /// Temps écoulé, en secondes : c'est lui qui fait avancer toutes les séquences.
    clock: f32,
    /// Tampon du tri par distance, réutilisé d'une image à l'autre.
    ranked: Vec<(f32, usize)>,
    /// Les places où s'asseoir, et la durée des séquences d'entrée et de sortie de chaque sorte.
    seats: Vec<Seat>,
    settle: HashMap<SeatKind, (f32, f32)>,
    /// Les repères où se tenir, et le squelette de chaque corps : voir [`posts`].
    posts: Vec<Post>,
    rigs: Vec<usize>,
    /// La place que prend chaque corps, et le joueur qu'on croise : voir [`bulk`].
    bulks: Vec<bulk::Bulk>,
    visitor: bulk::Visitor,
    /// Heure de jeu à laquelle les occupations ont été distribuées la dernière fois.
    ///
    /// Les paquets d'un habitant ont des horaires : il dort la nuit, mange à midi, patrouille le
    /// reste du temps. On ne redistribue qu'au changement d'heure — soixante fois moins souvent
    /// qu'à chaque image, et sans que personne ne s'en aperçoive.
    hour: f32,
}

impl Crowd {
    pub fn new(people: Vec<Person>) -> Crowd {
        Crowd {
            people,
            on_stage: Vec::new(),
            clock: 0.0,
            ranked: Vec::new(),
            seats: Vec::new(),
            settle: HashMap::new(),
            posts: Vec::new(),
            rigs: Vec::new(),
            bulks: Vec::new(),
            visitor: bulk::Visitor::default(),
            hour: f32::NAN,
        }
    }

    /// Donne les places de la zone, et la durée des séquences pour s'y asseoir et s'en lever. Une
    /// sorte de place dont les séquences manquent n'est jamais choisie.
    pub fn set_seats(&mut self, seats: Vec<Seat>, settle: HashMap<SeatKind, (f32, f32)>) {
        self.seats = seats.into_iter().filter(|seat| settle.contains_key(&seat.kind)).collect();
        self.settle = settle;
    }

    pub fn seats(&self) -> &[Seat] {
        &self.seats
    }

    /// Fait asseoir l'habitant de ce rang sur une place libre de ce meuble, ou le fait se lever
    /// avec `furniture` à zéro : ce que les scripts décident (`machine.sit`). Rend `true` si
    /// quelque chose a changé.
    pub fn seat(&mut self, number: usize, furniture: u32) -> bool {
        let Some(person) = self.people.get(number) else { return false };
        match (furniture, person.sitting) {
            (0, Some(sitting)) if sitting.stage != SitStage::Leaving => {
                let person = &mut self.people[number];
                person.sitting = Some(Sitting { stage: SitStage::Leaving, time: 0.0, ..sitting });
                true
            }
            (0, _) => false,
            (furniture, Some(sitting)) if self.seats[sitting.seat].furniture == furniture => false,
            (furniture, None) if person.told && person.heading_to.is_some_and(|seat| self.seats[seat].furniture == furniture) => false,
            (furniture, _) => {
                let position = person.position;
                let Some(seat) = self
                    .seats
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| s.furniture == furniture && !s.taken)
                    .min_by(|a, b| distance(a.1.entry, position).total_cmp(&distance(b.1.entry, position)))
                    .map(|(rank, _)| rank)
                else {
                    return false;
                };
                self.release(number);
                // Il est devant : il finit d'y aller. De plus loin, le script l'y pose, comme il l'entend.
                let near = distance(self.seats[seat].entry, position) <= ARRIVED * 4.0;
                if near && self.clock > SETTLING && self.seats[seat].kind != SeatKind::Cross {
                    self.seats[seat].taken = true;
                    let person = &mut self.people[number];
                    (person.path, person.at) = (Vec::new(), 0);
                    (person.heading_to, person.told) = (Some(seat), true);
                    return true;
                }
                self.sit_down(number, seat, f32::INFINITY);
                // On le découvre en arrivant : il y est depuis longtemps.
                if let Some(sitting) = self.people[number].sitting.as_mut().filter(|_| self.clock <= SETTLING) {
                    sitting.stage = SitStage::Seated;
                }
                true
            }
        }
    }

    /// Libère la place qu'il occupe ou vers laquelle il va.
    fn release(&mut self, number: usize) {
        let person = &mut self.people[number];
        for rank in [person.sitting.map(|s| s.seat), person.heading_to.take()].into_iter().flatten() {
            if let Some(seat) = self.seats.get_mut(rank) {
                seat.taken = false;
            }
        }
        person.sitting = None;
        (person.approach, person.told) = (0.0, false);
        if let Some(watch) = person.watch.take() {
            self.posts[watch.post].taken = false;
        }
    }

    /// L'installe au repère de la place, tourné vers elle, et lance la séquence d'entrée.
    fn sit_down(&mut self, number: usize, seat: usize, stay: f32) {
        let place = &mut self.seats[seat];
        place.taken = true;
        let person = &mut self.people[number];
        person.position = place.entry;
        person.yaw = place.yaw;
        person.ground = None;
        person.path.clear();
        person.at = 0;
        person.speed = 0.0;
        person.heading_to = None;
        person.drift = 0.0;
        (person.approach, person.told, person.back) = (0.0, false, None);
        person.sitting = Some(Sitting { seat, stage: SitStage::Entering, time: 0.0, stay });
    }

    /// Fait avancer l'assise : entrer, rester, se lever. Rend `true` tant qu'il est occupé à
    /// cela, et qu'il ne doit donc pas marcher.
    fn settle(&mut self, number: usize, dt: f32) -> bool {
        let Some(mut sitting) = self.people[number].sitting else { return false };
        let kind = self.seats[sitting.seat].kind;
        let (enter, exit) = self.settle.get(&kind).copied().unwrap_or((0.0, 0.0));
        sitting.time += dt;
        match sitting.stage {
            SitStage::Entering if sitting.time >= enter => {
                sitting = Sitting { stage: SitStage::Seated, time: 0.0, ..sitting };
            }
            // On finit sa phrase avant de se lever.
            SitStage::Seated if sitting.time >= sitting.stay && self.people[number].meeting.is_none() => {
                sitting = Sitting { stage: SitStage::Leaving, time: 0.0, ..sitting };
            }
            SitStage::Leaving if sitting.time >= exit => {
                self.release(number);
                let person = &mut self.people[number];
                // Debout, il souffle avant de reprendre sa ronde.
                person.wait = 1.0 + person.phase * 2.0;
                return true;
            }
            _ => {}
        }
        self.people[number].sitting = Some(sitting);
        true
    }

    /// À l'arrivée dans la zone, ceux qui vaquent librement sont déjà assis s'il y a une place
    /// libre à moins de [`SEATED_REACH`] de lui et dans son rayon. Le jeu
    /// fait de même — on entre au Prospector Saloon et des clients sont attablés —, et c'est la
    /// seule façon d'asseoir quelqu'un dans une cellule close, qui n'a pas encore de plan de
    /// marche pour l'y mener.
    fn settle_in(&mut self) {
        for number in 0..self.people.len() {
            if self.people[number].presence == Presence::Here {
                self.install(number);
            }
        }
    }

    /// Met cet habitant là où son occupation l'aurait déjà mené : voir [`Crowd::settle_in`]. Celui qu'on
    /// attend d'ailleurs est encore absent.
    pub fn install(&mut self, number: usize) {
        if self.people[number].sitting.is_some() {
            return;
        }
        if let Some(cross) = self.cross_of(number) {
            self.release(number);
            self.sit_down(number, cross, ALL_NIGHT);
            if let Some(sitting) = &mut self.people[number].sitting {
                sitting.stage = SitStage::Seated;
                sitting.time = (shuffle(cross as u32 ^ 0xA11) % 1000) as f32 / 100.0;
            }
            return;
        }
        let person = &self.people[number];
        let Errand::Sandbox { home, radius, habit } = person.errand else { return };
        // Le lit d'un dormeur est celui de sa chambre, où que la journée l'ait laissé.
        let (around, reach) = match habit {
            Habit::Sleep => (home, f32::INFINITY),
            _ => (person.position, SEATED_REACH),
        };
        let nearest = (0..self.seats.len())
            .filter(|&rank| {
                let seat = &self.seats[rank];
                habit.suits(seat.kind)
                    && !seat.taken
                    && distance(seat.entry, home) <= radius
                    && distance(seat.entry, around) <= reach
            })
            .min_by(|&a, &b| distance(self.seats[a].entry, around).total_cmp(&distance(self.seats[b].entry, around)));
        // S'il y a aussi des repères par là, quelques-uns y sont déjà.
        let mut posts = self.free_posts(number);
        posts.retain(|&rank| distance(self.posts[rank].entry, around) <= reach);
        let roll = shuffle(self.people[number].seed ^ 0x90575) as usize;
        if !posts.is_empty() && (nearest.is_none() || roll % 3 == 0) {
            self.already_at(number, posts[(roll >> 8) % posts.len()]);
            return;
        }
        let Some(seat) = nearest else {
            // Ni siège ni repère : il est là, à souffler. Tous se mettaient en marche à l'image où l'on entrait.
            let person = &mut self.people[number];
            person.wait = person.wait.max(1.0 + person.phase * 8.0);
            return;
        };
        let stay = match habit {
            Habit::Sleep => ALL_NIGHT,
            _ => 30.0 + (shuffle(person.seed ^ 0x57A7) % 9000) as f32 / 100.0,
        };
        self.release(number);
        self.sit_down(number, seat, stay);
        // Déjà assis, et depuis un moment : pas de séquence d'entrée sous les yeux du joueur.
        if let Some(sitting) = &mut self.people[number].sitting {
            sitting.stage = SitStage::Seated;
            sitting.time = (shuffle(sitting.seat as u32 ^ 0xA11) % 1000) as f32 / 100.0;
        }
    }

    /// La croix où son paquet l'envoie. À Nipton comme au Fort, les suppliciés sont posés à côté, avec un
    /// paquet de voyage vers le meuble : le jeu les y attache d'emblée.
    fn cross_of(&self, number: usize) -> Option<usize> {
        let Errand::Patrol { markers, .. } = &self.people[number].errand else { return None };
        let &[goal] = markers.as_slice() else { return None };
        self.seats.iter().position(|seat| seat.kind == SeatKind::Cross && !seat.taken && distance(seat.entry, goal) < 1.0)
    }

    /// Un habitant en ronde libre (`Sandbox`) qui cherche un nouveau but : une fois sur deux, une
    /// place ou un repère libre dans son rayon, comme les habitants du jeu qui s'attablent d'eux-mêmes. À
    /// l'heure du repas ou du coucher, à tous les coups. Rend le chemin vers son repère.
    fn choose_seat(&mut self, number: usize, nav: &Navigation) -> bool {
        let person = &self.people[number];
        let Errand::Sandbox { home, radius, habit } = person.errand else { return false };
        if person.heading_to.is_some() || person.sitting.is_some() || person.watch.is_some() || person.at < person.path.len() || person.wait > 0.0 {
            return false;
        }
        let roll = shuffle(person.seed ^ 0x5EA7);
        if habit == Habit::Free && roll % 2 == 0 {
            return false;
        }
        let free = |&rank: &usize| {
            let seat = &self.seats[rank];
            habit.suits(seat.kind) && !seat.taken && distance(seat.entry, home) <= radius
        };
        let seat = match habit {
            // Son lit est le plus proche de l'endroit où son paquet l'envoie dormir.
            Habit::Sleep => (0..self.seats.len())
                .filter(free)
                .min_by(|&a, &b| distance(self.seats[a].entry, home).total_cmp(&distance(self.seats[b].entry, home))),
            _ => {
                let candidates: Vec<usize> = (0..self.seats.len()).filter(free).collect();
                // Un repère vaut une chaise : 1 424 sont posés pour cela.
                let posts = self.free_posts(number);
                let pick = (roll >> 8) as usize % (candidates.len() + posts.len()).max(1);
                if let Some(&post) = pick.checked_sub(candidates.len()).and_then(|rank| posts.get(rank)) {
                    return self.head_for_post(number, post, nav);
                }
                candidates.get(pick).copied()
            }
        };
        let Some(seat) = seat else { return false };
        // Le plan de marche du jeu s'écarte des meubles : le repère tombe dans le trou qu'il laisse
        // autour d'une table. On marche jusqu'au bord praticable le plus proche, puis on fait les
        // derniers pas hors du plan — voir [`Crowd::stride`].
        let place = &self.seats[seat];
        let Some(goal) = foothold(nav, place.entry, place.yaw) else { return false };
        let Some(path) = nav.route(person.position, goal) else { return false };
        let person = &mut self.people[number];
        person.seed = shuffle(person.seed);
        person.path = path;
        person.at = 0;
        person.heading_to = Some(seat);
        self.seats[seat].taken = true;
        true
    }

    /// Les quelques pas faits hors du plan de marche : du bord praticable jusqu'à la place qu'il
    /// vise, où il s'assoit, ou de sa place, une fois levé, jusqu'au bord. Rend `true` tant qu'il
    /// est occupé à cela, et qu'il ne doit donc pas suivre son chemin ordinaire.
    fn stride(&mut self, number: usize, nav: &Navigation, pace: f32, dt: f32) -> bool {
        let person = &mut self.people[number];
        // Hors du plan de marche ou à son bord, parce qu'il vient de se lever ou qu'on l'a posé là : on cherche
        // une fois par où le regagner franchement, sans quoi son premier pas retomberait dans le trou.
        if person.sitting.is_none() && person.heading_to.is_none() && person.ground.is_none() && person.rejoin.is_none() {
            person.ground = open_floor(nav, person.position);
            if person.ground.is_none() {
                // Il n'a nulle part où aller : le barman reste derrière son comptoir, face à la salle.
                if matches!(person.errand, Errand::Still) && person.meeting.is_none() {
                    return false;
                }
                if person.wait > 0.0 {
                    person.wait -= dt;
                    person.speed = 0.0;
                    return true;
                }
                person.rejoin = foothold(nav, person.position, person.yaw);
            }
        }
        let target = match (person.heading_to, person.rejoin) {
            (Some(seat), _) if person.at >= person.path.len() => self.seats[seat].entry,
            (None, Some(point)) => point,
            _ => return false,
        };
        let person = &mut self.people[number];
        let to = [target[0] - person.position[0], target[1] - person.position[1]];
        let far = (to[0] * to[0] + to[1] * to[1]).sqrt();

        if let Some(seat) = person.heading_to {
            person.approach += dt;
            // Au repère, il se met d'abord dos au siège : la séquence part de là. Que quelque chose l'en
            // empêche, et il s'assoit tout de même au bout d'un moment.
            let ready = far <= THERE && {
                person.speed = 0.0;
                person.drift = 0.0;
                person.turn_to(self.seats[seat].yaw, dt).abs() < ALIGNED
            };
            if ready || person.approach > LATE && far <= ARRIVED {
                // Assis de vingt secondes à une minute, selon l'habitant. Un repas dure deux
                // fois plus, et une nuit jusqu'au matin.
                let short = 20.0 + (shuffle(person.seed) % 4000) as f32 / 100.0;
                let stay = match person.errand {
                    _ if person.told => f32::INFINITY,
                    Errand::Sandbox { habit: Habit::Sleep, .. } => ALL_NIGHT,
                    Errand::Sandbox { habit: Habit::Eat, .. } => short * 2.0,
                    _ => short,
                };
                self.sit_down(number, seat, stay);
                return true;
            }
            if far <= THERE {
                return true;
            }
        } else if far <= THERE {
            person.rejoin = None;
            person.ground = floor_under(nav, target);
            person.speed = 0.0;
            person.drift = 0.0;
            person.wait = 0.2;
            return true;
        }
        // Trop loin pour quelques pas hors du plan : on renonce plutôt que de traverser un mur.
        if far > ARRIVED * (FOOTHOLD_STEPS as f32 + 3.0) || person.approach > 2.0 * LATE {
            person.rejoin = None;
            self.release(number);
            return false;
        }

        person.step_off_plan(target, pace, dt);
        true
    }

    /// Lance l'habitant de cette référence à la poursuite de `goal`, ou l'arrête là où il est.
    /// Voir [`Person::hunt`].
    pub fn hunt(&mut self, reference: u32, goal: Option<[f32; 3]>, pace: f32) -> bool {
        let Some(number) = self.people.iter().position(|p| p.reference == reference && reference != 0) else {
            return false;
        };
        if goal.is_some() && self.people[number].hunting.is_none() {
            // Il quitte sa place et son occupation pour se battre.
            self.release(number);
            self.people[number].direct(Errand::Still);
            self.people[number].drive = Default::default();
        }
        let who = &mut self.people[number];
        who.meeting = None;
        who.hunting = goal;
        who.hunt_pace = pace;
        who.drive.stop_facing();
        if goal.is_some() {
            (who.drift, who.course) = (0.0, None);
        } else if who.speed > 0.0 && who.course.is_none() {
            who.course = Some(who.yaw - who.drift);
        }
        true
    }

    /// Lui fait laisser là son occupation pour se battre : sa place assise, son repère, sa ronde.
    /// Celui qu'un script a assis y reste. Un fumeur attaqué à son repère se remettait sans cesse
    /// dans l'axe du mur, le dos à son agresseur.
    pub fn rise(&mut self, number: usize) {
        if self.people[number].sitting.is_none_or(|s| s.stay.is_finite()) {
            self.release(number);
            self.people[number].direct(Errand::Still);
        }
    }

    /// Il change d'occupation : il se lève en prenant son temps, ou renonce à la place où il allait.
    fn leave_seat(&mut self, number: usize) {
        match self.people[number].sitting {
            Some(sitting) if sitting.stay.is_finite() && sitting.stage != SitStage::Leaving => {
                self.people[number].sitting = Some(Sitting { stage: SitStage::Leaving, time: 0.0, ..sitting });
            }
            Some(_) => {}
            None => {
                if !self.people[number].leave_post() {
                    self.release(number);
                }
            }
        }
    }

    /// Ses conditions désignent ce paquet : il en fait l'occupation, et le garde jusqu'à ce qu'on
    /// lui en désigne un autre. Rend `false` si personne ici ne porte cette référence.
    ///
    /// 1 539 des 6 385 personnages placés dans le jeu ont au moins un paquet à conditions. Ils
    /// restaient plantés dès que le premier retenu était une ronde, un repas ou une nuit.
    pub fn follow(&mut self, reference: u32, package: u32, nav: &Navigation) -> bool {
        let Some(number) = self.people.iter().position(|p| p.reference == reference && reference != 0) else {
            return false;
        };
        let hour = self.hour;
        let who = &mut self.people[number];
        let ordered = std::mem::take(&mut who.ordered);
        who.package = Some(package);
        if ordered {
            who.doing = usize::MAX;
        }
        if hour.is_nan() || !who.reconsider(hour) {
            return true;
        }
        // Sa journée se passe dans un autre coin de la pièce, que le plan de marche ne relie pas.
        if let Errand::Sandbox { home, radius, .. } = who.errand
            && distance(who.position, home) > radius
            && nav.route(who.position, home).is_none()
        {
            self.release(number);
            let who = &mut self.people[number];
            (who.position, who.ground) = (home, None);
        } else {
            self.leave_seat(number);
        }
        true
    }

    /// Rend à son emploi du temps quelqu'un qu'un combat ou une quête menait.
    pub fn resume(&mut self, reference: u32) {
        let hour = self.hour;
        let Some(who) = self.people.iter_mut().find(|p| p.reference == reference && reference != 0) else { return };
        who.hunting = None;
        who.drift = 0.0;
        if std::mem::take(&mut who.ordered) {
            who.doing = usize::MAX;
            who.errand = Errand::Still;
            if !hour.is_nan() {
                who.reconsider(hour);
            }
        }
    }

    /// Celui-ci dort-il ?
    pub fn is_asleep(&self, number: usize) -> bool {
        self.people[number].sitting.is_some_and(|s| {
            s.stage == SitStage::Seated && self.seats.get(s.seat).is_some_and(|seat| seat.kind.is_bed())
        })
    }

    /// Tire un dormeur du lit : il se lève, et se recouchera de lui-même.
    pub fn wake(&mut self, reference: u32) -> bool {
        let Some(number) = self.people.iter().position(|p| p.reference == reference && reference != 0) else {
            return false;
        };
        let asleep = self.is_asleep(number);
        if asleep {
            self.leave_seat(number);
        }
        asleep
    }

    /// Il quitte sa place à l'allure de quelqu'un qui n'est pas pressé.
    pub fn take_leave(&mut self, number: usize) {
        self.leave_seat(number);
    }

    /// Il est debout, et rien ne le retient.
    pub fn is_up(&self, number: usize) -> bool {
        let who = &self.people[number];
        who.sitting.is_none() && who.watch.is_none() && !who.rising
    }

    /// Le plan de marche mène-t-il de chez lui jusque-là, une fois debout ?
    pub fn leads(&self, number: usize, at: [f32; 3], nav: &Navigation) -> bool {
        self.people[number].way_to(nav, at).is_some()
    }

    /// Tourne l'habitant de cette référence vers `point`, à l'allure d'un pas tournant, et dit
    /// s'il lui fait face.
    pub fn face(&mut self, reference: u32, point: [f32; 3], dt: f32) -> bool {
        let Some(person) = self.people.iter_mut().find(|p| p.reference == reference && reference != 0) else {
            return false;
        };
        person.remember_facing();
        let to = [point[0] - person.position[0], point[1] - person.position[1]];
        person.turn_to(to[0].atan2(to[1]), dt).abs() <= FACING
    }

    /// Arrête l'habitant de cette référence pour qu'il parle à `with`, qui se tient en `at`. À redemander
    /// à chaque image. `comes` : c'est à lui de faire le chemin. Assis, il ne quitte pas sa place.
    ///
    /// Rend `true` quand il est prêt : assez près, arrêté, et tourné vers l'autre s'il est debout.
    pub fn meet(&mut self, reference: u32, with: u32, at: [f32; 3], comes: bool, nav: &Navigation) -> bool {
        let Some(who) = self.people.iter_mut().find(|p| p.reference == reference && reference != 0) else { return false };
        let to = [at[0] - who.position[0], at[1] - who.position[1]];
        match &mut who.meeting {
            Some(meeting) if meeting.with == with => (meeting.at, meeting.left) = (at, LAPSED),
            _ => {
                who.remember_facing();
                let goal = who.path.get(who.at..).and_then(|rest| rest.last().copied());
                let comes = comes && who.sitting.is_none() && to[0].hypot(to[1]) > TALKING;
                if comes {
                    who.path = who.way_to(nav, at).unwrap_or_default();
                    who.at = 0;
                }
                who.meeting = Some(Meeting { with, at, comes, goal, left: LAPSED });
            }
        }
        let turn = (to[0].atan2(to[1]) - who.yaw + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI;
        match who.sitting {
            Some(sitting) => sitting.stage == SitStage::Seated,
            None => who.speed == 0.0 && turn.abs() <= FACING,
        }
    }

    /// Peut-il marcher jusqu'à cette personne-là ?
    pub fn can_reach(&self, number: usize, at: [f32; 3], nav: &Navigation) -> bool {
        self.people[number].sitting.is_none() && self.people[number].way_to(nav, at).is_some()
    }

    /// Lui fait prendre congé.
    pub fn part(&mut self, reference: u32, nav: &Navigation) {
        if let Some(who) = self.people.iter_mut().find(|p| p.reference == reference && reference != 0) {
            who.part(nav);
        }
    }

    pub fn people(&self) -> &[Person] {
        &self.people
    }

    /// Pose l'habitant de cette référence à un endroit, d'un coup, et rend son rang. Il quitte son
    /// siège, oublie son chemin, et reprend ses occupations de là.
    pub fn put(&mut self, reference: u32, position: [f32; 3], yaw: f32) -> Option<usize> {
        let number = self.people.iter().position(|p| p.reference == reference && reference != 0)?;
        self.release(number);
        let hour = self.hour;
        let who = &mut self.people[number];
        (who.position, who.yaw) = (position, yaw);
        (who.ground, who.rejoin, who.hunting, who.meeting) = (None, None, None, None);
        (who.speed, who.wait) = (0.0, 0.0);
        who.path.clear();
        who.at = 0;
        who.doing = usize::MAX;
        who.errand = Errand::Still;
        if !hour.is_nan() {
            who.reconsider(hour);
        }
        Some(number)
    }

    /// Envoie l'habitant de cette référence vers `goal`, ou le fixe sur place.
    ///
    /// Quand le plan de marche ne mène pas au but — un marqueur posé sur un meuble, hors du
    /// maillage —, il y est posé directement : mieux vaut un pas de côté qu'un personnage qui
    /// reste planté et bloque la scène qui l'attend.
    pub fn direct(&mut self, reference: u32, goal: Option<[f32; 3]>, nav: &Navigation) -> bool {
        let Some(number) = self.people.iter().position(|p| p.reference == reference && reference != 0) else {
            return false;
        };
        // Envoyé ailleurs : il quitte sa place, s'il en avait une.
        self.release(number);
        let who = &mut self.people[number];
        let Some(goal) = goal else {
            who.direct(Errand::Still);
            return true;
        };
        let walkable = nav.locate(who.position).is_some() && nav.route(who.position, goal).is_some();
        match walkable {
            true => who.direct(Errand::Patrol { markers: vec![goal], next: 0, forward: true, loops: false }),
            false => {
                who.position = goal;
                who.ground = None;
                who.direct(Errand::Still);
            }
        }
        true
    }

    /// Lui donne une occupation, qui vaut jusqu'à la prochaine consigne ou jusqu'à [`Crowd::resume`].
    pub fn occupy(&mut self, reference: u32, errand: Errand) {
        if let Some(number) = self.people.iter().position(|p| p.reference == reference && reference != 0) {
            self.leave_seat(number);
            self.people[number].direct(errand);
        }
    }

    /// Combien d'habitants ont une occupation qui les fait bouger.
    pub fn busy(&self) -> usize {
        self.people.iter().filter(|p| p.duties.iter().any(|d| d.errand != Errand::Still)).count()
    }

    /// Les habitants en scène, par rang dans `people`.
    pub fn on_stage(&self) -> &[usize] {
        &self.on_stage
    }

    pub fn is_empty(&self) -> bool {
        self.people.is_empty()
    }

    /// Fait avancer l'horloge commune.
    pub fn advance(&mut self, dt: f32) {
        self.clock += dt;
        for person in self.people.iter_mut() {
            if let Presence::Fallen(since) = &mut person.presence {
                *since += dt;
            }
        }
    }

    /// Quelqu'un de plus, venu d'un autre lieu. Rend son rang.
    pub fn welcome(&mut self, person: Person) -> usize {
        self.people.push(person);
        self.people.len() - 1
    }

    /// Un corps de plus au catalogue : son squelette, et la place qu'il prend.
    pub fn learn_body(&mut self, rig: usize, bulk: bulk::Bulk) {
        self.rigs.push(rig);
        self.bulks.push(bulk);
    }

    /// Lui donne une autre tenue, par son rang dans le catalogue.
    pub fn dress(&mut self, number: usize, body: usize, complexion: Option<[u8; 3]>) {
        if let Some(person) = self.people.get_mut(number) {
            person.body = body;
            person.complexion = complexion;
        }
    }

    /// Dit si l'habitant de ce rang est là et vivant, et rend `true` si son état a changé. Un mort
    /// garde son compte de secondes ; un absent qui revient repart vivant, ou déjà au sol s'il
    /// était mort.
    pub fn set_presence(&mut self, number: usize, present: bool, dead: bool) -> bool {
        let Some(person) = self.people.get_mut(number) else { return false };
        let next = match (present, dead, person.presence) {
            (false, _, _) => Presence::Absent,
            (true, true, Presence::Fallen(since)) => Presence::Fallen(since),
            // Mort sans qu'on l'ait vu tomber — tué ailleurs, ou à l'arrivée d'une partie : il
            // est déjà au sol.
            (true, true, Presence::Absent) => Presence::Fallen(f32::INFINITY),
            (true, true, Presence::Here) => Presence::Fallen(0.0),
            (true, false, _) => Presence::Here,
        };
        let changed = next != person.presence;
        if changed && next != Presence::Here {
            person.speed = 0.0;
        }
        person.presence = next;
        // Parti ailleurs, il laisse sa chaise aux autres.
        if changed && next == Presence::Absent {
            self.release(number);
        }
        changed
    }

    /// Repose un mort là où sa chute l'a mené. Il n'est plus assis nulle part.
    pub fn lay(&mut self, number: usize, position: [f32; 3]) {
        self.release(number);
        let who = &mut self.people[number];
        who.position = position;
        who.speed = 0.0;
        (who.ground, who.rejoin, who.hunting) = (None, None, None);
        who.path.clear();
    }

    /// Tous les morts le sont depuis toujours : voir [`Presence::Fallen`].
    pub fn lay_the_dead(&mut self) {
        for person in &mut self.people {
            if let Presence::Fallen(since) = &mut person.presence {
                *since = f32::INFINITY;
            }
        }
    }

    /// Dit dans quel état les scripts ont mis cet habitant.
    pub fn set_mobility(&mut self, number: usize, limp: Option<Limp>, stride: f32) {
        if let Some(person) = self.people.get_mut(number) {
            person.limp = limp;
            person.stride = stride;
        }
    }

    pub fn set_gesturing(&mut self, number: usize, gesturing: bool) {
        if let Some(person) = self.people.get_mut(number) {
            person.gesturing = gesturing;
        }
    }

    pub fn set_rising(&mut self, number: usize, rising: bool) {
        if let Some(person) = self.people.get_mut(number) {
            person.rising = rising;
        }
    }

    #[cfg(test)]
    fn stir(&mut self, nav: &Navigation, eye: [f32; 3], hour: f32, pace: f32, dt: f32) -> usize {
        self.stir_in(nav, &CollisionWorld::default(), eye, hour, pace, dt)
    }

    /// Fait vaquer à leurs occupations les habitants assez proches, et dit combien marchent.
    ///
    /// `hour` est l'heure de jeu, qui décide de qui est de service ; `pace` l'allure de marche,
    /// lue sur l'animation elle-même pour que les pieds ne patinent pas.
    pub fn stir_in(&mut self, nav: &Navigation, solid: &CollisionWorld, eye: [f32; 3], hour: f32, pace: f32, dt: f32) -> usize {
        // Une nouvelle heure sonne : chacun reprend l'occupation qui lui revient.
        if self.hour.is_nan() || self.hour.floor() != hour.floor() {
            // À l'arrivée, ou après une nuit passée à dormir, chacun est déjà où l'heure le veut.
            let first = self.hour.is_nan() || (hour - self.hour).rem_euclid(24.0) > SKIPPED;
            self.hour = hour;
            for number in 0..self.people.len() {
                if self.people[number].reconsider(hour) {
                    self.leave_seat(number);
                }
            }
            if first {
                self.settle_in();
            }
        }

        let mut walking = 0;
        for number in 0..self.people.len() {
            let who = &mut self.people[number];
            let (from, ground) = (who.position, who.ground);
            // Ne pas reprojeter à chaque image une allure déjà réduite par la paroi.
            if dt > 0.0 {
                if who.speed > 0.0 {
                    who.speed = who.speed.max(who.sliding);
                }
                who.sliding = 0.0;
            }
            self.live(number, nav, eye, pace, dt);
            self.jostle(nav, number, from, ground, dt);
            self.stop_at_wall(nav, solid, number, from, ground, dt);
            walking += self.people[number].is_walking() as usize;
        }
        walking
    }

    /// Un instant de la vie d'un habitant, sans égard pour ceux qu'il croise.
    fn live(&mut self, number: usize, nav: &Navigation, eye: [f32; 3], pace: f32, dt: f32) {
        let person = &mut self.people[number];
        let squared: f32 = (0..3).map(|a| (person.position[a] - eye[a]).powi(2)).sum();
        if squared > LIVE_RADIUS * LIVE_RADIUS || person.presence != Presence::Here || person.limp.is_some() || person.rising {
            person.speed = 0.0;
            return;
        }
        if let Some(meeting) = &mut person.meeting {
            meeting.left -= dt;
            if meeting.left <= 0.0 {
                person.part(nav);
            }
        }
        if self.settle(number, dt) {
            return;
        }
        if let Some(goal) = self.people[number].hunting {
            let person = &mut self.people[number];
            person.pursue(nav, goal, dt);
            return;
        }
        // On vient de l'arrêter en pleine poursuite.
        if self.people[number].course.is_some() && self.people[number].meeting.is_none() {
            return self.people[number].coast(nav, dt);
        }
        if self.people[number].meeting.is_some() {
            // Celui qui se déplace regagne d'abord le plan de marche, s'il était contre un meuble.
            let person = &self.people[number];
            let astray = person.ground.is_none() && person.heading_to.is_none() && person.meeting.as_ref().is_some_and(|m| m.comes);
            if astray && self.stride(number, nav, pace, dt) {
                return;
            }
            let person = &mut self.people[number];
            person.attend(nav, pace, dt);
            return;
        }
        if self.keep_post(number, nav, pace, dt) || self.stride(number, nav, pace, dt) {
            return;
        }
        self.choose_seat(number, nav);
        let person = &mut self.people[number];
        person.walk(nav, pace, dt);
        self.halt_at_post(number);
    }

    /// Redistribue la scène autour de `eye`, et dit si elle a changé.
    ///
    /// Un `true` oblige l'appelant à réinstaller la géométrie des emplacements ; un `false` lui
    /// permet de se contenter de redéformer les peaux déjà en place, ce qui est le cas de
    /// l'immense majorité des images.
    pub fn restage(&mut self, eye: [f32; 3]) -> bool {
        self.ranked.clear();
        for (number, person) in self.people.iter().enumerate() {
            if person.presence == Presence::Absent {
                continue;
            }
            let squared: f32 =
                (0..3).map(|a| (person.position[a] - eye[a]).powi(2)).sum();
            // Déjà en scène : on le garde un peu au-delà du rayon d'entrée.
            let limit = match self.on_stage.binary_search(&number).is_ok() {
                true => STAGE_RADIUS * STAGE_HYSTERESIS,
                false => STAGE_RADIUS,
            };
            if squared <= limit * limit {
                self.ranked.push((squared, number));
            }
        }

        // Les plus proches d'abord ; à égalité, le rang décide, pour que la scène ne dépende que
        // de la position du joueur.
        self.ranked.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        self.ranked.truncate(STAGE_SIZE);

        let mut chosen: Vec<usize> = self.ranked.iter().map(|&(_, number)| number).collect();
        chosen.sort_unstable();
        let changed = chosen != self.on_stage;
        self.on_stage = chosen;
        changed
    }

    /// Où en est la lecture de la séquence pour cet habitant, dans les bornes de l'animation.
    pub fn read_head(&self, person: usize, start: f32, duration: f32) -> f32 {
        if duration <= 0.0 {
            return start;
        }
        let phase = self.people.get(person).map_or(0.0, |p| p.phase);
        start + (self.clock + phase * duration).rem_euclid(duration)
    }
}

/// Brasse un entier de façon que chaque bit d'entrée touche chaque bit de sortie.
///
/// Sert à enchaîner les tirages d'un même habitant : la graine du prochain but est le brassage de
/// celle du précédent, donc la promenade est la même à chaque exécution.
/// La distance au sol entre deux points.
/// Le triangle du plan de marche sous ce point, si c'est bien le sol où l'on se tient. Derrière un comptoir
/// de l'Atomic Wrangler, le seul à l'aplomb est celui de l'étage : on y montait de 320 unités d'un coup.
fn floor_under(nav: &Navigation, point: [f32; 3]) -> Option<u32> {
    let triangle = nav.locate(point)?;
    let (_, height) = nav.step(triangle, point)?;
    ((height - point[2]).abs() <= SAME_LEVEL).then_some(triangle)
}

/// Le même, à une main du bord au moins.
fn open_floor(nav: &Navigation, point: [f32; 3]) -> Option<u32> {
    let around = [(MARGIN, 0.0), (-MARGIN, 0.0), (0.0, MARGIN), (0.0, -MARGIN)];
    let clear = around.into_iter().all(|(x, y)| floor_under(nav, [point[0] + x, point[1] + y, point[2]]).is_some());
    floor_under(nav, point).filter(|_| clear)
}

/// Un point franchement praticable près de `around` : on cherche d'abord derrière (à l'opposé de
/// `yaw`, le dos au siège), puis sur les côtés, puis devant, de plus en plus loin, et l'on retient
/// le point situé un pas au-delà du bord trouvé — un point sur le bord même laisserait le premier
/// pas du chemin retomber dans le trou autour du meuble.
pub(crate) fn foothold(nav: &Navigation, around: [f32; 3], yaw: f32) -> Option<[f32; 3]> {
    let (sin, cos) = yaw.sin_cos();
    let ground = |point: [f32; 3]| {
        let triangle = floor_under(nav, point)?;
        nav.step(triangle, point).map(|(_, height)| [point[0], point[1], height])
    };
    (0..=FOOTHOLD_STEPS).find_map(|step| {
        [(-sin, -cos), (cos, -sin), (-cos, sin), (sin, cos)].into_iter().find_map(|(dx, dy)| {
            let at = |reach: f32| [around[0] + dx * reach, around[1] + dy * reach, around[2]];
            ground(at(step as f32 * ARRIVED))?;
            ground(at((step + 1) as f32 * ARRIVED))
        })
    })
}

fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

fn shuffle(seed: u32) -> u32 {
    let mut mixed = seed;
    mixed ^= mixed >> 16;
    mixed = mixed.wrapping_mul(0x7feb_352d);
    mixed ^= mixed >> 15;
    mixed = mixed.wrapping_mul(0x846c_a68b);
    mixed ^ (mixed >> 16)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crowd_along_x(count: usize, spacing: f32) -> Crowd {
        let people = (0..count)
            .map(|n| Person::new([n as f32 * spacing, 0.0, 0.0], 0.0, 1.0, 0, n as u32))
            .collect();
        Crowd::new(people)
    }

    #[test]
    fn la_scene_ne_retient_que_les_plus_proches() {
        let mut crowd = crowd_along_x(40, STAGE_RADIUS / 4.0);
        assert!(crowd.restage([0.0; 3]), "la première distribution est un changement");

        assert_eq!(crowd.on_stage().len(), STAGE_SIZE.min(5), "le rayon passe avant le compte");
        assert_eq!(crowd.on_stage()[0], 0, "et le plus proche en fait partie");
    }

    /// Une foule plus dense que la scène : c'est le compte qui tranche, et toujours en faveur des
    /// plus proches.
    #[test]
    fn une_foule_serree_garde_les_plus_proches() {
        let mut crowd = crowd_along_x(40, 10.0);
        crowd.restage([0.0; 3]);

        assert_eq!(crowd.on_stage(), &(0..STAGE_SIZE).collect::<Vec<_>>()[..]);
    }

    /// Un habitant pile à la frontière ne doit pas entrer et sortir à chaque image : chaque
    /// bascule coûte un téléversement complet de sa géométrie.
    #[test]
    fn la_frontiere_ne_clignote_pas() {
        let mut crowd = Crowd::new(vec![Person::new([STAGE_RADIUS * 0.99, 0.0, 0.0], 0.0, 1.0, 0, 1)]);
        assert!(crowd.restage([0.0; 3]));
        assert_eq!(crowd.on_stage(), &[0]);

        // Le joueur recule d'un cheveu : sans hystérésis, l'habitant sortirait aussitôt.
        assert!(!crowd.restage([-20.0, 0.0, 0.0]), "il reste en scène, et rien n'est à refaire");
        assert_eq!(crowd.on_stage(), &[0]);

        // Un vrai éloignement, lui, le fait bien sortir.
        assert!(crowd.restage([-STAGE_RADIUS, 0.0, 0.0]));
        assert!(crowd.on_stage().is_empty());
    }

    /// Un inconscient s'arrête net, et celui qui se relève attend d'être debout.
    #[test]
    fn un_inconscient_ne_va_nulle_part() {
        let nav = Navigation::build(&[]);
        let mut crowd = crowd_along_x(1, 0.0);
        crowd.people[0].reference = 7;
        let mut walk = |limp, rising| {
            crowd.set_mobility(0, limp, 1.);
            crowd.set_rising(0, rising);
            crowd.hunt(7, Some([0.0, 500.0, 0.0]), 85.0);
            let from = crowd.people()[0].position;
            (0..30).for_each(|_| { crowd.stir(&nav, [0.0; 3], 12.0, 85.0, 1.0 / 60.0); });
            distance(crowd.people()[0].position, from)
        };
        assert!(walk(None, false) > 1.0);
        assert_eq!(walk(Some(Limp::Still), false), 0.0);
        assert_eq!(walk(None, true), 0.0);
        assert!(walk(None, false) > 1.0);
    }

    /// Chacun son lit la nuit, sa ronde le jour ; un paquet désigné passe avant l'horaire, et une
    /// consigne avant les deux.
    /// Un comptoir en équerre : le plan de marche en fait le tour, et le coin rentrant est à (0, 0).
    #[test]
    fn a_walker_rounds_the_corner_of_a_counter() {
        use crate::formats::esm::{NavMesh, NavTriangle};
        let vertices = [[0.0, 0.0], [0.0, 400.0], [-400.0, 400.0], [-400.0, 0.0], [-400.0, -400.0], [0.0, -400.0], [400.0, -400.0], [400.0, 0.0]];
        let nav = Navigation::build(&[&NavMesh {
            cell: 1, worldspace: 0, grid: None,
            vertices: vertices.map(|[x, y]| [x, y, 0.0]).to_vec(),
            triangles: [([0, 1, 2], [-1, -1, 1]), ([0, 2, 3], [0, -1, 2]), ([0, 3, 4], [1, -1, 3]),
                        ([0, 4, 5], [2, -1, 4]), ([0, 5, 6], [3, -1, 5]), ([0, 6, 7], [4, -1, -1])]
                .map(|(corners, neighbours)| NavTriangle { corners, neighbours }).to_vec(),
        }]);
        for (from, to) in [([-20.0, 300.0, 0.0], [300.0, -20.0, 0.0]), ([300.0, -5.0, 0.0], [-5.0, 300.0, 0.0])] {
            let mut crowd = Crowd::new(vec![Person::new(from, 0.0, 1.0, 0, 1)]);
            crowd.people[0].reference = 7;
            crowd.direct(7, Some(to), &nav);
            let mut time = 0.0;
            while distance(crowd.people[0].position, to) > ARRIVED * 2.0 {
                crowd.stir(&nav, [0.0; 3], 12.0, 85.0, 1.0 / 60.0);
                time += 1.0 / 60.0;
                assert!(time < 15.0, "arrêté en {:?}", crowd.people[0].position);
            }
        }
    }

    /// Le comptoir du motel de Novac : Jeannie May s'arrêtait à son coin, à treize pas de sa chaise.
    #[test]
    #[ignore = "nécessite les données Steam de Fallout New Vegas"]
    fn installed_motel_counter_does_not_stop_anyone() {
        let esm = crate::formats::esm::load(&crate::vfs::installed_data().join("FalloutNV.esm")).unwrap();
        let lobby = esm.forms_by_name["novacmotellobby"];
        let meshes: Vec<_> = esm.nav_meshes.iter().filter(|m| m.cell == lobby).collect();
        let nav = Navigation::build(&meshes);
        let door = [2640.8, 1026.1, 8960.0];
        let mut crowd = Crowd::new(vec![Person::new([2360.5, 1439.8, 8960.0], 0.0, 1.0, 0, 1)]);
        crowd.people[0].reference = 7;
        crowd.direct(7, Some(door), &nav);
        for _ in 0..1200 {
            crowd.stir(&nav, [2400.0, 1200.0, 8960.0], 12.0, 85.0, 1.0 / 60.0);
        }
        let at = crowd.people[0].position;
        assert!(distance(at, door) < 60.0, "arrêté en {at:?}");
    }

    #[test]
    fn la_journee_reprend_apres_la_nuit_et_apres_un_combat() {
        let nav = Navigation::build(&[]);
        let round = |habit| Errand::Sandbox { home: [0.0; 3], radius: 500.0, habit };
        let duty = |package, hour, errand| Duty { package, hour: Some(hour), duration: 8.0, errand };
        let mut crowd = crowd_along_x(1, 0.0);
        crowd.people[0].reference = 7;
        crowd.people[0].duties =
            vec![duty(1, 22.0, round(Habit::Sleep)), duty(2, 8.0, Errand::Still), duty(3, 0.0, round(Habit::Eat))];
        let place = |kind, x| Seat { furniture: 9, entry: [x, 0.0, 0.0], yaw: 0.0, kind, taken: false };
        let settle = SeatKind::ALL.into_iter().map(|kind| (kind, (1.0, 1.0))).collect();
        crowd.set_seats(vec![place(SeatKind::Forward, 10.0), place(SeatKind::BedLeft, 60.0)], settle);

        crowd.stir(&nav, [0.0; 3], 23.0, 85.0, 0.01);
        assert!(crowd.is_asleep(0) && crowd.people[0].package() == 1);
        // Le matin, il se lève au lieu de disparaître de son lit.
        crowd.stir(&nav, [0.0; 3], 24.0 % 24.0, 85.0, 0.01);
        assert!(crowd.is_asleep(0));
        crowd.follow(7, 2, &nav);
        assert_eq!(crowd.people[0].sitting.map(|s| s.stage), Some(SitStage::Leaving));
        crowd.stir(&nav, [0.0; 3], 0.5, 85.0, 2.0);
        assert!(crowd.people[0].sitting.is_none() && crowd.seats.iter().all(|s| !s.taken));

        // Ses conditions l'envoient manger : il s'attable, jamais sur un lit.
        crowd.follow(7, 3, &nav);
        crowd.settle_in();
        assert_eq!(crowd.people[0].sitting.map(|s| crowd.seats[s.seat].kind), Some(SeatKind::Forward));
        crowd.hunt(7, Some([0.0, 900.0, 0.0]), 85.0);
        assert!(crowd.people[0].sitting.is_none() && crowd.people[0].package() == 0);
        crowd.resume(7);
        assert_eq!((crowd.people[0].package(), crowd.people[0].hunting), (3, None));
    }

    /// Il rejoint son voisin à travers la pièce, s'arrête à portée de voix, face à lui, puis reprend la
    /// route qu'il avait quittée. Que personne ne lui redemande de rester, et il repart de lui-même.
    #[test]
    fn two_neighbours_meet_face_to_face_then_go_their_ways() {
        use crate::formats::esm::{NavMesh, NavTriangle};
        let floor = NavMesh {
            cell: 1, worldspace: 0, grid: None,
            vertices: vec![[-900.0, -900.0, 0.0], [900.0, -900.0, 0.0], [900.0, 900.0, 0.0], [-900.0, 900.0, 0.0]],
            triangles: vec![
                NavTriangle { corners: [0, 1, 2], neighbours: [-1, -1, 1] },
                NavTriangle { corners: [0, 2, 3], neighbours: [0, -1, -1] },
            ],
        };
        let nav = Navigation::build(&[&floor]);
        let mut crowd = crowd_along_x(2, 600.0);
        (crowd.people[0].reference, crowd.people[1].reference) = (7, 8);
        // Le premier était en route pour le nord.
        crowd.direct(7, Some([0.0, 800.0, 0.0]), &nav);
        let minute = |crowd: &mut Crowd, talk: bool, seconds: usize| {
            let mut ready = false;
            for _ in 0..seconds * 60 {
                if talk {
                    let at = [crowd.people[0].position, crowd.people[1].position];
                    ready = [crowd.meet(7, 8, at[1], true, &nav), crowd.meet(8, 7, at[0], false, &nav)] == [true; 2];
                }
                crowd.stir(&nav, [0.0; 3], 12.0, 85.0, 1.0 / 60.0);
            }
            ready
        };
        minute(&mut crowd, false, 1);
        assert!(!minute(&mut crowd, true, 2), "il marche encore");
        assert!(minute(&mut crowd, true, 8));
        let [a, b] = [0, 1].map(|n| (crowd.people[n].position, crowd.people[n].yaw));
        assert!(distance(a.0, b.0) <= TALKING && b.0 == [600.0, 0.0, 0.0]);
        assert!((a.1 - b.1).cos() < -0.8, "dos à dos ou côte à côte : {} et {}", a.1, b.1);
        assert_eq!(crowd.people[0].company(), Some(8));

        minute(&mut crowd, false, 1);
        assert_eq!(crowd.people[0].company(), None);
        minute(&mut crowd, false, 14);
        assert!(distance(crowd.people[0].position, [0.0, 800.0, 0.0]) <= ARRIVED, "{:?}", crowd.people[0].position);
    }

    #[test]
    fn the_same_walker_slows_down_and_recovers() {
        let mut person = Person::new([0.; 3], 0., 1., 0, 1);
        for factor in [1., 0.85, 0.75, 0., 1.] {
            person.stride = factor;
            for _ in 0..60 {
                person.gait(0., 100., f32::INFINITY, 1. / 60.);
            }
            assert!((person.speed - 100. * factor).abs() < 0.01);
        }
    }

    /// Il part doucement, ne s'arrête pas pour un coin de couloir, et s'arrête pour un demi-tour.
    #[test]
    fn on_marche_sans_a_coup() {
        let mut who = Person::new([0.0; 3], 0.0, 1.0, 0, 1);
        let dt = 1.0 / 60.0;
        let first = who.gait(0.0, 85.0, f32::INFINITY, dt).unwrap();
        assert!(first < 0.1 * 85.0 * dt, "départ lancé : {first}");
        (0..40).for_each(|_| { who.gait(0.0, 85.0, f32::INFINITY, dt); });
        assert!((who.speed - 85.0).abs() < 0.1);
        // Un virage à 57 degrés : jamais à l'arrêt, et le cap est pris en moins d'une seconde.
        for _ in 0..60 {
            assert!(who.gait(1.0, 85.0, f32::INFINITY, dt).is_some() && who.speed > 20.0);
        }
        assert!((who.yaw - 1.0).abs() < 0.05);
        assert!(who.gait(1.0 + 2.5, 85.0, f32::INFINITY, dt).is_none() && who.speed == 0.0);
    }

    /// Un sol carré de `half` unités de demi-côté, à cette hauteur.
    fn storey(half: f32, height: f32) -> crate::formats::esm::NavMesh {
        use crate::formats::esm::{NavMesh, NavTriangle};
        NavMesh {
            cell: 1, worldspace: 0, grid: None,
            vertices: [[-half, -half], [half, -half], [half, half], [-half, half]].map(|[x, y]| [x, y, height]).to_vec(),
            triangles: vec![
                NavTriangle { corners: [0, 1, 2], neighbours: [-1, -1, 1] },
                NavTriangle { corners: [0, 2, 3], neighbours: [0, -1, -1] },
            ],
        }
    }

    const FRAME: f32 = 1.0 / 60.0;

    /// Le plus grand bond et la plus grande volte d'une image à l'autre, en `seconds` secondes.
    fn jolts(crowd: &mut Crowd, nav: &Navigation, seconds: f32) -> (f32, f32) {
        let mut worst = (0.0f32, 0.0f32);
        for _ in 0..(seconds / FRAME) as usize {
            let before = (crowd.people[0].position, crowd.people[0].yaw);
            crowd.stir(nav, [0.0; 3], 12.0, 85.0, FRAME);
            let who = &crowd.people[0];
            let leap = (0..3).map(|a| (who.position[a] - before.0[a]).powi(2)).sum::<f32>().sqrt();
            worst = (worst.0.max(leap), worst.1.max((who.yaw - before.1).abs()));
        }
        worst
    }

    /// Le barman de l'Atomic Wrangler : derrière son comptoir, le seul sol à l'aplomb est celui de l'étage.
    /// Il y montait de 320 unités, ou tournait le dos à la salle pour regagner le plan de marche.
    #[test]
    fn a_barman_stays_behind_the_counter() {
        let nav = Navigation::build(&[&storey(300.0, 320.0)]);
        let mut crowd = Crowd::new(vec![Person::new([0.0; 3], 1.2, 1.0, 0, 1)]);
        assert_eq!(jolts(&mut crowd, &nav, 20.0), (0.0, 0.0));
        assert_eq!((crowd.people[0].position, crowd.people[0].yaw), ([0.0; 3], 1.2));
        assert!(floor_under(&nav, [0.0; 3]).is_none() && floor_under(&nav, [0.0, 0.0, 310.0]).is_some());
    }

    /// Il marche jusqu'au repère, se met dos au siège, puis s'assoit : jamais d'un bond.
    #[test]
    fn one_walks_to_a_seat_and_turns_before_sitting() {
        let nav = Navigation::build(&[&storey(900.0, 0.0)]);
        let mut crowd = Crowd::new(vec![Person::new([0.0; 3], 0.0, 1.0, 0, 1)]);
        crowd.people[0].reference = 7;
        crowd.people[0].errand = Errand::Sandbox { home: [0.0; 3], radius: 800.0, habit: Habit::Eat };
        let settle = SeatKind::ALL.into_iter().map(|kind| (kind, (1.0, 1.0))).collect();
        crowd.set_seats(vec![Seat { furniture: 9, entry: [0.0, 200.0, 0.0], yaw: 3.0, kind: SeatKind::Forward, taken: false }], settle);
        // Passé l'arrivée dans le lieu, où l'on trouve chacun déjà à sa place.
        crowd.hour = 12.0;
        let mut leap = (0.0f32, 0.0f32);
        let mut time = 0.0;
        while crowd.people[0].sitting.is_none() {
            let jolt = jolts(&mut crowd, &nav, FRAME * 1.5);
            leap = (leap.0.max(jolt.0), leap.1.max(jolt.1));
            time += FRAME;
            assert!(time < 60.0, "debout en {:?}", crowd.people[0].position);
        }
        assert!(leap.0 < 2.0 && leap.1 < 0.15, "{leap:?}");
        assert!(time > 2.0, "assis sans avoir marché");
    }

    /// Un poursuivant qu'on arrête finit sa foulée sur sa lancée, même en se tournant vers sa cible.
    #[test]
    fn a_runner_does_not_stop_dead() {
        let nav = Navigation::build(&[&storey(5000.0, 0.0)]);
        let mut crowd = Crowd::new(vec![Person::new([0.0; 3], 0.0, 1.0, 0, 1)]);
        crowd.people[0].reference = 7;
        crowd.hunt(7, Some([0.0, 4000.0, 0.0]), 354.0);
        (0..120).for_each(|_| { crowd.stir(&nav, [0.0; 3], 12.0, 85.0, FRAME); });
        let from = crowd.people[0].position;
        assert!(crowd.people[0].speed > 340.0);
        let mut frames = 0;
        while crowd.people[0].speed > 0.0 {
            crowd.hunt(7, None, 354.0);
            crowd.face(7, [4000.0, from[1], 0.0], FRAME);
            let before = crowd.people[0].speed;
            crowd.stir(&nav, [0.0; 3], 12.0, 85.0, FRAME);
            assert!(before - crowd.people[0].speed < 25.0, "de {before} à {}", crowd.people[0].speed);
            frames += 1;
            assert!(frames < 60, "il glisse encore");
        }
        let at = crowd.people[0].position;
        assert!(at[0].abs() < 1.0 && (40.0..100.0).contains(&(at[1] - from[1])), "arrêté en {at:?}, parti de {from:?}");
        assert_eq!((crowd.people[0].drift, crowd.people[0].course), (0.0, None));
    }

    /// Celui qu'on a dérangé se remet face à la salle.
    #[test]
    fn one_turns_back_after_a_talk() {
        let nav = Navigation::build(&[&storey(900.0, 0.0)]);
        let mut crowd = Crowd::new(vec![Person::new([0.0; 3], 0.5, 1.0, 0, 1)]);
        crowd.people[0].reference = 7;
        for _ in 0..120 {
            crowd.meet(7, 8, [0.0, -80.0, 0.0], false, &nav);
            crowd.stir(&nav, [0.0; 3], 12.0, 85.0, FRAME);
        }
        assert!((crowd.people[0].yaw - 0.5).cos() < 0.0, "il regarde qui lui parle");
        jolts(&mut crowd, &nav, 12.0);
        assert!((crowd.people[0].yaw - 0.5).cos() > 0.99, "cap {}", crowd.people[0].yaw);
    }

    #[test]
    fn deux_voisins_ne_respirent_pas_ensemble() {
        let crowd = crowd_along_x(8, 100.0);
        let heads: Vec<f32> = (0..8).map(|n| crowd.read_head(n, 0.0, 2.0)).collect();

        for (number, &head) in heads.iter().enumerate() {
            assert!((0.0..2.0).contains(&head), "{number} lit hors de la séquence : {head}");
            for (other, &twin) in heads.iter().enumerate().skip(number + 1) {
                assert!(
                    (head - twin).abs() > 1e-4,
                    "{number} et {other} lisent au même instant : {head}"
                );
            }
        }
    }

    /// L'horloge avance pour tout le monde à la fois, sans que les décalages se rattrapent.
    #[test]
    fn l_horloge_avance_sans_rattraper_les_decalages() {
        let mut crowd = crowd_along_x(2, 100.0);
        let before = (crowd.read_head(0, 0.0, 10.0), crowd.read_head(1, 0.0, 10.0));
        crowd.advance(1.0);
        let after = (crowd.read_head(0, 0.0, 10.0), crowd.read_head(1, 0.0, 10.0));

        assert!((after.0 - before.0 - 1.0).abs() < 1e-4);
        assert!(((after.0 - after.1) - (before.0 - before.1)).abs() < 1e-4);
    }
}
