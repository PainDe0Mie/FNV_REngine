//! Les visages : ce qui fait de chaque habitant quelqu'un.
//!
//! Le jeu ne livre **aucune tête toute faite**. Tous les humains partagent le même crâne
//! (`headhuman.nif`, 1 449 sommets), les mêmes yeux et une poignée de coiffures ; ce qui distingue
//! Doc Mitchell de Sunny Smiles tient dans 130 nombres de son record `NPC_` :
//!
//! - **la forme** (`FGGS`, 50 coefficients, et `FGGA`, 30) dose autant de déformations rangées
//!   dans un `.egm` à côté de chaque maillage — le crâne, les yeux, chaque coiffure, chaque
//!   sourcil, pour qu'ils suivent tous le même visage ;
//! - **la teinte** (`FGTS`, 50 coefficients) dose autant de variations de couleur rangées dans
//!   `headhuman.egt`. C'est elle, et non la race, qui donne la couleur de peau : la texture de
//!   race ne dit que l'âge (`male`, `old`, `raider`, `ghoul`) ;
//! - **la couleur des cheveux** (`HCLR`), qui teinte des textures de coiffure en niveaux de gris,
//!   et **les yeux** (`ENAM`), qui choisissent la texture de l'iris.
//!
//! Sans tout cela, les 2 573 personnages du plugin avaient le même visage, la même peau claire,
//! les mêmes cheveux brun-gris et pas d'yeux.
//!
//! # La teinte, mesurée
//!
//! Le jeu range une teinte précalculée par personnage nommé (3 098 fichiers
//! `textures\characters\facemods\falloutnv.esm\<FormID>_0.dds`, 256×256). Recalculée depuis
//! `headhuman.egt` avec les `FGTS` de Doc Mitchell, elle vaut **127,5 + ½ Σ coefficient ×
//! échelle × écart**, image retournée verticalement : corrélation de 0,92 à 0,96 selon le canal,
//! résidu de 1 à 2 niveaux sur 255. Moyenne autour du gris, elle module la peau de race au
//! double : `peau × teinte × 2`. C'est ce qui permet de teinter aussi ceux qui n'ont pas de
//! fichier précalculé — et le corps, dont le jeu ne précalcule rien.
//!
//! # Comment ça s'insère
//!
//! Les maillages d'un personnage reçoivent une **clé à eux** (`pnj:<FormID>:<chapeau>:<chemin>`)
//! au lieu du chemin du fichier : le chargement les lit alors par [`read_model`], qui déforme et
//! teinte la copie, et leur texture de visage par [`read_texture`]. Le reste du moteur — pose,
//! scène animée, instanciation — ne voit qu'un modèle de plus. Deux figurants qui partagent leur
//! visage (même patron) partagent aussi la clé, et donc la géométrie.

use crate::formats::dds::{DdsFormat, DdsImage};
use crate::formats::esm::{Actor, BodyParts, EsmContents, FaceGen};
use crate::formats::nif::{self, NifModel, NifSubMesh};
use crate::render::shaders::{InstanceRaw, MATERIAL_TINTED};
use crate::render::texture::{self, PreparedTexture};
use crate::render::world::{HEAD_BONE, SKELETON_MESH};
use crate::vfs::VirtualFileSystem;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

pub(super) mod fold;
pub(super) mod look;
pub(super) mod motion;

// Chaque lot prend la qualité de sa scène AVANT sa répartition entre les
// tâches Rayon. Un changement en cours de partie relit ce qui est monté : voir `quality`.
thread_local! {
    static DETAIL: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

pub fn set_detail(level: u8) {
    DETAIL.set(level.min(nif::refine::ULTRA));
}

pub fn detail() -> u8 {
    DETAIL.get()
}

const MODEL_PREFIX: &str = "pnj:";
pub const TEXTURE_PREFIX: &str = "visage:";

/// Côté de la peau de visage composée, en texels.
///
/// La teinte précalculée n'en a que 256 ; la peau de race en a 1 024, et c'est elle qui porte les
/// pores et les rides. 512 garde l'essentiel des deux pour 175 Ko par visage une fois compressé,
/// contre 5,6 Mo en RGBA à pleine taille : la Mojave compte quelques centaines de visages
/// chargés à la fois.
const FACE_SIZE: u32 = 512;

/// Ce que désigne une clé de modèle de personnage.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Key<'a> {
    /// Le personnage dont c'est le visage. Pas forcément celui qui est posé : un figurant qui
    /// reprend les traits de son patron porte le visage du patron.
    pub owner: u32,
    /// Un chapeau est porté : la coiffure montre sa forme `Hat`, rabattue, au lieu de `NoHat`.
    pub hat: bool,
    pub path: &'a str,
}

/// La clé sous laquelle le maillage `path` d'un personnage est chargé.
pub fn model_key(owner: u32, hat: bool, path: &str) -> String {
    format!("{MODEL_PREFIX}{owner:08x}:{}:{path}", u8::from(hat))
}

pub fn parse_key(key: &str) -> Option<Key<'_>> {
    let rest = key.strip_prefix(MODEL_PREFIX)?;
    let (owner, rest) = rest.split_once(':')?;
    let (hat, path) = rest.split_once(':')?;
    Some(Key { owner: u32::from_str_radix(owner, 16).ok()?, hat: hat == "1", path })
}

/// La clé de la peau de visage d'un personnage, composée sur la texture de race `base`.
/// Une tenue qui peut montrer de la peau : `tenue:<race>:<sexe>:<chemin>`.
///
/// 97 des 250 tenues portées du jeu laissent voir une poitrine, des bras ou des mains. Leur fichier
/// cite la peau de l'humain ordinaire ; c'est la race qui dit la bonne. La **teinte**, elle, est
/// celle de chaque porteur et voyage avec l'instance ([`Complexion`]) : une copie de la tenue par
/// personne ferait 782 modèles et 3,9 millions de sommets.
const OUTFIT_PREFIX: &str = "tenue:";

pub fn outfit_key(contents: &EsmContents, actor: &Actor, path: &str) -> String {
    let race = contents.skin_race(actor.race, actor.female);
    format!("{OUTFIT_PREFIX}{race:08x}:{}:{path}", u8::from(actor.female))
}

/// La race et le sexe dont une tenue montre la peau, et son maillage.
fn parse_outfit(key: &str) -> Option<(u32, bool, &str)> {
    let mut parts = key.strip_prefix(OUTFIT_PREFIX)?.splitn(3, ':');
    let race = u32::from_str_radix(parts.next()?, 16).ok()?;
    let female = parts.next()? == "1";
    Some((race, female, parts.next()?))
}

/// Le maillage que désigne une clé, quelle qu'en soit la sorte.
pub fn mesh_path(key: &str) -> &str {
    parse_key(key).map(|key| key.path).or_else(|| parse_outfit(key).map(|(_, _, path)| path)).unwrap_or(key)
}

/// La couleur de peau d'une personne, à la moitié de sa valeur : voir `NifMaterial::tint`.
pub type Complexion = [u8; 3];

/// Cette surface est-elle une peau dont la teinte reste à donner par qui la porte ?
pub fn awaits_complexion(key: &str, material: &nif::NifMaterial) -> bool {
    material.skin && material.tint.is_none() && parse_outfit(key).is_some()
}

/// Donne à une peau d'emprunt la teinte de qui la porte.
pub fn flesh(instance: &mut InstanceRaw, complexion: Option<Complexion>) {
    if let Some(color) = complexion {
        instance.tint[..3].copy_from_slice(&color);
        instance.flags |= MATERIAL_TINTED;
    }
}

/// La même chose pour une tenue que personne d'autre ne partage : celle du joueur.
pub fn flesh_model(vfs: &VirtualFileSystem, contents: &EsmContents, owner: u32, key: &str, model: &mut NifModel) {
    let mut color = None;
    for sub in &mut model.submeshes {
        if awaits_complexion(key, &sub.material) {
            sub.material.tint = *color.get_or_insert_with(|| complexion(vfs, contents, owner));
        }
    }
}

fn texture_key(owner: u32, base: &str) -> String {
    format!("{TEXTURE_PREFIX}{owner:08x}:{base}")
}

/// Les visages du joueur au Reflectron, chacun sous un numéro à lui.
///
/// Le joueur n'est pas un record du plugin qu'on relit : son visage change à chaque geste du
/// Reflectron. Chaque version reçoit un numéro dans l'octet `FF`, celui que le jeu réserve aux
/// formulaires créés en cours de partie et qu'aucun plugin n'emploie : les caches de maillages
/// et de textures, qui rangent tout par clé, voient donc un personnage neuf à chaque version et
/// n'ont rien à oublier.
pub const PLAYER_FACES: u32 = 0xFF00_0000;
/// Combien de versions rester capable de relire : celle qu'on montre, et celles dont un
/// chargement en cours pourrait encore demander une pièce.
const PLAYER_VERSIONS: usize = 4;
static PLAYER: Mutex<Vec<(u32, Actor)>> = Mutex::new(Vec::new());

/// Range une version du visage du joueur, et rend le numéro sous lequel la charger.
pub fn register_player(actor: Actor) -> u32 {
    let mut versions = PLAYER.lock().unwrap_or_else(|e| e.into_inner());
    let owner = versions.last().map_or(PLAYER_FACES, |&(owner, _)| PLAYER_FACES | ((owner + 1) & 0x00FF_FFFF));
    versions.push((owner, actor));
    if versions.len() > PLAYER_VERSIONS {
        versions.remove(0);
    }
    owner
}

/// Ce chemin est-il la peau composée du visage `owner` ? Chaque retouche au Reflectron en compose une.
pub fn is_skin_of(owner: u32, path: &str) -> bool {
    let skin = path.strip_prefix(TEXTURE_PREFIX).and_then(|rest| rest.split_once(':'));
    skin.is_some_and(|(of, _)| u32::from_str_radix(of, 16) == Ok(owner))
}

