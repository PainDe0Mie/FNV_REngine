//! Les bras du joueur et son arme, en vue subjective.
//!
//! Le jeu ne dessine pas le corps entier sous la caméra : il a pour cela un second squelette
//! (`_1stperson\skeleton.nif`), réduit au buste et aux bras, avec un os `Camera1st` qui marque
//! l'œil, et ses propres séquences — viser, dégainer, rengainer, tirer, recharger — rangées dans
//! le même dossier sous les mêmes noms que celles du corps entier. On y habille le joueur comme
//! [`Avatar`](super::avatar::Avatar) le fait, à deux différences près : la tête n'est pas montrée,
//! et les mains sont leurs variantes `…1st.nif`, faites pour être vues de près.
//!
//! Le tout est placé de sorte que `Camera1st` tombe sur la caméra et que le +Y du squelette suive
//! le regard, tangage compris : les bras accompagnent la visée vers le haut ou le bas.

use std::collections::HashSet;
use std::sync::Arc;

use super::shaders::{self, ModelVertex};
use super::world::{self, arsenal, Part, Rig};
use super::{bust, face, CastPart, Renderer};
use crate::formats::esm::{Actor, EsmContents, Weapon};
use crate::formats::nif::{self, NifTransform};
use crate::sights::Scope;
use crate::brawl::Lunge;
use crate::game::animator::{self, Animator, Build, Clip, Motion, Stance};
use crate::game::handling::{self, Bearer, Handling};
use crate::vfs::VirtualFileSystem;

/// Au plus autant de pièces : le buste, deux mains, le Pip-Boy et l'arme.
const SLOTS: usize = 64;

/// Aucune arme n'a encore été assemblée : zéro, lui, veut dire les poings.
const NO_WEAPON: u32 = u32::MAX;

/// L'arme à l'œil, la main qui tient la carabine est à 8,2 unités et l'image est coupée à 8 : il n'en
/// restait qu'une lamelle. Deux fois plus loin et deux fois plus grande, elle est la même à l'écran.
const SIGHT_PUSH: f32 = 2.0;

/// Le nœud d'une arme où passe l'œil qui vise.
const SIGHT_NODE: &str = "##SightingNode";

/// L'os de l'œil.
const EYE_BONE: &str = "Camera1st";

/// Au-dessus de cette hauteur (en unités, à la pose de liaison des modèles), une forme est sur
/// la tête : le crâne, un chapeau, un masque. Le cou des corps du jeu est vers 100 à 105 et
/// le haut des épaules vers 95 ; les manches et les mains pendent bien plus bas.
const HEAD_LINE: f32 = 102.0;

/// L'angle de vue horizontal sous lequel le jeu dessine les bras : `fDefault1stPersonFOV` de
/// `Fallout_default.ini`, 55°, contre 75° pour le monde. Le moteur du jeu le tient à
/// l'horizontale quel que soit l'écran : en 16:9, c'est 32,6° à la verticale, bien plus serré
/// que nos 70°. Sans en tenir compte, le fusil tiendrait petit au bas de l'image.
const FIRST_PERSON_FOV: f32 = 55.0;

/// Rayon de la sphère englobante autour de l'œil : de quoi contenir un fusil tenu à l'épaule.
const RADIUS: f32 = 90.0;

/// Les bras du joueur. Voir le module.
pub struct Viewmodel {
    rig: Option<Rig>,
    pub(super) parts: Vec<Part>,
    skinned: Vec<Vec<ModelVertex>>,
    animator: Option<Animator>,
    handling: Handling,
    build: Build,
    owner: Option<u32>,
    slots: Option<(usize, u64)>,
    shown: bool,
    /// L'œil dans le repère du squelette, à la pose de repos.
    eye: [f32; 3],
    weapon: u32,
    weapon_parts: usize,
    /// Attaquer et recharger avec l'arme tenue : un seul geste de tir, ou les coups à enchaîner.
    attacks: Vec<Arc<Clip>>,
    /// Le même tir, l'arme à l'œil (`attack8is`).
    sighted_attack: Option<Arc<Clip>>,
    blows: usize,
    /// Les coups puissants, et la secousse d'un coup paré.
    powers: Vec<(Lunge, Arc<Clip>)>,
    parried: Option<Arc<Clip>>,
    /// L'arme portée à l'œil, de 0 à 1, et de combien l'œil doit se déplacer pour passer par
    /// l'organe de visée.
    sight: f32,
    sight_offset: [f32; 3],
    /// La lunette de l'arme, si elle en a une.
    scope: Option<Arc<Scope>>,
    /// L'arme dont les séquences sont lues. Rien au départ, et zéro pour les poings.
    ready: Option<u32>,
    pub(crate) reload: ReloadClips,
    /// Une séquence demandée avant que l'arme soit prête — le tir qui suit `equipitem` dans la
    /// même image —, jouée dès qu'elle l'est.
    pending_fire: bool,
}

