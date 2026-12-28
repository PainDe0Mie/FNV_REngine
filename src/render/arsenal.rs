//! L'arme des habitants : dans leur main, et dans leurs gestes.
//!
//! Au repos, un habitant garde son arme pour lui et n'en montre rien. Quand un combat commence, il
//! la sort : son modèle s'accroche au nœud `Weapon` de sa main droite, comme pour le joueur, et
//! son corps prend la garde de cette arme (`2hraim` pour un fusil, `1hmaim` pour un couteau). Une
//! créature fait de même avec ses crocs (`h2haim`), ou avec l'arme dont elle est faite : le modèle
//! d'un robot sentinelle comprend déjà sa mitrailleuse, il n'y a donc rien à lui ajouter.
//!
//! Tout est lu à la première sortie de l'arme et gardé, par squelette et par arme : une bande de
//! huit Poudriers armés pareil ne lit qu'un fusil et qu'un geste de tir.

use super::*;
use crate::game::animator::{Animator, Clip, Stance};
use crate::brawl::Lunge;
use crate::render::bust;

/// Emplacements de rendu réservés à l'arme de chaque habitant en scène. Un fusil tient en quatre
/// à six pièces.
pub(super) const WEAPON_SLOTS: usize = 8;

/// Le nœud du squelette où se tient l'arme, dans la main droite.
pub(in crate::render) const WEAPON_BONE: &str = "Weapon";

/// L'épaisseur de la tranche de sommets, au bout de l'arme, dont le milieu passe pour sa bouche.
const TIP: f32 = 2.0;

/// Ce qu'il faut pour montrer une arme et s'en servir, sur un squelette donné.
pub(super) struct Kit {
    weapon: u32,
    stance: Stance,
    /// Rangs dans `Cast::parts`. Vide pour des poings, des crocs, ou une arme incorporée.
    pub(super) parts: Vec<usize>,
    /// La main et la bouche du canon dans son repère.
    muzzle: Option<(usize, [f32; 3])>,
    /// Les gestes d'attaque : un seul pour une arme à feu, plusieurs coups de près.
    attacks: Vec<Arc<Clip>>,
    /// Les coups puissants que ce corps sait porter avec elle, et la secousse d'un coup paré.
    powers: Vec<(Lunge, Arc<Clip>)>,
    parried: Option<Arc<Clip>>,
    /// Le geste de rechargement, et celui qui ouvre l'arme quand on la remplit cartouche par cartouche.
    reload: Option<Arc<Clip>>,
    open: Option<Arc<Clip>>,
}

/// L'arme qu'un habitant tient en ce moment.
pub(super) struct Drawn {
    pub(super) kit: Arc<Kit>,
    /// Ses pièces occupent des emplacements de rendu.
    pub(super) shown: bool,
    /// Combien de coups il a portés : les gestes alternent.
    blows: usize,
}

/// Un geste d'attaque qui commence.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Swing {
    /// Dans combien de temps le coup porte.
    pub hit: f32,
    /// Combien de temps dure le geste entier.
    pub duration: f32,
}

impl Cast {
    pub(super) fn resident(&self, reference: u32) -> Option<usize> {
        self.crowd.people().iter().position(|who| who.reference == reference && reference != 0)
    }

    /// Le corps de cet habitant sait-il tenir une arme de cette sorte ? Un super-mutant, oui ; une
    /// brahmine de bât, non, et la batte de son chargement n'est que de la marchandise.
    pub fn can_hold(&self, reference: u32, stance: Stance) -> bool {
        self.resident(reference).is_some_and(|person| self.rig_of(person).moves.can_hold(stance))
    }

    /// Le dossier de ses séquences, et s'il marche.
    pub fn gait(&self, reference: u32) -> Option<(&str, bool)> {
        let person = self.resident(reference)?;
        let (animator, _) = self.animators.get(person)?;
        Some((&self.rig_of(person).folder, animator.group().moves()))
    }

    /// Ce qu'il reste du geste qu'il joue.
    pub fn gesture_left(&self, reference: u32) -> f32 {
        let gesture = self.resident(reference).and_then(|person| self.animators.get(person)?.0.playing());
        gesture.map_or(0.0, |gesture| gesture.remaining())
    }

    /// La référence d'un habitant en scène, chacun son tour ; zéro s'il n'y a personne.
    pub fn stage_member(&self, turn: usize) -> u32 {
        let stage = self.crowd.on_stage();
        stage.get(turn % stage.len().max(1)).map_or(0, |&person| self.crowd.people()[person].reference)
    }

