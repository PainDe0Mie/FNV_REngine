//! Le corps du joueur, vu de l'extérieur.
//!
//! En vue subjective, le jeu ne montre du joueur que ses bras et son arme ; en vue à la troisième
//! personne, il le montre tout entier, habillé de son apparence et animé par ses déplacements.
//! Le corps est assemblé exactement comme celui d'un habitant ([`world::dress_actor`], mêmes
//! visages composés par [`face`]), puis déformé à chaque image comme les habitants en scène
//! ([`world::skin_part`]) — à ceci près que ce n'est pas l'IA qui le mène mais le joueur : le
//! lecteur d'animation reçoit sa vraie vitesse, la direction de son pas par rapport au regard, et
//! sa vitesse de rotation.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::shaders::{self, ModelVertex};
use super::viewmodel::ReloadClips;
use super::world::{self, arsenal, Part, Rig, HEAD_BONE};
use super::{bust, cloth, face, CastPart, Renderer};
use crate::brawl::Lunge;
use crate::formats::esm::{Actor, EsmContents};
use crate::formats::nif;
use crate::game::animator::{self, Animator, Build, Clip, Motion, Stance};
use crate::game::poise::{ARMED, Bearing, GUARDED, Poise, RELAXED};
use crate::game::ragdoll::{Doll, Surroundings};
use crate::vfs::VirtualFileSystem;

/// Au plus autant de pièces : un corps habillé en compte une quinzaine, le Pip-Boy une trentaine
/// de plus sur le bras gauche.
const SLOTS: usize = 64;

/// Rayon de la sphère englobante du corps, en unités, autour du bassin : de quoi contenir un bras
/// tendu et la tête, quelle que soit la pose.
const RADIUS: f32 = 110.0;

/// Le corps du joueur. Voir le module.
pub struct Avatar {
    rig: Option<Rig>,
    /// Les séquences accroupies, lues la première fois qu'il se baisse, et où en est ce mouvement.
    sneaking: Option<animator::Moves>,
    crouch: f32,
    /// Celles de la nage, de même.
    swimming: Option<animator::Moves>,
    afloat: f32,
    pub(super) parts: Vec<Part>,
    skinned: Vec<Vec<ModelVertex>>,
    animator: Option<Animator>,
    build: Build,
    /// Le visage pour lequel le corps a été assemblé : en changer oblige à le refaire.
    owner: Option<u32>,
    /// Premier emplacement réservé, et pour quelle scène.
    slots: Option<(usize, u64)>,
    /// Les emplacements portent une géométrie : il faudra les vider pour cacher le corps.
    shown: bool,
    /// Le cap à l'image précédente, pour mesurer la rotation sur place.
    last_yaw: Option<f32>,
    /// La hauteur de la tête au repos, au-dessus des pieds.
    pub head_height: f32,
    /// Où en est la chute du joueur mort, de 0 (debout) à 1 (au sol). Voir `death`.
    fall: f32,
    /// Sa poupée de chiffon, et le dernier coup reçu : un point et une quantité de mouvement.
    doll: Option<Doll>,
    blow: Option<([f32; 3], [f32; 3], std::time::Instant)>,
    /// Un groupe imposé par la console, gardé d'un assemblage à l'autre.
    forced: Option<crate::game::animator::Group>,
    /// L'arme équipée (`WEAP`) et ses pièces, à la suite de celles du corps dans `parts`.
    weapon: u32,
    weapon_parts: usize,
    /// La tenue de cette arme, qui dit où elle pend une fois rangée.
    weapon_stance: Option<Stance>,
    pub(crate) reload: ReloadClips,
    /// Les gestes d'attaque, et l'arme pour laquelle ils ont été lus.
    attacks: Option<(u32, Vec<Arc<Clip>>)>,
    blows: usize,
    /// Les coups du V.A.T.S. déjà lus, par fichier.
    swings: HashMap<String, Option<Arc<Clip>>>,
    /// La bouche de l'arme dans le monde, à la dernière pose montrée.
    muzzle: Option<[f32; 3]>,
    /// Ce que le corps ajoute de lui-même à ses séquences.
    pub poise: Poise,
    /// Où la caméra regarde, par rapport au corps : à gauche, puis vers le haut. Et le temps écoulé
    /// depuis la dernière pose montrée.
    gaze: [f32; 2],
    elapsed: f32,
    /// Son manteau et ses cheveux.
    drapery: cloth::Drapery,
}