/// Le même geste sur deux squelettes différents, celui des bras et celui du corps.
#[derive(Default)]
pub(crate) struct ReloadClips {
    pub open: Option<Box<Clip>>,
    pub load: Option<Box<Clip>>,
}

impl ReloadClips {
    pub(super) fn read(vfs: &VirtualFileSystem, rig: &Rig, weapon: Option<&Weapon>) -> Self {
        let Some(w) = weapon.filter(|w| w.ammo != 0 && w.anim_type != 13) else { return Self::default() };
        let prefix = Stance::of_weapon(w.anim_type).prefix();
        let stem = format!(r"{}\{prefix}reload{}", rig.folder, arsenal::reload_letter(w.reload_anim));
        let read = |tail: &str| animator::read_clip(vfs, &rig.skeleton, &format!("{stem}{tail}.kf")).map(Box::new);
        let open = crate::magazines::one_by_one(w.reload_anim).then(|| read("start")).flatten();
        Self { open, load: read("") }
    }

    pub(super) fn at(&self, loading: Option<(bool, f32)>) -> Option<(&Clip, f32)> {
        let (open, time) = loading?;
        let clip = if open { &self.open } else { &self.load };
        Some((clip.as_deref()?, time))
    }
}

impl Viewmodel {
    pub fn new() -> Self {
        Self {
            rig: None,
            parts: Vec::new(),
            skinned: Vec::new(),
            animator: None,
            handling: Handling::default(),
            build: Build::Male,
            owner: None,
            slots: None,
            shown: false,
            eye: [0.0, -3.741, 118.0],
            weapon: 0,
            weapon_parts: 0,
            attacks: Vec::new(),
            sighted_attack: None,
            sight: 0.0,
            sight_offset: [0.0; 3],
            scope: None,
            blows: 0,
            powers: Vec::new(),
            parried: None,
            ready: None,
            reload: ReloadClips::default(),
            pending_fire: false,
        }
    }

    /// Le visage pour lequel les bras sont assemblés, s'ils le sont.
    pub fn owner(&self) -> Option<u32> {
        self.owner
    }