/// Le personnage dont `owner` désigne le visage : une version du joueur, ou un record.
fn actor_of(contents: &EsmContents, owner: u32) -> Option<Actor> {
    if owner & 0xFF00_0000 == PLAYER_FACES {
        let versions = PLAYER.lock().unwrap_or_else(|e| e.into_inner());
        return versions.iter().find(|(o, _)| *o == owner).map(|(_, actor)| actor.clone());
    }
    contents.resolved_actor(owner)
}

/// Le personnage dont un habitant porte le visage : lui-même, ou le patron dont il reprend les
/// traits.
pub fn face_owner(actor: &Actor, base_id: u32) -> u32 {
    match actor.face_owner {
        0 => base_id,
        owner => owner,
    }
}

/// Les mains et le torse portent la même teinte, même si le chargement
/// en parallèle les attribue à des threads différents. Une case par visage,
/// limitée au lot de modèles courant, sans conserver les images ni les EGT.
pub struct SkinTints {
    colors: HashMap<u32, OnceLock<Option<[u8; 3]>>>,
    // Le NIF avant toute retouche et les octets du .egm, seulement
    // pour les chemins demandés plusieurs fois dans ce lot.
    models: HashMap<String, OnceLock<Result<NifModel, String>>>,
    shapes: HashMap<String, OnceLock<Option<Vec<u8>>>>,
    pub(super) motion: motion::Library,
    pub(super) detail: u8,
}

impl SkinTints {
    pub fn new<'a>(keys: impl Iterator<Item = &'a str>) -> Self {
        let mut colors = HashMap::new();
        let mut seen = HashSet::new();
        let mut models = HashMap::new();
        let mut shapes = HashMap::new();
        let mut motion = motion::Library::default();
        for key in keys.filter_map(parse_key) {
            colors.entry(key.owner).or_default();
            if !seen.insert(key.path) {
                models.entry(key.path.to_owned()).or_default();
                shapes.entry(sibling(key.path, "", "egm")).or_default();
            }
            if key.owner & 0xFF00_0000 != PLAYER_FACES {
                motion.reserve(key);
            }
        }
        Self { colors, models, shapes, motion, detail: detail() }
    }

    /// Chaque habitant déforme et teinte sa propre copie du modèle lu en commun.
    fn original(&self, path: &str, parse: impl FnOnce() -> Result<NifModel, String>) -> Result<NifModel, String> {
        match self.models.get(path) {
            Some(slot) => slot.get_or_init(parse).clone(),
            None => parse(),
        }
    }

    /// Ne retenir que les formes communes, le temps de ce lot. Le chemin complet
    /// distingue aussi les variantes d'une coiffure avec et sans chapeau.
    fn shape(&self, path: &str, read: impl FnOnce() -> Option<Vec<u8>>) -> Option<Cow<'_, [u8]>> {
        match self.shapes.get(path) {
            Some(slot) => slot.get_or_init(read).as_deref().map(Cow::Borrowed),
            None => read().map(Cow::Owned),
        }
    }

    fn get(&self, owner: u32, compute: impl FnOnce() -> Option<[u8; 3]>) -> Option<[u8; 3]> {
        match self.colors.get(&owner) {
            Some(slot) => *slot.get_or_init(compute),
            None => compute(),
        }
    }
}

/// La marque d'un écran de Securitron en colère, à la fin de la clé de son modèle.
pub(super) const ALERT: &str = "|alert";

/// Lit un modèle, qu'il soit désigné par son chemin ou par une clé de personnage.
pub fn read_model(
    vfs: &VirtualFileSystem,
    contents: &EsmContents,
    key: &str,
    tints: &SkinTints,
) -> Result<NifModel, String> {
    if let Some(tree) = contents.trees.get(key) {
        return super::trees::read(vfs, key, tree);
    }
    if let Some(calm) = key.strip_suffix(ALERT) {
        let mut model = read_model(vfs, contents, calm, tints)?;
        for picture in model.submeshes.iter_mut().filter_map(|sub| sub.material.diffuse.as_mut()) {
            *picture = picture.to_ascii_lowercase().replace("_neutral.dds", "_alert.dds");
        }
        return Ok(model);
    }
    let parse = |path: &str| {
        vfs.read_mesh(path)
            .map_err(|e| e.to_string())
            .and_then(|bytes| nif::parse(&bytes).map_err(|e| e.to_string()))
    };
    let model = match parse_key(key) {
        Some(key) => {
            let mut model = tints.original(key.path, || parse(key.path))?;
            if let Some(actor) = actor_of(contents, key.owner) {
                wear(vfs, contents, &actor, key, &mut model, tints);
            }
            name_materials(&mut model);
            model
        }
        None => {
            let outfit = parse_outfit(key);
            let path = outfit.map_or(key, |(_, _, path)| path);
            let mut model = parse(path)?;
            if let Some((race, female, _)) = outfit
                && let Some(race) = contents.races.get(&race)
            {
                show_skin(vfs, race.body(female), &mut model);
            }
            // La matière se lit sur les facettes d'origine. Un lissage et
            // ses biseaux ne doivent pas changer la clé de texture.
            name_materials(&mut model);
            super::leaves::part(&mut model, path);
            nif::refine::model(&mut model, path, tints.detail);
            // Le feu d'un baril est un effet partagé, que son modèle ne fait que désigner. Les
            // épaves et les décors qui en appellent aussi attendent d'être regardés un par un :
            // une voiture n'en fume qu'une fois détruite. Un modèle du dossier des effets n'est que
            // cela : 210 feux de camp et 80 fumées restaient éteints.
            let effect = path.get(..8).is_some_and(|start| start.eq_ignore_ascii_case("effects\\"));
            if effect || contents.lamp_models.contains(path) {
                for (index, at) in std::mem::take(&mut model.addons) {
                    let Some(effect) = contents.addons.get(&index).and_then(|path| parse(path).ok()) else { continue };
                    model.particle_systems.extend(effect.particle_systems.iter().map(|system| {
                        // Les petites flammes ont une texture blanche : toute leur teinte est dans
                        // le dégradé, écrit en gamma. Pris pour du linéaire, l'orangé (1 ; 0,74 ;
                        // 0,32) sortait en papier jauni (255, 222, 153).
                        let mut system = system.attached(&at);
                        // Une fumée en volume s'en charge elle-même.
                        if super::puffs::volume(&system).is_none_or(|_| system.additive) {
                            system.color_curve = system.color_curve.map(super::puffs::linear);
                        }
                        system
                    }));
                }
            }
            model
        }
    };
    Ok(model)
}

fn name_materials(model: &mut NifModel) {
    // Une tenue peut comporter un bras découvert. Réciproquement, UpperBody.nif
    // contient le maillot, la peau et les sections de démembrement. Seule la
    // diffuse de la pièce permet de les distinguer.
    for sub in &mut model.submeshes {
        if exposed_body(sub) {
            sub.material.skin = true;
        }
    }
    // La peau et les yeux ont maintenant leur diffuse définitive.
    texture::key_materials(model);
}

/// Ce qu'un maillage est, pour le personnage qui le porte.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Piece {
    Head,
    Eye,
    Mouth,
    /// La chevelure, et tout ce qui en prend la couleur : sourcils, barbe, moustache.
    Hair,
    Beard,
    /// Une main ou le torse nu.
    Skin,
}

/// Donne à la peau d'un modèle celle de la race : sa texture, et le relief qui va avec.
///
/// Le relief se redonne même quand la texture ne change pas : les gants des colons citent leur
/// couleur (`HandFemale.dds`) en guise de carte de normales.
fn show_skin(vfs: &VirtualFileSystem, body: &BodyParts, model: &mut NifModel) {
    for sub in model.submeshes.iter_mut().filter(|sub| exposed_body(sub)) {
        let file = sub.material.diffuse.as_deref().unwrap_or_default();
        let file = file.rsplit(['/', '\\']).next().unwrap_or_default().to_ascii_lowercase();
        // Les mains de la vue subjective ont leur propre texture, que seuls les humains ont.
        if file.contains("_1st") {
            continue;
        }
        let texture = if file.starts_with("hand") { &body.hand_texture } else { &body.body_texture };
        let Some(texture) = texture.as_deref().map(|icon| format!("textures\\{icon}")) else { continue };
        if vfs.exists(&texture) {
            relief(vfs, &texture, sub);
            sub.material.diffuse = Some(texture);
        }
    }
}

/// Le relief rangé à côté d'une texture de peau : même nom, `_n` en plus.
///
/// Le maillage de tête est le même pour tous et cite le relief du visage d'homme. Sans ceci, les
/// femmes, les vieux et les goules portaient les rides et la mâchoire d'un autre.
fn relief(vfs: &VirtualFileSystem, texture: &str, sub: &mut NifSubMesh) {
    let Some((stem, extension)) = texture.rsplit_once('.') else { return };
    let normal = format!("{stem}_n.{extension}");
    if vfs.exists(&normal) {
        sub.material.normal = Some(normal);
    }
}

fn exposed_body(sub: &NifSubMesh) -> bool {
    if sub.dismember_cap || sub.material.hair { return false; }
    let Some(path) = &sub.material.diffuse else { return false };
    let mut parts = path.split(['/', '\\']);
    let file = parts.next_back().unwrap_or_default();
    // Les textures de torse et de mains sont aussi partagées par certaines tenues.
    let prefix = |name: &str| file.get(..name.len()).is_some_and(|s| s.eq_ignore_ascii_case(name));
    (prefix("upperbody") || prefix("hand"))
        && parts.any(|dir| dir.eq_ignore_ascii_case("characters"))
}