impl Avatar {
    pub fn new() -> Self {
        Self {
            fall: 0.0,
            doll: None,
            blow: None,
            rig: None,
            sneaking: None,
            crouch: 0.0,
            swimming: None,
            afloat: 0.0,
            parts: Vec::new(),
            skinned: Vec::new(),
            animator: None,
            build: Build::Male,
            owner: None,
            slots: None,
            shown: false,
            last_yaw: None,
            head_height: 120.0,
            forced: None,
            weapon: 0,
            weapon_parts: 0,
            weapon_stance: None,
            reload: ReloadClips::default(),
            attacks: None,
            blows: 0,
            swings: HashMap::new(),
            poise: Poise::default(),
            gaze: [0.0; 2],
            elapsed: 0.0,
            drapery: cloth::Drapery::default(),
            muzzle: None,
        }
    }

    /// Le visage pour lequel le corps est assemblé, s'il l'est.
    pub fn owner(&self) -> Option<u32> {
        self.owner
    }

    /// Assemble le corps de `actor`, dont le visage est rangé sous `owner`.
    pub fn rebuild(
        &mut self,
        renderer: &mut Renderer,
        vfs: &VirtualFileSystem,
        contents: &EsmContents,
        actor: &Actor,
        owner: u32,
    ) {
        if self.rig.is_none() {
            self.rig = Rig::load(vfs);
        }
        let Some(rig) = self.rig.as_ref() else {
            eprintln!("[Joueur] Squelette illisible : pas de corps à montrer.");
            return;
        };
        let mut on_head = HashSet::new();
        let dressed = world::dress_actor(contents, actor, owner, &mut on_head);
        let tints = face::SkinTints::new(dressed.models.iter().map(String::as_str));
        let mut parts = Vec::new();
        for key in &dressed.models {
            let mut model = match face::read_model(vfs, contents, key, &tints) {
                Ok(model) => model,
                Err(e) => {
                    eprintln!("[Joueur] Pièce illisible ({e}) : {key}");
                    continue;
                }
            };
            face::flesh_model(vfs, contents, owner, key, &mut model);
            let attached = on_head.contains(key);
            // La posture d'origine d'abord : c'est elle que la peau sait défaire. La pose ne sert
            // qu'à donner aux sommets complets leurs coordonnées de texture et leur couleur.
            let rest = world::rest_shapes(rig, &model, attached, true);
            match attached {
                true => rig.attach(&mut model, HEAD_BONE, rig.idle.start),
                false => rig.pose(&mut model, rig.idle.start, true),
            };
            for shape in rest {
                let sub = &model.submeshes[shape.sub];
                if sub.indices.is_empty() {
                    continue;
                }
                let texture = bust::texture(renderer, vfs, contents, sub.material.diffuse.as_deref());
                parts.push(Part {
                    rig: 0,
                    positions: shape.positions,
                    normals: shape.normals,
                    vertices: world::build_vertices_swaying(sub, world::Sway::None),
                    indices: sub.indices.clone(),
                    hold: shape.hold,
                    texture,
                    two_sided: sub.material.two_sided,
                    // Rien ne trie ces pièces : un seuil découpe mèches et cils.
                    alpha_threshold: super::world::arsenal::threshold(&sub.material),
                    flags: world::material_flags(&sub.material),
                    bare: false,
                    opacity: world::material_opacity(&sub.material),
                    emissive: world::material_emissive(&sub.material),
                    sections: Vec::new(),
                    cap: false,
                });
            }
        }
        let body = parts.len();
        parts.extend(weapon_parts(renderer, vfs, contents, rig, self.weapon));
        self.weapon_parts = parts.len() - body;
        if parts.len() > SLOTS {
            eprintln!("[Joueur] {} pièces, {SLOTS} montrées.", parts.len());
            parts.truncate(SLOTS);
        }
        let world_rest = rig.skeleton.to_world(&crate::game::animation::local_pose(
            &rig.skeleton,
            &rig.idle,
            rig.idle.start,
        ));
        if let Some(head) = rig.skeleton.find(HEAD_BONE).and_then(|bone| world_rest.get(bone)) {
            self.head_height = head.translation[2];
        }
        self.build = match dressed.female {
            true => Build::Female,
            false => Build::Male,
        };
        let mut animator = Animator::new(&rig.moves, self.build, 0.0);
        animator.force(self.forced);
        self.animator = Some(animator);
        println!("[Joueur] Corps assemblé : {} pièce(s) de {} modèle(s).", parts.len(), dressed.models.len());
        self.skinned = vec![Vec::new(); parts.len()];
        self.parts = parts;
        self.drapery.clear();
        self.owner = Some(owner);
        // Les emplacements doivent recevoir les nouvelles pièces.
        self.shown = false;
        self.slots = None;
    }