    /// Habille les bras de `actor` : ce qu'il porte, sans la tête, avec les mains de près.
    pub fn rebuild(
        &mut self,
        renderer: &mut Renderer,
        vfs: &VirtualFileSystem,
        contents: &EsmContents,
        actor: &Actor,
        owner: u32,
    ) {
        if self.rig.is_none() {
            self.rig = Rig::first_person(vfs);
        }
        let Some(rig) = self.rig.as_ref() else {
            eprintln!("[Joueur] Squelette de la vue subjective illisible : pas de bras à montrer.");
            return;
        };
        let mut on_head = HashSet::new();
        let dressed = world::dress_actor(contents, actor, owner, &mut on_head);
        let tints = face::SkinTints::new(dressed.models.iter().map(String::as_str));
        let mut parts = Vec::new();
        let mut shown = Vec::new();
        for key in &dressed.models {
            // La tête, les cheveux, les yeux et le chapeau resteraient plantés dans la caméra.
            if on_head.contains(key) {
                continue;
            }
            let key = close_up(vfs, key);
            let mut model = match face::read_model(vfs, contents, &key, &tints) {
                Ok(model) => model,
                Err(e) => {
                    eprintln!("[Joueur] Pièce illisible ({e}) : {key}");
                    continue;
                }
            };
            face::flesh_model(vfs, contents, owner, &key, &mut model);
            let rest = world::rest_shapes(rig, &model, false, true);
            rig.pose(&mut model, rig.idle.start, true);
            for shape in rest {
                let height = shape.positions.iter().map(|p| p[2]).sum::<f32>() / shape.positions.len().max(1) as f32;
                // Un chapeau rigide est rangé autour de l'origine : sa hauteur ne dit rien.
                if height > HEAD_LINE || matches!(shape.hold, world::Hold::Bone(_)) {
                    continue;
                }
                let sub = &model.submeshes[shape.sub];
                if sub.indices.is_empty() {
                    continue;
                }
                parts.push(Part {
                    rig: 0,
                    positions: shape.positions,
                    normals: shape.normals,
                    vertices: world::build_vertices_swaying(sub, world::Sway::None),
                    indices: sub.indices.clone(),
                    hold: shape.hold,
                    texture: bust::texture(renderer, vfs, contents, sub.material.diffuse.as_deref()),
                    two_sided: sub.material.two_sided,
                    alpha_threshold: arsenal::threshold(&sub.material),
                    flags: world::material_flags(&sub.material),
                    bare: false,
                    opacity: world::material_opacity(&sub.material),
                    emissive: world::material_emissive(&sub.material),
                    sections: Vec::new(),
                    cap: false,
                });
            }
            shown.push(key);
        }
        // L'arme revient au prochain `arm`, qui la croit changée.
        self.weapon = NO_WEAPON;
        self.weapon_parts = 0;
        parts.truncate(SLOTS);

        let rest = rig.skeleton.to_world(&crate::game::animation::local_pose(&rig.skeleton, &rig.idle, rig.idle.start));
        if let Some(eye) = rig.skeleton.find(EYE_BONE).and_then(|bone| rest.get(bone)) {
            self.eye = eye.translation;
        }
        self.build = if dressed.female { Build::Female } else { Build::Male };
        self.animator = Some(Animator::new(&rig.moves, self.build, 0.0));
        println!("[Joueur] Bras assemblés : {} pièce(s) de {}.", parts.len(), shown.join(", "));
        self.skinned = vec![Vec::new(); parts.len()];
        self.parts = parts;
        self.owner = Some(owner);
        self.shown = false;
        self.slots = None;
    }

    /// Change l'arme portée, comme [`Avatar::arm`](super::avatar::Avatar::arm), et lit ses
    /// séquences de tir et de rechargement.
    pub fn arm(&mut self, renderer: &mut Renderer, vfs: &VirtualFileSystem, contents: &EsmContents, weapon: u32, out: bool) {
        let Some(rig) = self.rig.as_ref() else { return };
        let record = contents.weapons.get(&weapon);
        let stance = record.map_or(Stance::HandToHand, |w| Stance::of_weapon(w.anim_type));
        if weapon != self.weapon {
            self.parts.truncate(self.parts.len() - self.weapon_parts);
            let mut extra = weapon_parts(renderer, vfs, contents, rig, weapon);
            extra.truncate(SLOTS.saturating_sub(self.parts.len()));
            self.weapon_parts = extra.len();
            self.parts.extend(extra);
            let offset = sight_offset(vfs, contents, rig, weapon, stance);
            let scope = contents.scopes.get(&weapon).filter(|_| record.is_some_and(|w| scoped(w, offset)));
            self.scope = scope.and_then(|path| read_scope(vfs, path)).map(Arc::new);
            self.sight_offset = offset.unwrap_or_default();
            self.skinned = vec![Vec::new(); self.parts.len()];
            self.weapon = weapon;
            self.shown = false;
        }
        if self.ready != Some(weapon) {
            self.ready = Some(weapon);
            let clip = |stem: String| {
                let path = format!(r"{}\{}{stem}.kf", animator::FIRST_PERSON, stance.prefix());
                animator::read_clip(vfs, &rig.skeleton, &path).map(Arc::new)
            };
            let attack = record.map_or(255, |w| w.attack_anim);
            self.attacks = animator::read_attacks(vfs, &rig.skeleton, animator::FIRST_PERSON, stance, attack)
                .into_iter()
                .map(Arc::new)
                .collect();
            self.sighted_attack = animator::attack_stems(attack)
                .into_iter()
                .filter(|_| stance.shoots())
                .find_map(|stem| clip(format!("{stem}is")));
            self.blows = 0;
            let melee = matches!(stance, Stance::HandToHand | Stance::OneHandMelee | Stance::TwoHandMelee);
            let lunges = Lunge::ALL.into_iter().filter(|_| melee);
            self.powers = lunges.filter_map(|lunge| Some((lunge, clip(lunge.stem().to_string())?))).collect();
            let parried = animator::parried(animator::FIRST_PERSON, stance);
            self.parried = melee.then(|| animator::read_clip(vfs, &rig.skeleton, &parried)).flatten().map(Arc::new);
            self.reload = ReloadClips::read(vfs, rig, record);
            let seconds = self.reload.load.as_ref().map_or_else(|| "aucune".into(), |c| format!("{:.2} s", c.animation.duration()));
            println!("[Joueur] Séquences de l'arme : {} attaque(s), rechargement {seconds}.", self.attacks.len());
        }
        if let Some(animator) = self.animator.as_mut() {
            animator.arm(&rig.moves, stance, out);
        }
        if std::mem::take(&mut self.pending_fire) {
            self.fire();
        }
    }