fn piece(contents: &EsmContents, actor: &Actor, path: &str) -> Option<Piece> {
    let same = |candidate: &str| candidate.eq_ignore_ascii_case(path);
    let race = contents.races.get(&actor.race)?;
    let body = race.body(actor.female);
    if body.head.as_deref().is_some_and(same) {
        return Some(Piece::Head);
    }
    if body.eyes.iter().flatten().any(|eye| same(eye)) {
        return Some(Piece::Eye);
    }
    if body.mouth.iter().flatten().any(|part| same(part)) {
        return Some(Piece::Mouth);
    }
    let hair = match actor.hair {
        0 => race.hair(actor.female),
        own => own,
    };
    if contents.hairs.get(&hair).is_some_and(|h| same(&h.model)) {
        return Some(Piece::Hair);
    }
    let is_part = |id: &u32| {
        contents.base_objects.get(id).is_some_and(|part| &part.kind == b"HDPT" && same(&part.model))
    };
    if actor.head_parts.iter().any(is_part) {
        return Some(Piece::Beard);
    }
    // En vue subjective, la variante …1st.nif remplace la main de la race
    // dans la clé de personnage. Elle garde sa teinte et son propriétaire.
    let hand = |base: &str| {
        same(base) || base.rsplit_once('.').is_some_and(|(stem, ext)| {
            ext.eq_ignore_ascii_case("nif") && same(&format!("{stem}1st.nif"))
        })
    };
    (body.upper_body.as_deref().is_some_and(same)
        || body.left_hand.as_deref().is_some_and(hand)
        || body.right_hand.as_deref().is_some_and(hand))
        .then_some(Piece::Skin)
}

/// Habille une copie de maillage aux traits du personnage : forme, textures, teintes.
fn wear(
    vfs: &VirtualFileSystem,
    contents: &EsmContents,
    actor: &Actor,
    key: Key,
    model: &mut NifModel,
    tints: &SkinTints,
) {
    let Some(piece) = piece(contents, actor, key.path) else { return };
    if piece == Piece::Skin {
        nif::refine::model(model, key.path, tints.detail);
        if let Some(race) = contents.races.get(&actor.race) {
            show_skin(vfs, race.body(actor.female), model);
        }
        let color = tints.get(key.owner, || complexion_of(vfs, contents, actor, key.owner));
        for sub in &mut model.submeshes {
            if let Some(color) = color {
                sub.material.tint = Some(color);
            }
        }
        return;
    }
    let face = features(contents, actor);
    let face = face.as_ref();

    if piece == Piece::Hair {
        // Une coiffure porte ses deux formes dans le même fichier ; le jeu n'en montre qu'une.
        let shown = if key.hat { "hat" } else { "nohat" };
        let named = model.submeshes.iter().any(|s| matches!(s.name.to_ascii_lowercase().as_str(), "hat" | "nohat"));
        if named {
            model.submeshes.retain(|s| s.name.eq_ignore_ascii_case(shown));
        }
    }

    let frame = match piece {
        Piece::Eye | Piece::Mouth => upright(vfs, model),
        _ => None,
    };
    // 36 coiffures sur 67, dont presque toutes celles des femmes, sont rangées sur le côté, et la
    // racine du NIF les redresse. Le `.egm`, lui, est rangé **droit** : comparé aux déplacements du
    // crâne sous chaque mèche, il en diffère de 14 % tel quel et de 184 % une fois tourné avec elle.
    // Il passe donc après la racine. Dans l'autre ordre, un crâne étroit rétrécissait la coiffure
    // de haut en bas, et le front perçait les cheveux.
    if piece == Piece::Hair
        && let Some(root) = model.root.take().filter(|root| !root.is_identity())
    {
        for sub in &mut model.submeshes {
            sub.positions.iter_mut().for_each(|p| *p = root.apply_point(*p));
            sub.normals.iter_mut().for_each(|n| *n = root.apply_normal(*n));
        }
    }
    let skull = if piece == Piece::Hair { skull(vfs, contents, actor, face, tints) } else { Vec::new() };
    for (index, sub) in model.submeshes.iter_mut().enumerate() {
        // Chaque forme a son `.egm` : celles d'une coiffure sont suffixées de leur nom.
        let egm = face.and_then(|face| {
            let suffix = if piece == Piece::Hair { sub.name.to_ascii_lowercase() } else { String::new() };
            let path = sibling(key.path, &suffix, "egm");
            Some((face, tints.shape(&path, || vfs.read_mesh(&path).ok())?))
        });
        if let Some((face, bytes)) = &egm {
            apply_egm(bytes, face, &mut sub.positions);
        }
        // Le .egm doit voir exactement les sommets du NIF. Le .tri, lui,
        // donnera aussi un déplacement à chaque nouveau milieu.
        let count = sub.positions.len();
        let parents = match piece {
            Piece::Head | Piece::Hair => nif::refine::refine(sub, tints.detail),
            _ => Vec::new(),
        };
        if piece != Piece::Hair {
            let side = match piece {
                Piece::Eye => frame.map_or([0.0; 3], |f| f.apply_point(middle(&sub.positions)))[0],
                _ => 0.0,
            };
            tints.motion.prepare(vfs, key, index, (count, &parents), frame, side, |vertices| {
                if let Some((face, bytes)) = &egm {
                    apply_egm(bytes, face, vertices);
                }
            });
        }
        if let Some(frame) = frame {
            for position in &mut sub.positions {
                *position = frame.apply_point(*position);
            }
            for normal in &mut sub.normals {
                *normal = frame.apply_normal(*normal);
            }
        }
        dye(vfs, contents, actor, key, piece, sub);
        if piece == Piece::Hair && super::materials::is_hair(super::materials::pack(&sub.material)) {
            super::hairline::mark(sub, &skull);
        }
    }
}

/// Les points et les normales du crâne de ce personnage, dans le repère de sa coiffure. Vide si l'on n'en
/// sait rien : la coiffure garde alors son bord d'origine.
fn skull(vfs: &VirtualFileSystem, contents: &EsmContents, actor: &Actor, face: Option<&FaceGen>, tints: &SkinTints) -> Vec<([f32; 3], [f32; 3])> {
    static BONE: OnceLock<Option<[f32; 3]>> = OnceLock::new();
    let bone = BONE.get_or_init(|| {
        let skeleton = nif::parse_skeleton(&vfs.read(SKELETON_MESH).ok()?).ok()?;
        Some(skeleton.rest_pose().get(skeleton.find(HEAD_BONE)?)?.translation)
    });
    let read = || {
        let path = contents.races.get(&actor.race)?.body(actor.female).head.as_deref()?;
        let head = tints.original(path, || {
            vfs.read_mesh(path).map_err(|e| e.to_string()).and_then(|bytes| nif::parse(&bytes).map_err(|e| e.to_string()))
        });
        let sub = head.ok()?.submeshes.into_iter().next().filter(|sub| sub.normals.len() == sub.positions.len())?;
        let mut positions = sub.positions;
        let egm = sibling(path, "", "egm");
        if let Some((face, bytes)) = face.and_then(|face| Some((face, tints.shape(&egm, || vfs.read_mesh(&egm).ok())?))) {
            apply_egm(&bytes, face, &mut positions);
        }
        let bone = (*bone)?;
        Some(positions.into_iter().map(|p| std::array::from_fn(|i| p[i] - bone[i])).zip(sub.normals).collect())
    };
    read().unwrap_or_default()
}

/// Repère qui redresse les yeux et la bouche comme les coiffures.
///
/// Une coiffure est rangée debout, l'axe Z vers le ciel, et le moteur l'accroche en ne lui
/// appliquant que le **déplacement** de l'os de la tête (voir `Rig::attach`). Les yeux, eux, sont
/// rangés dans le repère de l'os même — Biped, l'axe X vers le ciel : mesuré sur
/// `eyelefthuman.nif`, X va de 6,3 à 7,8, Z de 1,1 à 3,3 de côté. Accrochés tels quels, ils
/// finissaient couchés au fond du crâne et l'on voyait des orbites vides. Leur appliquer la
/// rotation de repos de l'os les remet dans le repère des coiffures, où la suite les place.
///
/// Le nœud racine du fichier les oriente d'abord dans le repère de l'os (un quart de tour
/// autour de Y sur `eyelefthuman.nif`) : le parseur ne l'applique plus aux sommets, puisqu'une
/// référence posée la remplace, alors c'est ici qu'on la rend aux yeux, comme le jeu qui la
/// garde à la pièce accrochée. Sans elle, ils flottaient à côté de la tête.
fn upright(vfs: &VirtualFileSystem, model: &mut NifModel) -> Option<nif::NifTransform> {
    static FRAME: OnceLock<Option<nif::NifTransform>> = OnceLock::new();
    let frame = FRAME.get_or_init(|| {
        let skeleton = nif::parse_skeleton(&vfs.read(SKELETON_MESH).ok()?).ok()?;
        let head = skeleton.find(HEAD_BONE)?;
        let rest = *skeleton.rest_pose().get(head)?;
        Some(nif::NifTransform { translation: [0.0; 3], ..rest })
    });
    let frame = frame.as_ref()?;
    Some(match model.root.take() {
        Some(root) => nif::NifTransform::combine(frame, &root),
        None => *frame,
    })
}

/// Le milieu de la boîte d'un maillage.
fn middle(positions: &[[f32; 3]]) -> [f32; 3] {
    std::array::from_fn(|k| {
        let (low, high) = positions.iter().fold((f32::MAX, f32::MIN), |(l, h), p| (l.min(p[k]), h.max(p[k])));
        if low <= high { 0.5 * (low + high) } else { 0.0 }
    })
}

/// Le visage complet d'un personnage : le sien, posé sur celui de sa race.
fn features(contents: &EsmContents, actor: &Actor) -> Option<FaceGen> {
    let own = actor.face.as_ref()?;
    Some(match contents.races.get(&actor.race) {
        Some(race) => own.over(race.face(actor.female)),
        None => own.clone(),
    })
}

