//! Choisir quelle animation un personnage joue, et passer de l'une à l'autre sans à-coup.
//!
//! [`animation`](super::animation) sait poser un squelette à un instant d'une séquence ; ce module
//! décide **laquelle**, à partir de ce que fait le personnage. Le jeu range ses déplacements par
//! groupes nommés (`mtidle`, `mtforward`, `mtfastleft`, `mtturnright`…) dans
//! `meshes\characters\_male\locomotion` : 125 fichiers, tous types d'arme confondus. Le préfixe
//! `mt` est celui des mains vides ; les autres (`1hp` pistolet, `2hr` fusil…) sont ceux d'une arme
//! sortie, voir [`Stance`].
//!
//! Le rangement mêle deux règles, relevées dans les archives :
//! - le repos et les pivots sur place sont communs à tous : `mtidle.kf`, `mtturnleft.kf` ;
//! - les pas, eux, existent par morphologie : `male\mtforward.kf`, `female\mtforward.kf`,
//!   `child\mtforward.kf` — huit chacun, quatre directions au pas et quatre en courant.
//!
//! Chaque personnage a son [`Animator`] : la séquence en cours, son propre curseur de lecture, et
//! celle qu'il quitte pendant le fondu. Un curseur partagé par toute la foule ne permettait que de
//! mélanger repos et marche selon la vitesse ; il ne pouvait pas faire démarrer une séquence au
//! moment où le personnage en change.

use std::collections::HashMap;

use crate::formats::nif::{self, Animation, NifTransform, Skeleton};
use crate::game::animation;
use crate::game::gesture::Gesture;
use crate::game::people::{SeatKind, SitStage};
use crate::vfs::VirtualFileSystem;

/// Dossier des séquences de déplacement des humanoïdes.
const LOCOMOTION: &str = r"meshes\characters\_male\locomotion";

/// Dossier des séquences d'action : viser, dégainer, rengainer, et les pivots arme en main.
pub const ACTIONS: &str = r"meshes\characters\_male";

/// Dossier des séquences de la vue subjective : les bras du joueur et son arme, sur leur propre
/// squelette (`skeleton.nif` du même dossier), avec les mêmes noms que les séquences du corps
/// entier — `2hraim.kf`, `2hrequip.kf` —, et en plus le tir et le rechargement de chaque arme.
pub const FIRST_PERSON: &str = r"meshes\characters\_1stperson";

/// Os à partir duquel le corps est « le haut » : la colonne, et tout ce qui en descend — bras,
/// tête, arme. Le reste — le bassin, les jambes, `Bip01` et `Bip01 NonAccum` — porte le pas.
const UPPER_BODY: &str = "Bip01 Spine";

/// Durée du fondu d'entrée et de sortie d'une action jouée une fois (dégainer, rengainer).
const ACTION_FADE: f32 = 0.1;

/// Durée d'un fondu d'une séquence à la suivante, en secondes.
///
/// Assez long pour qu'une jambe ne saute pas d'une pose à l'autre au démarrage, assez court pour
/// qu'un personnage qui s'arrête ne semble pas glisser encore un pas.
const FADE: f32 = 0.25;
/// La même durée quand on s'arrête : les pieds se rejoignent d'un pas, au lieu de filer l'un vers l'autre.
const HALTING: f32 = 0.42;
/// À quelle vitesse tournent les pivots du jeu, en radians par seconde, relevée sur le pied posé. Les
/// habitants tournent plus vite qu'eux : jouée telle quelle, la séquence laissait les pieds patiner.
const PIVOTING: f32 = 1.25;

/// Le même fondu pour un geste : une main qui monte du flanc à la bouche en un quart de seconde
/// part comme un coup.
const GESTURE_FADE: f32 = 0.4;

/// En dessous de cette vitesse au sol, en unités par seconde, un personnage est à l'arrêt.
const STILL: f32 = 5.0;

/// Au-delà de cette vitesse de lacet à l'arrêt, en radians par seconde, il pivote sur place.
const PIVOT: f32 = 0.6;

/// Bornes de la cadence de lecture d'un pas. La séquence est accélérée ou ralentie pour que les
/// pieds suivent la vitesse réelle ; au-delà, mieux vaut changer d'allure que de pédaler.
const RATE: (f32, f32) = (0.4, 1.6);

/// Ce qu'un personnage fait de ses jambes : le nom de groupe du jeu, sans le préfixe d'arme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Group {
    Idle,
    TurnLeft,
    TurnRight,
    Forward,
    Backward,
    Left,
    Right,
    FastForward,
    FastBackward,
    FastLeft,
    FastRight,
}

impl Group {
    pub const ALL: [Group; 11] = [
        Group::Idle,
        Group::TurnLeft,
        Group::TurnRight,
        Group::Forward,
        Group::Backward,
        Group::Left,
        Group::Right,
        Group::FastForward,
        Group::FastBackward,
        Group::FastLeft,
        Group::FastRight,
    ];

    /// Le groupe nommé comme dans les fichiers du jeu, sans préfixe d'arme, casse indifférente.
    pub fn parse(name: &str) -> Option<Group> {
        Group::ALL.into_iter().find(|g| g.stem().eq_ignore_ascii_case(name))
    }

    /// Le nom du groupe dans les fichiers du jeu.
    fn stem(self) -> &'static str {
        match self {
            Group::Idle => "idle",
            Group::TurnLeft => "turnleft",
            Group::TurnRight => "turnright",
            Group::Forward => "forward",
            Group::Backward => "backward",
            Group::Left => "left",
            Group::Right => "right",
            Group::FastForward => "fastforward",
            Group::FastBackward => "fastbackward",
            Group::FastLeft => "fastleft",
            Group::FastRight => "fastright",
        }
    }

    /// Un groupe qui déplace le personnage : il a une allure, et sa lecture suit la vitesse.
    pub fn moves(self) -> bool {
        !matches!(self, Group::Idle | Group::TurnLeft | Group::TurnRight)
    }

    fn fast(self) -> bool {
        matches!(self, Group::FastForward | Group::FastBackward | Group::FastLeft | Group::FastRight)
    }

    /// Vers où il va, dans la mesure de [`Motion::heading`].
    fn direction(self) -> Option<f32> {
        use std::f32::consts::{FRAC_PI_2, PI};
        match self {
            Group::Forward | Group::FastForward => Some(0.0),
            Group::Left | Group::FastLeft => Some(FRAC_PI_2),
            Group::Right | Group::FastRight => Some(-FRAC_PI_2),
            Group::Backward | Group::FastBackward => Some(PI),
            _ => None,
        }
    }

    /// Le pas qui va dans cette direction, au pas ou en courant.
    fn heading(angle: f32, fast: bool) -> Group {
        use std::f32::consts::FRAC_PI_4;
        let (walk, run) = match angle {
            a if a.abs() <= FRAC_PI_4 => (Group::Forward, Group::FastForward),
            a if a.abs() >= 3.0 * FRAC_PI_4 => (Group::Backward, Group::FastBackward),
            a if a > 0.0 => (Group::Left, Group::FastLeft),
            _ => (Group::Right, Group::FastRight),
        };
        if fast { run } else { walk }
    }
}

/// La morphologie dont les pas dépendent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Build {
    Male,
    Female,
    Child,
}

impl Build {
    fn folder(self) -> &'static str {
        match self {
            Build::Male => "male",
            Build::Female => "female",
            Build::Child => "child",
        }
    }
}

/// La façon de tenir le corps selon l'arme sortie : le préfixe des groupes du jeu.
///
/// Le type d'animation d'une arme (`WEAP` `DNAM`+0) dit lequel. Mains vides et arme rangée, c'est
/// `mt` ; poings levés, `h2h`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Stance {
    #[default]
    Unarmed,
    HandToHand,
    OneHandMelee,
    TwoHandMelee,
    Pistol,
    RifleAutomatic,
    Rifle,
    Handle,
    Launcher,
    Grenade,
    LandMine,
    MineDrop,
}

impl Stance {
    pub const ARMED: [Stance; 11] = [
        Stance::HandToHand,
        Stance::OneHandMelee,
        Stance::TwoHandMelee,
        Stance::Pistol,
        Stance::RifleAutomatic,
        Stance::Rifle,
        Stance::Handle,
        Stance::Launcher,
        Stance::Grenade,
        Stance::LandMine,
        Stance::MineDrop,
    ];

    /// La tenue pour une arme de ce type d'animation, telle que l'éditeur du jeu les numérote :
    /// pistolets balistique et à énergie (3, 4) se tiennent pareil, comme les fusils à un coup
    /// balistique et à énergie (5, 7) ; les armes lancées (13) comme les grenades.
    pub fn of_weapon(anim_type: u8) -> Stance {
        match anim_type {
            0 => Stance::HandToHand,
            1 => Stance::OneHandMelee,
            2 => Stance::TwoHandMelee,
            3 | 4 => Stance::Pistol,
            5 | 7 => Stance::Rifle,
            6 => Stance::RifleAutomatic,
            8 => Stance::Handle,
            9 => Stance::Launcher,
            10 | 13 => Stance::Grenade,
            11 => Stance::LandMine,
            12 => Stance::MineDrop,
            _ => Stance::Rifle,
        }
    }

    /// Une arme qui se tire, et non qui se lance ou qui frappe.
    pub fn shoots(self) -> bool {
        matches!(
            self,
            Stance::Pistol | Stance::Rifle | Stance::RifleAutomatic | Stance::Handle | Stance::Launcher
        )
    }

    pub fn prefix(self) -> &'static str {
        match self {
            Stance::Unarmed => "mt",
            Stance::HandToHand => "h2h",
            Stance::OneHandMelee => "1hm",
            Stance::TwoHandMelee => "2hm",
            Stance::Pistol => "1hp",
            Stance::RifleAutomatic => "2ha",
            Stance::Rifle => "2hr",
            Stance::Handle => "2hh",
            Stance::Launcher => "2hl",
            Stance::Grenade => "1gt",
            Stance::LandMine => "1lm",
            Stance::MineDrop => "1md",
        }
    }
}

/// Ce qu'une arme fait faire au haut du corps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    /// Tenir l'arme prête : la pose de fond de toute la tenue.
    Aim,
    /// Dégainer, une fois.
    Equip,
    /// Rengainer, une fois.
    Unequip,
    /// L'arme à l'œil : la pose de visée de la vue subjective.
    Sight,
    /// La garde levée, au corps à corps.
    Guard,
}

impl Action {
    fn stem(self) -> &'static str {
        match self {
            Action::Aim => "aim",
            Action::Equip => "equip",
            Action::Unequip => "unequip",
            Action::Sight => "aimis",
            Action::Guard => "blockidle",
        }
    }

    /// Le nom de sa séquence. Les poings n'ont pas de garde à eux : c'est celle du corps, `mtblockidle`.
    fn file(self, stance: Stance) -> String {
        format!("{}{}", if self == Action::Guard { guarded(stance) } else { stance.prefix() }, self.stem())
    }
}

/// Une séquence prête à jouer.
pub struct Clip {
    pub animation: Animation,
    /// Vitesse au sol qu'elle impose, en unités par seconde, lue sur la séquence elle-même (voir
    /// [`animation::stride`]). Zéro pour le repos et les pivots.
    pub pace: f32,
    /// Les os du squelette que la séquence anime, par rang. Les autres restent à ce que la couche
    /// du dessous leur donne.
    pub bones: Vec<bool>,
    /// Les instants où un pied touche le sol, depuis le début de la séquence, et lequel (`true`
    /// pour le gauche). Voir [`footfalls`].
    pub feet: Vec<(f32, bool)>,
}

impl Clip {
    fn new(animation: Animation, skeleton: &Skeleton) -> Clip {
        let duration = animation.duration();
        let pace = match duration > 0.0 {
            true => animation::stride(skeleton, &animation) / duration,
            false => 0.0,
        };
        let mut bones = vec![false; skeleton.bones.len()];
        for track in &animation.tracks {
            if let Some(bone) = skeleton.find(&track.bone) {
                bones[bone] = true;
            }
        }
        let feet = footfalls(&animation);
        Clip { animation, pace, bones, feet }
    }

    fn sample(&self, skeleton: &Skeleton, time: f32) -> Vec<NifTransform> {
        animation::local_pose(skeleton, &self.animation, self.animation.start + time)
    }