    /// Un coup de feu, ou un coup tout court. Rend l'instant où il porte et la durée du geste, si
    /// l'arme est prête.
    pub fn fire(&mut self) -> Option<(f32, f32)> {
        let raised = self.sighted_attack.clone().filter(|_| self.sight > 0.5);
        let clip = raised.or_else(|| self.attacks.get(animator::alternate(self.blows, self.attacks.len())).cloned());
        let (Some(animator), Some(clip)) = (self.animator.as_mut(), clip) else {
            self.pending_fire = true;
            return None;
        };
        self.blows += 1;
        let timing = (clip.hit(), clip.animation.duration());
        animator.perform(clip);
        Some(timing)
    }

    /// Un coup puissant. Rend les mêmes instants que [`Viewmodel::fire`].
    pub fn power(&mut self, lunge: Lunge) -> Option<(f32, f32)> {
        let clip = self.powers.iter().find(|(own, _)| *own == lunge)?.1.clone();
        let timing = (clip.hit(), clip.animation.duration());
        self.animator.as_mut()?.perform(clip);
        Some(timing)
    }

    /// Lève la garde, de 0 à 1.
    pub fn guard(&mut self, level: f32) {
        if let Some(animator) = self.animator.as_mut() {
            animator.guard(level);
        }
    }

    /// La secousse d'un coup reçu sur la garde.
    pub fn recoil(&mut self) {
        if let (Some(animator), Some(clip)) = (self.animator.as_mut(), self.parried.clone()) {
            animator.perform(clip);
        }
    }

    /// La lunette à montrer, quand l'arme en a une.
    pub fn scope(&self) -> Option<Arc<Scope>> {
        self.scope.clone()
    }

    /// Porte l'arme à l'œil, de 0 à 1.
    pub fn sight(&mut self, level: f32) {
        self.sight = level;
        if let Some(animator) = self.animator.as_mut() {
            animator.sight(level);
        }
    }

    /// Jusqu'où l'arme porte devant l'œil : au-delà, un mur ne la gêne pas.
    pub fn length(&self) -> f32 {
        self.animator.as_ref().filter(|a| a.holding()).map_or(0.0, |a| handling::length(a.stance()))
    }

    /// Fait avancer les séquences des bras, et ce que l'arme sent du porteur. Il n'a pas à dire ce qu'il
    /// tient : c'est ici qu'on le sait.
    pub fn step(&mut self, bearer: Bearer, reloading: bool, dt: f32) {
        let (Some(rig), Some(animator)) = (self.rig.as_ref(), self.animator.as_mut()) else { return };
        if dt <= 0.0 {
            return;
        }
        let (sin, cos) = bearer.yaw.sin_cos();
        let [x, y, _] = bearer.velocity;
        let (ahead, left) = (x * cos + y * sin, y * cos - x * sin);
        // Le pas du pistolet déplace l'arme : le viseur à l'œil, il quitterait l'axe du regard.
        let speed = if bearer.on_ground && self.sight < 0.5 { ahead.hypot(left) } else { 0.0 };
        animator.step(&rig.moves, self.build, Motion { speed, heading: left.atan2(ahead), turn: 0.0 }, dt);
        let stance = animator.stance();
        let busy = reloading || animator.busy();
        self.handling.step(Bearer { stance, stepping: rig.moves.steps(stance), sighted: self.sight, busy, ..bearer }, dt);
    }