    /// Impose un groupe d'animation, ou rend le corps aux déplacements du joueur.
    pub fn force(&mut self, group: Option<crate::game::animator::Group>) {
        self.forced = group;
        if let Some(animator) = self.animator.as_mut() {
            animator.force(group);
        }
    }

    /// Change l'arme portée : refait ses pièces si c'en est une autre, et dit au corps comment la
    /// tenir. `out` dit qu'elle est sortie.
    pub fn arm(
        &mut self,
        renderer: &mut Renderer,
        vfs: &VirtualFileSystem,
        contents: &EsmContents,
        weapon: u32,
        out: bool,
    ) {
        let Some(rig) = self.rig.as_ref() else { return };
        if weapon != self.weapon {
            self.parts.truncate(self.parts.len() - self.weapon_parts);
            let mut extra = weapon_parts(renderer, vfs, contents, rig, weapon);
            extra.truncate(SLOTS.saturating_sub(self.parts.len()));
            self.weapon_parts = extra.len();
            self.parts.extend(extra);
            self.skinned = vec![Vec::new(); self.parts.len()];
            self.reload = ReloadClips::read(vfs, rig, contents.weapons.get(&weapon));
            self.weapon = weapon;
            self.shown = false;
        }
        // Mains vides, sortir l'arme, c'est lever les poings.
        let stance = match contents.weapons.get(&weapon) {
            Some(record) => Stance::of_weapon(record.anim_type),
            None => Stance::HandToHand,
        };
        self.weapon_stance = contents.weapons.contains_key(&weapon).then_some(stance);
        if let Some(animator) = self.animator.as_mut() {
            animator.arm(&rig.moves, stance, out);
        }
    }

    /// Joue le geste d'attaque de l'arme en main. Rend l'instant où le coup part et la durée du
    /// geste, ou rien si le jeu n'en a pas.
    pub fn attack(&mut self, vfs: &VirtualFileSystem, contents: &EsmContents) -> Option<(f32, f32)> {
        let (rig, animator) = (self.rig.as_ref()?, self.animator.as_mut()?);
        if self.attacks.as_ref().is_none_or(|(weapon, _)| *weapon != self.weapon) {
            let record = contents.weapons.get(&self.weapon);
            let stance = record.map_or(Stance::HandToHand, |w| Stance::of_weapon(w.anim_type));
            let code = record.map_or(255, |w| w.attack_anim);
            let clips = animator::read_attacks(vfs, &rig.skeleton, &rig.folder, stance, code);
            self.attacks = Some((self.weapon, clips.into_iter().map(Arc::new).collect()));
        }
        let (_, clips) = self.attacks.as_ref()?;
        let clip = clips.get(animator::alternate(self.blows, clips.len()))?.clone();
        self.blows += 1;
        let timing = (clip.hit(), clip.animation.duration());
        animator.perform(clip);
        Some(timing)
    }