    /// Sur une arme à remplir une cartouche après l'autre, le repère `Hit` termine
    /// l'insertion. La suite referme l'arme et ne se joue qu'après la dernière.
    pub fn reload_time(&self, more: bool) -> f32 {
        let end = self.animation.duration();
        let hit = self.hit();
        if more && hit > 0. && hit < end { hit } else { end }
    }

    /// L'instant où le coup porte, depuis le début de la séquence : son repère `Hit`. À 0,03 s
    /// pour un tir, 0,3 s pour un coup de couteau, 0,57 s pour une batte, 0,33 s pour la morsure
    /// d'un gecko. Zéro pour une séquence qui n'en porte pas.
    pub fn hit(&self) -> f32 {
        self.key("hit").unwrap_or(0.0)
    }

    /// L'instant d'un de ses repères, depuis son début.
    fn key(&self, name: &str) -> Option<f32> {
        let (time, _) = self.animation.text_keys.iter().find(|(_, text)| text.trim().eq_ignore_ascii_case(name))?;
        Some((time - self.animation.start).max(0.0))
    }
}

/// Le préfixe des séquences de parade.
fn guarded(stance: Stance) -> &'static str {
    if stance == Stance::HandToHand { "mt" } else { stance.prefix() }
}

/// La séquence d'un coup reçu sur la garde.
pub fn parried(folder: &str, stance: Stance) -> String {
    format!(r"{folder}\{}blockhit.kf", guarded(stance))
}

/// Les noms possibles de la séquence de tir, de la plus probable à la moins probable.
///
/// `DNAM`+41 range les tirs de six en six à partir de 26 : `AttackLeft`, `AttackRight`, puis
/// `Attack3` à `Attack8`, et `AttackLoop`. À 255, le jeu choisit lui-même : on essaie alors le
/// tir le plus courant, puis les autres. `AttackSpin` n'existe que pour les robots.
pub fn attack_stems(code: u8) -> Vec<&'static str> {
    const NAMES: [&str; 9] =
        ["attackleft", "attackright", "attack3", "attack4", "attack5", "attack6", "attack7", "attack8", "attackloop"];
    let chosen = code.checked_sub(26).filter(|n| n % 6 == 0).and_then(|n| NAMES.get(usize::from(n / 6)).copied());
    let mut stems: Vec<&str> = chosen.into_iter().collect();
    for fallback in ["attack3", "attackright", "attackleft", "attackloop", "attackspin"] {
        if !stems.contains(&fallback) {
            stems.push(fallback);
        }
    }
    stems
}

/// DNAM+41 ne numérote pas les lancers à la suite : 144 est Attack9, pas AttackThrow6.
/// Essayer d'abord le geste demandé, puis les autres lancers si le fichier manque.
fn throw_stems(code: u8) -> impl Iterator<Item = &'static str> {
    const THROWS: [(u8, &str); 8] = [
        (114, "attackthrow"), (120, "attackthrow2"), (126, "attackthrow3"), (132, "attackthrow4"),
        (138, "attackthrow5"), (150, "attackthrow6"), (156, "attackthrow7"), (162, "attackthrow8"),
    ];
    let first = THROWS.into_iter().find(|&(id, _)| id == code);
    let rest = THROWS.into_iter().filter(move |&(id, _)| id != code);
    first.into_iter().chain(rest).map(|(_, stem)| stem)
}

/// Le coup qu'une arme de mêlée impose, ou rien quand le jeu choisit (255). Même rangement que les
/// tirs, prolongé des deux rotations.
fn own_swing(code: u8) -> Option<&'static str> {
    const NAMES: [&str; 11] = [
        "attackleft", "attackright", "attack3", "attack4", "attack5", "attack6", "attack7", "attack8", "attackloop",
        "attackspin", "attackspin2",
    ];
    code.checked_sub(26).filter(|n| n % 6 == 0).and_then(|n| NAMES.get(usize::from(n / 6)).copied())
}

/// L'ordre où enchaîner `count` coups lus par ordre alphabétique : ceux de droite et de gauche
/// alternent, au lieu de frapper deux fois du même côté.
pub fn alternate(blow: usize, count: usize) -> usize {
    let half = count.div_ceil(2);
    let turn = blow % count.max(1);
    match turn % 2 {
        0 => turn / 2,
        _ => half + turn / 2,
    }
}

/// Un coup ordinaire de corps à corps, d'après ce qui suit `attack` dans le nom du fichier :
/// `right_a`, `left_midbite`, `right_slash`. Ni les coups puissants, ni les variantes vers le
/// haut ou le bas, que le jeu réserve à d'autres moments.
fn plain_swing(rest: &str) -> bool {
    (rest.starts_with("left") || rest.starts_with("right"))
        && !["power", "up", "down"].iter().any(|word| rest.contains(word))
}

/// Les gestes d'attaque d'un personnage dont les séquences sont dans `folder` : le tir ou le
/// lancer de son arme, ou tous les coups ordinaires qu'il sait porter de près. `code` est la séquence de tir de
/// l'arme (`Weapon::attack_anim`). Vide quand le jeu n'en a pas.
pub fn read_attacks(vfs: &VirtualFileSystem, skeleton: &Skeleton, folder: &str, stance: Stance, code: u8) -> Vec<Clip> {
    let prefix = stance.prefix();
    let clip = |stem: &str| read_clip(vfs, skeleton, &format!(r"{folder}\{prefix}{stem}.kf"));
    if stance == Stance::Grenade {
        return throw_stems(code).find_map(clip).into_iter().collect();
    }
    if stance.shoots() {
        return attack_stems(code).into_iter().find_map(clip).into_iter().collect();
    }
    // Certaines armes imposent leur coup : l'éventreur tourne (80), le gantelet balistique porte
    // toujours le direct d'`Attack5` (50), qui n'a parfois que sa variante `_a`.
    if let Some(stem) = own_swing(code) {
        let own = ["", "_a", "_b"].iter().filter_map(|tail| read_clip(vfs, skeleton, &format!(r"{folder}\{prefix}{stem}{tail}.kf")));
        let own: Vec<Clip> = own.collect();
        if !own.is_empty() {
            return own;
        }
    }
    let start = format!(r"{folder}\{prefix}attack").to_lowercase();
    vfs.attack_files()
        .iter()
        .filter(|path| path.strip_prefix(&start).and_then(|rest| rest.strip_suffix(".kf")).is_some_and(plain_swing))
        .filter_map(|path| read_clip(vfs, skeleton, path))
        .collect()
}

/// Les pas d'une séquence, lus sur ses repères datés.
///
/// Les séquences de marche du jeu portent `Enum: Left` et `Enum: Right` à l'image où le talon
/// touche le sol — 0,37 s et 1,03 s sur les 1,2 s de `mtforward.kf`, 0,17 s et 0,57 s sur les
/// 0,8 s de `mtfastforward.kf` —, entre d'autres repères (`Enum: ArmorWalk`, `Enum: FoleyWalk`,
/// `Blend:6`) qui commandent le froissement de l'armure ou le fondu. Les textes traînent parfois
/// un retour à la ligne.
fn footfalls(animation: &Animation) -> Vec<(f32, bool)> {
    animation
        .text_keys
        .iter()
        .filter_map(|(time, text)| {
            let what = text.trim().strip_prefix("Enum:")?.trim();
            let left = match what.to_ascii_lowercase().as_str() {
                "left" => true,
                "right" => false,
                _ => return None,
            };
            Some((time - animation.start, left))
        })
        .collect()
}

/// Lit une séquence quelconque pour `skeleton`. `None` si elle manque ou ne se lit pas.
pub fn read_clip(vfs: &VirtualFileSystem, skeleton: &Skeleton, path: &str) -> Option<Clip> {
    let bytes = vfs.read(path).ok()?;
    match nif::parse_animation(&bytes) {
        Ok(animation) => Some(Clip::new(animation, skeleton)),
        Err(e) => {
            eprintln!("[Animation] {path} illisible : {e}");
            None
        }
    }
}

/// Où pend une arme rangée : au dos pour ce qui se tient à deux mains, à la hanche pour le reste.
///
/// La séquence qui range finit par changer le nœud `Weapon` de parent (son repère
/// `prn: Bip01 Spine2`), et sa piste donne alors la place de l'arme dans ce nouveau repère. Le saut
/// d'un repère à l'autre se fait à l'instant `Detach`, et à `Attach` quand on dégaine.
#[derive(Debug, Clone, Copy)]
pub struct Sheath {
    parent: usize,
    place: NifTransform,
    /// Quand la main la lâche, en rangeant, et la prend, en dégainant.
    leaves: f32,
    grips: f32,
}

impl Sheath {
    /// La place de l'arme, le corps étant résolu dans `world`.
    pub fn on(&self, world: &[NifTransform]) -> NifTransform {
        NifTransform::combine(&world[self.parent], &self.place)
    }

    /// Celles que donnent ces séquences.
    fn all(skeleton: &Skeleton, actions: &HashMap<(Stance, Action), Clip>) -> HashMap<Stance, Sheath> {
        let Some(weapon) = skeleton.find("Weapon") else { return HashMap::new() };
        let of = |stance: Stance| {
            let clip = actions.get(&(stance, Action::Unequip))?;
            let parent = clip.animation.text_keys.iter().rev().find_map(|(_, text)| {
                let (key, name) = text.trim().split_once(':')?;
                key.eq_ignore_ascii_case("prn").then(|| skeleton.find(name.trim()))?
            })?;
            // Une arme lourde reste dans la main : elle n'a pas de place à elle.
            if Some(parent) == skeleton.bones[weapon].parent {
                return None;
            }
            let place = clip.sample(skeleton, clip.animation.duration())[weapon];
            let grips = actions.get(&(stance, Action::Equip)).and_then(|equip| equip.key("attach")).unwrap_or(0.0);
            Some(Sheath { parent, place, leaves: clip.key("detach").unwrap_or(0.0), grips })
        };
        Stance::ARMED.into_iter().filter(|&stance| stance != Stance::HandToHand).filter_map(|stance| Some((stance, of(stance)?))).collect()
    }
}

/// Les séquences de déplacement : mains vides par morphologie, et celles de chaque arme.
#[derive(Default)]
pub struct Moves {
    clips: HashMap<(Build, Group), Clip>,
    /// Les pas et pivots propres à une arme. Le jeu n'en a pas pour toutes : `2hr` n'a que la
    /// marche en avant et les quatre courses. Les autres se font avec les jambes mains vides.
    armed: HashMap<(Stance, Group), Clip>,
    actions: HashMap<(Stance, Action), Clip>,
    sheaths: HashMap<Stance, Sheath>,
    /// Les os du haut du corps, par rang : voir [`UPPER_BODY`].
    upper: Vec<bool>,
}

impl Moves {
    /// Lit les séquences du jeu. Une séquence absente manque seulement à ce groupe : les autres
    /// restent jouables, et [`Moves::get`] se rabat sur l'homme puis sur le repos.
    pub fn load(vfs: &VirtualFileSystem, skeleton: &Skeleton) -> Moves {
        let mut clips = HashMap::new();
        for build in [Build::Male, Build::Female, Build::Child] {
            for group in Group::ALL {
                let path = match group.moves() {
                    true => format!(r"{LOCOMOTION}\{}\mt{}.kf", build.folder(), group.stem()),
                    false => format!(r"{LOCOMOTION}\mt{}.kf", group.stem()),
                };
                if let Some(clip) = read_clip(vfs, skeleton, &path) {
                    clips.insert((build, group), clip);
                }
            }
        }
        // Arme en main, les pas sont dans `locomotion` et le reste à la racine : `1hpforward`
        // d'un côté, `1hpturnleft`, `1hpaim`, `1hpequip` de l'autre. `h2hidle` et `1hmidle`
        // existent aussi, pour les armes de poing.
        let mut armed = HashMap::new();
        let mut actions = HashMap::new();
        for stance in Stance::ARMED {
            let prefix = stance.prefix();
            for group in Group::ALL {
                let folder = if group.moves() { LOCOMOTION } else { ACTIONS };
                if let Some(clip) = read_clip(vfs, skeleton, &format!(r"{folder}\{prefix}{}.kf", group.stem())) {
                    armed.insert((stance, group), clip);
                }
            }
            for action in [Action::Aim, Action::Equip, Action::Unequip, Action::Guard] {
                if let Some(clip) = read_clip(vfs, skeleton, &format!(r"{ACTIONS}\{}.kf", action.file(stance))) {
                    actions.insert((stance, action), clip);
                }
            }
        }
        let sheaths = Sheath::all(skeleton, &actions);
        Moves { clips, armed, actions, sheaths, upper: upper_body(skeleton) }
    }