    /// Montre les bras devant la caméra en `eye`, qui regarde selon `yaw` et `pitch` (radians,
    /// comme [`Camera`](super::camera::Camera)). Rien tant que l'arme n'est pas en main : arme
    /// rangée, le jeu ne montre pas de bras.
    pub fn show(
        &mut self, renderer: &mut Renderer, eye: [f32; 3], yaw: f32, pitch: f32, fovy: f32, aspect: f32,
        loading: Option<(bool, f32)>,
    ) {
        let (Some(rig), Some(animator)) = (self.rig.as_ref(), self.animator.as_ref()) else { return };
        if self.parts.is_empty() || !animator.holding() {
            self.hide(renderer);
            return;
        }
        let epoch = renderer.scene_epoch();
        let base = match self.slots {
            Some((base, installed)) if installed == epoch => base,
            _ => {
                let base = renderer.add_cast_slots(SLOTS);
                self.slots = Some((base, epoch));
                self.shown = false;
                base
            }
        };

        let pose = animator.pose_with(&rig.moves, self.build, &rig.skeleton, self.reload.at(loading));
        let mut world = rig.skeleton.to_world(&pose);
        let slide = self.sight * self.sight * (3.0 - 2.0 * self.sight);
        let view = view_transform(eye, yaw, pitch, std::array::from_fn(|a| self.eye[a] + self.sight_offset[a] * slide));
        let view = match self.handling.carried(self.eye, renderer.carry) {
            Some(carried) => NifTransform::combine(&view, &carried),
            None => view,
        };
        for bone in world.iter_mut() {
            *bone = NifTransform::combine(&view, bone);
        }
        let lens = Lens::new(yaw, pitch, eye, fovy, aspect).pushed(1.0 + slide * (SIGHT_PUSH - 1.0));
        let sphere = (eye, RADIUS * lens.widen * lens.push);
        for (number, part) in self.parts.iter().enumerate() {
            world::skin_part(part, rig, &world, &mut self.skinned[number]);
            for vertex in self.skinned[number].iter_mut() {
                lens.apply(vertex);
            }
            // Les sommets sont déjà dans le monde : l'instance n'y ajoute rien.
            let mut instance = shaders::create_instance_raw([0.0; 3], [0.0; 3], 1.0, part.alpha_threshold, part.flags);
            // La peau des mains pâlit avec les blessures, comme celle du corps entier.
            renderer.player_skin.apply(&mut instance);
            match self.shown {
                true => {
                    renderer.cast_skin(base + number, renderer.player_skin, 0.0);
                    renderer.reskin_cast(base + number, &self.skinned[number], sphere, Some(instance.model_matrix));
                }
                false => {
                    instance.tint[3] = part.opacity;
                    instance.emissive = part.emissive;
                    renderer.fill_cast_slot(
                        base + number,
                        Some(CastPart {
                            vertices: &self.skinned[number],
                            indices: &part.indices,
                            texture: part.texture.clone(),
                            two_sided: part.two_sided,
                            instance,
                            sphere,
                            visible_to: f32::INFINITY,
                            fade_band: 1.0,
                        }),
                    );
                }
            }
        }
        if !self.shown {
            for number in self.parts.len()..SLOTS {
                renderer.fill_cast_slot(base + number, None);
            }
        }
        self.shown = true;
    }

    /// Cache les bras : arme rangée, vue à la troisième personne, menu.
    pub fn hide(&mut self, renderer: &mut Renderer) {
        if !self.shown {
            return;
        }
        if let Some((base, installed)) = self.slots
            && installed == renderer.scene_epoch()
        {
            for number in 0..SLOTS {
                renderer.fill_cast_slot(base + number, None);
            }
        }
        self.shown = false;
    }
}

impl Default for Viewmodel {
    fn default() -> Self {
        Self::new()
    }
}