    /// Un coup puissant. Accroupi, il n'y en a qu'un, `sneak1hmattackpower`.
    pub fn power(&mut self, vfs: &VirtualFileSystem, contents: &EsmContents, lunge: Lunge) -> Option<(f32, f32)> {
        let (folder, prefix) = (self.rig.as_ref()?.folder.clone(), self.stance_of(contents).prefix());
        let low = (self.crouch > 0.5).then(|| format!(r"{folder}\sneak{prefix}{}.kf", Lunge::Standing.stem()));
        low.and_then(|path| self.swing(vfs, &path)).or_else(|| self.swing(vfs, &format!(r"{folder}\{prefix}{}.kf", lunge.stem())))
    }

    /// Lève la garde, de 0 à 1.
    pub fn guard(&mut self, level: f32) {
        if let Some(animator) = self.animator.as_mut() {
            animator.guard(level);
        }
    }

    /// La secousse d'un coup reçu sur la garde.
    pub fn recoil(&mut self, vfs: &VirtualFileSystem, contents: &EsmContents) {
        if let Some(folder) = self.rig.as_ref().map(|rig| rig.folder.clone()) {
            self.swing(vfs, &animator::parried(&folder, self.stance_of(contents)));
        }
    }

    fn stance_of(&self, contents: &EsmContents) -> Stance {
        contents.weapons.get(&self.weapon).map_or(Stance::HandToHand, |w| Stance::of_weapon(w.anim_type))
    }

    /// Joue un geste nommé par le plugin : un coup du V.A.T.S. Rend les mêmes instants.
    pub fn swing(&mut self, vfs: &VirtualFileSystem, path: &str) -> Option<(f32, f32)> {
        let (rig, animator) = (self.rig.as_ref()?, self.animator.as_mut()?);
        let clip = match self.swings.get(path) {
            Some(clip) => clip.clone(),
            None => {
                let clip = animator::read_clip(vfs, &rig.skeleton, path).map(Arc::new);
                self.swings.insert(path.to_owned(), clip.clone());
                clip
            }
        }?;
        let timing = (clip.hit(), clip.animation.duration());
        animator.perform(clip);
        Some(timing)
    }

    /// La bouche de l'arme, si le corps est montré et qu'il en tient une.
    pub fn muzzle(&self) -> Option<[f32; 3]> {
        self.muzzle.filter(|_| self.shown)
    }