/// Le fichier voisin d'un maillage : même nom, suffixe et extension changés.
fn sibling(path: &str, suffix: &str, extension: &str) -> String {
    let stem = path.rsplit_once('.')
        .filter(|(_, ext)| ext.eq_ignore_ascii_case("nif"))
        .map_or(path, |(base, _)| base);
    format!("{stem}{suffix}.{extension}")
}

/// Les textures et teintes d'un morceau.
fn dye(
    vfs: &VirtualFileSystem,
    contents: &EsmContents,
    actor: &Actor,
    key: Key,
    piece: Piece,
    sub: &mut NifSubMesh,
) {
    let in_textures = |icon: &str| format!("textures\\{icon}");
    let race = contents.races.get(&actor.race);
    match piece {
        Piece::Head => {
            sub.material.skin = true;
            // Les zones du shader suivent le dépliage UV des têtes humaines du jeu.
            sub.material.face = key.path.rsplit(['/', '\\']).next()
                .is_some_and(|name| name.eq_ignore_ascii_case("headhuman.nif"));
            let base = race
                .and_then(|r| r.body(actor.female).head_texture.as_deref())
                .map(in_textures)
                .or_else(|| sub.material.diffuse.clone());
            if let Some(base) = base {
                relief(vfs, &base, sub);
                sub.material.diffuse = Some(texture_key(key.owner, &base));
            }
        }
        Piece::Eye => {
            if let Some(iris) = contents.eyes.get(&actor.eyes) {
                sub.material.diffuse = Some(in_textures(iris));
                sub.material.eye = super::eyes::standard_iris(iris);
            }
        }
        Piece::Mouth => {}
        Piece::Hair | Piece::Beard => {
            if piece == Piece::Hair {
                let hair = match actor.hair {
                    0 => race.map_or(0, |r| r.hair(actor.female)),
                    own => own,
                };
                if let Some(texture) = contents.hairs.get(&hair).and_then(|h| h.texture.as_deref()) {
                    sub.material.diffuse = Some(in_textures(texture));
                }
            }
            // Seules les surfaces du shader de cheveux prennent la couleur : une barbe peut
            // porter un morceau de peau, qui reste peau.
            if sub.material.hair
                && let Some(color) = actor.hair_color
            {
                sub.material.tint = Some(color.map(|c| c / 2));
            }
        }
        Piece::Skin => unreachable!("la teinte de peau est commune aux surfaces du modèle"),
    }
}

// --- Forme ------------------------------------------------------------------------------------

/// En-tête commun aux `.egm` et `.egt` : signature, puis tailles, puis réservé jusqu'à 64 octets.
const FACEGEN_HEADER: usize = 64;

/// Déforme `positions` selon un `.egm` et les coefficients d'un visage. Rend `false` sans rien
/// toucher si le fichier ne correspond pas au maillage.
///
/// Un `.egm` peut compter **plus** de sommets que le maillage : ceux des expressions du `.tri`
/// voisin, rangés à la suite. `headhuman.nif` en a 1 211 et son `.tri` en ajoute 238, soit les
/// 1 449 de `headhuman.egm` ; les yeux, 49 plus 196. Les premiers sont ceux du maillage, dans
/// son ordre.
///
/// Chaque déformation est un facteur, puis un écart entier sur 16 bits par sommet et par axe : le
/// déplacement d'un sommet vaut Σ coefficient × facteur × écart. Les 50 symétriques sont dosées
/// par `FGGS`, les 30 asymétriques par `FGGA`.
pub fn apply_egm(bytes: &[u8], face: &FaceGen, positions: &mut [[f32; 3]]) -> bool {
    if bytes.len() < FACEGEN_HEADER || &bytes[..8] != b"FREGM002" {
        return false;
    }
    let word = |at: usize| u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]) as usize;
    let (count, symmetric, asymmetric) = (word(8), word(12), word(16));
    let Some(stride) = count.checked_mul(6).and_then(|n| n.checked_add(4)) else {
        return false;
    };
    let available = (bytes.len() - FACEGEN_HEADER) / stride;
    if count < positions.len() || symmetric > available || asymmetric > available - symmetric {
        return false;
    }
    let coefficients = (0..symmetric)
        .map(|k| face.shape.get(k).copied().unwrap_or(0.0))
        .chain((0..asymmetric).map(|k| face.asymmetry.get(k).copied().unwrap_or(0.0)));
    for (morph, coefficient) in coefficients.enumerate() {
        let at = FACEGEN_HEADER + morph * stride;
        let scale = f32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
        let weight = coefficient * scale;
        if weight == 0.0 {
            continue;
        }
        let deltas = &bytes[at + 4..at + 4 + positions.len() * 6];
        for (position, delta) in positions.iter_mut().zip(deltas.chunks_exact(6)) {
            for axis in 0..3 {
                let d = i16::from_le_bytes([delta[axis * 2], delta[axis * 2 + 1]]);
                position[axis] += weight * f32::from(d);
            }
        }
    }
    true
}

// --- Teinte -----------------------------------------------------------------------------------

/// Une teinte FaceGen : son image (valeurs autour de 127,5), sa largeur et sa hauteur.
struct Detail {
    texels: Vec<[f32; 3]>,
    width: u32,
    height: u32,
}

/// Lit un `.egt` et en dose les variations : 127,5 + ½ Σ coefficient × facteur × écart, image
/// retournée (le fichier range ses lignes de bas en haut).
fn egt_detail(bytes: &[u8], coefficients: &[f32]) -> Option<Detail> {
    if bytes.len() < FACEGEN_HEADER || &bytes[..8] != b"FREGT003" {
        return None;
    }
    let word = |at: usize| u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
    let (rows, cols, morphs) = (word(8), word(12), word(16) as usize);
    // Le filtrage bilinéaire exige au moins un texel dans chaque direction.
    // Vérifier la place disponible avant toute allocation de l'image.
    let plane = rows.checked_mul(cols)? as usize;
    let stride = plane.checked_mul(3)?.checked_add(4)?;
    if plane == 0 || morphs == 0 || morphs > (bytes.len() - FACEGEN_HEADER) / stride {
        return None;
    }
    // Le fichier porte trois plans contigus. Garder leur ordre pendant
    // les additions et ne réunir les canaux qu'une fois, à la sortie.
    let mut sum = vec![0.0f32; plane * 3];
    for (morph, &coefficient) in coefficients.iter().enumerate().take(morphs) {
        let at = FACEGEN_HEADER + morph * stride;
        let weight = coefficient * f32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
        if weight == 0.0 {
            continue;
        }
        for (value, &d) in sum.iter_mut().zip(&bytes[at + 4..at + stride]) {
            *value += weight * f32::from(d as i8);
        }
    }
    let mut texels = Vec::with_capacity(plane);
    for row in (0..rows as usize).rev() {
        for i in row * cols as usize..(row + 1) * cols as usize {
            texels.push(std::array::from_fn(|channel| 127.5 + 0.5 * sum[channel * plane + i]));
        }
    }
    Some(Detail { texels, width: cols, height: rows })
}

/// La couleur de peau d'une personne, partout ailleurs qu'au visage.
pub fn complexion(vfs: &VirtualFileSystem, contents: &EsmContents, owner: u32) -> Option<Complexion> {
    complexion_of(vfs, contents, &actor_of(contents, owner)?, owner)
}

/// Le jeu la précalcule : `bodymods`, à côté de `facemods`, range pour chaque personnage un carré
/// de 8 × 8 d'une seule couleur, qui est exactement celle du bas du cou de son visage. C'est ce qui
/// efface la couture. À défaut — le joueur, 5 % des visages — le calcul en approche à 1 sur 255 en
/// moyenne, 7 au pire.
fn complexion_of(vfs: &VirtualFileSystem, contents: &EsmContents, actor: &Actor, owner: u32) -> Option<Complexion> {
    if owner < PLAYER_FACES {
        let (plugin, form) = contents.filed_under(owner);
        let sex = if actor.female { "female" } else { "male" };
        let path = format!("textures\\characters\\bodymods\\{plugin}\\{form:08x}modbody{sex}.dds");
        if let Some(image) = vfs.read_texture(&path).ok().and_then(|b| image::load_from_memory(&b).ok()) {
            return Some(image.to_rgb8().get_pixel(0, 0).0);
        }
    }
    let egt = contents.races.get(&actor.race)?.body(actor.female).body_tint.as_deref()?;
    let tint = skin_tint(vfs, egt, &features(contents, actor)?.tint)?;
    Some(tint.map(|t| (t * 127.5).round().clamp(0.0, 255.0) as u8))
}

/// La même couleur, calculée : on applique à `upperbodyhumanmale.egt` les coefficients du visage et
/// on n'en garde que la moyenne, en multiplicateur de la texture (1 = inchangée).
fn skin_tint(vfs: &VirtualFileSystem, egt: &str, coefficients: &[f32]) -> Option<[f32; 3]> {
    let bytes = vfs.read_mesh(egt).ok()?;
    let detail = egt_detail(&bytes, coefficients)?;
    let mut mean = [0.0f32; 3];
    for texel in &detail.texels {
        for channel in 0..3 {
            mean[channel] += texel[channel];
        }
    }
    let count = detail.texels.len().max(1) as f32;
    Some(mean.map(|m| m / count / 127.5))
}

/// La teinte de visage d'un personnage : le fichier précalculé du jeu s'il existe, sinon le calcul.
fn face_detail(vfs: &VirtualFileSystem, contents: &EsmContents, owner: u32) -> Option<Detail> {
    // Les visages du joueur, eux, ne sont d'aucun plugin.
    if owner < PLAYER_FACES {
        let (plugin, form) = contents.filed_under(owner);
        let path = format!("textures\\characters\\facemods\\{plugin}\\{form:08x}_0.dds");
        if let Some(image) = vfs.read_texture(&path).ok().and_then(|b| image::load_from_memory(&b).ok()) {
            let image = image.into_rgb8();
            let (width, height) = image.dimensions();
            let texels = image.pixels().map(|p| p.0.map(f32::from)).collect();
            return Some(Detail { texels, width, height });
        }
    }
    let actor = actor_of(contents, owner)?;
    let face = features(contents, &actor)?;
    let head = contents.races.get(&actor.race)?.body(actor.female).head.as_deref()?;
    let bytes = vfs.read_mesh(&sibling(head, "", "egt")).ok()?;
    egt_detail(&bytes, &face.tint)
}