    /// Lui met son arme au dos ou à la hanche, sans la sortir. Rend `false` s'il l'a déjà, ou s'il se bat.
    pub fn sling(&mut self, renderer: &mut Renderer, vfs: &VirtualFileSystem, contents: &esm::EsmContents, reference: u32, weapon: u32) -> bool {
        let Some(person) = self.resident(reference) else { return false };
        let who = &self.crowd.people()[person];
        let outfit = &self.outfits[who.body];
        let busy = in_hand(self.animators.get(person));
        if busy || who.presence != people::Presence::Here || outfit.parts.is_empty() || self.drawn.get(&person).is_some_and(|d| d.kit.weapon == weapon) {
            return false;
        }
        let kit = self.kit(renderer, vfs, contents, outfit.rig, weapon);
        self.drawn.insert(person, Drawn { kit, shown: false, blows: 0 });
        self.dirty = true;
        true
    }

    /// Son arme est à montrer : tenue, ou rangée là où sa sorte se range. Couché, on la pose.
    pub(super) fn bears(&self, person: usize) -> bool {
        let Some(drawn) = self.drawn.get(&person) else { return false };
        in_hand(self.animators.get(person))
            || (self.rig_of(person).moves.sheath(drawn.kit.stance).is_some() && self.crowd.people()[person].sitting.is_none())
    }

    /// Met son arme rangée à sa place, la pose de `person` étant résolue dans `world`.
    pub(super) fn hang(&self, person: usize, world: &mut [nif::NifTransform]) {
        let (Some(drawn), Some((animator, _))) = (self.drawn.get(&person), self.animators.get(person)) else { return };
        let rig = self.rig_of(person);
        if let (Some(sheath), Some(bone)) = (animator.sheathed(&rig.moves, drawn.kit.stance), rig.skeleton.find(WEAPON_BONE)) {
            world[bone] = sheath.on(world);
        }
    }

    fn kit(&mut self, renderer: &mut Renderer, vfs: &VirtualFileSystem, contents: &esm::EsmContents, rank: usize, weapon: u32) -> Arc<Kit> {
        if let Some(kit) = self.arsenal.get(&(rank, weapon)) {
            return kit.clone();
        }
        let kit = Arc::new(self.read_kit(renderer, vfs, contents, rank, weapon));
        self.arsenal.insert((rank, weapon), kit.clone());
        kit
    }

    /// Fait sortir son arme à cet habitant, ou lever les poings si `weapon` vaut 0. Rend le temps
    /// qu'il lui faut, ou `None` s'il la tient déjà ou n'est pas d'ici.
    pub fn draw_weapon(
        &mut self,
        renderer: &mut Renderer,
        vfs: &VirtualFileSystem,
        contents: &esm::EsmContents,
        reference: u32,
        weapon: u32,
    ) -> Option<f32> {
        let person = self.resident(reference)?;
        let who = &self.crowd.people()[person];
        let outfit = &self.outfits[who.body];
        if who.presence != people::Presence::Here || outfit.parts.is_empty() {
            return None;
        }
        let armed = self.animators.get(person).is_some_and(|(animator, _)| animator.out());
        if armed && self.drawn.get(&person).is_some_and(|d| d.kit.weapon == weapon) {
            return None;
        }
        let rank = outfit.rig;
        let kit = self.kit(renderer, vfs, contents, rank, weapon);
        // On ne se bat pas assis.
        self.crowd.rise(person);
        let moves = &self.rigs.list[rank].moves;
        let stance = kit.stance;
        if let Some((animator, _)) = self.animators.get_mut(person) {
            animator.arm(moves, stance, true);
        }
        self.drawn.insert(person, Drawn { kit, shown: false, blows: 0 });
        self.dirty = true;
        Some(moves.equip_time(stance))
    }

    /// Lui fait ranger son arme. Rend `false` s'il n'est pas d'ici.
    pub fn sheathe(&mut self, reference: u32) -> bool {
        let Some(person) = self.resident(reference) else { return false };
        // Un mort garde la pose, et l'arme, qu'il avait en tombant.
        if self.crowd.people()[person].presence != people::Presence::Here {
            return true;
        }
        let moves = &self.rigs.list[self.outfits[self.crowd.people()[person].body].rig].moves;
        if let (Some(drawn), Some((animator, _))) = (self.drawn.get(&person), self.animators.get_mut(person)) {
            animator.arm(moves, drawn.kit.stance, false);
        }
        true
    }