    /// Il regarde où regarde le joueur : `turn` vers la gauche et `pitch` vers le haut, depuis le cap du
    /// corps.
    pub fn look(&mut self, turn: f32, pitch: f32, dt: f32) {
        let turn = (turn + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI;
        // Passé l'épaule, la tête revient devant plutôt que de claquer de l'autre côté.
        let goal = if turn.abs() > 1.9 { [0.0; 2] } else { [turn.clamp(-1.05, 1.05), pitch.clamp(-0.8, 0.8)] };
        let ease = 1.0 - (-12.0 * dt).exp();
        self.gaze = std::array::from_fn(|i| self.gaze[i] + (goal[i] - self.gaze[i]) * ease);
        self.elapsed += dt;
    }

    /// Sonde le sol sous ses pieds.
    pub fn feel(&mut self, feet: [f32; 3], around: Surroundings) {
        self.poise.feel(around, feet);
    }

    /// Le corps vient d'être tourné d'un coup : ne pas le faire pivoter sur place.
    pub fn face_now(&mut self) {
        self.last_yaw = None;
    }

    /// Couche le corps : `progress` va de 0 (debout) à 1 (au sol), comme pour un habitant mort.
    pub fn fall(&mut self, progress: f32) {
        self.fall = progress.clamp(0.0, 1.0);
        if self.fall <= 0.0 {
            (self.doll, self.blow) = (None, None);
        }
    }

    /// Le dernier coup reçu, au cas où ce serait le dernier. Voir `Cast::shove`.
    pub fn shove(&mut self, point: [f32; 3], momentum: [f32; 3]) {
        self.blow = Some((point, momentum, std::time::Instant::now()));
    }

    /// Fait tomber le corps du joueur mort, comme celui d'un habitant : la même poupée, contre le
    /// même décor. `velocity` est celle qu'il avait.
    pub fn tumble(&mut self, feet: [f32; 3], yaw: f32, velocity: [f32; 3], dt: f32, around: Surroundings) {
        const FRAME: f32 = 1.0 / 60.0;
        let (Some(rig), Some(animator)) = (self.rig.as_ref(), self.animator.as_ref()) else { return };
        if self.fall <= 0.0 {
            return;
        }
        if self.doll.is_none() {
            let placed = shaders::create_instance_raw(feet, [0.0, 0.0, std::f32::consts::FRAC_PI_2 - yaw], 1.0, 0.0, 0).model_matrix;
            let placed = world::corpse::frame_of(&placed, 1.0);
            let pose = rig.skeleton.to_world(&self.stance(rig, animator, None));
            let pose: Vec<_> = pose.iter().map(|bone| nif::NifTransform::combine(&placed, bone)).collect();
            let earlier: Vec<_> = pose
                .iter()
                .map(|bone| nif::NifTransform {
                    translation: std::array::from_fn(|a| bone.translation[a] - velocity[a] * FRAME),
                    ..*bone
                })
                .collect();
            let Some(mut doll) = Doll::new(&rig.ragdoll, &rig.skeleton, &pose, Some((&earlier, FRAME))) else { return };
            if animator.holding() {
                let weapon = &self.parts[self.parts.len() - self.weapon_parts..];
                world::corpse::drop_weapon(&mut doll, rig, &pose, weapon.iter().flat_map(|part| &part.positions));
            }
            if let Some((point, momentum, _)) = self.blow.take().filter(|(.., when)| when.elapsed().as_secs_f32() < 0.5) {
                doll.push(point, momentum);
            }
            self.doll = Some(doll);
        }
        if let Some(doll) = &mut self.doll {
            doll.step(dt, around);
        }
    }

    /// Baisse le corps : `level` va de 0 (debout) à 1 (accroupi).
    pub fn crouch(&mut self, vfs: &VirtualFileSystem, level: f32) {
        self.crouch = level.clamp(0.0, 1.0);
        if self.crouch > 0.0 && self.sneaking.is_none() {
            self.sneaking = self.rig.as_ref().map(|rig| animator::Moves::load_sneaking(vfs, &rig.skeleton));
        }
    }

    /// Le corps se couche dans l'eau, ou se redresse.
    pub fn swim(&mut self, vfs: &VirtualFileSystem, afloat: bool, dt: f32) {
        const LAUNCH: f32 = 0.35;
        let step = dt / LAUNCH;
        self.afloat += (f32::from(afloat) - self.afloat).clamp(-step, step);
        if self.afloat > 0.0 && self.swimming.is_none() {
            self.swimming = self.rig.as_ref().map(|rig| animator::Moves::load_swimming(vfs, &rig.skeleton));
        }
    }

    /// Fait avancer l'animation d'après ce que fait le joueur. `velocity` est la vitesse des
    /// pieds dans le monde, `yaw` le cap du regard (radians, depuis +X vers +Y).
    pub fn step(&mut self, velocity: [f32; 3], yaw: f32, dt: f32) {
        let (Some(rig), Some(animator)) = (self.rig.as_ref(), self.animator.as_mut()) else { return };
        if dt <= 0.0 {
            return;
        }
        let (sin, cos) = yaw.sin_cos();
        // Dans le repère du regard : devant, et à gauche.
        let ahead = velocity[0] * cos + velocity[1] * sin;
        let left = -velocity[0] * sin + velocity[1] * cos;
        let turned = match self.last_yaw {
            Some(last) => {
                (yaw - last + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI
            }
            None => 0.0,
        };
        self.last_yaw = Some(yaw);
        let motion = Motion { speed: ahead.hypot(left), heading: left.atan2(ahead), turn: turned / dt };
        let moves = self.sneaking.as_ref().filter(|_| self.crouch > 0.5).unwrap_or(&rig.moves);
        let moves = self.swimming.as_ref().filter(|_| self.afloat > 0.5).unwrap_or(moves);
        animator.step(moves, self.build, motion, dt);
    }

    /// La pose du moment, debout, accroupi ou entre les deux.
    /// Le geste de l'arme se compose ici, avant les corrections du regard,
    /// des appuis et de la main tendue dans `show`.
    fn stance(&self, rig: &Rig, animator: &Animator, loading: Option<(bool, f32)>) -> Vec<nif::NifTransform> {
        let reload = self.reload.at(loading);
        let pose = |moves| animator.pose_with(moves, self.build, &rig.skeleton, reload);
        let swimming = self.swimming.as_ref().filter(|_| self.afloat > 0.0);
        if let Some(stroke) = swimming.filter(|_| self.afloat >= 1.0) {
            return pose(stroke);
        }
        let ashore = match self.sneaking.as_ref().filter(|_| self.crouch > 0.0) {
            Some(low) if self.crouch >= 1.0 => pose(low),
            Some(low) => crate::game::animation::blend(&pose(&rig.moves), &pose(low), self.crouch),
            None => pose(&rig.moves),
        };
        match swimming {
            Some(stroke) => crate::game::animation::blend(&ashore, &pose(stroke), self.afloat),
            None => ashore,
        }
    }

    /// Montre le corps debout en `feet`, face au cap `yaw` (radians, depuis +X vers +Y).
    pub fn show(&mut self, renderer: &mut Renderer, feet: [f32; 3], yaw: f32, loading: Option<(bool, f32)>) {
        let (Some(rig), Some(animator)) = (self.rig.as_ref(), self.animator.as_ref()) else { return };
        if self.parts.is_empty() {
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

        // Les personnages sont rangés face au +Y de leur modèle, et le lacet des références tourne
        // dans le sens des aiguilles d'une montre : pour regarder vers `yaw`, mesuré depuis +X
        // dans l'autre sens, il faut ce quart de tour-là.
        let turn = std::f32::consts::FRAC_PI_2 - yaw;
        let placed = shaders::create_instance_raw(feet, [0.0, 0.0, turn], 1.0, 0.0, 0).model_matrix;
        let mut world = match &self.doll {
            Some(doll) => doll.pose(&rig.skeleton, &world::corpse::frame_of(&placed, 1.0)),
            None => rig.skeleton.to_world(&self.stance(rig, animator, loading)),
        };
        let elapsed = std::mem::take(&mut self.elapsed);
        if renderer.lively
            && self.doll.is_none()
            && self.fall <= 0.0
            && let Some(anatomy) = rig.anatomy.as_ref()
        {
            let armed = animator.holding();
            let shares = match armed {
                true if animator.points() => ARMED,
                true => GUARDED,
                false => RELAXED,
            };
            anatomy.turn_gaze(&mut world, self.gaze, [1.0, 0.0, 0.0], shares);
            self.poise.apply(anatomy, &mut world, &placed, Bearing { afoot: self.afloat <= 0.0, armed, stride: animator.stride(), tuning: renderer.tuning }, elapsed);
        }
        let center = [feet[0], feet[1], feet[2] + self.head_height * 0.5];
        let sphere = self.doll.as_ref().map_or((center, RADIUS), |doll| (doll.heart(), doll.extent()));
        let holding = animator.holding();
        // Rangée, l'arme pend au dos ou à la hanche.
        let sheathed = self.weapon_stance.and_then(|stance| animator.sheathed(&rig.moves, stance));
        if let (Some(sheath), Some(bone)) = (sheathed, rig.skeleton.find(arsenal::WEAPON_BONE)) {
            world[bone] = sheath.on(&world);
        }
        let borne = holding || sheathed.is_some();
        let first_weapon_part = self.parts.len() - self.weapon_parts;
        self.muzzle = arsenal::tip(self.parts[first_weapon_part..].iter().flat_map(|part| &part.positions))
            .filter(|_| holding)
            .and_then(|tip| Some(world.get(rig.skeleton.find(arsenal::WEAPON_BONE)?)?.apply_point(tip)))
            .map(|point| world::transform_point(&placed, point));
        if renderer.lively {
            let alive = self.doll.is_none() && self.fall <= 0.0 && self.afloat <= 0.0;
            let body = cloth::Body {
                frame: world::corpse::frame_of(&placed, 1.0),
                wind: renderer.breeze_at(feet),
                free: if alive { cloth::upright(rig, &world) } else { 0.0 },
            };
            let jobs: Vec<cloth::Job> = self.parts[..first_weapon_part].iter().enumerate()
                .map(|(number, part)| cloth::Job { who: 0, number, part, rig, world: &world, body: &body }).collect();
            self.drapery.step(&jobs, elapsed);
        } else {
            self.drapery.clear();
        }
        for (number, part) in self.parts.iter().enumerate() {
            // Une arme lourde n'a pas de place où pendre : rangée, elle n'est pas montrée.
            if number >= first_weapon_part && !borne {
                self.skinned[number].clear();
                self.skinned[number].extend(part.vertices.iter().map(|v| ModelVertex { position: [0.0; 3], ..*v }));
            } else {
                world::skin_part(part, rig, &world, &mut self.skinned[number]);
                self.drapery.drape(0, number, part, rig, &world, &mut self.skinned[number]);
            }
            let mut instance = shaders::create_instance_raw(feet, [0.0, 0.0, turn], 1.0, part.alpha_threshold, part.flags);
            renderer.player_skin.apply(&mut instance);
            if self.fall > 0.0 && self.doll.is_none() {
                // Relevé d'un sixième de la taille, comme les habitants : le flanc pose sur le sol.
                instance.model_matrix = world::topple(instance.model_matrix, self.fall, self.head_height / 6.0);
            }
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

    /// Cache le corps : en vue subjective, la caméra serait dans la tête.
    pub fn hide(&mut self, renderer: &mut Renderer) {
        if !self.shown {
            return;
        }
        if let Some((base, installed)) = self.slots {
            if installed == renderer.scene_epoch() {
                for number in 0..SLOTS {
                    renderer.fill_cast_slot(base + number, None);
                }
            }
        }
        self.shown = false;
    }
}

/// Les pièces d'une arme, prêtes à suivre l'os de la main. Rien pour les mains nues.
fn weapon_parts(
    renderer: &mut Renderer,
    vfs: &VirtualFileSystem,
    contents: &EsmContents,
    rig: &Rig,
    weapon: u32,
) -> Vec<Part> {
    let Some(path) = arsenal::weapon_model(contents, weapon) else { return Vec::new() };
    let parts = arsenal::weapon_parts(renderer, vfs, contents, rig, 0, &path);
    println!("[Joueur] Arme en main : {} pièce(s) de {path}.", parts.len());
    parts
}

impl Default for Avatar {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_same_outfit_must_be_reassembled_after_loading() {
        let mut app = crate::App::new(crate::Options::default());
        let look: crate::third_person::Look = (Default::default(), vec![42]);
        app.avatar_built = Some(look.clone());
        app.avatar.owner = Some(7);
        app.avatar.shown = true;
        app.avatar.muzzle = Some([3.0, 4.0, 5.0]);
        app.avatar.shove([1.0; 3], [2.0; 3]);
        app.begin_restore();
        assert_ne!(app.avatar_built.as_ref(), Some(&look));
        assert!(app.avatar.owner().is_none() && app.avatar.muzzle().is_none());
        assert!(app.avatar.blow.is_none());
    }
}