    /// Les séquences d'une créature, rangées dans le dossier de son squelette : repos et pivots à la
    /// racine (`mtidle.kf`, `mtturnleft.kf`), pas dans `locomotion` (`mtforward.kf`,
    /// `mtfastforward.kf` pour le gecko). Une seule morphologie, rangée sous [`Build::Male`].
    pub fn load_creature(vfs: &VirtualFileSystem, skeleton: &Skeleton, folder: &str) -> Moves {
        let mut clips = HashMap::new();
        for group in Group::ALL {
            let path = match group.moves() {
                true => format!(r"{folder}\locomotion\mt{}.kf", group.stem()),
                false => format!(r"{folder}\mt{}.kf", group.stem()),
            };
            if let Some(clip) = read_clip(vfs, skeleton, &path) {
                clips.insert((Build::Male, group), clip);
            }
        }
        // Au combat, elle a sa garde comme un homme a la sienne : `h2haim` pour les crocs du
        // gecko, `2hhaim` pour la mitrailleuse du robot sentinelle. Ses pas d'arme, quand elle en
        // a, sont tantôt dans `locomotion`, tantôt à la racine (`2hmfastforward` des mutants).
        let mut armed = HashMap::new();
        let mut actions = HashMap::new();
        for stance in Stance::ARMED {
            let prefix = stance.prefix();
            for group in Group::ALL {
                let clip = [format!(r"{folder}\locomotion"), folder.to_string()]
                    .iter()
                    .find_map(|folder| read_clip(vfs, skeleton, &format!(r"{folder}\{prefix}{}.kf", group.stem())));
                if let Some(clip) = clip {
                    armed.insert((stance, group), clip);
                }
            }
            for action in [Action::Aim, Action::Equip, Action::Unequip] {
                if let Some(clip) = read_clip(vfs, skeleton, &format!(r"{folder}\{prefix}{}.kf", action.stem())) {
                    actions.insert((stance, action), clip);
                }
            }
        }
        let sheaths = Sheath::all(skeleton, &actions);
        Moves { clips, armed, actions, sheaths, upper: upper_body(skeleton) }
    }

    /// Les séquences accroupies : pas, pivots et repos (`sneakmtforward.kf`…), et la visée de chaque
    /// arme (`sneak1hpaim.kf`). Elles sont toutes à la racine, pour l'homme seulement ; seul le lance-
    /// flammes et ses semblables (`2hh`) ont leurs propres pas.
    pub fn load_sneaking(vfs: &VirtualFileSystem, skeleton: &Skeleton) -> Moves {
        let read = |stem: String| read_clip(vfs, skeleton, &format!(r"{ACTIONS}\sneak{stem}.kf"));
        let mut moves = Moves { upper: upper_body(skeleton), ..Moves::default() };
        for group in Group::ALL {
            if let Some(clip) = read(format!("mt{}", group.stem())) {
                moves.clips.insert((Build::Male, group), clip);
            }
            for stance in Stance::ARMED {
                // Le repos armé est la visée ; `sneak1hmidle` est celui de l'arme rangée.
                if group != Group::Idle && let Some(clip) = read(format!("{}{}", stance.prefix(), group.stem())) {
                    moves.armed.insert((stance, group), clip);
                }
            }
        }
        for stance in Stance::ARMED {
            for action in [Action::Aim, Action::Equip, Action::Unequip, Action::Guard] {
                if let Some(clip) = read(action.file(stance)) {
                    moves.actions.insert((stance, action), clip);
                }
            }
        }
        moves
    }

    /// Les séquences de nage, à la racine elles aussi (`swimmtforward.kf`…).
    pub fn load_swimming(vfs: &VirtualFileSystem, skeleton: &Skeleton) -> Moves {
        let clip = |group: Group| read_clip(vfs, skeleton, &format!(r"{ACTIONS}\swimmt{}.kf", group.stem()));
        let clips = Group::ALL.into_iter().filter_map(|group| Some(((Build::Male, group), clip(group)?))).collect();
        Moves { clips, upper: upper_body(skeleton), ..Moves::default() }
    }

    /// Les séquences des bras en vue subjective : pour chaque arme, viser, dégainer, rengainer, et ses pas.
    /// Le jeu n'en a que pour le pistolet et l'arme de mêlée à une main ; `mtforward` et les autres ne
    /// bougent aucun os des bras, et ne servent ici qu'à dire l'allure et la durée d'une foulée.
    pub fn load_first_person(vfs: &VirtualFileSystem, skeleton: &Skeleton) -> Moves {
        let mut actions = HashMap::new();
        for stance in Stance::ARMED {
            for action in [Action::Aim, Action::Equip, Action::Unequip, Action::Sight, Action::Guard] {
                if let Some(clip) = read_clip(vfs, skeleton, &format!(r"{FIRST_PERSON}\{}.kf", action.file(stance))) {
                    actions.insert((stance, action), clip);
                }
            }
        }
        let read = |prefix: &str, group: Group| {
            read_clip(vfs, skeleton, &format!(r"{FIRST_PERSON}\locomotion\{prefix}{}.kf", group.stem()))
        };
        let steps = || Group::ALL.into_iter().filter(|group| group.moves());
        let clips = steps().filter_map(|group| Some(((Build::Male, group), read("mt", group)?))).collect();
        let armed = Stance::ARMED.into_iter()
            .flat_map(|stance| steps().map(move |group| (stance, group)))
            .filter_map(|(stance, group)| Some(((stance, group), read(stance.prefix(), group)?)))
            .collect();
        // Tout le squelette est « le haut » : il n'y a que des bras.
        let upper = vec![true; skeleton.bones.len()];
        Moves { clips, armed, actions, upper, ..Moves::default() }
    }

    /// Où pend une arme de cette tenue, rangée.
    pub fn sheath(&self, stance: Stance) -> Option<&Sheath> {
        self.sheaths.get(&stance)
    }

    /// Cette tenue a-t-elle ses propres pas ?
    pub fn steps(&self, stance: Stance) -> bool {
        self.armed.contains_key(&(stance, Group::Forward))
    }

    /// Combien de séquences d'arme ont été lues : pas, pivots, et actions.
    pub fn armed_len(&self) -> usize {
        self.armed.len() + self.actions.len()
    }

    /// Construit un jeu de séquences à partir de clips déjà lus : pour les tests.
    #[cfg(test)]
    pub fn from_clips(clips: impl IntoIterator<Item = ((Build, Group), Clip)>) -> Moves {
        Moves { clips: clips.into_iter().collect(), ..Moves::default() }
    }

    /// La séquence d'un groupe pour cette morphologie, celle de l'homme à défaut, le repos en
    /// dernier recours.
    pub fn get(&self, build: Build, group: Group) -> Option<&Clip> {
        self.clips
            .get(&(build, group))
            .or_else(|| self.clips.get(&(Build::Male, group)))
            .or_else(|| self.clips.get(&(build, Group::Idle)))
            .or_else(|| self.clips.get(&(Build::Male, Group::Idle)))
    }

    /// L'allure de marche en avant, en unités par seconde : celle à laquelle l'IA fait marcher les
    /// habitants. Zéro si aucune n'a été lue.
    pub fn walking_pace(&self, build: Build) -> f32 {
        self.get(build, Group::Forward).map_or(0.0, |c| c.pace)
    }

    /// L'allure de course, celle d'une poursuite : 1,6 fois la marche pour qui n'a pas de course.
    pub fn running_pace(&self, build: Build) -> f32 {
        let walk = self.walking_pace(build);
        self.get(build, Group::FastForward).map_or(0.0, |c| c.pace).max(walk * 1.6)
    }

    /// L'allure du pas de côté ou à reculons qui va dans cette direction, à la course s'il en a une.
    /// `None` si ce corps ne sait pas faire ce pas : le gecko ne va que droit devant lui.
    pub fn sidling_pace(&self, build: Build, stance: Stance, heading: f32) -> Option<f32> {
        [true, false].into_iter().find_map(|fast| {
            let group = Group::heading(heading, fast);
            let clip = self.armed.get(&(stance, group)).or_else(|| self.clips.get(&(build, group)));
            clip.or_else(|| self.clips.get(&(Build::Male, group))).map(|clip| clip.pace).filter(|&pace| pace > 0.0)
        })
    }

    /// Ce corps sait tenir une arme de cette sorte : il a la pose pour viser avec.
    pub fn can_hold(&self, stance: Stance) -> bool {
        self.actions.contains_key(&(stance, Action::Aim))
    }

    /// La séquence d'une action, si le jeu en a une pour cette arme.
    pub fn action(&self, stance: Stance, action: Action) -> Option<&Clip> {
        self.actions.get(&(stance, action))
    }

    /// Le temps qu'il faut pour sortir cette arme, ou zéro sans séquence pour le faire.
    pub fn equip_time(&self, stance: Stance) -> f32 {
        self.actions.get(&(stance, Action::Equip)).map_or(0.0, |c| c.animation.duration())
    }

    /// Combien de séquences ont été lues.
    pub fn len(&self) -> usize {
        self.clips.len()
    }

    /// Au-delà de cette vitesse, on court : à mi-chemin entre la marche et la course.
    fn running_from(&self, build: Build) -> f32 {
        let walk = self.walking_pace(build);
        let run = self.get(build, Group::FastForward).map_or(0.0, |c| c.pace);
        match run > walk {
            true => (walk + run) / 2.0,
            false => f32::INFINITY,
        }
    }
}

/// Les séquences pour s'asseoir, rester assis et se lever, par sorte de place.
///
/// Assis, le corps tient la dernière pose de l'entrée — bassin à 37 unités du sol, demi-tour
/// fait —, et la boucle (`dynamicidle_chairsit.kf`) ne fait bouger que le haut du corps : elle
/// ne contient aucune piste pour la racine ni le bassin. C'est la même règle que pour l'arme
/// dégainée : un os qu'aucune séquence ne pilote garde la dernière valeur qu'on lui a donnée.
#[derive(Default)]
pub struct Sits {
    clips: HashMap<SeatKind, (Clip, Clip, Clip)>,
    /// Le nœud d'accumulation, dont la piste dit de combien la racine avance pour atteindre le
    /// siège : 54 unités pour une chaise abordée de face.
    root: Option<String>,
    /// Le nœud qu'il porte, qui tient tout le corps, et le quart de tour que la racine lui donne au repos.
    body: Option<(String, NifTransform)>,
}

impl Sits {
    pub fn load(vfs: &VirtualFileSystem, skeleton: &Skeleton) -> Sits {
        let idle = r"meshes\characters\_male\idleanims";
        let mut clips = HashMap::new();
        for kind in SeatKind::ALL {
            let (enter, exit, sit) = match kind {
                SeatKind::Left => ("chair_leftenter", "chair_leftexit", "dynamicidle_chairsit"),
                SeatKind::Right => ("chair_rightenter", "chair_rightexit", "dynamicidle_chairsit"),
                SeatKind::Back => ("chair_backenter", "chair_backexit", "dynamicidle_chairsit"),
                SeatKind::Forward => ("chair_forwardenter", "chair_forwardexit", "dynamicidle_chairsit"),
                SeatKind::Stool => ("stoolenter", "stoolexit", "dynamicidle_sitstool"),
                SeatKind::BedLeft => ("bedleft_enter", "bedleft_exit", "dynamicidle_sleep"),
                SeatKind::BedRight => ("bedright_enter", "bedright_exit", "dynamicidle_sleep"),
                SeatKind::MatLeft => ("floorbedleftenter", "floorbedleftexit", "floorbeddynamicidle"),
                SeatKind::MatRight => ("floorbedrightenter", "floorbedrightexit", "floorbeddynamicidle"),
                SeatKind::FloorLeft => ("floorsleepleftenter", "floorsleepleftexit", "floorsleepdynamicidle"),
                SeatKind::FloorRight => ("floorsleeprightenter", "floorsleeprightexit", "floorsleepdynamicidle"),
                SeatKind::Cross => ("specialidle_nvcrucifixenter", "specialidle_nvcrucifixexit", "dynamicidle_nvcrucifiedidle"),
            };
            let read = |stem: &str| read_clip(vfs, skeleton, &format!(r"{idle}\{stem}.kf"));
            if let (Some(enter), Some(exit), Some(sit)) = (read(enter), read(exit), read(sit)) {
                clips.insert(kind, (enter, exit, sit));
            }
        }
        let node = animation::accumulation_node(skeleton);
        let root = node.map(|bone| skeleton.bones[bone].name.clone());
        let body = node.and_then(|node| {
            let body = skeleton.bones.iter().find(|bone| bone.parent == Some(node))?;
            Some((body.name.clone(), NifTransform { translation: [0.0; 3], scale: 1.0, ..skeleton.bones[node].rest }))
        });
        Sits { clips, root, body }
    }