/// La transformation qui pose le squelette des bras sous la caméra : `Camera1st` sur l'œil, le
/// +Y du squelette dans l'axe du regard, son +X vers la droite de l'écran, son +Z vers le haut.
fn view_transform(eye: [f32; 3], yaw: f32, pitch: f32, camera_bone: [f32; 3]) -> NifTransform {
    let (sy, cy) = yaw.sin_cos();
    let (sp, cp) = pitch.sin_cos();
    let forward = [cy * cp, sy * cp, sp];
    let right = [sy, -cy, 0.0];
    let up = [
        right[1] * forward[2] - right[2] * forward[1],
        right[2] * forward[0] - right[0] * forward[2],
        right[0] * forward[1] - right[1] * forward[0],
    ];
    let rotation = [
        [right[0], forward[0], up[0]],
        [right[1], forward[1], up[1]],
        [right[2], forward[2], up[2]],
    ];
    let mut view = NifTransform { rotation, translation: [0.0; 3], scale: 1.0 };
    let moved = view.apply_point(camera_bone);
    view.translation = std::array::from_fn(|a| eye[a] - moved[a]);
    view
}

/// Ce qui donne aux bras l'angle de vue du jeu sans toucher à celui du monde : les écarts à
/// l'axe du regard sont agrandis, la profondeur gardée. À l'écran, c'est exactement l'image
/// qu'aurait donnée une caméra à [`FIRST_PERSON_FOV`], et le tampon de profondeur reste juste
/// puisque la distance à l'œil ne change pas.
struct Lens {
    eye: [f32; 3],
    forward: [f32; 3],
    right: [f32; 3],
    up: [f32; 3],
    /// Le facteur d'agrandissement des écarts : 2,4 en 16:9 avec un monde à 70°.
    widen: f32,
    /// De combien tout est éloigné de l'œil, en grandissant d'autant : l'image ne change pas.
    push: f32,
}

impl Lens {
    fn new(yaw: f32, pitch: f32, eye: [f32; 3], fovy: f32, aspect: f32) -> Lens {
        let (sy, cy) = yaw.sin_cos();
        let (sp, cp) = pitch.sin_cos();
        let forward = [cy * cp, sy * cp, sp];
        let right = [sy, -cy, 0.0];
        let up = [-sp * cy, -sp * sy, cp];
        // La demi-hauteur du champ des bras, à partir de leur demi-largeur et du format.
        let half_height = (FIRST_PERSON_FOV.to_radians() * 0.5).tan() / aspect.max(0.1);
        let widen = (fovy * 0.5).tan() / half_height;
        Lens { eye, forward, right, up, widen: widen.max(1.0), push: 1.0 }
    }

    fn pushed(self, push: f32) -> Lens {
        Lens { push, ..self }
    }

    fn apply(&self, vertex: &mut ModelVertex) {
        let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let d: [f32; 3] = std::array::from_fn(|a| vertex.position[a] - self.eye[a]);
        let (f, r, u) = (dot(d, self.forward), dot(d, self.right), dot(d, self.up));
        let k = self.widen;
        vertex.position =
            std::array::from_fn(|a| self.eye[a] + self.push * (f * self.forward[a] + k * (r * self.right[a] + u * self.up[a])));
        // Une normale se transforme par l'inverse transposée : les écarts y sont rétrécis.
        let n = vertex.normal;
        let (f, r, u) = (dot(n, self.forward), dot(n, self.right), dot(n, self.up));
        let n: [f32; 3] = std::array::from_fn(|a| f * self.forward[a] + (r * self.right[a] + u * self.up[a]) / k);
        let length = dot(n, n).sqrt().max(1e-6);
        vertex.normal = n.map(|v| v / length);
    }
}

/// Cette arme se vise à la lunette. Le drapeau 0x04 ne suffit pas : le 9 mm et le fusil à vermines le
/// portent pour une lunette à acheter, et se visent d'ici là par leur nœud. Les autres sont les armes sans
/// pose de visée, et celles qui n'ont pas de nœud — le fusil Gauss, La Longue Carabine, l'appareil photo.
fn scoped(weapon: &Weapon, offset: Option<[f32; 3]>) -> bool {
    weapon.scope && (weapon.unsighted || offset.is_none())
}

fn read_scope(vfs: &VirtualFileSystem, path: &str) -> Option<Scope> {
    Scope::read(&nif::parse(&vfs.read_mesh(path).ok()?).ok()?)
}