/// Seules les peaux de race se répètent. Garder les plus demandées, déjà ramenées
/// à la taille du visage mais sans teinte ni arrondi, le temps de lire la zone.
#[derive(Default)]
pub(super) struct Skins<'a> {
    bases: HashMap<&'a str, OnceLock<Option<Vec<[f32; 3]>>>>,
}

impl<'a> Skins<'a> {
    pub(super) fn new(keys: impl Iterator<Item = &'a str>) -> Self {
        let mut counts = HashMap::new();
        for key in keys.filter(|key| key.starts_with(TEXTURE_PREFIX)) {
            if let Some((_, base)) = skin_key(key) {
                *counts.entry(base).or_insert(0usize) += 1;
            }
        }
        let mut repeated: Vec<_> = counts.into_iter().filter(|&(_, n)| n > 1).collect();
        repeated.sort_unstable_by_key(|&(path, n)| (std::cmp::Reverse(n), path));
        // Quatre peaux de 512² à trois flottants par pixel, soit 12 Mio au plus.
        let bases = repeated.into_iter().take(4).map(|(path, _)| (path, OnceLock::new())).collect();
        Self { bases }
    }

    pub(super) fn read(
        &self,
        vfs: &VirtualFileSystem,
        contents: &EsmContents,
        key: &str,
        supports_bc: bool,
    ) -> Option<PreparedTexture> {
        let (owner, base) = skin_key(key)?;
        if let Some(slot) = self.bases.get(base) {
            let pixels = slot.get_or_init(|| {
                let skin = image::load_from_memory(&vfs.read_texture(base).ok()?).ok()?.into_rgb8();
                Some(samples(&skin, FACE_SIZE).collect())
            });
            if let Some(pixels) = pixels {
                let Some(detail) = face_detail(vfs, contents, owner) else {
                    return texture::prepare(vfs.read_texture(base).ok()?, supports_bc);
                };
                let level = compose(pixels.iter().copied(), &detail, FACE_SIZE);
                return Some(pack(level, FACE_SIZE, supports_bc));
            }
        }
        // Une peau isolée ou un format que le décodeur ne comprend pas.
        read_texture(vfs, contents, key, supports_bc)
    }
}

fn skin_key(key: &str) -> Option<(u32, &str)> {
    let (owner, base) = texture::material_paths(key).0.strip_prefix(TEXTURE_PREFIX)?.split_once(':')?;
    Some((u32::from_str_radix(owner, 16).ok()?, base))
}

/// Lit une texture, qu'elle soit un fichier ou une peau de visage à composer.
pub fn read_texture(
    vfs: &VirtualFileSystem,
    contents: &EsmContents,
    key: &str,
    supports_bc: bool,
) -> Option<PreparedTexture> {
    let (key, _) = texture::material_paths(key);
    if !key.starts_with(TEXTURE_PREFIX) {
        return texture::prepare(vfs.read_texture(key).ok()?, supports_bc);
    }
    let (owner, base) = skin_key(key)?;
    let bytes = vfs.read_texture(base).ok()?;
    // Faute de teinte, ou de pouvoir décoder la peau de race, le visage garde la peau de race
    // telle quelle : la scène animée écarte toute pièce sans texture, et c'est la tête entière
    // qui disparaîtrait.
    let Some(detail) = face_detail(vfs, contents, owner) else {
        return texture::prepare(bytes, supports_bc);
    };
    let skin = match image::load_from_memory(&bytes) {
        Ok(skin) => skin.into_rgb8(),
        Err(e) => {
            eprintln!("[Visage] Peau de race illisible ({e}) : {base}, laissée sans teinte.");
            return texture::prepare(bytes, supports_bc);
        }
    };
    let level = compose(samples(&skin, FACE_SIZE), &detail, FACE_SIZE);
    Some(pack(level, FACE_SIZE, supports_bc))
}

fn samples(skin: &image::RgbImage, size: u32) -> impl Iterator<Item = [f32; 3]> {
    let (w, h) = skin.dimensions();
    let xs: Vec<_> = (0..size).map(|i| span(i, size, w)).collect();
    let ys: Vec<_> = (0..size).map(|i| span(i, size, h)).collect();
    (0..size * size).map(move |i| {
        bilinear(xs[(i % size) as usize], ys[(i / size) as usize], |x, y| skin.get_pixel(x, y).0.map(f32::from))
    })
}

/// Peau et teinte se lisent sur deux grilles distinctes. Un seul arrondi après multiplication.
fn compose(mut skin: impl Iterator<Item = [f32; 3]>, detail: &Detail, size: u32) -> Vec<u8> {
    let columns: Vec<_> = (0..size).map(|x| span(x, size, detail.width)).collect();
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        let row = span(y, size, detail.height);
        for (&column, base) in columns.iter().zip(skin.by_ref()) {
            let tint = bilinear(column, row, |x, y| detail.texels[(y * detail.width + x) as usize]);
            for channel in 0..3 {
                out.push((base[channel] * tint[channel] * 2.0 / 255.0).round().clamp(0.0, 255.0) as u8);
            }
            out.push(255);
        }
    }
    out
}

/// Les deux voisins du centre d'un texel et la part du second, bords répliqués.
fn span(i: u32, size: u32, extent: u32) -> (u32, u32, f32) {
    let uv = (i as f32 + 0.5) / size as f32;
    let f = (uv * extent as f32 - 0.5).clamp(0.0, (extent - 1) as f32);
    let start = f.floor() as u32;
    (start, (start + 1).min(extent - 1), f - start as f32)
}

fn bilinear<const N: usize>(
    (x0, x1, tx): (u32, u32, f32),
    (y0, y1, ty): (u32, u32, f32),
    at: impl Fn(u32, u32) -> [f32; N],
) -> [f32; N] {
    let (a, b, c, d) = (at(x0, y0), at(x1, y0), at(x0, y1), at(x1, y1));
    std::array::from_fn(|i| {
        let top = a[i] + (b[i] - a[i]) * tx;
        let bottom = c[i] + (d[i] - c[i]) * tx;
        top + (bottom - top) * ty
    })
}

// --- Mise en texture --------------------------------------------------------------------------

/// Monte la chaîne de mips d'une image RGBA carrée et la compresse en BC1 si le GPU le permet.
fn pack(level0: Vec<u8>, size: u32, supports_bc: bool) -> PreparedTexture {
    let format = if supports_bc { DdsFormat::Bc1 } else { DdsFormat::Rgba8 };
    let mut levels = Vec::new();
    let (mut pixels, mut side) = (level0, size);
    loop {
        let next = (side > 4).then(|| halve(&pixels, side));
        let bytes = if supports_bc { encode_bc1(&pixels, side) } else { pixels };
        levels.push((side, side, bytes));
        let Some(smaller) = next else { break };
        pixels = smaller;
        side /= 2;
    }
    PreparedTexture::Dds(DdsImage::from_levels(format, levels, false))
}

/// Moyenne chaque carré de quatre texels.
fn halve(pixels: &[u8], side: u32) -> Vec<u8> {
    let half = side / 2;
    let mut out = Vec::with_capacity((half * half * 4) as usize);
    for y in 0..half {
        for x in 0..half {
            for channel in 0..4 {
                let at = |dx: u32, dy: u32| pixels[(((y * 2 + dy) * side + x * 2 + dx) * 4 + channel) as usize] as u32;
                out.push(((at(0, 0) + at(1, 0) + at(0, 1) + at(1, 1) + 2) / 4) as u8);
            }
        }
    }
    out
}

/// Compresse une image RGBA en BC1 (DXT1) opaque.
///
/// Par bloc de 4×4 : l'axe principal des couleurs, estimé par quelques itérations de la
/// puissance sur leur covariance, donne les deux extrêmes ; les quatre teintes de la palette
/// s'interpolent entre eux et chaque texel prend la plus proche. Sur une peau, faite de dégradés
/// d'une même couleur, l'écart à l'original reste de l'ordre de deux ou trois niveaux.
pub fn encode_bc1(pixels: &[u8], side: u32) -> Vec<u8> {
    let blocks = side.div_ceil(4);
    let mut out = Vec::with_capacity((blocks * blocks * 8) as usize);
    for by in 0..blocks {
        for bx in 0..blocks {
            let mut block = [[0.0f32; 3]; 16];
            for (i, texel) in block.iter_mut().enumerate() {
                let x = (bx * 4 + i as u32 % 4).min(side - 1);
                let y = (by * 4 + i as u32 / 4).min(side - 1);
                let at = ((y * side + x) * 4) as usize;
                *texel = [pixels[at] as f32, pixels[at + 1] as f32, pixels[at + 2] as f32];
            }
            out.extend_from_slice(&encode_block(&block));
        }
    }
    out
}