    pub fn len(&self) -> usize {
        self.clips.len()
    }

    /// La durée de l'entrée et de la sortie de chaque sorte de place.
    pub fn durations(&self) -> HashMap<SeatKind, (f32, f32)> {
        self.clips
            .iter()
            .map(|(&kind, (enter, exit, _))| (kind, (enter.animation.duration(), exit.animation.duration())))
            .collect()
    }

    /// La pose locale du squelette, à ce moment de l'assise.
    pub fn pose(&self, kind: SeatKind, stage: SitStage, time: f32, skeleton: &Skeleton) -> Option<Vec<NifTransform>> {
        let (enter, exit, sit) = self.clips.get(&kind)?;
        Some(match stage {
            SitStage::Entering => enter.sample(skeleton, time.min(enter.animation.duration())),
            SitStage::Seated => {
                let mut pose = enter.sample(skeleton, enter.animation.duration());
                let frame = self.frame(kind, skeleton)?;
                let mask: Vec<bool> = sit.bones.iter().enumerate().map(|(bone, &on)| on && Some(bone) != frame.root).collect();
                let mut played = sit.sample(skeleton, looped(sit, time));
                frame.turn(&mut played, skeleton);
                overlay(&mut pose, &played, &mask);
                pose
            }
            SitStage::Leaving => exit.sample(skeleton, time.min(exit.animation.duration())),
        })
    }

    /// Dans quel sens cette place tourne les séquences jouées assis.
    ///
    /// Elles sont toutes dessinées de face. L'entrée, elle, finit le corps tourné vers l'avant du
    /// siège : d'un quart de tour quand on l'aborde de côté, d'un demi-tour quand on l'aborde de
    /// face. Le jeu fait passer ce tour dans l'orientation du personnage ; ici, on le mesure entre
    /// la fin de l'entrée et la pose assise, qui sont la même à ce tour près.
    ///
    /// Figer le bassin sur la fin de l'entrée donnerait le bon sens aussi, mais collerait les gens
    /// à leur chaise : Doc se soulève de onze unités pour tendre le miroir et s'avance de treize.
    pub fn frame(&self, kind: SeatKind, skeleton: &Skeleton) -> Option<SeatFrame> {
        let (enter, _, sit) = self.clips.get(&kind)?;
        let root = self.root.as_deref().and_then(|name| skeleton.find(name));
        let hips = skeleton.bones.iter().enumerate().find(|(bone, b)| root.is_some() && b.parent == root && sit.bones[*bone]);
        let turn = hips.map_or_else(NifTransform::identity, |(hips, _)| {
            let seated = enter.sample(skeleton, enter.animation.duration())[hips];
            NifTransform::combine(&seated, &sit.sample(skeleton, 0.0)[hips].inverse())
        });
        Some(SeatFrame { root, turn })
    }

    /// De combien la racine s'est écartée du repère de la place, dans le repère du personnage
    /// tel qu'il s'y tenait (x à droite, y devant). L'entrée part du repère ; la sortie y ramène.
    pub fn offset(&self, kind: SeatKind, stage: SitStage, time: f32) -> [f32; 2] {
        let Some((enter, exit, _)) = self.clips.get(&kind) else { return [0.0; 2] };
        let track = |clip: &'_ Clip, name: &str| clip.animation.tracks.iter().position(|t| t.bone.eq_ignore_ascii_case(name));
        // Les séquences de la croix n'ont pas de piste pour la racine : elles posent le corps droit devant
        // le repère, au pied du montant, et le quart de tour de repos l'enverrait 59 unités sur le côté.
        let aside = |clip: &Clip, at: f32| -> Option<[f32; 2]> {
            let (body, turn) = self.body.as_ref()?;
            if track(clip, self.root.as_deref()?).is_some() {
                return None;
            }
            let at = clip.animation.start + at.clamp(0.0, clip.animation.duration());
            let there = clip.animation.tracks[track(clip, body)?].translation.sample(at)?;
            let turned = turn.apply_point(there);
            Some([there[0] - turned[0], there[1] - turned[1]])
        };
        let held = match stage {
            SitStage::Entering => aside(enter, time),
            SitStage::Seated => aside(enter, enter.animation.duration()),
            SitStage::Leaving => aside(exit, time),
        };
        if let Some(held) = held {
            return held;
        }
        let root = |clip: &Clip, at: f32| -> [f32; 2] {
            let track = self.root.as_deref().and_then(|name| {
                clip.animation.tracks.iter().find(|t| t.bone.eq_ignore_ascii_case(name))
            });
            let at = clip.animation.start + at.clamp(0.0, clip.animation.duration());
            track.and_then(|t| t.translation.sample(at)).map_or([0.0; 2], |p| [p[0], p[1]])
        };
        let minus = |a: [f32; 2], b: [f32; 2]| [a[0] - b[0], a[1] - b[1]];
        match stage {
            SitStage::Entering => minus(root(enter, time), root(enter, 0.0)),
            SitStage::Seated => minus(root(enter, enter.animation.duration()), root(enter, 0.0)),
            SitStage::Leaving => minus(root(exit, time), root(exit, exit.animation.duration())),
        }
    }
}

/// Le tour qu'un siège fait faire aux séquences jouées assis : voir [`Sits::frame`].
pub struct SeatFrame {
    root: Option<usize>,
    turn: NifTransform,
}

impl SeatFrame {
    /// Tourne une pose avec le siège, par les os que la racine porte.
    fn turn(&self, pose: &mut [NifTransform], skeleton: &Skeleton) {
        for (local, bone) in pose.iter_mut().zip(&skeleton.bones) {
            if self.root.is_some() && bone.parent == self.root {
                *local = NifTransform::combine(&self.turn, local);
            }
        }
    }
}

/// Les os du haut du corps : `UPPER_BODY` et ses descendants. Les parents précédant toujours
/// leurs enfants dans le squelette, un seul passage suffit.
fn upper_body(skeleton: &Skeleton) -> Vec<bool> {
    let root = skeleton.find(UPPER_BODY);
    let mut upper = vec![false; skeleton.bones.len()];
    for (number, bone) in skeleton.bones.iter().enumerate() {
        upper[number] = Some(number) == root || bone.parent.is_some_and(|parent| upper[parent]);
    }
    upper
}

/// Un pied qui touche le sol, à faire entendre.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Footfall {
    /// Le pied gauche, ou le droit.
    pub left: bool,
    /// Au pas de course : le jeu a d'autres bruits de pas pour la course.
    pub running: bool,
}

/// Ce que fait le corps, dans le repère du personnage.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Motion {
    /// Vitesse au sol, en unités par seconde.
    pub speed: f32,
    /// Direction du déplacement par rapport au regard, en radians : 0 devant, positif à gauche.
    pub heading: f32,
    /// Vitesse de rotation sur soi, en radians par seconde, positive vers la gauche.
    pub turn: f32,
}

/// Une séquence en cours de lecture.
#[derive(Debug, Clone, Copy)]
struct Playing {
    group: Group,
    /// Temps écoulé dans la séquence, depuis son début.
    time: f32,
}

/// Ce qu'un personnage est en train de jouer.
#[derive(Clone)]
pub struct Animator {
    current: Playing,
    /// Les séquences quittées, de la plus ancienne à la plus récente, et l'avancée (0 à 1) du fondu
    /// de chacune vers la suivante.
    ///
    /// Plusieurs, parce qu'on change d'avis en chemin : tourner, avancer, s'arrêter tiennent dans un
    /// quart de seconde. À n'en garder qu'une, le corps sautait à la pose de la deuxième.
    ///
    /// Le dernier nombre est la durée de ce fondu.
    leaving: Vec<(Playing, f32, f32)>,
    /// Un groupe imposé de l'extérieur, joué à sa cadence propre quoi que fasse le corps.
    forced: Option<Group>,
    /// L'arme tenue, sortie ou non. Rangée, le corps se tient mains vides.
    stance: Stance,
    out: bool,
    /// Le temps de la pose de visée, qui boucle doucement sous tout le reste.
    aim_time: f32,
    /// Une action jouée une fois par-dessus le haut du corps, et où elle en est.
    action: Option<(Action, f32)>,
    /// Une séquence propre à l'arme, jouée une fois par-dessus tout le reste : le tir, le
    /// rechargement. Voir [`Animator::perform`].
    once: Option<(std::sync::Arc<Clip>, f32)>,
    /// Cette séquence entre en fondu : voir [`Animator::handle`] et [`Animator::strike`].
    eased: bool,
    /// À quel point les jambes sont arrêtées, de 0 en marche à 1 debout : la part que leur prennent les
    /// gestes du corps entier. À les rendre d'un coup à celui d'un tir, un pied sautait de cinquante unités.
    planted: f32,
    /// Les gestes par-dessus la pose, le plus récent à la fin : voir [`Animator::gesture`].
    gestures: Vec<Layer>,
    /// Il ne bouge plus de lui-même : inconscient, ou à terre.
    frozen: bool,
    /// L'arme portée à l'œil, de 0 à 1.
    sighted: f32,
    /// La garde levée, de 0 à 1.
    guarded: f32,
}

/// Un geste et la part qu'il prend dans la pose.
#[derive(Clone)]
struct Layer {
    gesture: Gesture,
    weight: f32,
    /// Il s'efface : fini, ou coupé.
    leaving: bool,
    /// Un script ou une réplique l'ont demandé.
    ordered: bool,
    /// Il s'arrête sur une image et y reste : voir [`Animator::hold`].
    held: Option<Held>,
    /// Il relève quelqu'un qui était à terre.
    rising: bool,
}

/// Où s'arrête une séquence tenue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Held {
    /// Sur sa première image : celle d'un relevé, où le corps est encore couché.
    Start,
    /// Elle se joue, puis reste sur la dernière : celle d'un robot qui s'éteint.
    End,
}

impl Animator {
    /// Un personnage au repos, `phase` (0 à 1) dans sa respiration : deux voisins ne respirent
    /// pas ensemble.
    pub fn new(moves: &Moves, build: Build, phase: f32) -> Animator {
        let duration = moves.get(build, Group::Idle).map_or(0.0, |c| c.animation.duration());
        Animator {
            current: Playing { group: Group::Idle, time: phase.fract() * duration },
            leaving: Vec::new(),
            forced: None,
            stance: Stance::Unarmed,
            out: false,
            aim_time: 0.0,
            sighted: 0.0,
            guarded: 0.0,
            action: None,
            once: None,
            eased: false,
            planted: 1.0,
            gestures: Vec::new(),
            frozen: false,
        }
    }

    /// Commence un geste, par-dessus celui qui se jouait.
    pub fn gesture(&mut self, gesture: Gesture, ordered: bool) {
        self.gestures.push(Layer { gesture, weight: 0.0, leaving: false, ordered, held: None, rising: false });
    }

    /// Fige le corps, ou le rend à lui-même. Le pas en cours finit de se fondre dans le repos avant :
    /// personne ne s'éteint une jambe en l'air.
    pub fn freeze(&mut self, frozen: bool) {
        self.frozen = frozen;
        if frozen {
            for layer in &mut self.gestures {
                layer.leaving |= layer.held.is_none() && !layer.rising;
            }
        }
    }

    /// Prend une séquence et s'y tient. `at_once` : il y est déjà quand on le découvre.
    pub fn hold(&mut self, mut gesture: Gesture, held: Held, at_once: bool) {
        if at_once && held == Held::End {
            gesture.time = gesture.duration();
        }
        let weight = if at_once { 1.0 } else { 0.0 };
        self.gestures.push(Layer { gesture, weight, leaving: false, ordered: true, held: Some(held), rising: false });
    }

    /// Lâche la séquence tenue : celui qui était à terre se relève, l'autre revient à lui.
    pub fn release(&mut self) {
        for layer in &mut self.gestures {
            match layer.held.take() {
                Some(Held::Start) => layer.rising = true,
                Some(Held::End) => layer.leaving = true,
                None => {}
            }
        }
    }

    /// Il est en train de se relever.
    pub fn rising(&self) -> bool {
        self.gestures.iter().any(|layer| layer.rising && !layer.leaving)
    }