    /// Lui fait porter un coup, ou tirer. `None` si le jeu n'a pas de geste pour cela.
    pub fn attack(&mut self, reference: u32) -> Option<Swing> {
        let person = self.resident(reference)?;
        let drawn = self.drawn.get_mut(&person)?;
        let clip = drawn.kit.attacks.get(drawn.blows % drawn.kit.attacks.len().max(1))?.clone();
        drawn.blows += 1;
        let swing = Swing { hit: clip.hit(), duration: clip.animation.duration() };
        self.animators.get_mut(person)?.0.perform(clip);
        Some(swing)
    }

    /// Le geste d'un coup puissant, tiré selon le poids de chacun. `None` si son corps n'en a pas.
    pub fn power(&mut self, reference: u32, weights: [u8; 5], drawn: f32) -> Option<(Lunge, Swing)> {
        let person = self.resident(reference)?;
        let powers = &self.drawn.get(&person)?.kit.powers;
        let weight = |lunge: Lunge| Lunge::ALL.iter().position(|&l| l == lunge).map_or(0.0, |rank| f32::from(weights[rank]));
        let mut left = drawn * powers.iter().map(|&(lunge, _)| weight(lunge)).sum::<f32>();
        let (lunge, clip) = powers.iter().filter(|&&(lunge, _)| weight(lunge) > 0.0).find(|&&(lunge, _)| {
            left -= weight(lunge);
            left < 0.0
        })?;
        let (lunge, clip) = (*lunge, clip.clone());
        let swing = Swing { hit: clip.hit(), duration: clip.animation.duration() };
        self.animators.get_mut(person)?.0.perform(clip);
        Some((lunge, swing))
    }

    /// Il a de quoi parer : une arme de mêlée ou ses poings, et un corps qui sait lever la garde.
    pub fn can_guard(&self, reference: u32) -> bool {
        self.resident(reference).is_some_and(|person| {
            self.drawn.get(&person).is_some_and(|drawn| {
                let stance = drawn.kit.stance;
                matches!(stance, Stance::HandToHand | Stance::OneHandMelee | Stance::TwoHandMelee)
                    && self.rig_of(person).moves.action(stance, animator::Action::Guard).is_some()
            })
        })
    }

    /// Lève sa garde, de 0 à 1.
    pub fn guard(&mut self, reference: u32, level: f32) {
        if let Some((animator, _)) = self.resident(reference).and_then(|person| self.animators.get_mut(person)) {
            animator.guard(level);
        }
    }

    /// La secousse d'un coup reçu sur la garde.
    pub fn recoil(&mut self, reference: u32) {
        self.handle(reference, |kit| kit.parried.clone(), false);
    }

    /// Lui fait ouvrir son arme pour la remplir. `None` si elle se recharge d'un seul geste.
    pub fn open_breech(&mut self, reference: u32) -> Option<f32> {
        self.handle(reference, |kit| kit.open.clone(), false)
    }

    /// Lui fait recharger son arme, ou y glisser une cartouche.
    pub fn load(&mut self, reference: u32, more: bool) -> Option<f32> {
        self.handle(reference, |kit| kit.reload.clone(), more)
    }

    /// Joue un geste de son arme, et rend sa durée.
    fn handle(&mut self, reference: u32, which: impl Fn(&Kit) -> Option<Arc<Clip>>, more: bool) -> Option<f32> {
        let person = self.resident(reference)?;
        let clip = which(&self.drawn.get(&person)?.kit)?;
        let time = clip.reload_time(more);
        self.animators.get_mut(person)?.0.perform(clip);
        Some(time)
    }

    /// La bouche de son arme dans le monde, s'il en tient une à feu et qu'il est en scène.
    pub fn muzzle(&self, reference: u32) -> Option<[f32; 3]> {
        self.muzzles.iter().find(|(id, _)| *id == reference).map(|(_, point)| *point)
    }

    /// Relève la bouche de l'arme de `person`, sa pose étant résolue dans `world`.
    pub(super) fn note_muzzle(&mut self, person: usize, matrix: &[[f32; 4]; 4], world: &[nif::NifTransform]) {
        let Some(drawn) = self.drawn.get(&person).filter(|_| in_hand(self.animators.get(person))) else { return };
        if let Some((bone, tip)) = drawn.kit.muzzle
            && let Some(hand) = world.get(bone)
        {
            let point = transform_point(matrix, hand.apply_point(tip));
            self.muzzles.push((self.crowd.people()[person].reference, point));
        }
    }