pub(super) fn encode_block(block: &[[f32; 3]; 16]) -> [u8; 8] {
    let mean = block.iter().fold([0.0f32; 3], |acc, t| std::array::from_fn(|i| acc[i] + t[i] / 16.0));
    let mut cov = [[0.0f32; 3]; 3];
    for texel in block {
        let d: [f32; 3] = std::array::from_fn(|i| texel[i] - mean[i]);
        for i in 0..3 {
            for j in 0..3 {
                cov[i][j] += d[i] * d[j];
            }
        }
    }
    let mut axis = [0.577f32, 0.577, 0.577];
    for _ in 0..4 {
        let next: [f32; 3] = std::array::from_fn(|i| (0..3).map(|j| cov[i][j] * axis[j]).sum());
        let norm = next.iter().map(|v| v * v).sum::<f32>().sqrt();
        if norm < 1e-6 {
            // La différence entre deux couleurs de même somme R+V+B est
            // orthogonale à l'axe gris. Repartir du canal qui varie le plus.
            let best = (0..3).max_by(|&i, &j| cov[i][i].total_cmp(&cov[j][j])).unwrap();
            // Garder la moyenne sous le bruit de quantification du RGB565.
            // Pour un canal à 5 bits, la variance de l'arrondi vaut pas² / 12.
            let noise = (255.0f32 / 31.0).powi(2) / 12.0;
            if cov[best][best] <= block.len() as f32 * noise {
                break;
            }
            axis = [0.0; 3];
            axis[best] = 1.0;
            continue;
        }
        axis = next.map(|v| v / norm);
    }
    let project = |t: &[f32; 3]| (0..3).map(|i| (t[i] - mean[i]) * axis[i]).sum::<f32>();
    let (low, high) = block.iter().map(project).fold((f32::MAX, f32::MIN), |(lo, hi), p| (lo.min(p), hi.max(p)));
    let end = |p: f32| -> [f32; 3] { std::array::from_fn(|i| mean[i] + axis[i] * p) };
    let (mut c0, mut c1) = (to_565(end(high)), to_565(end(low)));
    // Le mode quatre couleurs exige c0 > c1 ; à égalité, le bloc est uni.
    if c0 < c1 {
        std::mem::swap(&mut c0, &mut c1);
    }
    let mut bytes = [0u8; 8];
    bytes[..2].copy_from_slice(&c0.to_le_bytes());
    bytes[2..4].copy_from_slice(&c1.to_le_bytes());
    if c0 == c1 {
        return bytes;
    }
    let (p0, p1) = (from_565(c0), from_565(c1));
    let palette: [[f32; 3]; 4] = [
        p0,
        p1,
        std::array::from_fn(|i| (2.0 * p0[i] + p1[i]) / 3.0),
        std::array::from_fn(|i| (p0[i] + 2.0 * p1[i]) / 3.0),
    ];
    let mut indices = 0u32;
    for (n, texel) in block.iter().enumerate() {
        // Mesurer chaque couleur une seule fois. À égalité, garder
        // le premier indice de la palette, comme le faisait min_by.
        let d = palette.map(|p| (0..3).map(|i| (p[i] - texel[i]).powi(2)).sum::<f32>());
        let nearer = |a: usize, b: usize| if d[a].total_cmp(&d[b]).is_le() { a } else { b };
        let best = nearer(nearer(0, 1), nearer(2, 3));
        indices |= (best as u32) << (n * 2);
    }
    bytes[4..].copy_from_slice(&indices.to_le_bytes());
    bytes
}

fn to_565(c: [f32; 3]) -> u16 {
    let q = |v: f32, max: f32| ((v.clamp(0.0, 255.0) / 255.0) * max).round() as u16;
    (q(c[0], 31.0) << 11) | (q(c[1], 63.0) << 5) | q(c[2], 31.0)
}