    /// Le geste en cours finit sa boucle, et un geste sans fin s'efface tout de suite.
    pub fn hush(&mut self) {
        for layer in &mut self.gestures {
            layer.leaving |= layer.gesture.remaining().is_infinite();
        }
    }

    fn acting(&self) -> Option<&Layer> {
        self.gestures.last().filter(|layer| !layer.leaving)
    }

    pub fn gesturing(&self) -> bool {
        self.acting().is_some()
    }

    /// Il joue un geste qu'on lui a demandé.
    pub fn obeying(&self) -> bool {
        self.acting().is_some_and(|layer| layer.ordered)
    }

    /// Le geste en cours.
    pub fn playing(&self) -> Option<&Gesture> {
        self.acting().map(|layer| &layer.gesture)
    }

    /// Avance les gestes, et rend les bruits qu'ils commandent.
    pub fn step_gestures(&mut self, dt: f32) -> Vec<String> {
        let mut heard = Vec::new();
        for layer in &mut self.gestures {
            if layer.held != Some(Held::Start) {
                heard.extend(layer.gesture.advance(dt));
            }
            // Il s'efface avant sa dernière image, pour ne pas y rester figé.
            layer.leaving |= layer.held.is_none() && layer.gesture.remaining() <= GESTURE_FADE;
            let step = if layer.leaving { -dt } else { dt } / GESTURE_FADE;
            layer.weight = (layer.weight + step).clamp(0.0, 1.0);
        }
        self.gestures.retain(|layer| !layer.leaving || layer.weight > 0.0);
        // Un geste recouvert entièrement par le suivant ne sert plus à rien.
        if let Some(top) = self.gestures.iter().rposition(|layer| layer.weight >= 1.0) {
            self.gestures.drain(..top);
        }
        heard
    }

    /// Pose les gestes sur la pose du moment. En marchant, les jambes gardent leur pas ; assis, le
    /// geste entier — bassin compris — tourne avec le siège.
    pub fn overlay_gestures(&self, pose: &mut Vec<NifTransform>, moves: &Moves, skeleton: &Skeleton, seat: Option<&SeatFrame>) {
        for layer in &self.gestures {
            let clip = &layer.gesture.clip;
            let mask: Vec<bool> = clip
                .bones
                .iter()
                .enumerate()
                .map(|(bone, &on)| on && seat.is_none_or(|seat| Some(bone) != seat.root))
                .collect();
            let mut played = clip.sample(skeleton, layer.gesture.time);
            if let Some(seat) = seat {
                seat.turn(&mut played, skeleton);
            }
            let legs = if seat.is_some() { 1.0 } else { smooth(self.planted) };
            *pose = cover(pose, &played, &mask, &moves.upper, smooth(layer.weight), legs);
        }
    }

    /// Joue une fois `clip` par-dessus la pose : le recul d'un tir, un rechargement. Elle
    /// remplace celle qui jouait encore — un second tir reprend le recul depuis le début.
    pub fn perform(&mut self, clip: std::sync::Arc<Clip>) {
        self.once = Some((clip, 0.0));
        self.eased = false;
    }

    /// Joue une fois un geste qui n'a rien d'un choc : un rechargement. La main quitte le canon en un dixième
    /// de seconde, au lieu de se retrouver à la ceinture à l'image suivante.
    pub fn handle(&mut self, clip: std::sync::Arc<Clip>) {
        // Une cartouche après l'autre, la main est déjà là.
        let resting = self.once.is_none();
        self.perform(clip);
        self.eased = resting;
    }

    /// Le coup d'un habitant. Celui qui court porte l'arme contre lui : il l'abaisse en un dixième de seconde,
    /// là où les deux mains descendaient de quarante unités dans la première image du tir.
    pub fn strike(&mut self, clip: std::sync::Arc<Clip>) {
        let running = self.once.is_none() && self.current.group.fast();
        self.perform(clip);
        self.eased = running;
    }

    /// Donne l'arme tenue et dit si elle est sortie. Sortir ou ranger l'arme joue la séquence
    /// pour dégainer ou rengainer, quand le jeu en a une.
    pub fn arm(&mut self, moves: &Moves, stance: Stance, out: bool) {
        let out = out && stance != Stance::Unarmed;
        if out != self.out {
            let action = if out { Action::Equip } else { Action::Unequip };
            // Rengainer se joue avec l'arme qu'on range, pas celle qui la remplace.
            let with = if out { stance } else { self.stance };
            self.action = moves.actions.contains_key(&(with, action)).then_some((action, 0.0));
            if !out {
                self.stance = with;
            }
        }
        if out || self.action.is_none() {
            self.stance = stance;
        }
        self.out = out;
    }

    /// Porte l'arme à l'œil : `level` va de 0 (à la hanche) à 1.
    pub fn sight(&mut self, level: f32) {
        self.sighted = level.clamp(0.0, 1.0);
    }

    /// Lève la garde, de 0 à 1.
    pub fn guard(&mut self, level: f32) {
        self.guarded = level.clamp(0.0, 1.0);
    }

    pub fn stance(&self) -> Stance {
        self.stance
    }

    /// L'arme est sortie, ou en train de l'être.
    pub fn out(&self) -> bool {
        self.out
    }

    /// Vers où marche la séquence en cours, en radians depuis l'avant, positif à gauche.
    pub fn stride(&self) -> Option<f32> {
        self.current.group.direction()
    }

    /// Un tir, un coup, dégainer ou rengainer est en cours.
    pub fn busy(&self) -> bool {
        self.once.is_some() || self.action.is_some()
    }

    /// L'arme est dans la main : sortie, ou en train d'être dégainée ou rengainée.
    pub fn holding(&self) -> bool {
        self.out || self.action.is_some()
    }

    /// Où pend son arme, de cette tenue, quand elle n'est pas dans sa main.
    pub fn sheathed<'a>(&self, moves: &'a Moves, stance: Stance) -> Option<&'a Sheath> {
        let sheath = moves.sheath(stance)?;
        let away = match self.action {
            Some((Action::Equip, time)) => time < sheath.grips,
            Some((Action::Unequip, time)) => time >= sheath.leaves,
            _ => !self.out,
        };
        away.then_some(sheath)
    }

    /// Ce qu'il a en main tire : le corps le pointe sur la cible.
    pub fn points(&self) -> bool {
        self.holding() && self.stance.shoots()
    }

    /// Le groupe joué en ce moment.
    pub fn group(&self) -> Group {
        self.current.group
    }

    /// Impose un groupe, ou rend le personnage à ce que fait son corps.
    pub fn force(&mut self, group: Option<Group>) {
        self.forced = group;
    }

    /// Le groupe qui correspond à ce que fait le corps.
    fn choose(moves: &Moves, build: Build, motion: Motion) -> Group {
        if motion.speed < STILL {
            return match motion.turn {
                t if t > PIVOT => Group::TurnLeft,
                t if t < -PIVOT => Group::TurnRight,
                _ => Group::Idle,
            };
        }
        Group::heading(motion.heading, motion.speed > moves.running_from(build))
    }

    /// Deux touches à la fois font marcher à 45°, pile entre deux séquences : on garde celle qui joue
    /// jusqu'à 50°, sans quoi un rien ferait hésiter les jambes.
    fn keep_heading(&self, wanted: Group, motion: Motion) -> Group {
        use std::f32::consts::{PI, TAU};
        let current = self.current.group;
        match current.direction() {
            Some(way) if wanted.moves() && wanted.fast() == current.fast() => {
                let off = ((motion.heading - way + PI).rem_euclid(TAU) - PI).abs();
                if off < 50f32.to_radians() { current } else { wanted }
            }
            _ => wanted,
        }
    }

    /// Avance d'un pas de temps : change de séquence si le corps a changé d'allure, et fait
    /// progresser la lecture à la cadence qui empêche les pieds de patiner. Rend le pied qui
    /// vient de toucher le sol, s'il y en a un.
    pub fn step(&mut self, moves: &Moves, build: Build, motion: Motion, dt: f32) -> Option<Footfall> {
        let settled = self.current.group == Group::Idle && self.leaving.is_empty() && self.action.is_none() && self.once.is_none();
        if self.frozen && settled {
            return None;
        }
        let group = self.forced.unwrap_or_else(|| self.keep_heading(Self::choose(moves, build, motion), motion));
        if group != self.current.group {
            // D'un pas à un autre, on garde l'avancée dans le cycle : le pied qui était devant le
            // reste, et le fondu ne croise pas deux jambes. Vers le repos, on repart du début.
            let progress = match group.moves() && self.current.group.moves() {
                true => fraction(moves, build, self.current),
                false => 0.0,
            };
            let duration = moves.get(build, group).map_or(0.0, |c| c.animation.duration());
            let entering = Playing { group, time: progress * duration };
            let fade = if self.current.group.moves() && !group.moves() { HALTING } else { FADE };
            self.leaving.push((std::mem::replace(&mut self.current, entering), 0.0, fade));
        }

        let rate = |playing: Playing| match moves.get(build, playing.group) {
            Some(clip) if playing.group.moves() && clip.pace > 0.0 && self.forced.is_none() => {
                (motion.speed / clip.pace).clamp(RATE.0, RATE.1)
            }
            Some(_) if matches!(playing.group, Group::TurnLeft | Group::TurnRight) && self.forced.is_none() => {
                (motion.turn.abs() / PIVOTING).clamp(0.6, 2.2)
            }
            _ => 1.0,
        };
        self.aim_time += dt;
        self.planted = match self.current.group.moves() {
            true => (self.planted - dt / FADE).max(0.0),
            false => (self.planted + dt / HALTING).min(1.0),
        };
        if let Some((clip, time)) = &mut self.once {
            *time += dt;
            if *time >= clip.animation.duration() {
                self.once = None;
            }
        }
        if let Some((action, time)) = &mut self.action {
            *time += dt;
            let ended = moves.actions.get(&(self.stance, *action)).is_none_or(|c| *time >= c.animation.duration());
            if ended {
                self.action = None;
            }
        }

        let current_rate = rate(self.current);
        let before = self.current.time;
        advance(moves, build, &mut self.current, dt * current_rate);
        let after = self.current.time;
        // Le pas se lit sur la séquence qui mène, et seulement en marchant : un pivot sur place
        // n'en porte pas, et la séquence qu'on quitte en fondu se tait.
        let footfall = match self.current.group.moves() {
            true => moves.get(build, self.current.group).and_then(|clip| {
                let crossed = |t: f32| match after >= before {
                    true => t > before && t <= after,
                    // La boucle est repassée par zéro pendant ce pas de temps.
                    false => t > before || t <= after,
                };
                clip.feet.iter().find(|&&(t, _)| crossed(t)).map(|&(_, left)| Footfall {
                    left,
                    running: motion.speed > moves.running_from(build),
                })
            }),
            false => None,
        };
        for (leaving, fade, length) in &mut self.leaving {
            let leaving_rate = rate(*leaving);
            advance(moves, build, leaving, dt * leaving_rate);
            *fade += dt / *length;
        }
        // Un fondu achevé efface tout ce qui le précédait.
        if let Some(done) = self.leaving.iter().rposition(|&(_, fade, _)| fade >= 1.0) {
            self.leaving.drain(..=done);
        }
        footfall
    }

    /// La pose locale du squelette en ce moment, fondu compris.
    ///
    /// Arme sortie, le corps se compose en couches, comme le jeu le fait avec les priorités de ses
    /// séquences : la visée de l'arme au fond ; par-dessus, le pas propre à l'arme s'il existe,
    /// sinon les seules jambes du pas mains vides ; enfin dégainer ou rengainer, sur le haut du
    /// corps.
    pub fn pose(&self, moves: &Moves, build: Build, skeleton: &Skeleton) -> Vec<NifTransform> {
        self.pose_with(moves, build, skeleton, None)
    }

    /// Le geste du joueur peut avoir sa propre horloge. Les bras et le corps consultent alors
    /// le même instant du rechargement, même si l'un des deux était caché juste avant.
    pub fn pose_with(
        &self, moves: &Moves, build: Build, skeleton: &Skeleton, reload: Option<(&Clip, f32)>,
    ) -> Vec<NifTransform> {
        let armed = self.out && self.stance != Stance::Unarmed;
        let aim = moves.actions.get(&(self.stance, Action::Aim)).filter(|_| armed);
        // Le fond de la tenue. Un os qu'aucune séquence en cours n'anime garde, dans le moteur du
        // jeu, la dernière valeur qu'on lui a donnée : le nœud `Weapon` n'est animé que pour
        // dégainer, et c'est la fin de cette séquence qui oriente l'arme pour la suite — le fusil
        // à l'horizontale, alors qu'au repos du squelette il pointerait vers le sol.
        let held = || {
            let mut pose = rest(skeleton);
            if let Some(equip) = moves.actions.get(&(self.stance, Action::Equip)) {
                overlay(&mut pose, &equip.sample(skeleton, equip.animation.duration()), &equip.bones);
            }
            if let Some(aim) = aim {
                overlay(&mut pose, &aim.sample(skeleton, looped(aim, self.aim_time)), &aim.bones);
            }
            pose
        };
        let sample = |playing: Playing| {
            let own = moves.armed.get(&(self.stance, playing.group)).filter(|_| armed);
            match (aim, own, moves.get(build, playing.group)) {
                (_, Some(own), _) => {
                    let mut pose = held();
                    overlay(&mut pose, &own.sample(skeleton, playing.time), &own.bones);
                    pose
                }
                // Immobile, la visée est la pose entière : jambes écartées pour un fusil.
                (Some(_), None, _) if playing.group == Group::Idle => held(),
                (Some(_), None, Some(legs)) => {
                    let mut pose = held();
                    let lower: Vec<bool> = moves.upper.iter().map(|upper| !upper).collect();
                    overlay(&mut pose, &legs.sample(skeleton, playing.time), &lower);
                    pose
                }
                (_, None, Some(clip)) => clip.sample(skeleton, playing.time),
                (_, None, None) => rest(skeleton),
            }
        };
        let mut layers = self.leaving.iter().map(|&(playing, ..)| playing).chain([self.current]).map(sample);
        let mut pose = layers.next().unwrap_or_else(|| rest(skeleton));
        for (&(_, fade, _), next) in self.leaving.iter().zip(layers) {
            pose = animation::blend(&pose, &next, smooth(fade));
        }
        if armed && self.sighted > 0.0 && let Some(clip) = moves.actions.get(&(self.stance, Action::Sight)) {
            let mut raised = pose.clone();
            overlay(&mut raised, &clip.sample(skeleton, looped(clip, self.aim_time)), &clip.bones);
            pose = animation::blend(&pose, &raised, smooth(self.sighted));
        }
        if armed && self.guarded > 0.0 && let Some(clip) = moves.actions.get(&(self.stance, Action::Guard)) {
            // En marchant, les jambes gardent leur pas.
            let raised = clip.sample(skeleton, looped(clip, self.aim_time));
            pose = cover(&pose, &raised, &clip.bones, &moves.upper, smooth(self.guarded), smooth(self.planted));
        }
        if let Some((action, time)) = self.action {
            if let Some(clip) = moves.actions.get(&(self.stance, action)) {
                let duration = clip.animation.duration();
                let weight = smooth((time / ACTION_FADE).min((duration - time) / ACTION_FADE));
                let mut over = pose.clone();
                let mask: Vec<bool> = moves.upper.iter().zip(&clip.bones).map(|(u, b)| *u && *b).collect();
                overlay(&mut over, &clip.sample(skeleton, time.min(duration)), &mask);
                pose = animation::blend(&pose, &over, weight);
            }
        }
        let once = self.once.as_ref().map(|(clip, time)| (clip.as_ref(), *time));
        if let Some((clip, time)) = reload.or(once) {
            let duration = clip.animation.duration();
            // Le tir part dès la première image : pas de fondu d'entrée, qui mangerait le recul.
            let entered = if self.eased && reload.is_none() { time / ACTION_FADE } else { 1.0 };
            let weight = smooth(((duration - time) / ACTION_FADE).min(entered).min(1.0));
            // En marchant, les jambes gardent leur pas : la séquence entière les planterait au sol
            // pendant que le corps avance.
            let over = clip.sample(skeleton, time.min(duration));
            pose = cover(&pose, &over, &clip.bones, &moves.upper, weight, smooth(self.planted));
        }
        pose
    }
}