    fn read_kit(
        &mut self,
        renderer: &mut Renderer,
        vfs: &VirtualFileSystem,
        contents: &esm::EsmContents,
        rank: usize,
        weapon: u32,
    ) -> Kit {
        let rig = &self.rigs.list[rank];
        let record = contents.weapons.get(&weapon);
        let stance = record.map_or(Stance::HandToHand, |w| Stance::of_weapon(w.anim_type));
        let code = record.map_or(255, |w| w.attack_anim);
        let attacks: Vec<Arc<Clip>> =
            animator::read_attacks(vfs, &rig.skeleton, &rig.folder, stance, code).into_iter().map(Arc::new).collect();
        let blade = matches!(stance, Stance::HandToHand | Stance::OneHandMelee | Stance::TwoHandMelee);
        let strong = |lunge: Lunge| {
            let path = format!(r"{}\{}{}.kf", rig.folder, stance.prefix(), lunge.stem());
            animator::read_clip(vfs, &rig.skeleton, &path).map(|clip| (lunge, Arc::new(clip)))
        };
        let powers = if blade { Lunge::ALL.into_iter().filter_map(strong).collect() } else { Vec::new() };
        let parried = blade.then(|| animator::read_clip(vfs, &rig.skeleton, &animator::parried(&rig.folder, stance)).map(Arc::new)).flatten();
        let stem = record.filter(|_| stance.shoots()).map(|w| format!(r"{}\{}reload{}", rig.folder, stance.prefix(), reload_letter(w.reload_anim)));
        let gesture = |tail: &str| {
            let path = format!("{}{tail}.kf", stem.as_ref()?);
            animator::read_clip(vfs, &rig.skeleton, &path).map(Arc::new)
        };
        let (reload, open) = (gesture(""), gesture("start"));
        let model = weapon_model(contents, weapon).filter(|_| record.is_some_and(|w| !w.embedded));
        let mut pieces = match &model {
            Some(path) => weapon_parts(renderer, vfs, contents, rig, rank, path),
            None => Vec::new(),
        };
        if pieces.len() > WEAPON_SLOTS {
            eprintln!("[Combat] Arme de {} pièces, {WEAPON_SLOTS} montrées : {model:?}", pieces.len());
            pieces.truncate(WEAPON_SLOTS);
        }
        let muzzle = match stance.shoots() {
            true => rig.skeleton.find(WEAPON_BONE).zip(tip(pieces.iter().flat_map(|part| &part.positions))),
            false => None,
        };
        println!(
            "[Combat] {} : {} pièce(s), {} geste(s) d'attaque, {} coup(s) puissant(s), rechargement {:.2} s ({}).",
            model.as_deref().unwrap_or("sans arme à montrer"),
            pieces.len(),
            attacks.len(),
            powers.len(),
            reload.as_ref().map_or(0.0, |clip| clip.animation.duration()),
            rig.folder,
        );
        let first = self.parts.len();
        // La scène des visages tient un rang par morceau : une arme n'a pas d'expression.
        self.faces.parts.extend(pieces.iter().map(|_| None));
        self.parts.extend(pieces);
        Kit { weapon, stance, parts: (first..self.parts.len()).collect(), muzzle, attacks, powers, parried, reload, open }
    }
}

/// La lettre d'une séquence de rechargement (`DNAM`+15) : de `ReloadA` à `ReloadS`, puis `ReloadW` à
/// `ReloadZ`, comme dans les définitions de xEdit. Les fichiers le confirment : 20, 21 et 22, les seuls
/// codes au-delà de 16, sont le .357, le fusil à pompe et le trail carbine, et seuls `x`, `y` et `z` ont
/// un geste d'ouverture.
pub(in crate::render) fn reload_letter(code: u8) -> char {
    let code = if code > 18 { code.saturating_add(3) } else { code };
    char::from(b'a' + code.min(25))
}

/// Les pièces de l'arme de `animator` sont à montrer : sortie, ou en train de l'être.
pub(super) fn in_hand(animator: Option<&(Animator, f32)>) -> bool {
    animator.is_some_and(|(animator, _)| animator.holding())
}

/// La bouche d'une arme : le milieu de sa tranche la plus avancée le long de +Y, l'axe du canon
/// dans le repère du nœud `Weapon`.
pub(in crate::render) fn tip<'a>(positions: impl Iterator<Item = &'a [f32; 3]> + Clone) -> Option<[f32; 3]> {
    let end = positions.clone().map(|p| p[1]).fold(f32::NEG_INFINITY, f32::max);
    let (mut sum, mut count) = ([0.0f32; 3], 0.0f32);
    for p in positions.filter(|p| p[1] >= end - TIP) {
        for a in 0..3 {
            sum[a] += p[a];
        }
        count += 1.0;
    }
    (count > 0.0).then(|| sum.map(|v| v / count))
}