pub(super) fn from_565(c: u16) -> [f32; 3] {
    let r = ((c >> 11) & 31) as f32 * 255.0 / 31.0;
    let g = ((c >> 5) & 63) as f32 * 255.0 / 63.0;
    let b = (c & 31) as f32 * 255.0 / 31.0;
    [r, g, b]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_face_samples_the_skin_and_tint_on_their_own_grids() {
        let skin = image::RgbaImage::from_raw(2, 1, vec![32, 96, 160, 0, 96, 160, 224, 255]).unwrap();
        let tint = Detail { width: 1, height: 2, texels: vec![[127.5; 3], [63.75; 3]] };
        let rgb = image::DynamicImage::ImageRgba8(skin).into_rgb8();
        let face = compose(samples(&rgb, 4), &tint, 4);
        let pixel = |x: usize, y: usize| &face[(y * 4 + x) * 4..][..4];
        assert_eq!(pixel(0, 0), [32, 96, 160, 255]);
        assert_eq!(pixel(3, 0), [96, 160, 224, 255]);
        assert_eq!(pixel(1, 1), [42, 98, 154, 255]);
        assert_eq!(pixel(2, 2), [50, 90, 130, 255]);
        assert_eq!(pixel(3, 3), [48, 80, 112, 255]);
    }

    #[test]
    fn only_the_most_used_skins_are_prepared_together() {
        let keys = [
            "visage:01:a", "visage:02:a|normal", "visage:03:b", "visage:04:b",
            "visage:05:c", "visage:06:c", "visage:07:d", "visage:08:d",
            "visage:09:e", "visage:0a:e", "visage:0b:e", "visage:0c:f",
            "visage:invalide:f", "a", "f",
        ];
        for list in [keys, std::array::from_fn(|i| keys[keys.len() - 1 - i])] {
            let skins = Skins::new(list.into_iter());
            let mut selected: Vec<_> = skins.bases.keys().copied().collect();
            selected.sort_unstable();
            assert_eq!(selected, ["a", "b", "c", "e"]);
            assert!(skins.bases.values().all(|slot| slot.get().is_none()));
        }
    }

    #[test]
    fn sampled_skins_keep_fractions_and_never_share_the_tint() {
        let skin = image::RgbImage::from_raw(2, 1, vec![1, 5, 9, 2, 6, 10]).unwrap();
        let base: Vec<_> = samples(&skin, 4).collect();
        assert_eq!(base[1], [1.25, 5.25, 9.25]);
        for level in [255., 0., 127.5] {
            let detail = Detail { width: 1, height: 1, texels: vec![[level; 3]] };
            let face = compose(base.iter().copied(), &detail, 4);
            assert_eq!(face, compose(samples(&skin, 4), &detail, 4));
            if level == 255. {
                assert_eq!(&face[4..8], [3, 11, 19, 255]);
            }
        }
    }

    #[test]
    fn a_key_says_whose_piece_it_is() {
        let key = model_key(0x104c0c, true, "Characters\\Hair\\HairBase.NIF");
        assert_eq!(
            parse_key(&key),
            Some(Key { owner: 0x104c0c, hat: true, path: "Characters\\Hair\\HairBase.NIF" })
        );
        assert_eq!(parse_key("characters\\head\\headhuman.nif"), None);
        assert_eq!(sibling("Characters\\Hair\\HairBase.NIF", "nohat", "egm"), "Characters\\Hair\\HairBasenohat.egm");
        assert_eq!(sibling("Épée", "", "egm"), "Épée.egm");
    }

    #[test]
    fn a_morph_moves_vertices_by_its_dose() {
        // Deux sommets, une déformation symétrique et une asymétrique.
        let mut egm = b"FREGM002".to_vec();
        for word in [2u32, 1, 1, 0] {
            egm.extend_from_slice(&word.to_le_bytes());
        }
        egm.resize(FACEGEN_HEADER, 0);
        for (scale, deltas) in [(0.5f32, [2i16, 0, 0, 0, 0, 4]), (1.0, [0, 1, 0, 0, 0, 0])] {
            egm.extend_from_slice(&scale.to_le_bytes());
            for d in deltas {
                egm.extend_from_slice(&d.to_le_bytes());
            }
        }
        let face = FaceGen { shape: vec![2.0], asymmetry: vec![-1.0], tint: vec![] };
        let mut positions = [[0.0f32; 3]; 2];
        assert!(apply_egm(&egm, &face, &mut positions));
        assert_eq!(positions, [[2.0, -1.0, 0.0], [0.0, 0.0, 4.0]]);
        // Un maillage plus court n'en prend que le début ; plus long, il n'est pas touché.
        let mut first = [[0.0f32; 3]; 1];
        assert!(apply_egm(&egm, &face, &mut first));
        assert_eq!(first, [[2.0, -1.0, 0.0]]);
        let mut other = [[0.0f32; 3]; 3];
        assert!(!apply_egm(&egm, &face, &mut other));
        let old = positions;
        assert!(!apply_egm(&egm[..egm.len() - 1], &face, &mut positions));
        assert_eq!(positions, old);
    }

    #[test]
    fn shared_models_keep_each_face_and_load_independent() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let keys = [model_key(3, false, "tete.nif"), model_key(4, true, "tete.nif"), model_key(3, false, "oeil.nif")];
        let batch = || SkinTints::new(keys.iter().map(String::as_str));
        let tints = batch();
        let calls = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    let mut model = tints.original("tete.nif", || {
                        calls.fetch_add(1, Ordering::Relaxed);
                        Ok(NifModel { submeshes: vec![NifSubMesh::default()], ..Default::default() })
                    }).unwrap();
                    let sub = &mut model.submeshes[0];
                    assert!(sub.positions.is_empty() && sub.material.tint.is_none());
                    sub.positions.push([1., 2., 3.]);
                    sub.material.tint = Some([4, 5, 6]);
                });
            }
        });
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(!tints.models.contains_key("oeil.nif"));
        let next = batch();
        assert_eq!(next.original("tete.nif", || Err("illisible".into())).unwrap_err(), "illisible");
        assert_eq!(next.original("tete.nif", || panic!("déjà lu")).unwrap_err(), "illisible");
    }

    #[test]
    fn only_repeated_shapes_are_shared_across_faces_in_a_batch() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let keys = [model_key(3, false, "tete.NIF"), model_key(4, true, "tete.NIF"), model_key(3, false, "oeil.nif")];
        let batch = || SkinTints::new(keys.iter().map(String::as_str));
        let tints = batch();
        let calls = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    let bytes = tints.shape("tete.egm", || {
                        calls.fetch_add(1, Ordering::Relaxed);
                        Some(vec![1, 2])
                    });
                    assert_eq!(bytes.as_deref(), Some(&[1, 2][..]));
                });
            }
        });
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        for path in ["oeil.egm", "tetehat.egm", "tetenohat.egm"] {
            assert!(matches!(tints.shape(path, || Some(vec![3])), Some(Cow::Owned(_))));
        }
        let next = batch();
        assert!(next.shape("tete.egm", || None).is_none());
        assert!(next.shape("tete.egm", || panic!("forme absente déjà cherchée")).is_none());
    }

    #[test]
    fn body_tint_is_shared_by_owner_only_within_one_load() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let keys = [
            model_key(7, false, "main.nif"),
            model_key(7, true, "torse.nif"),
            model_key(9, false, "main.nif"),
            "autre.nif".to_owned(),
        ];
        let start = || SkinTints::new(keys.iter().map(String::as_str));
        let tints = start();
        assert_eq!(tints.colors.len(), 2);
        let calls = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..12 {
                scope.spawn(|| {
                    let tint = tints.get(7, || {
                        calls.fetch_add(1, Ordering::Relaxed);
                        Some([1, 2, 3])
                    });
                    assert_eq!(tint, Some([1, 2, 3]));
                });
            }
        });
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(tints.get(9, || None), None);
        assert_eq!(tints.get(9, || panic!("teinte absente déjà cherchée")), None);
        assert_eq!(start().get(7, || Some([4, 5, 6])), Some([4, 5, 6]));
    }

    #[test]
    fn hands_and_torso_keep_the_combined_actor_and_race_tint() {
        use crate::formats::esm::Race;
        use std::fs;
        let dir = std::env::temp_dir().join(format!("fnv-tint-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        // BSA vide pour le montage et une teinte libre à un seul texel.
        let mut bsa = b"BSA\0".to_vec();
        for word in [104u32, 36, 3, 0, 0, 0, 0, 0] {
            bsa.extend(word.to_le_bytes());
        }
        fs::write(dir.join("Vide.bsa"), bsa).unwrap();
        let mut data = b"FREGT003".to_vec();
        for word in [1u32, 1, 1] {
            data.extend(word.to_le_bytes());
        }
        data.resize(FACEGEN_HEADER, 0);
        data.extend(2.0f32.to_le_bytes());
        data.extend([8, 0, 248]);
        fs::write(dir.join("test.egt"), data).unwrap();
        let vfs = VirtualFileSystem::mount(&dir).unwrap();
        let mut race = Race::default();
        race.face[0].tint = vec![0.25];
        race.male.body_tint = Some("test.egt".into());
        race.male.upper_body = Some("torse.nif".into());
        race.male.left_hand = Some("bras/LeftHand.nif".into());
        race.male.right_hand = Some("bras/RightHand.NIF".into());
        let mut contents = EsmContents::default();
        contents.races.insert(1, race);
        let actor = Actor {
            race: 1,
            face: Some(FaceGen { tint: vec![0.75], ..Default::default() }),
            ..Default::default()
        };
        for foreign in ["torse1st.nif", "gant/LeftHand1st.nif", "bras/RightHand1st.dds"] {
            assert_eq!(piece(&contents, &actor, foreign), None);
        }
        let keys = [
            "torse.nif", "bras/LeftHand.nif", "bras/RightHand.nif",
            "bras/lefthand1st.nif", "bras/RIGHTHAND1ST.NIF",
        ].map(|path| model_key(7, false, path));
        let tints = SkinTints::new(keys.iter().map(String::as_str));
        for path in &keys {
            let mut model = NifModel {
                submeshes: vec![NifSubMesh::default(); 3],
                ..Default::default()
            };
            wear(&vfs, &contents, &actor, parse_key(path).unwrap(), &mut model, &tints);
            for sub in model.submeshes {
                assert_eq!(sub.material.tint, Some([136, 128, 120]));
            }
        }
        drop(vfs);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[ignore = "nécessite les données Steam de Fallout New Vegas"]
    fn installed_skin_surfaces_are_separate_from_eyes_and_teeth() {
        let data = std::env::var_os("FNV_DATA")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(crate::vfs::default_data_path);
        let vfs = VirtualFileSystem::mount(&data).unwrap();
        let esm = crate::formats::esm::load(&data.join(crate::DEFAULT_ESM)).unwrap();
        let id = esm.forms_by_name["docmitchell"];
        let actor = esm.resolved_actor(id).unwrap();
        let body = esm.races[&actor.race].body(actor.female);
        let tints = SkinTints::new(std::iter::empty());
        let load = |path: &str| {
            let key = model_key(id, false, path);
            read_model(&vfs, &esm, &key, &tints).unwrap()
        };
        let face = load(body.head.as_deref().unwrap());
        assert!(face.submeshes.iter().any(|s| s.material.skin && s.material.face));
        for path in [&body.upper_body, &body.left_hand, &body.right_hand].into_iter().flatten() {
            let model = load(path);
            for sub in &model.submeshes {
                let key = sub.material.diffuse.as_deref().unwrap_or_default().to_ascii_lowercase();
                if sub.dismember_cap || key.contains("underwear") {
                    assert!(!sub.material.skin);
                }
            }
            assert!(model.submeshes.iter().any(|s| s.material.skin && !s.material.face));
        }
        for path in body.eyes.iter().flatten() {
            let model = load(path);
            assert!(model.submeshes.iter().all(|s| !s.material.skin));
            assert!(model.submeshes.iter().any(|s| super::super::eyes::marked(
                super::super::world::material_flags(&s.material)
            )));
        }
        for path in body.mouth.iter().flatten() {
            assert!(load(path).submeshes.iter().all(|s| !s.material.skin && !s.material.eye));
        }
    }

    #[test]
    #[ignore = "nécessite les données de Fallout New Vegas"]
    fn installed_sunny_hair_sits_on_the_head_with_and_without_a_hat() {
        let data = crate::vfs::installed_data();
        let vfs = VirtualFileSystem::mount(&data).unwrap();
        let esm = crate::formats::esm::load(&data.join(crate::DEFAULT_ESM)).unwrap();
        let id = esm.forms_by_name["gssunnysmiles"];
        let actor = esm.resolved_actor(id).unwrap();
        let path = &esm.hairs[&actor.hair].model;
        let tints = SkinTints::new(std::iter::empty());
        for (hat, name) in [(false, "nohat"), (true, "hat")] {
            let key = model_key(face_owner(&actor, id), hat, path);
            let hair = read_model(&vfs, &esm, &key, &tints).unwrap();
            let [sub] = &hair.submeshes[..] else { panic!("forme de coiffure absente ou doublée") };
            assert!(sub.name.eq_ignore_ascii_case(name));
            // Avant la pose, le sommet du chignon doit coiffer le crâne
            // (environ 15 unités au-dessus du pivot), pas avancer sur l'axe Y.
            let top = sub.positions.iter().map(|p| p[2]).fold(f32::NEG_INFINITY, f32::max);
            assert!((13.0..17.0).contains(&top), "{name} : hauteur {top}");
        }
    }

    /// Une coiffure et le crâne qu'elle couvre se déforment ensemble, ou l'un perce l'autre.
    #[test]
    #[ignore = "nécessite les données de Fallout New Vegas"]
    fn installed_hair_follows_the_skull_it_covers() {
        let data = crate::vfs::installed_data();
        let vfs = VirtualFileSystem::mount(&data).unwrap();
        let mut esm = crate::formats::esm::load(&data.join(crate::DEFAULT_ESM)).unwrap();
        let id = esm.forms_by_name["gssunnysmiles"];
        let tints = SkinTints::new(std::iter::empty());
        let bone = nif::parse_skeleton(&vfs.read(SKELETON_MESH).unwrap()).unwrap();
        let bone = bone.rest_pose()[bone.find(HEAD_BONE).unwrap()].translation;
        let actor = esm.resolved_actor(id).unwrap();
        let head = esm.races[&actor.race].body(true).head.clone().unwrap();
        let plain = nif::parse(&vfs.read_mesh(&head).unwrap()).unwrap().submeshes[0].positions.clone();
        let skull = read_model(&vfs, &esm, &model_key(id, false, &head), &tints).unwrap().submeshes[0].positions.clone();
        let minus = |a: [f32; 3], b: [f32; 3]| -> [f32; 3] { std::array::from_fn(|i| a[i] - b[i]) };
        let square = |v: [f32; 3]| v.iter().map(|x| x * x).sum::<f32>();
        let hairs: Vec<_> = esm.hairs.iter().filter(|(_, h)| !h.model.to_ascii_lowercase().contains("child")).map(|(&i, h)| (i, h.model.clone())).collect();
        for (hair, path) in hairs {
            esm.actors.get_mut(&id).unwrap().hair = hair;
            let raw = nif::parse(&vfs.read_mesh(&path).unwrap()).unwrap();
            let worn = read_model(&vfs, &esm, &model_key(id, false, &path), &tints).unwrap();
            let Some(sub) = raw.submeshes.iter().find(|s| s.name.eq_ignore_ascii_case("nohat")) else { continue };
            let (mut gap, mut moved, mut near) = (0.0, 0.0, 0);
            for (&rest, &shaped) in sub.positions.iter().zip(&worn.submeshes[0].positions) {
                let rest = raw.root.as_ref().map_or(rest, |root| root.apply_point(rest));
                let at = std::array::from_fn(|i| rest[i] + bone[i]);
                let (i, far) = plain.iter().map(|&q| square(minus(at, q))).enumerate().min_by(|a, b| a.1.total_cmp(&b.1)).unwrap();
                if far < 0.25 {
                    let scalp = minus(skull[i], plain[i]);
                    gap += square(minus(minus(shaped, rest), scalp));
                    moved += square(scalp);
                    near += 1;
                }
            }
            // Les goules et les crêtes n'ont presque pas de mèche contre le crâne.
            if near > 100 {
                assert!((gap / moved).sqrt() < 0.45, "{path} : {} sur {near} sommets", (gap / moved).sqrt());
            }
        }
    }

    /// Le bas du cou et la peau que montrent les vêtements : même couleur, même race, même relief.
    #[test]
    #[ignore = "nécessite les données de Fallout New Vegas"]
    fn installed_outfits_show_the_skin_of_their_wearer() {
        let data = crate::vfs::installed_data();
        let vfs = VirtualFileSystem::mount(&data).unwrap();
        let esm = crate::formats::esm::load(&data.join(crate::DEFAULT_ESM)).unwrap();
        let neck = complexion(&vfs, &esm, 0x000a59e0).unwrap();
        assert!(neck.iter().zip([123u8, 117, 110]).all(|(&a, b)| a.abs_diff(b) <= 1), "{neck:?}");
        let tints = SkinTints::new(std::iter::empty());
        let (ghoul, human) = (0x3b3e, 0x19);
        let outfit = |race: u32, female: bool, path: &str| {
            let key = outfit_key(&esm, &Actor { race, female, ..Default::default() }, path);
            assert_eq!(mesh_path(&key), path);
            let model = read_model(&vfs, &esm, &key, &tints).unwrap();
            let bare: Vec<_> = model.submeshes.into_iter().filter(|s| awaits_complexion(&key, &s.material)).collect();
            assert!(!bare.is_empty(), "{path}");
            bare[0].material.diffuse.clone().unwrap().to_ascii_lowercase()
        };
        let skin = |set: &str, name: &str| {
            format!("textures\\characters\\{set}\\{name}.dds|textures\\characters\\{set}\\{name}_n.dds")
        };
        let settler = r"Armor\WastelandSettler02\F\Outfit.NIF";
        assert_eq!(outfit(human, true, settler), skin("female", "upperbodyfemale"));
        assert_eq!(outfit(ghoul, true, settler), skin("ghoulfemale", "upperbodyfemale"));
        // Citée comme celle d'une enfant par le fichier.
        assert_eq!(outfit(human, true, r"Armor\LeatherArmor\F\OutfitF.NIF"), skin("female", "upperbodyfemale"));
        // Sa couleur en guise de relief.
        assert_eq!(outfit(human, true, r"Armor\WastelandSettler02\F\leftglove.NIF"), skin("female", "handfemale"));
        // Le visage d'une femme a son propre relief.
        let id = esm.forms_by_name["gssunnysmiles"];
        let path = esm.races[&human].body(true).head.clone().unwrap();
        let head = read_model(&vfs, &esm, &model_key(id, false, &path), &tints).unwrap();
        let head = head.submeshes[0].material.normal.clone().unwrap().to_ascii_lowercase();
        assert_eq!(head, r"textures\characters\female\headhuman_n.dds");
    }

    #[test]
    fn clothes_and_body_caps_stay_out_of_skin_shading() {
        let mut sub = NifSubMesh::default();
        for (path, expected) in [
            ("Textures/CHARACTERS/Female/UpperBodyFemale.dds", true),
            ("textures\\characters\\male\\HandMale.dds", true),
            ("textures/armor/underwear/UnderwearM.dds", false),
            ("textures/weapons/handgrip.dds", false),
            ("textures/characters/hair/hair.dds", false),
        ] {
            sub.material.diffuse = Some(path.to_owned());
            assert_eq!(exposed_body(&sub), expected);
        }
        sub.material.diffuse = Some("characters/male/HandMale.dds".into());
        sub.dismember_cap = true;
        assert!(!exposed_body(&sub));
    }

    #[test]
    fn a_tint_must_have_pixels_before_sampling() {
        for dims in [[0u32, 16, 1], [8, 0, 1], [8, 8, 0], [32, 32, 1]] {
            let mut data = b"FREGT003".to_vec();
            for word in dims {
                data.extend(word.to_le_bytes());
            }
            data.resize(FACEGEN_HEADER + 4, 0);
            assert!(egt_detail(&data, &[1.0]).is_none());
        }
    }

    #[test]
    fn tint_uses_signed_channels_and_flips_rows() {
        let mut data = b"FREGT003".to_vec();
        for word in [2u32, 2, 1] {
            data.extend(word.to_le_bytes());
        }
        data.resize(FACEGEN_HEADER, 0);
        data.extend(2.0f32.to_le_bytes());
        data.extend([1, 2, 3, 4, 5, 6, 7, 8, 254, 253, 252, 251]);
        let detail = egt_detail(&data, &[1.0]).unwrap();
        assert_eq!((detail.width, detail.height), (2, 2));
        assert_eq!(detail.texels[0], [130.5, 134.5, 123.5]);
        assert_eq!(detail.texels[3], [129.5, 133.5, 124.5]);
        assert!(egt_detail(&data[..data.len() - 1], &[1.0]).is_none());
    }

    #[test]
    fn planar_tints_match_a_scalar_reference_on_a_rectangular_image() {
        const WIDTH: usize = 7;
        const HEIGHT: usize = 5;
        const PLANE: usize = WIDTH * HEIGHT;
        let coefficients = [-1.125f32, 0.0, 0.75, 2.25];
        let mut data = b"FREGT003".to_vec();
        for word in [HEIGHT as u32, WIDTH as u32, 5] {
            data.extend(word.to_le_bytes());
        }
        data.resize(FACEGEN_HEADER, 0);
        let scales = [0.375f32, 1.5, -0.25, 0.03, 123.0];
        let delta = |m: usize, i: usize| (m * 53 + i * 17 + 127) as u8;
        for (m, scale) in scales.into_iter().enumerate() {
            data.extend(scale.to_le_bytes());
            data.extend((0..PLANE * 3).map(|i| delta(m, i)));
        }
        let result = egt_detail(&data, &coefficients).unwrap();
        assert_eq!((result.width, result.height), (WIDTH as u32, HEIGHT as u32));
        assert_eq!(result.texels.len(), PLANE);
        for (i, rgb) in result.texels.iter().enumerate() {
            let pixel = (HEIGHT - 1 - i / WIDTH) * WIDTH + i % WIDTH;
            for (channel, value) in rgb.iter().enumerate() {
                let mut sum = 0.0;
                for (m, coefficient) in coefficients.iter().enumerate() {
                    sum += coefficient * scales[m] * f32::from(delta(m, channel * PLANE + pixel) as i8);
                }
                assert_eq!(*value, 127.5 + 0.5 * sum);
            }
        }
    }

    #[test]
    fn bc1_breaks_distance_ties_in_palette_order() {
        // Jaune, noir et deux jaunes intermédiaires. Les quatre derniers texels
        // sont à mi-distance des entrées 0/2, 1/3, 2/3 et 2/3.
        let mut block = [[255., 255., 0.]; 16];
        block[6..12].fill([0.; 3]);
        block[12..].copy_from_slice(&[[212., 213., 0.], [42., 43., 0.], [127., 128., 0.], [128., 127., 0.]]);
        let encoded = encode_block(&block);
        assert_eq!(encoded[..4], [224, 255, 0, 0]);
        assert_eq!(encoded[7], 0b10_10_01_00);
    }

    #[test]
    fn bc1_keeps_nearby_colors_in_a_single_bin() {
        let pixels = [[15, 181, 203, 255], [12, 184, 203, 255]].concat().repeat(8);
        let encoded = encode_bc1(&pixels, 4);
        assert_eq!(encoded[..2], encoded[2..4]);
    }

    #[test]
    fn bc1_keeps_two_colors_with_the_same_rgb_sum() {
        let red = [255, 0, 0, 255];
        for other in [[0, 255, 0, 255], [0, 0, 255, 255]] {
            let pixels = [red, other].concat().repeat(8);
            let encoded = encode_bc1(&pixels, 4);
            let codes = u32::from_le_bytes(encoded[4..].try_into().unwrap());
            for (i, expected) in [red, other].iter().enumerate() {
                let code = (codes >> (2 * i)) & 3;
                assert!(code < 2);
                let j = code as usize * 2;
                let rgb = from_565(u16::from_le_bytes([encoded[j], encoded[j + 1]]));
                assert_eq!(rgb.map(|v| v as u8), expected[..3]);
            }
        }
    }

    #[test]
    fn bc1_keeps_a_gradient_close() {
        let side = 8;
        let pixels: Vec<u8> = (0..side * side)
            .flat_map(|i| {
                let v = (i % side * 30) as u8;
                [v, v / 2, 40, 255]
            })
            .collect();
        let encoded = encode_bc1(&pixels, side as u32);
        assert_eq!(encoded.len(), 4 * 8);
        // Décode le premier bloc et compare.
        let c0 = u16::from_le_bytes([encoded[0], encoded[1]]);
        let c1 = u16::from_le_bytes([encoded[2], encoded[3]]);
        let (p0, p1) = (from_565(c0), from_565(c1));
        let palette = [p0, p1, std::array::from_fn(|i| (2.0 * p0[i] + p1[i]) / 3.0), std::array::from_fn(|i| (p0[i] + 2.0 * p1[i]) / 3.0)];
        let indices = u32::from_le_bytes([encoded[4], encoded[5], encoded[6], encoded[7]]);
        for n in 0..16usize {
            let (x, y) = (n % 4, n / 4);
            let original = &pixels[(y * side + x) * 4..][..3];
            let decoded: [f32; 3] = palette[((indices >> (n * 2)) & 3) as usize];
            for c in 0..3 {
                assert!((decoded[c] - original[c] as f32).abs() <= 12.0, "texel {n} canal {c}");
            }
        }
    }

    #[test]
    fn composed_skin_keeps_its_opaque_levels_without_bc() {
        for bc in [false, true] {
            let PreparedTexture::Dds(img) = pack(vec![255; 8 * 8 * 4], 8, bc) else { panic!() };
            assert!(!img.has_alpha);
            assert_eq!(img.mip_count(), 2);
            assert_eq!(img.mip(1).unwrap().2.len(), if bc { 8 } else { 64 });
        }
    }
}