/// La pose de repos du squelette.
fn rest(skeleton: &Skeleton) -> Vec<NifTransform> {
    skeleton.bones.iter().map(|b| b.rest).collect()
}

/// Un temps bouclé sur la durée d'une séquence.
fn looped(clip: &Clip, time: f32) -> f32 {
    match clip.animation.duration() {
        d if d > 0.0 => time.rem_euclid(d),
        _ => 0.0,
    }
}

/// Recouvre une pose par une autre, sur les os de `mask` seulement.
fn overlay(pose: &mut [NifTransform], over: &[NifTransform], mask: &[bool]) {
    for ((bone, over), &take) in pose.iter_mut().zip(over).zip(mask) {
        if take {
            *bone = *over;
        }
    }
}

/// Fond une pose vers une autre sur les os de `mask` : `weight` pour le haut du corps, et cette part-là
/// multipliée par `legs` pour le bassin et les jambes.
fn cover(pose: &[NifTransform], over: &[NifTransform], mask: &[bool], upper: &[bool], weight: f32, legs: f32) -> Vec<NifTransform> {
    let part = |high: bool| {
        let mut covered = pose.to_vec();
        let mask: Vec<bool> = mask.iter().zip(upper).map(|(&on, &up)| on && up == high).collect();
        overlay(&mut covered, over, &mask);
        covered
    };
    let raised = animation::blend(pose, &part(true), weight);
    if legs <= 0.0 {
        return raised;
    }
    let mut lower: Vec<bool> = upper.iter().map(|up| !up).collect();
    lower.iter_mut().zip(mask).for_each(|(low, &on)| *low &= on);
    let stepped = animation::blend(pose, &part(false), weight * legs);
    let mut mixed = raised;
    overlay(&mut mixed, &stepped, &lower);
    mixed
}

/// Où en est une lecture dans son cycle, de 0 à 1.
fn fraction(moves: &Moves, build: Build, playing: Playing) -> f32 {
    match moves.get(build, playing.group).map(|c| c.animation.duration()) {
        Some(duration) if duration > 0.0 => (playing.time / duration).fract(),
        _ => 0.0,
    }
}

/// Fait progresser une lecture et la boucle sur sa durée.
fn advance(moves: &Moves, build: Build, playing: &mut Playing, by: f32) {
    let duration = moves.get(build, playing.group).map_or(0.0, |c| c.animation.duration());
    playing.time = match duration > 0.0 {
        true => (playing.time + by).rem_euclid(duration),
        false => 0.0,
    };
}