/// Où l'œil passe pour viser avec cette arme, depuis l'os `Camera1st` : de côté et en hauteur seulement,
/// la distance reste celle de la pose. Rien sans nœud `##SightingNode`.
fn sight_offset(vfs: &VirtualFileSystem, contents: &EsmContents, rig: &Rig, weapon: u32, stance: Stance) -> Option<[f32; 3]> {
    let bytes = vfs.read_mesh(&near_model(contents, weapon)?).ok()?;
    let model = nif::parse_skeleton(&bytes).ok()?;
    let node = model.find(SIGHT_NODE)?;
    let rest: Vec<_> = model.bones.iter().map(|bone| bone.rest).collect();
    let node = model.to_world(&rest)[node];
    let clip = rig.moves.action(stance, animator::Action::Sight)?;
    let mut pose: Vec<_> = rig.skeleton.bones.iter().map(|bone| bone.rest).collect();
    crate::game::animation::overlay(&mut pose, &rig.skeleton, &clip.animation, clip.animation.start);
    let world = rig.skeleton.to_world(&pose);
    let eye = world[rig.skeleton.find(EYE_BONE)?].translation;
    let sight = world[rig.skeleton.find(arsenal::WEAPON_BONE)?].apply_point(node.translation);
    Some([sight[0] - eye[0], 0.0, sight[2] - eye[2]])
}

/// La variante vue de près d'une main : `lefthand.nif` devient `lefthand1st.nif` quand le jeu
/// en a une, ce qui est le cas des mains nues et du gant du Pip-Boy.
///
/// La clé peut porter devant le chemin le préfixe du teint (`pnj:…:`), qu'on garde.
fn close_up(vfs: &VirtualFileSystem, key: &str) -> String {
    let path = face::mesh_path(key);
    let lower = path.to_ascii_lowercase();
    if lower.ends_with("hand.nif") || lower.ends_with("glove.nif") {
        let near = format!("{}1st.nif", &path[..path.len() - 4]);
        if vfs.mesh_exists(&near) {
            return format!("{}{near}", &key[..key.len() - path.len()]);
        }
    }
    key.to_string()
}

/// Les pièces de l'arme en vue subjective, accrochées à l'os `Weapon`. Le jeu a souvent un
/// modèle à part pour la vue subjective (`WNAM`), plus détaillé ; à défaut, celui du monde.
fn weapon_parts(renderer: &mut Renderer, vfs: &VirtualFileSystem, contents: &EsmContents, rig: &Rig, weapon: u32) -> Vec<Part> {
    let Some(path) = near_model(contents, weapon) else { return Vec::new() };
    let parts = arsenal::weapon_parts(renderer, vfs, contents, rig, 0, &path);
    println!("[Joueur] Arme en vue subjective : {} pièce(s) de {path}.", parts.len());
    parts
}