/// Le modèle d'une arme posée dans le monde, qui est aussi celui qu'on tient. `None` pour les
/// mains nues et pour ce qui n'est pas une arme.
pub(in crate::render) fn weapon_model(contents: &esm::EsmContents, weapon: u32) -> Option<String> {
    contents
        .base_objects
        .get(&weapon)
        .filter(|object| &object.kind == b"WEAP" && !object.model.is_empty())
        .map(|object| object.model.clone())
}

/// Les pièces du modèle `path`, prêtes à suivre le nœud `Weapon` du squelette `rig`, qui a le rang
/// `rank` dans sa scène. Vide si le squelette n'a pas ce nœud ou si le modèle ne se lit pas.
pub(in crate::render) fn weapon_parts(
    renderer: &mut Renderer,
    vfs: &VirtualFileSystem,
    contents: &esm::EsmContents,
    rig: &Rig,
    rank: usize,
    path: &str,
) -> Vec<Part> {
    let Some(bone) = rig.skeleton.find(WEAPON_BONE) else { return Vec::new() };
    let read = vfs.read_mesh(path).map_err(|e| e.to_string());
    let mut model = match read.and_then(|bytes| nif::parse(&bytes).map_err(|e| e.to_string())) {
        Ok(model) => model,
        Err(e) => {
            eprintln!("[Combat] Arme illisible ({e}) : {path}");
            return Vec::new();
        }
    };
    texture::key_materials(&mut model);
    // Comme les yeux : une pièce accrochée à un os garde la transformation de son nœud racine,
    // qui l'oriente dans le repère de l'os.
    if let Some(root) = model.root.take() {
        for sub in model.submeshes.iter_mut() {
            for position in sub.positions.iter_mut() {
                *position = root.apply_point(*position);
            }
            for normal in sub.normals.iter_mut() {
                *normal = root.apply_normal(*normal);
            }
        }
    }
    model
        .submeshes
        .iter()
        .filter(|sub| !sub.indices.is_empty() && !sub.dismember_cap)
        .map(|sub| Part {
            rig: rank,
            positions: sub.positions.clone(),
            normals: normals_or_computed(sub),
            vertices: build_vertices_swaying(sub, Sway::None),
            indices: sub.indices.clone(),
            hold: Hold::Rigid(bone),
            texture: bust::texture(renderer, vfs, contents, sub.material.diffuse.as_deref()),
            two_sided: sub.material.two_sided,
            alpha_threshold: threshold(&sub.material),
            flags: material_flags(&sub.material),
            bare: false,
            opacity: material_opacity(&sub.material),
            emissive: material_emissive(&sub.material),
            sections: Vec::new(),
            cap: false,
        })
        .collect()
}

/// Le seuil de découpe d'un matériau tenu en main : rien ne trie ces pièces, un mélange alpha y
/// devient donc une découpe franche.
pub(in crate::render) fn threshold(material: &nif::NifMaterial) -> f32 {
    cutout(material, 0.5)
}

/// Le seuil de découpe d'une pièce que rien ne trie, `soft` pour un mélange alpha qui n'en a pas.
///
/// Un seuil de zéro **avec** un mélange n'en est pas un : 24 coiffures le déclarent, et comptent sur
/// le mélange pour effacer ce qui dépasse des mèches. Pris au mot, il dessinait ces zones vides en
/// noir plein — un bandeau en travers du front.
pub(in crate::render) fn cutout(material: &nif::NifMaterial, soft: f32) -> f32 {
    match (material.alpha_threshold, material.blend) {
        (Some(threshold), nif::BlendMode::Opaque) => threshold,
        (Some(threshold), _) if threshold > 0.02 => threshold,
        // Ce qui n'ajoute que de la lumière se dessine à part, sans rien découper.
        (None, nif::BlendMode::Opaque) | (_, nif::BlendMode::Additive) => 0.0,
        _ => soft,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_revolver_reloads_with_the_sequence_that_has_an_opening() {
        assert_eq!([0, 12, 18, 19, 20, 22, 255].map(reload_letter), ['a', 'm', 's', 'w', 'x', 'z', 'z']);
    }

    #[test]
    fn the_muzzle_is_the_middle_of_the_far_end() {
        let barrel = [[0.0, -10.0, 0.0], [1.0, 40.0, 3.0], [-1.0, 40.0, 5.0], [9.0, 20.0, 9.0]];
        assert_eq!(tip(barrel.iter()), Some([0.0, 40.0, 4.0]));
        assert_eq!(tip([].iter()), None);
    }
}