/// Adoucit un fondu linéaire : la pose quitte la première et rejoint la seconde sans cassure.
fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Un clip vide d'une durée donnée, qui impose une allure donnée.
    fn clip(duration: f32, pace: f32) -> Clip {
        Clip { animation: Animation { fades: Vec::new(), name: String::new(), start: 0.0, stop: duration, tracks: Vec::new(), text_keys: Vec::new() }, pace, bones: Vec::new(), feet: Vec::new() }
    }

    #[test]
    fn only_the_last_round_plays_the_end_of_the_reload() {
        let mut load = clip(3.75, 0.);
        load.animation.start = 2.;
        load.animation.text_keys.push((2.625, "hit".into()));
        assert_eq!(load.reload_time(true), 0.625);
        assert_eq!(load.reload_time(false), 1.75);
    }

    #[test]
    fn a_reload_without_a_valid_hit_plays_in_full() {
        let mut load = clip(1.5, 0.);
        assert_eq!(load.reload_time(true), 1.5);
        for at in [0., -1., 2., f32::NAN] {
            load.animation.text_keys = vec![(at, "Hit".into())];
            assert_eq!(load.reload_time(true), 1.5);
        }
    }

    #[test]
    #[ignore = "nécessite les données Steam de Fallout New Vegas"]
    fn installed_reload_clips_insert_before_closing() {
        let vfs = VirtualFileSystem::mount(crate::vfs::installed_data()).unwrap();
        for folder in [ACTIONS, FIRST_PERSON] {
            let skeleton = nif::parse_skeleton(&vfs.read(&format!(r"{folder}\skeleton.nif")).unwrap()).unwrap();
            for name in ["1hpreloadx", "2hrreloadx", "2hrreloady", "2hrreloadz"] {
                let path = format!(r"{folder}\{name}.kf");
                let load = read_clip(&vfs, &skeleton, &path).unwrap();
                let insert = load.reload_time(true);
                assert!(insert > 0. && insert < load.reload_time(false), "{path}");
            }
        }
    }

    fn moves() -> Moves {
        Moves::from_clips([
            ((Build::Male, Group::Idle), clip(4.0, 0.0)),
            ((Build::Male, Group::TurnLeft), clip(1.0, 0.0)),
            ((Build::Male, Group::Forward), clip(1.2, 85.0)),
            ((Build::Male, Group::Left), clip(1.2, 80.0)),
            ((Build::Male, Group::FastForward), clip(0.8, 354.0)),
            ((Build::Female, Group::Forward), clip(1.0, 90.0)),
        ])
    }

    fn walking(speed: f32, heading: f32) -> Motion {
        Motion { speed, heading, turn: 0.0 }
    }

    #[test]
    fn footfalls_come_from_the_foot_keys_only() {
        let keys = [
            (0.0, "start"),
            (0.033, "Blend:6\r\n"),
            (0.366, "Enum: ArmorWalk\r\n"),
            (0.367, "Enum: Left\r\n"),
            (1.033, "Enum: Right"),
            (1.2, "end"),
        ];
        let animation = Animation { fades: Vec::new(),
            name: String::new(),
            start: 0.0,
            stop: 1.2,
            tracks: Vec::new(),
            text_keys: keys.iter().map(|&(t, k)| (t, k.to_owned())).collect(),
        };
        assert_eq!(footfalls(&animation), vec![(0.367, true), (1.033, false)]);
    }

    #[test]
    fn each_foot_sounds_once_per_cycle_even_across_the_loop() {
        let mut forward = clip(1.2, 85.0);
        forward.feet = vec![(0.367, true), (1.033, false)];
        let m = Moves::from_clips([((Build::Male, Group::Idle), clip(4.0, 0.0)), ((Build::Male, Group::Forward), forward)]);
        let mut animator = Animator::new(&m, Build::Male, 0.0);
        let mut heard = Vec::new();
        // Trois cycles à l'allure exacte de la séquence, par pas de 1/60 s.
        for _ in 0..(3.6 * 60.0) as usize {
            if let Some(footfall) = animator.step(&m, Build::Male, walking(85.0, 0.0), 1.0 / 60.0) {
                heard.push(footfall.left);
            }
        }
        assert_eq!(heard.len(), 6, "{heard:?}");
        assert!(heard.windows(2).all(|pair| pair[0] != pair[1]), "les pieds alternent : {heard:?}");
    }

    #[test]
    fn picks_the_group_from_speed_direction_and_turn() {
        let m = moves();
        let pick = |motion| Animator::choose(&m, Build::Male, motion);
        assert_eq!(pick(Motion::default()), Group::Idle);
        assert_eq!(pick(Motion { turn: 1.5, ..Motion::default() }), Group::TurnLeft);
        assert_eq!(pick(Motion { turn: -1.5, ..Motion::default() }), Group::TurnRight);
        assert_eq!(pick(walking(85.0, 0.0)), Group::Forward);
        assert_eq!(pick(walking(85.0, 1.5)), Group::Left);
        assert_eq!(pick(walking(85.0, -1.5)), Group::Right);
        assert_eq!(pick(walking(85.0, 3.0)), Group::Backward);
        // Course au-delà de la mi-chemin entre 85 et 354 u/s.
        assert_eq!(pick(walking(200.0, 0.0)), Group::Forward);
        assert_eq!(pick(walking(250.0, 0.0)), Group::FastForward);
    }

    #[test]
    fn a_diagonal_walk_does_not_hesitate_between_two_steps() {
        let moves = moves();
        let mut animator = Animator::new(&moves, Build::Male, 0.0);
        let mut seen = Vec::new();
        for frame in 0..60 {
            let shiver = if frame % 2 == 0 { 0.02 } else { -0.02 };
            animator.step(&moves, Build::Male, walking(85.0, std::f32::consts::FRAC_PI_4 + shiver), 1.0 / 60.0);
            seen.push(animator.group());
        }
        seen.dedup();
        assert_eq!(seen.len(), 1, "{seen:?}");
        animator.step(&moves, Build::Male, walking(85.0, 1.4), 1.0 / 60.0);
        assert_eq!(animator.group(), Group::Left);
    }

    #[test]
    fn falls_back_to_the_male_clip_then_to_idle() {
        let m = moves();
        assert_eq!(m.get(Build::Female, Group::Forward).unwrap().pace, 90.0);
        assert_eq!(m.get(Build::Female, Group::Left).unwrap().pace, 80.0);
        assert_eq!(m.get(Build::Child, Group::Backward).unwrap().animation.duration(), 4.0);
    }

    /// Une course coupée par un tir : les jambes passent du pas à la position de tir, au lieu d'y sauter.
    #[test]
    fn a_shot_does_not_plant_the_legs_at_once() {
        let m = moves();
        let mut animator = Animator::new(&m, Build::Male, 0.0);
        (0..60).for_each(|_| { animator.step(&m, Build::Male, walking(354.0, 0.0), 1.0 / 60.0); });
        assert_eq!(animator.planted, 0.0);
        animator.strike(std::sync::Arc::new(clip(1.0, 0.0)));
        assert!(animator.eased, "il abaisse l'arme qu'il portait en courant");
        animator.step(&m, Build::Male, Motion::default(), 1.0 / 60.0);
        assert!(animator.planted > 0.0 && animator.planted < 0.1);
        (0..30).for_each(|_| { animator.step(&m, Build::Male, Motion::default(), 1.0 / 60.0); });
        assert_eq!(animator.planted, 1.0);
        // Debout, le recul part dès la première image, et une deuxième cartouche ne repasse pas par la visée.
        animator.once = None;
        animator.strike(std::sync::Arc::new(clip(1.0, 0.0)));
        assert!(!animator.eased);
        animator.handle(std::sync::Arc::new(clip(1.0, 0.0)));
        assert!(!animator.eased);
    }

    #[test]
    fn a_covering_pose_splits_between_body_and_legs() {
        let at = |x: f32| NifTransform::from_quaternion([1.0, 0.0, 0.0, 0.0], [x, 0.0, 0.0], 1.0);
        let mixed = cover(&[at(0.0); 3], &[at(10.0); 3], &[true, true, false], &[true, false, true], 1.0, 0.25);
        let x: Vec<f32> = mixed.iter().map(|bone| bone.translation[0]).collect();
        assert!((x[0] - 10.0).abs() < 1e-4 && (x[1] - 2.5).abs() < 1e-4 && x[2].abs() < 1e-4, "{x:?}");
    }

    #[test]
    fn fades_into_a_new_group_then_drops_the_old_one() {
        let m = moves();
        let mut animator = Animator::new(&m, Build::Male, 0.0);
        animator.step(&m, Build::Male, walking(85.0, 0.0), 0.1);
        assert_eq!(animator.group(), Group::Forward);
        assert!(!animator.leaving.is_empty(), "le repos se fond dans la marche");
        for _ in 0..3 {
            animator.step(&m, Build::Male, walking(85.0, 0.0), 0.1);
        }
        assert!(animator.leaving.is_empty(), "après {FADE} s, le repos est quitté");
    }

    #[test]
    fn keeps_the_stride_phase_from_one_step_to_another() {
        let m = moves();
        let mut animator = Animator::new(&m, Build::Male, 0.0);
        animator.step(&m, Build::Male, walking(85.0, 0.0), 0.0);
        animator.step(&m, Build::Male, walking(85.0, 0.0), 0.6);
        // À mi-cycle de la marche (0,6 s sur 1,2 s), le pas de côté reprend à mi-cycle aussi.
        animator.step(&m, Build::Male, walking(80.0, 1.5), 0.0);
        assert_eq!(animator.group(), Group::Left);
        assert!((animator.current.time - 0.6).abs() < 1e-4);
    }

    #[test]
    fn plays_steps_at_the_speed_of_the_feet() {
        let m = moves();
        let mut animator = Animator::new(&m, Build::Male, 0.0);
        animator.step(&m, Build::Male, walking(85.0, 0.0), 0.0);
        // À 102 u/s pour une séquence à 85 u/s, la lecture va 1,2 fois plus vite.
        animator.step(&m, Build::Male, walking(102.0, 0.0), 0.5);
        assert!((animator.current.time - 0.6).abs() < 1e-4);
    }

    #[test]
    fn drawing_and_holstering_play_once_then_settle() {
        let mut m = moves();
        m.actions.insert((Stance::Pistol, Action::Equip), clip(0.4, 0.0));
        m.actions.insert((Stance::Pistol, Action::Unequip), clip(0.5, 0.0));
        let mut animator = Animator::new(&m, Build::Male, 0.0);
        animator.arm(&m, Stance::Pistol, false);
        assert!(!animator.holding(), "une arme rangée n'est pas dans la main");
        animator.arm(&m, Stance::Pistol, true);
        assert_eq!(animator.action.map(|a| a.0), Some(Action::Equip));
        animator.step(&m, Build::Male, Motion::default(), 0.5);
        assert!(animator.action.is_none() && animator.holding(), "dégainée, l'arme reste en main");
        animator.arm(&m, Stance::Pistol, false);
        assert_eq!(animator.action.map(|a| a.0), Some(Action::Unequip));
        assert!(animator.holding(), "l'arme reste visible le temps de la rengainer");
        animator.step(&m, Build::Male, Motion::default(), 0.6);
        assert!(!animator.holding());
    }

    #[test]
    fn throws_prefer_the_named_clip_then_fall_back_to_other_throws() {
        for kind in [10, 13] {
            assert_eq!(Stance::of_weapon(kind).prefix(), "1gt");
        }
        assert_eq!(throw_stems(150).next(), Some("attackthrow6"));
        assert_eq!(throw_stems(162).next(), Some("attackthrow8"));
        assert_eq!(throw_stems(144).next(), Some("attackthrow"));
        assert_eq!(throw_stems(255).next(), Some("attackthrow"));
        assert_eq!(throw_stems(120).nth(1), Some("attackthrow"));
        for code in 0..=u8::MAX {
            let names: std::collections::HashSet<_> = throw_stems(code).collect();
            assert_eq!((names.len(), throw_stems(code).count()), (8, 8));
        }
    }

    /// La roue du Securitron est dans un bloc à part (`BSRotAccumTransfInterpolator`), et son squelette
    /// porte la place qu'il prend.
    #[test]
    #[ignore = "lit les archives du jeu"]
    fn installed_securitron_rolls_and_has_a_size() {
        let vfs = VirtualFileSystem::mount(crate::vfs::installed_data()).unwrap();
        let folder = r"meshes\creatures\nvsecuritron";
        let forward = nif::parse_animation(&vfs.read(&format!(r"{folder}\locomotion\mtforward.kf")).unwrap()).unwrap();
        let wheel = forward.tracks.iter().find(|t| t.bone == "Bip01 Wheel").expect("la roue");
        let (rest, later) = (wheel.rotation.sample(0.0).unwrap(), wheel.rotation.sample(forward.stop * 0.25).unwrap());
        assert!((0..4).map(|i| rest[i] * later[i]).sum::<f32>().abs() < 0.5);
        let sides = nif::body_box(&vfs.read(&format!(r"{folder}\skeleton.nif")).unwrap()).unwrap();
        assert!((sides[3] - 67.4).abs() < 0.1 && (sides[4] - 47.3).abs() < 0.1, "{sides:?}");
    }

    #[test]
    #[ignore = "lit les archives du jeu"]
    fn installed_throw_gestures_in_both_views() {
        let vfs = VirtualFileSystem::mount(crate::vfs::installed_data()).unwrap();
        for folder in [ACTIONS, FIRST_PERSON] {
            let path = format!(r"{folder}\skeleton.nif");
            let skeleton = nif::parse_skeleton(&vfs.read(&path).unwrap()).unwrap();
            let clips = read_attacks(&vfs, &skeleton, folder, Stance::Grenade, 255);
            assert_eq!(clips.len(), 1, "{folder}");
            assert!(clips[0].animation.duration() > 0., "{folder}");
        }
    }

    #[test]
    fn blows_alternate_sides_and_some_weapons_have_their_own() {
        assert_eq!([0, 1, 2, 3, 4].map(|n| alternate(n, 4)), [0, 2, 1, 3, 0]);
        assert_eq!([0, 1, 2].map(|n| alternate(n, 3)), [0, 2, 1]);
        assert_eq!(alternate(5, 1), 0);
        assert_eq!([80, 50, 38, 255].map(own_swing), [Some("attackspin"), Some("attack5"), Some("attack3"), None]);
    }

    #[test]
    #[ignore = "nécessite les données Steam de Fallout New Vegas"]
    fn installed_sneaking_lowers_the_head() {
        let vfs = VirtualFileSystem::mount(crate::vfs::installed_data()).unwrap();
        let skeleton = nif::parse_skeleton(&vfs.read(crate::render::world::SKELETON_MESH).unwrap()).unwrap();
        let (moves, sneak) = (Moves::load(&vfs, &skeleton), Moves::load_sneaking(&vfs, &skeleton));
        assert_eq!(sneak.len(), 11);
        for stance in Stance::ARMED {
            assert!(sneak.can_hold(stance), "{stance:?}");
        }
        let head = skeleton.find("Bip01 Head").unwrap();
        let height = |moves: &Moves| {
            let pose = Animator::new(moves, Build::Male, 0.0).pose(moves, Build::Male, &skeleton);
            skeleton.to_world(&pose)[head].translation[2]
        };
        let (up, down) = (height(&moves), height(&sneak));
        println!("tête : debout {up:.1}, accroupi {down:.1}, rapport {:.3}", down / up);
        println!("allures : {:?}", Group::ALL.map(|g| (g, sneak.get(Build::Male, g).unwrap().pace.round())));
        assert!((down / up - crate::stealth::CROUCHED).abs() < 0.02);
    }

    #[test]
    fn weapon_types_pick_the_game_prefix() {
        assert_eq!(Stance::of_weapon(3).prefix(), "1hp");
        assert_eq!(Stance::of_weapon(4).prefix(), "1hp");
        assert_eq!(Stance::of_weapon(5).prefix(), "2hr");
        assert_eq!(Stance::of_weapon(6).prefix(), "2ha");
        assert_eq!(Stance::of_weapon(0).prefix(), "h2h");
    }

    /// Toutes les séquences de déplacement du jeu, sur le vrai squelette : à chaque instant, le
    /// corps reste debout (la tête au-dessus des pieds, à hauteur d'homme) et ne se disloque pas ;
    /// pendant un pas, les pieds bougent vraiment, dans le sens du pas.
    #[test]
    #[ignore = "nécessite les données Steam de Fallout New Vegas"]
    fn installed_moves_keep_a_body_standing() {
        let vfs = VirtualFileSystem::mount(crate::vfs::installed_data()).unwrap();
        let skeleton = nif::parse_skeleton(&vfs.read(crate::render::world::SKELETON_MESH).unwrap()).unwrap();
        let moves = Moves::load(&vfs, &skeleton);
        assert_eq!(moves.len(), 33, "onze groupes pour chacune des trois morphologies");
        // Chaque arme a au moins sa visée, et le pistolet ses quatre pas et ses deux pivots.
        for stance in Stance::ARMED {
            assert!(moves.actions.contains_key(&(stance, Action::Aim)), "{stance:?} sans visée");
        }
        for group in [Group::Forward, Group::Backward, Group::Left, Group::Right, Group::TurnLeft, Group::TurnRight] {
            assert!(moves.armed.contains_key(&(Stance::Pistol, group)), "pistolet sans {group:?}");
        }
        assert!(moves.upper[skeleton.find("Bip01 R Hand").unwrap()] && !moves.upper[skeleton.find("Bip01 L Thigh").unwrap()]);
        let bone = |name: &str| skeleton.find(name).unwrap();
        let (head, left, right) = (bone("Bip01 Head"), bone("Bip01 L Foot"), bone("Bip01 R Foot"));
        // Le cap du bassin, vu d'en haut : l'axe X de `Bip01 NonAccum` dans le plan du sol.
        let hips = bone("Bip01 NonAccum");
        let heading = |world: &[NifTransform]| {
            let r = world[hips].rotation;
            r[1][0].atan2(r[0][0])
        };
        let idle = moves.get(Build::Male, Group::Idle).unwrap();
        let facing = heading(&skeleton.to_world(&animation::local_pose(&skeleton, &idle.animation, idle.animation.start)));

        for build in [Build::Male, Build::Female, Build::Child] {
            for group in Group::ALL {
                let clip = moves.get(build, group).unwrap();
                // L'amplitude du pas : le plus grand débattement d'un pied, d'avant en arrière ou de
                // côté — les pas de côté du jeu croisent les jambes autant qu'ils les écartent.
                let mut feet = [(f32::MAX, f32::MIN); 4];
                for step in 0..=12 {
                    let time = clip.animation.start + clip.animation.duration() * step as f32 / 12.0;
                    let world = skeleton.to_world(&animation::local_pose(&skeleton, &clip.animation, time));
                    let (h, l, r) = (world[head].translation, world[left].translation, world[right].translation);
                    let height = h[2] - l[2].min(r[2]);
                    assert!(
                        (80.0..140.0).contains(&height),
                        "{build:?} {group:?} à {time:.2} s : tête à {height:.0} u au-dessus des pieds"
                    );
                    // Qui avance ou recule garde le cap du repos. Pas ceux qui pivotent, ni ceux qui
                    // courent de côté : ceux-là tournent les hanches vers où ils vont (101° pour
                    // `mtfastleft`) et ramènent le buste devant.
                    let straight = matches!(
                        group,
                        Group::Idle | Group::Forward | Group::Backward | Group::FastForward | Group::FastBackward
                    );
                    let turn = (heading(&world) - facing + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU)
                        - std::f32::consts::PI;
                    assert!(!straight || turn.abs() < 0.6, "{build:?} {group:?} à {time:.2} s : bassin tourné de {:.0}°", turn.to_degrees());
                    for p in [h, l, r] {
                        assert!(p[0].hypot(p[1]) < 120.0, "{build:?} {group:?} : un os s'écarte de {p:?}");
                    }
                    for (range, value) in feet.iter_mut().zip([l[0], l[1], r[0], r[1]]) {
                        *range = (range.0.min(value), range.1.max(value));
                    }
                }
                let stride = feet.iter().map(|(low, high)| high - low).fold(0.0, f32::max);
                if group.moves() {
                    assert!(clip.pace > 30.0, "{build:?} {group:?} : allure {:.0} u/s", clip.pace);
                    assert!(stride > 15.0, "{build:?} {group:?} : les pieds ne bougent que de {stride:.0} u");
                }
            }
        }
    }

    /// Un robot s'éteint et reste sur sa dernière image ; quelqu'un à terre y reste, puis se relève.
    #[test]
    fn a_held_pose_lasts_until_it_is_released() {
        let moves = moves();
        let mut animator = Animator::new(&moves, Build::Male, 0.0);
        let mut run = |animator: &mut Animator, seconds: f32, speed: f32| {
            for _ in 0..(seconds * 60.0) as u32 {
                animator.step(&moves, Build::Male, walking(speed, 0.0), 1.0 / 60.0);
                animator.step_gestures(1.0 / 60.0);
            }
        };
        run(&mut animator, 1.0, 85.0);
        assert_eq!(animator.group(), Group::Forward);
        animator.freeze(true);
        animator.hold(Gesture::new(std::sync::Arc::new(clip(2.0, 0.0)), 0), Held::End, false);
        run(&mut animator, 1.0, 0.0);
        // Le pas s'est fondu dans le repos avant que le corps se fige.
        let still = animator.current.time;
        assert!(animator.group() == Group::Idle && animator.leaving.is_empty());
        run(&mut animator, 60.0, 0.0);
        assert!(animator.current.time == still && animator.gesturing() && !animator.rising());
        assert_eq!(animator.gestures[0].gesture.time, 2.0);

        // Il tombe : c'est la première image du relevé qui tient.
        animator.release();
        animator.hold(Gesture::new(std::sync::Arc::new(clip(3.0, 0.0)), 0), Held::Start, false);
        run(&mut animator, 10.0, 0.0);
        assert_eq!((animator.gestures.len(), animator.gestures[0].gesture.time), (1, 0.0));
        animator.freeze(false);
        animator.release();
        run(&mut animator, 1.0, 0.0);
        assert!(animator.rising());
        run(&mut animator, 3.0, 0.0);
        assert!(!animator.rising() && !animator.gesturing());
    }

    /// Assis, les gestes gardent les pieds au sol et l'avant du siège, d'où qu'on s'y soit assis.
    #[test]
    #[ignore = "lit les archives du jeu"]
    fn installed_seated_gestures_turn_with_the_seat() {
        let vfs = VirtualFileSystem::mount(crate::vfs::installed_data()).unwrap();
        let skeleton = nif::parse_skeleton(&vfs.read(r"meshes\characters\_male\skeleton.nif").unwrap()).unwrap();
        let sits = Sits::load(&vfs, &skeleton);
        let path = r"meshes\characters\_male\idleanims\specialidle_nvcg01docgivemirror.kf";
        let give = std::sync::Arc::new(read_clip(&vfs, &skeleton, path).unwrap());
        let moves = Moves::load(&vfs, &skeleton);
        let (hips, foot) = (skeleton.find("Bip01 Pelvis").unwrap(), skeleton.find("Bip01 L Foot").unwrap());
        for kind in [SeatKind::Left, SeatKind::Right, SeatKind::Back, SeatKind::Forward] {
            let seated = sits.pose(kind, SitStage::Seated, 0.0, &skeleton).unwrap();
            let rest = skeleton.to_world(&seated);
            let mut animator = Animator::new(&moves, Build::Male, 0.0);
            animator.gesture(Gesture::new(give.clone(), 0), true);
            let mut lifted = 0.0f32;
            for _ in 0..50 {
                animator.step_gestures(0.05);
                let mut pose = seated.clone();
                animator.overlay_gestures(&mut pose, &moves, &skeleton, sits.frame(kind, &skeleton).as_ref());
                let world = skeleton.to_world(&pose);
                lifted = lifted.max(world[hips].translation[2] - rest[hips].translation[2]);
                assert!((world[foot].translation[2] - rest[foot].translation[2]).abs() < 4.0, "{kind:?} : pied décollé");
            }
            assert!(lifted > 8.0, "{kind:?} : bassin collé au siège ({lifted:.1})");
        }
    }

    /// Un supplicié est contre le montant de sa croix, bras à hauteur de la traverse.
    #[test]
    #[ignore = "lit les archives du jeu"]
    fn installed_cross_holds_its_man_against_the_post() {
        let vfs = VirtualFileSystem::mount(crate::vfs::installed_data()).unwrap();
        let skeleton = nif::parse_skeleton(&vfs.read(crate::render::world::SKELETON_MESH).unwrap()).unwrap();
        let sits = Sits::load(&vfs, &skeleton);
        // `nv_crucifix.nif` : le montant est à 89 unités devant le repère, la traverse va de -71 à 71.
        for stage in [SitStage::Entering, SitStage::Seated, SitStage::Leaving] {
            let world = skeleton.to_world(&sits.pose(SeatKind::Cross, stage, 0.0, &skeleton).unwrap());
            let [right, ahead] = sits.offset(SeatKind::Cross, stage, 0.0);
            let at = |name: &str| {
                let [x, y, z] = world[skeleton.find(name).unwrap()].translation;
                [x + right, y + ahead, z]
            };
            let (hips, hands) = (at("Bip01 Pelvis"), [at("Bip01 L Hand"), at("Bip01 R Hand")]);
            assert!(hips[0].abs() < 6.0 && (55.0..75.0).contains(&hips[1]), "{stage:?} : bassin en {hips:?}");
            assert!(hands[0][0] * hands[1][0] < 0.0 && hands.iter().all(|h| h[0].abs() > 35.0 && h[2] > 200.0), "{stage:?} : {hands:?}");
            // Il tourne le dos au montant.
            assert!(at("Bip01 Head")[1] < hips[1]);
        }
        // Une chaise a sa piste de racine, et garde son calcul.
        assert!(sits.offset(SeatKind::Forward, SitStage::Seated, 0.0)[1] > 40.0);
    }

    /// Rangé, un fusil pend en travers du dos, un pistolet à la hanche, le canon vers le bas, et une arme
    /// lourde nulle part : on ne la montre que tenue.
    #[test]
    #[ignore = "lit les archives du jeu"]
    fn installed_sheathed_weapons_hang_on_the_body() {
        let vfs = VirtualFileSystem::mount(crate::vfs::installed_data()).unwrap();
        let skeleton = nif::parse_skeleton(&vfs.read(crate::render::world::SKELETON_MESH).unwrap()).unwrap();
        let moves = Moves::load(&vfs, &skeleton);
        let world = skeleton.to_world(&moves.get(Build::Male, Group::Idle).unwrap().sample(&skeleton, 0.0));
        let hung = |stance| {
            let sheath = moves.sheath(stance)?;
            let on = sheath.on(&world);
            Some((on.translation, on.apply_normal([0.0, 1.0, 0.0])))
        };
        for stance in [Stance::Rifle, Stance::RifleAutomatic] {
            let (at, barrel) = hung(stance).unwrap();
            assert!(at[1] < -4.0 && at[2] > 90.0 && barrel[2] < -0.2, "{stance:?} : {at:?} {barrel:?}");
        }
        let (at, barrel) = hung(Stance::Pistol).unwrap();
        assert!(at[0] > 8.0 && (55.0..80.0).contains(&at[2]) && barrel[2] < -0.3, "{at:?} {barrel:?}");
        assert!(moves.sheath(Stance::Handle).is_none());

        // Elle quitte la main au repère `Detach`, et y revient au repère `Attach`.
        let mut animator = Animator::new(&moves, Build::Male, 0.0);
        let mut held = |animator: &mut Animator, dt: f32| {
            animator.step(&moves, Build::Male, walking(0.0, 0.0), dt);
            animator.sheathed(&moves, Stance::Rifle).is_none()
        };
        assert!(!held(&mut animator, 0.01));
        animator.arm(&moves, Stance::Rifle, true);
        assert!(!held(&mut animator, 0.2) && held(&mut animator, 0.2) && held(&mut animator, 1.0));
        animator.arm(&moves, Stance::Rifle, false);
        assert!(held(&mut animator, 0.3) && !held(&mut animator, 0.3) && !held(&mut animator, 1.0));
    }

    /// Un coup à la jambe met un genou à terre, il n'enfonce personne dans le sol : pendant toute la
    /// réaction, à l'arrêt comme en marchant, une jambe porte et rien ne passe dessous.
    #[test]
    #[ignore = "lit les archives du jeu"]
    fn installed_blows_leave_the_legs_on_the_ground() {
        let vfs = VirtualFileSystem::mount(crate::vfs::installed_data()).unwrap();
        let skeleton = nif::parse_skeleton(&vfs.read(crate::render::world::SKELETON_MESH).unwrap()).unwrap();
        let moves = Moves::load(&vfs, &skeleton);
        let joints: Vec<usize> = ["L Calf", "R Calf", "L Foot", "R Foot", "L Toe0", "R Toe0", "Pelvis"]
            .iter()
            .map(|name| skeleton.find(&format!("Bip01 {name}")).unwrap())
            .collect();
        let lowest = |pose: &[NifTransform]| {
            let world = skeleton.to_world(pose);
            joints.iter().map(|&joint| world[joint].translation[2]).fold(f32::MAX, f32::min)
        };
        let paths = vfs.find(r"meshes\characters\_male\idleanims\mt_hit");
        assert_eq!(paths.len(), 18);
        for path in paths {
            let clip = std::sync::Arc::new(read_clip(&vfs, &skeleton, &path).unwrap());
            for (stance, speed) in [(Stance::Pistol, 0.0), (Stance::HandToHand, 0.0), (Stance::Pistol, 85.0)] {
                let mut animator = Animator::new(&moves, Build::Male, 0.0);
                animator.arm(&moves, stance, true);
                for _ in 0..120 {
                    animator.step(&moves, Build::Male, walking(speed, 0.0), 1.0 / 60.0);
                }
                animator.gesture(Gesture::new(clip.clone(), 0), true);
                let mut range = (f32::MAX, f32::MIN);
                for _ in 0..(clip.animation.duration() * 30.0) as u32 {
                    animator.step(&moves, Build::Male, walking(speed, 0.0), 1.0 / 30.0);
                    animator.step_gestures(1.0 / 30.0);
                    let mut pose = animator.pose(&moves, Build::Male, &skeleton);
                    animator.overlay_gestures(&mut pose, &moves, &skeleton, None);
                    let low = lowest(&pose);
                    range = (range.0.min(low), range.1.max(low));
                }
                // Le genou d'une jambe pliée descend de quatre unités, l'épaisseur du mollet.
                assert!(range.0 > -6.0 && range.1 < 6.0, "{path} {stance:?} à {speed} u/s : {range:.1?}");
            }
        }
    }
}