/// Le modèle d'une arme vue de près, ou celui de tout le monde.
fn near_model(contents: &EsmContents, weapon: u32) -> Option<String> {
    contents
        .weapons
        .get(&weapon)
        .and_then(|w| contents.base_objects.get(&w.first_person))
        .map(|o| o.model.clone())
        .filter(|m| !m.is_empty())
        .or_else(|| arsenal::weapon_model(contents, weapon))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_person_hands_use_the_same_mesh_root_as_loading() -> std::io::Result<()> {
        use std::fs;
        let temp = std::env::temp_dir().join(format!("fnv-hands-{}-{:?}", std::process::id(), std::thread::current().id()));
        fs::create_dir(&temp)?;
        let folder = temp.join("Pack/Meshes/Héros");
        fs::create_dir_all(&folder)?;
        fs::write(folder.join("LeftHand1st.NIF"), [1])?;
        let vfs = VirtualFileSystem::default();
        vfs.mount_packs(&temp);

        let key = face::model_key(3, false, r"DaTa/Meshes\HÉROS/LeftHand.NIF");
        let expected = face::model_key(3, false, r"DaTa/Meshes\HÉROS/LeftHand1st.nif");
        let near = close_up(&vfs, &key);
        let bytes = vfs.read_mesh(face::mesh_path(&expected));
        let other = close_up(&vfs, "Héros/RightGlove.NIF");
        fs::remove_dir_all(temp)?;
        assert_eq!(bytes.unwrap(), [1]);
        assert_eq!(near, expected);
        assert_eq!(other, "Héros/RightGlove.NIF");
        Ok(())
    }

    #[test]
    fn the_eye_bone_lands_on_the_camera_and_the_skeleton_looks_ahead() {
        let eye = [100.0, 200.0, 300.0];
        let bone = [0.0, -3.741, 118.0];
        // Regard vers +Y du monde (lacet d'un quart de tour), à l'horizontale.
        let view = view_transform(eye, std::f32::consts::FRAC_PI_2, 0.0, bone);
        let at = view.apply_point(bone);
        assert!((0..3).all(|a| (at[a] - eye[a]).abs() < 1e-3), "{at:?}");
        // Un point devant l'œil, dans le squelette, reste devant lui dans le monde.
        let ahead = view.apply_point([0.0, 50.0, 118.0]);
        assert!((ahead[1] - (eye[1] + 53.741)).abs() < 1e-3 && (ahead[0] - eye[0]).abs() < 1e-3, "{ahead:?}");
        // La droite du squelette est la droite de l'écran : regardant vers +Y, c'est +X.
        let right = view.apply_point([10.0, -3.741, 118.0]);
        assert!((right[0] - (eye[0] + 10.0)).abs() < 1e-3, "{right:?}");
    }

    #[test]
    #[ignore = "nécessite les données Steam de Fallout New Vegas"]
    fn installed_sights_meet_the_eye_and_every_scope_has_its_image() {
        let vfs = VirtualFileSystem::mount(crate::vfs::installed_data()).unwrap();
        let contents = crate::formats::esm::load(&crate::vfs::installed_data().join("FalloutNV.esm")).unwrap();
        let rig = Rig::first_person(&vfs).unwrap();
        let (mut aligned, mut scopes) = (0, 0);
        for (&form, weapon) in &contents.weapons {
            let stance = Stance::of_weapon(weapon.anim_type);
            if !stance.shoots() || near_model(&contents, form).is_none() {
                continue;
            }
            let offset = sight_offset(&vfs, &contents, &rig, form, stance);
            if scoped(weapon, offset) && let Some(path) = contents.scopes.get(&form) {
                let scope = read_scope(&vfs, path).unwrap_or_else(|| panic!("{form:08x} : {path}"));
                assert!(scope.images().all(|image| vfs.exists(image)), "{form:08x} : {scope:?}");
                scopes += 1;
            } else if let Some(offset) = offset {
                // La pose aligne déjà de côté ; seule la hauteur reste à combler.
                assert!(offset[0].abs() < 1.0 && offset[2].abs() < 6.0, "{form:08x} : {offset:?}");
                aligned += 1;
            }
        }
        println!("{aligned} armes alignées, {scopes} lunettes");
        assert!(aligned >= 50 && scopes >= 18, "{aligned} alignées, {scopes} lunettes");
    }

    #[test]
    fn the_lens_widens_around_the_gaze_and_keeps_the_depth() {
        let lens = Lens::new(0.0, 0.0, [0.0; 3], 70f32.to_radians(), 16.0 / 9.0);
        let mut vertex = ModelVertex { position: [50.0, -10.0, 4.0], normal: [0.0, 0.0, 1.0], ..bytemuck::Zeroable::zeroed() };
        lens.apply(&mut vertex);
        assert!((vertex.position[0] - 50.0).abs() < 1e-4, "{:?}", vertex.position);
        assert!((vertex.position[1] + 10.0 * lens.widen).abs() < 1e-3 && (vertex.position[2] - 4.0 * lens.widen).abs() < 1e-3);
        assert!((lens.widen - 2.39).abs() < 0.02, "{}", lens.widen);
        assert!((vertex.normal[2] - 1.0).abs() < 1e-5);
    }

    #[test]
    fn weapon_codes_name_their_sequences() {
        assert_eq!(animator::attack_stems(68)[0], "attack8");
        assert_eq!(animator::attack_stems(32)[0], "attackright");
        assert_eq!(animator::attack_stems(26)[0], "attackleft");
        assert_eq!(animator::attack_stems(255)[0], "attack3");
        assert_eq!(arsenal::reload_letter(12), 'm');
        assert_eq!(arsenal::reload_letter(0), 'a');
    }
}
