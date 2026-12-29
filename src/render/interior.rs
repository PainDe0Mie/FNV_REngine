//! Monter une cellule close : entrer dans un bâtiment.
//!
//! **Pourquoi ce n'est pas le chargeur de zone en plus petit.** Les 388 cellules closes du jeu
//! partagent un unique repère et s'y chevauchent sans gêne : le Prospector Saloon et le sous-sol de
//! la REPCONN occupent tous deux les environs de Z = 3 500. Aucun test de distance ne saurait donc
//! trancher entre deux intérieurs, ni entre un intérieur et la Mojave — seule l'appartenance le
//! peut, et c'est ce que porte [`super::GroupUpload::location`].
//!
//! **Ce qu'une pièce n'a pas.** Pas de relief, pas d'herbe, pas de niveau de détail lointain, pas
//! de fondu par taille : à quinze mètres de mur à mur, tout ce qui est dans la pièce est visible,
//! et l'effacer par la distance ne ferait que trouer le décor. Le chemin est donc franchement plus
//! court que celui du dehors, et c'est la cellule qui le veut, pas un raccourci.
//!
//! **Rien n'est démonté en ressortant.** Les lots restent en mémoire vidéo et cessent d'être
//! soumis. Revenir dans le saloon est alors instantané, là où reconstruire la Mojave à chaque
//! sortie coûterait dix secondes. Une cellule pèse quelques mégaoctets ; on paie cette mémoire-là
//! plutôt que l'attente.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rayon::prelude::*;

use crate::audio::Emitter;
use crate::formats::esm;
use crate::formats::nif;
use crate::game::activate::Reachables;
use crate::game::collision::CollisionWorld;
use crate::game::navigation::Navigation;
use crate::game::physics::PhysicsWorld;
use crate::game::player::Movement;
use crate::game::script;
use crate::game::sky::Atmosphere;
use crate::game::terrain::HeightField;
use crate::render::texture::{Opacity, PreparedTexture};
use crate::vfs::VirtualFileSystem;

use super::camera::SceneLight;
use super::debris::Debris;
use super::fixtures::{self, Fixtures};
use super::props::{self, Props};
use super::shaders;
use super::world::{
    self, Cast, ModelPlacements, PeopleStats, Placement, RestShape, Rig, Sway, material_emissive,
    material_flags, material_opacity, scene_light, skip_reason, submesh_bounding_sphere,
    surface_layer, transform_point,
};
use super::sightline::Sight;
use super::{GroupUpload, Layer, Renderer, windows};

/// Une cellule close montée, prête à être habitée.
pub struct Mounted {
    /// Le numéro que portent ses lots dans le renderer. Jamais 0, qui est le monde extérieur.
    pub location: u16,
    /// Son relief, si c'est un petit monde à ciel ouvert : le ciel, le soleil et ses ombres y sont
    /// ceux du dehors. `None` pour une pièce.
    pub relief: Option<HeightField>,
    /// Ce que le joueur doit lire du lieu — « Prospector Saloon » — déjà traduit.
    pub name: String,
    /// Les murs et les meubles de cette pièce, et rien d'autre : le décor de la Mojave n'y a pas
    /// sa place, et l'y laisser ferait buter le joueur sur un rocher qui est ailleurs.
    pub collision: CollisionWorld,
    /// Ses objets libres de bouger, et ce qui s'y brise.
    pub physics: PhysicsWorld,
    pub debris: Debris,
    /// Ce que le joueur y a jeté.
    pub strays: Debris,
    /// Ses portes, ses coffres et ses interrupteurs, prêts à jouer leurs séquences.
    pub fixtures: Fixtures,
    /// Ce que les scripts y font paraître et disparaître.
    pub props: Props,
    /// Ce qu'on peut viser ici. À part, pour la même raison que la collision.
    pub reachables: Reachables,
    pub lights: Vec<SceneLight>,
    pub emitters: Vec<Emitter>,
    pub atmosphere: Atmosphere,
    /// Où la pièce se trouve dans la carte. `None` si aucune de ses portes n'y mène.
    pub seam: Option<windows::Seam>,
    /// Les panneaux de ses fenêtres, que la vue du dehors remplace.
    pub openings: Vec<[[f32; 3]; 3]>,
    /// Les habitants de la pièce, et de quoi faire respirer ceux qui sont près du joueur.
    ///
    /// Une scène à part de celle du dehors, avec ses propres emplacements de rendu : les deux ne
    /// se dessinent jamais ensemble, et ressortir ne doit rien réinstaller. `None` sans squelette
    /// lu, ou dans une pièce vide.
    pub cast: Option<Cast>,
}

/// Ce qu'un montage a coûté et rapporté. Seul le compte rendu les lit : ils sont là pour être
/// affichés, pas consommés.
#[derive(Debug, Default, Clone, Copy)]
struct MountStats {
    references: usize,
    models: usize,
    models_missing: usize,
    textures_new: usize,
    textures_reused: usize,
    submeshes: usize,
    triangles: usize,
    solid_bodies: usize,
    actors: usize,
    /// Habitants dont le corps n'a pas pu être assemblé : ni race exploitable, ni modèle propre.
    actors_without_body: usize,
    scripted: usize,
}

/// Modèle lu, prêt à être découpé en lots.
struct Prepared {
    path: String,
    submeshes: Vec<nif::NifSubMesh>,
    /// La pose d'un habitant a déplacé des sommets du modèle.
    posed: bool,
    /// Ses flammes et ses fumées : 230 pièces du jeu en ont.
    particle_systems: Vec<nif::NifParticleSystem>,
    collision: nif::CollisionMesh,
    placements: Vec<Placement>,
    /// Les formes animables, dans leur posture d'origine : vide hors des corps d'habitants.
    rest: Vec<RestShape>,
}

/// Une cellule close lue et décodée, qu'il ne reste qu'à installer.
///
/// Lire une pièce prend de 60 à 380 ms, et rien de cela ne touche à la carte graphique : cette
/// moitié se fait dans un fil à part quand on approche d'une maison, et l'image ne s'arrête pas.
pub struct Room {
    cell: u32,
    prepared: Vec<Prepared>,
    /// Ceux de ses modèles qui coiffent quelqu'un, et la finesse à laquelle tous ont été lus.
    on_head: HashSet<String>,
    detail: u8,
    textures: Vec<(String, PreparedTexture, Opacity)>,
    normals: HashMap<String, Vec<u8>>,
    openables: HashMap<(String, usize), u32>,
    staged: props::Slots,
    /// Ce qu'on peut ramasser, par modèle et par rang, et ce que le plugin pose comme décor.
    portables: HashMap<(String, usize), u32>,
    anchored: HashSet<(String, usize)>,
    mechanisms: HashMap<String, Arc<fixtures::Mechanism>>,
    people: PeopleStats,
    rigs: Option<world::Rigs>,
    seam: Option<windows::Seam>,
    relief: Option<world::ground::Relief>,
    stats: MountStats,
    spent: Duration,
}

impl Room {
    /// Téléverse les textures de la pièce pendant au plus `budget`, et dit si elles y sont toutes.
    ///
    /// C'est l'essentiel de ce qu'il reste à faire : 62 des 75 ms que coûte l'installation du
    /// Prospector Saloon sur la carte entière. Réparties sur les images qui précèdent, elles ne se
    /// voient pas.
    pub fn upload(&mut self, renderer: &mut Renderer, budget: Duration) -> bool {
        let started = Instant::now();
        while started.elapsed() < budget {
            let Some((path, image, opacity)) = self.textures.pop() else { return true };
            if let Some(normal) = super::texture::material_paths(&path).1
                && let Some(data) = self.normals.remove(normal)
            {
                renderer.textures.room_normal(&renderer.device, &renderer.queue, &path, normal, data);
            }
            renderer.textures.insert_scenery(&renderer.device, &renderer.queue, &path, image, opacity);
        }
        self.textures.is_empty()
    }
}

/// Avancer la lecture des normales de la pièce, une fois par fichier.
/// Une fois le budget de stockage épuisé, le montage lit les suivantes
/// à la demande comme avant. Les packs peuvent fournir des images 4K.
fn room_normals<'a>(
    keys: impl Iterator<Item = &'a str>, known: &HashSet<String>, budget: usize,
    read: impl Fn(&str) -> Option<Vec<u8>> + Sync,
) -> HashMap<String, Vec<u8>> {
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    let mut paths: HashSet<_> = keys.filter_map(|key| super::texture::material_paths(key).1).collect();
    for key in known {
        if paths.is_empty() { break; }
        if let Some(path) = super::texture::material_paths(key).1 {
            paths.remove(path);
        }
    }
    let left = AtomicUsize::new(budget);
    paths.into_par_iter().filter_map(|path| {
        if left.load(Relaxed) == 0 { return None; }
        let data = read(path)?;
        let size = data.capacity();
        let before = left.update(Relaxed, Relaxed, |n| n.saturating_sub(size));
        (before >= size).then(|| (path.to_owned(), data))
    }).collect()
}

/// Lit une cellule close, sans rien installer.
///
/// `rig` sert à mettre les habitants dans leur pose de repos, puis à les animer ; sans lui ils
/// restent bras écartés et immobiles, ce qui reste préférable à ne pas les montrer du tout.
/// `world` est le monde extérieur chargé, celui que ses fenêtres peuvent montrer. `known` est la
/// liste des textures déjà en mémoire vidéo.
pub fn prepare(
    vfs: &VirtualFileSystem,
    contents: &esm::EsmContents,
    rig: Option<&Arc<Rig>>,
    cell: u32,
    world: u32,
    known: &HashSet<String>,
    supports_bc: bool,
) -> Result<Room, String> {
    let interior = contents
        .interiors
        .get(&cell)
        .ok_or_else(|| format!("la cellule 0x{cell:08X} n'est pas une cellule close du plugin"))?;
    let started = Instant::now();

    let mut stats = MountStats::default();
    let mut by_model: ModelPlacements = HashMap::new();
    // La référence de ce qui peut s'ouvrir, par modèle et par rang : la lecture parallèle réordonne
    // les modèles, jamais les poses de l'un d'eux.
    let mut openables: HashMap<(String, usize), u32> = HashMap::new();
    let mut staged = props::Slots::new();
    let mut portables: HashMap<(String, usize), u32> = HashMap::new();
    let mut anchored: HashSet<(String, usize)> = HashSet::new();
    let mut on_head: HashSet<String> = HashSet::new();
    let mut people = PeopleStats::default();

    // Ceux qui sont éteints au départ y sont aussi, en coulisse : un script peut les appeler.
    for reference in &interior.references {
        stats.references += usize::from(!reference.initially_disabled);
        match contents.base_objects.get(&reference.base_id) {
            Some(base) if skip_reason(&base.model).is_none() => {
                let placements = by_model.entry(base.model.clone()).or_default();
                if fixtures::may_move(contents, reference.base_id) {
                    openables.insert((base.model.clone(), placements.len()), reference.form_id);
                }
                if contents.items.contains_key(&reference.base_id) {
                    portables.insert((base.model.clone(), placements.len()), reference.form_id);
                }
                if contents.stage.is_movable(reference.form_id) {
                    staged.entry(base.model.clone()).or_default().push((placements.len(), reference.form_id));
                } else if matches!(&base.kind, b"STAT" | b"SCOL") {
                    anchored.insert((base.model.clone(), placements.len()));
                }
                placements.push((reference.position, reference.rotation, reference.scale));
            }
            _ => {}
        }
    }

    // Les habitants. Leur corps s'assemble comme dehors — la race donne le torse et les mains, les
    // vêtements portés remplacent ce qu'ils couvrent — puis rejoint `by_model` comme un meuble :
    // c'est sa statue, qu'il garde tant qu'il n'est pas en scène.
    // Les repères de la pièce, pour les paquets d'IA qui en désignent un.
    let landmarks: HashMap<u32, ([f32; 3], u32)> = interior
        .references
        .iter()
        .chain(&interior.actors)
        .map(|reference| (reference.form_id, (reference.position, reference.linked)))
        .collect();
    // Et ceux qu'un script peut y faire venir, absents d'ici là.
    for actor_ref in interior.actors.iter().chain(contents.travellers.get(&cell).into_iter().flatten()) {
        // Un désactivé au départ rejoint la foule, absent : c'est la machine qui dira quand il
        // paraît. Il n'est rien d'autre ici tant qu'il n'a pas paru.
        stats.references += usize::from(!actor_ref.initially_disabled);
        world::enlist(vfs, contents, cell, actor_ref, &landmarks, &mut by_model, &mut on_head, &mut people);
    }
    stats.actors = people.population();
    stats.actors_without_body = people.without_body();

    // Les squelettes : celui des humanoïdes, et celui de chaque sorte de créature de la pièce
    // (Rex, chez le King).
    let rigs = rig.map(|rig| world::Rigs::load(rig.clone(), vfs, &people.skeletons));

    // --- Maillages, en parallèle ---
    let tints = super::face::SkinTints::new(by_model.keys().map(String::as_str));
    let read: Vec<Result<Prepared, (String, String)>> = by_model
        .into_par_iter()
        .map(|(path, placements)| {
            let parsed = super::face::read_model(vfs, contents, &path, &tints)
                .and_then(|model| match model.is_empty() {
                    true => Err("aucune géométrie affichable".to_string()),
                    false => Ok(model),
                });
            let mut model = match parsed {
                Ok(model) => model,
                Err(reason) => return Err((path, reason)),
            };
            // Une chevelure n'est pas rangée à la taille du personnage mais à celle d'un crâne,
            // autour de l'origine : posée telle quelle, elle ferait un tas de cheveux entre les
            // pieds. Elle s'accroche à l'os de la tête, comme dehors.
            //
            // La posture d'origine d'un corps est mise de côté avant la pose, qui l'écrase : c'est
            // d'elle que la scène animée repart à chaque image.
            let mut rest = Vec::new();
            let mut posed = false;
            if let Some(rig) = rigs.as_ref().and_then(|rigs| rigs.for_model(&path)) {
                let on_head = on_head.contains(&path);
                let worn = people.wearers(&path).is_some();
                if worn {
                    rest = world::living_shapes(rig, &model, on_head, true, &tints.motion, &path);
                }
                posed = match on_head {
                    true => rig.attach(&mut model, world::HEAD_BONE, rig.idle.start),
                    false => rig.pose(&mut model, rig.idle.start, worn),
                } > 0;
            }
            model.particle_systems.retain(|system| !system.awaits_trigger);
            Ok(Prepared {
                path,
                posed,
                submeshes: model.submeshes,
                particle_systems: model.particle_systems,
                collision: model.collision,
                placements,
                rest,
            })
        })
        .collect();
    // Les poses utiles sont dans les modèles. Libérer les originaux avant les textures.
    drop(tints);

    let mut prepared = Vec::with_capacity(read.len());
    let mut unreadable = Vec::new();
    for outcome in read {
        match outcome {
            Ok(model) => prepared.push(model),
            Err(failure) => unreadable.push(failure),
        }
    }
    stats.models = prepared.len();
    stats.models_missing = unreadable.len();
    unreadable.sort();
    for (path, reason) in unreadable.iter().take(5) {
        eprintln!("[Cellule]   modèle ignoré ({reason}) : {path}");
    }

    // --- Textures : seulement celles que le monde extérieur n'a pas déjà téléversées ---
    //
    // Un intérieur partage beaucoup avec le dehors — les bois, les métaux, les tissus — et le
    // gestionnaire de textures range les siennes par chemin. Ne décoder que les nouvelles, c'est
    // payer une porte de saloon et non la moitié d'un atlas de la Mojave.
    let mut wanted: HashSet<String> = HashSet::new();
    for model in &prepared {
        let painted = model.submeshes.iter().filter_map(|sub| sub.material.diffuse.as_ref());
        for path in painted.chain(model.particle_systems.iter().filter_map(|system| system.texture.as_ref())) {
            if !known.contains(path) {
                wanted.insert(path.clone());
            } else {
                stats.textures_reused += 1;
            }
        }
    }
    let relief = interior.open.then(|| world::ground::relief(vfs, contents, cell, &interior.references));
    for lot in relief.iter().flat_map(|relief| &relief.lots) {
        if !known.contains(&lot.texture) {
            wanted.insert(lot.texture.clone());
        }
    }
    stats.textures_new = wanted.len();

    // Examiner les blocs sur le fil de lecture, une seule fois par matière.
    let textures: Vec<_> = wanted
        .into_par_iter()
        .filter_map(|path| {
            let image = super::face::read_texture(vfs, contents, &path, supports_bc)?;
            let opacity = image.opacity();
            Some((path, image, opacity))
        })
        .collect();

    let keys = textures.iter().map(|(key, ..)| key.as_str());
    let normals = room_normals(keys, known, 64 << 20, |path| vfs.read_texture(path).ok());

    // Les mécanismes, eux, bougent : leurs corps vont un par un, avec le nœud qui les porte.
    let openable_models: HashSet<&String> = openables.keys().map(|(path, _)| path).collect();
    let mechanisms = fixtures::load_mechanisms(vfs, openable_models.into_iter(), &fixtures::passages(contents, interior.references.iter()));
    let seam = windows::Seam::find(contents, interior, world).filter(|_| !interior.open);
    Ok(Room {
        cell,
        prepared,
        on_head,
        detail: super::face::detail(),
        textures,
        normals,
        openables,
        staged,
        portables,
        anchored,
        mechanisms,
        people,
        rigs,
        seam,
        relief,
        stats,
        spent: started.elapsed(),
    })
}

/// Rassemble les murs et les meubles d'une cellule close pour y caler les vitres de sa façade.
/// La lecture anticipée vient souvent de les décoder. Réutiliser ces formes tant
/// qu'elles sont dans leur posture d'origine et à la finesse demandée.
///
/// Les habitants n'en sont pas : ils se déplacent. Les vitres et les voiles non plus, on voit à
/// travers.
pub fn sight(vfs: &VirtualFileSystem, contents: &esm::EsmContents, cell: u32, room: Option<&Room>) -> Option<Sight> {
    let interior = contents.interiors.get(&cell)?;
    let mut by_model: HashMap<&str, Vec<&esm::Reference>> = HashMap::new();
    for reference in interior.references.iter().filter(|r| !r.initially_disabled) {
        if let Some(base) = contents.base_objects.get(&reference.base_id).filter(|b| skip_reason(&b.model).is_none()) {
            by_model.entry(&base.model).or_default().push(reference);
        }
    }
    let tints = super::face::SkinTints::new(std::iter::empty());
    let mut ready = HashMap::new();
    if let Some(room) = room.filter(|r| r.cell == cell && r.detail == tints.detail) {
        for model in &room.prepared {
            if !model.posed {
                ready.insert(model.path.as_str(), model.submeshes.as_slice());
            }
        }
    }
    let read: Vec<(Vec<_>, Vec<_>)> = by_model
        .into_par_iter()
        .filter_map(|(path, placed)| {
            let model;
            let parts = match ready.get(path) {
                Some(&parts) => parts,
                None => {
                    model = super::face::read_model(vfs, contents, path, &tints).ok()?;
                    &model.submeshes[..]
                }
            };
            let glazed = windows::is_glazed(parts);
            let (mut walls, mut panes) = (Vec::new(), Vec::new());
            for part in parts.iter().filter(|s| s.material.blend == nif::BlendMode::Opaque) {
                let backdrop = windows::is_backdrop(part, glazed);
                for r in &placed {
                    let raw = shaders::create_instance_raw(r.position, r.rotation, r.scale, 0.0, 0);
                    let triangles = windows::world_triangles(part, &raw.model_matrix);
                    if backdrop {
                        panes.extend(&triangles);
                    }
                    walls.extend(triangles.into_iter().map(|t| (t, part.material.two_sided)));
                }
            }
            Some((walls, panes))
        })
        .collect();
    let (walls, panes): (Vec<_>, Vec<_>) = read.into_iter().unzip();
    let panes: Vec<_> = panes.into_iter().flatten().collect();
    Some(Sight::new(walls.into_iter().flatten().collect(), windows::bays(&panes).0))
}

/// Retrouver aussi les découpes des textures déjà chargées. Sinon une porte
/// ajourée passe au mélange alpha et cesse d'écrire sa profondeur à la visite suivante.
fn reuse_opacity<'a>(
    paths: impl Iterator<Item = &'a String>,
    read: impl Fn(&str) -> Option<Opacity>,
) -> (HashSet<String>, HashSet<String>) {
    let (mut opaque, mut pierced) = (HashSet::new(), HashSet::new());
    for path in paths {
        let set = match read(path) {
            Some(Opacity::Solid) => &mut opaque,
            Some(Opacity::Pierced) => &mut pierced,
            _ => continue,
        };
        if !set.contains(path) {
            set.insert(path.clone());
        }
    }
    (opaque, pierced)
}

/// Installe une pièce lue dans le renderer, sous son propre numéro de lieu.
pub fn install(
    renderer: &mut Renderer,
    vfs: &VirtualFileSystem,
    contents: &esm::EsmContents,
    machine: &mut script::Machine,
    mut room: Room,
    location: u16,
) -> Result<Mounted, String> {
    let started = Instant::now();
    room.upload(renderer, Duration::MAX);
    let Room { cell, prepared, on_head, detail, openables, staged, portables, anchored, mechanisms, people, rigs, seam, relief, mut stats, spent, .. } = room;
    let interior = contents.interiors.get(&cell).ok_or("la cellule a disparu du plugin")?;
    let paths = prepared.iter().flat_map(|m| m.submeshes.iter()).filter_map(|s| s.material.diffuse.as_ref());
    let (opaque_textures, pierced) = reuse_opacity(paths, |key| renderer.textures.opacity(key));
    super::water::mount_room(renderer, vfs, contents, cell, location, &interior.references);
    if let Some(relief) = &relief {
        super::water::mount_world(renderer, vfs, contents, cell, location, relief.bounds);
    }

    let mut lights = Vec::new();
    let mut mounts = world::LampMounts::new(vfs, contents);
    let mut emitters = Vec::new();
    let mut reachables = Reachables::new(contents);
    for reference in interior.references.iter().chain(&interior.actors) {
        collect(contents, machine, reference, &mut reachables, &mut lights, &mut mounts, &mut emitters, &mut stats);
    }
    let drawn: HashMap<&str, &[nif::NifSubMesh]> = prepared.iter().map(|m| (m.path.as_str(), &m.submeshes[..])).collect();
    world::outline(&mut reachables, contents, interior.references.iter(), &drawn);

    // --- Décor solide ---
    //
    // Ce que le fichier Havok déclare libre de bouger l'est aussi : la bouteille du comptoir tombe
    // quand on la bouscule. Les corps se numérotent ici depuis zéro, et la plage que le renderer leur
    // réserve ensuite les sépare de ceux du dehors.
    let mut collision = CollisionWorld::default();
    let mut fixtures = Fixtures::default();
    let mut fixture_base: HashMap<&str, u32> = HashMap::new();
    let mut props = Props::default();
    let mut prop_handles: HashMap<&str, Vec<u32>> = HashMap::new();
    let gravity = Movement::from_settings(contents).gravity;
    let mut physics = PhysicsWorld::new(gravity);
    let mut loose: HashMap<&str, Vec<u32>> = HashMap::new();
    for model in &prepared {
        if let Some(mechanism) = mechanisms.get(&model.path).filter(|m| m.parts() == model.submeshes.len()) {
            let shapes = Fixtures::shapes(mechanism, &mut collision);
            let paint = renderer.paint_of(model.submeshes.iter());
            shapes.iter().flatten().for_each(|&shape| collision.paint(shape, paint));
            let parts = mechanism.parts() as u32;
            let base = renderer.claim_bodies(parts * model.placements.len() as u32);
            fixture_base.insert(&model.path, base);
            for (slot, &placement) in model.placements.iter().enumerate() {
                let form = openables.get(&(model.path.clone(), slot)).copied().unwrap_or(0);
                fixtures.install(form, mechanism, &shapes, placement, base + parts * slot as u32, &mut collision);
            }
            for &(_, form) in staged.get(&model.path).into_iter().flatten() {
                props.fixture(form);
            }
            continue;
        }
        let slot_of = |slot: usize| (model.path.clone(), slot);
        let held = |slot: usize| anchored.contains(&slot_of(slot));
        let slots = model.placements.len();
        if let Some(motion) = model.collision.motion.filter(|motion| motion.dynamic && !(0..slots).all(held))
            && let Some(bounds) = bounds_of(&model.submeshes)
        {
            let stuff = world::stuff_of(&model.path, &model.submeshes);
            let shape = (0..slots)
                .any(held)
                .then(|| collision.add_shape(&model.collision.vertices, &model.collision.triangles))
                .flatten();
            let mut bodies = Vec::with_capacity(slots);
            for (slot, &(position, rotation, scale)) in model.placements.iter().enumerate() {
                let rotation = shaders::placement_rotation(rotation);
                if held(slot) {
                    if let Some(shape) = shape {
                        collision.place(shape, position, rotation, scale);
                    }
                    bodies.push(props::FIXED);
                    continue;
                }
                let body = physics.add(&motion, bounds, position, rotation, scale);
                physics.describe(body, stuff.clone());
                if let Some(&form) = portables.get(&slot_of(slot)) {
                    reachables.bind_body(body, form);
                }
                bodies.push(body);
            }
            for &(slot, form) in staged.get(&model.path).into_iter().flatten() {
                props.loose(form, bodies[slot]);
            }
            loose.insert(&model.path, bodies);
            continue;
        }
        let solids: Option<Vec<u32>> = collision
            .add_shape(&model.collision.vertices, &model.collision.triangles)
            .map(|shape| {
                collision.paint(shape, renderer.paint_of(model.submeshes.iter()));
                let place = |&(position, rotation, scale): &Placement| {
                    collision.place(shape, position, shaders::placement_rotation(rotation), scale)
                };
                model.placements.iter().map(place).collect()
            });
        if let Some(slots) = staged.get(&model.path) {
            let handles = props.still(renderer, slots, &model.placements, &model.submeshes, solids.as_ref());
            prop_handles.insert(&model.path, handles);
        }
    }
    stats.solid_bodies = collision.body_count();
    physics.number_from(renderer.claim_bodies(physics.body_count() as u32));
    for (path, bodies) in loose {
        let handle = |body: u32| if body == props::FIXED { body } else { physics.handle(body) };
        prop_handles.insert(path, bodies.into_iter().map(handle).collect());
    }
    let debris = Debris::reserve(renderer, location, gravity);
    let strays = Debris::reserve_kept(renderer, location, gravity);

    // --- Lots ---
    //
    // Les statues des habitants reçoivent des numéros de corps, pris à la suite de ceux du dehors
    // et des pièces déjà montées : c'est par eux que la scène animée les escamote.
    let handle_base = renderer.claim_bodies((people.population() + world::GUESTS) as u32);
    let mut openings = Vec::new();
    let recipes = prepared.iter().map(|model| super::quality::Recipe {
        path: model.path.clone(),
        on_head: on_head.contains(&model.path),
        worn: people.wearers(&model.path).is_some(),
    });
    renderer.shelve(location, detail, rigs.clone(), recipes.collect());
    for (number, model) in prepared.iter().enumerate() {
        // Un modèle que la pièce pose *aussi* comme meuble romprait l'alignement entre instances
        // et porteurs : on renonce alors à l'escamotage plutôt que de cacher le mauvais objet.
        let bodies: Vec<u32> = people
            .wearers(&model.path)
            .filter(|wearers| wearers.len() == model.placements.len())
            .map(|wearers| wearers.iter().map(|&who| handle_base + who as u32).collect())
            .unwrap_or_default();
        let glazed = windows::is_glazed(&model.submeshes);
        for (part, sub) in model.submeshes.iter().enumerate() {
            if sub.dismember_cap {
                continue;
            }
            // Sans dehors à montrer, le panneau reste ce que le jeu en a fait.
            let backdrop = seam.is_some() && windows::is_backdrop(sub, glazed);
            let texture = sub.material.diffuse.as_ref().and_then(|path| renderer.textures.get(path));
            let Some(texture) = texture.or_else(|| backdrop.then(|| renderer.textures.default_bind_group())) else {
                continue;
            };

            let solid = sub.material.alpha >= 1.0
                && sub.material.diffuse.as_ref().is_some_and(|p| opaque_textures.contains(p));
            let cut = world::as_cutout(sub, &pierced);
            let blend = if solid || cut { nif::BlendMode::Opaque } else { sub.material.blend };
            let alpha_threshold = match (solid, cut) {
                (true, _) => 0.0,
                (_, true) => world::CUTOUT,
                _ => sub.material.alpha_threshold.unwrap_or(0.0),
            };
            let mut flags = material_flags(&sub.material);
            let opacity = material_opacity(&sub.material);
            let (animation, emissive) = world::placed_glow(sub, fixture_base.contains_key(model.path.as_str()), &mut flags);
            let (local_center, local_radius) = submesh_bounding_sphere(sub);

            let mut instances = Vec::with_capacity(model.placements.len());
            let mut spheres = Vec::with_capacity(model.placements.len());
            for &(position, rotation, scale) in &model.placements {
                let mut raw =
                    shaders::create_instance_raw(position, rotation, scale, alpha_threshold, flags);
                raw.tint[3] = opacity;
                raw.emissive = emissive;
                let center = transform_point(&raw.model_matrix, local_center);
                let radius = local_radius * scale.abs().max(1e-3);
                if backdrop {
                    openings.extend(windows::world_triangles(sub, &raw.model_matrix));
                }
                instances.push(raw);
                spheres.push((center, radius));
            }
            people.flesh(&model.path, &sub.material, &mut instances);
            stats.submeshes += 1;
            stats.triangles += sub.triangle_count() * instances.len();

            let from = renderer.groups.len();
            let group = GroupUpload {
                vertices: world::build_vertices_swaying(sub, Sway::None),
                indices: sub.indices.clone(),
                texture,
                blend,
                layer: if backdrop { Layer::Opening } else { surface_layer(blend, alpha_threshold) },
                two_sided: sub.material.two_sided,
                instances,
                instance_spheres: spheres,
                mobile: match fixture_base.get(model.path.as_str()) {
                    Some(&base) => world::part_handles(base, model.submeshes.len(), part, model.placements.len()),
                    None => prop_handles.get(model.path.as_str()).unwrap_or(&bodies).clone(),
                },
                particles: None,
                animation,
                // Aucune disparition par la distance : une pièce tient dans la portée du regard,
                // et effacer son fond y ferait un trou au lieu d'économiser quoi que ce soit.
                visible_from: 0.0,
                visible_to: f32::INFINITY,
                fade_band: super::LOD_FADE_BAND,
                location,
            };
            match super::dust::matter(sub, true) {
                Some(matter) => renderer.add_dust(group, matter),
                None => renderer.add_group(group),
            }
            renderer.trace_groups(from, number, part, Sway::None);
        }
        for system in &model.particle_systems {
            let Some(texture) = system.texture.as_ref().and_then(|path| renderer.textures.get(path)) else { continue };
            for (slot, &(position, rotation, scale)) in model.placements.iter().enumerate() {
                let bearer = match fixture_base.get(model.path.as_str()) {
                    Some(&base) => Some(base + (slot * model.submeshes.len()) as u32),
                    None => prop_handles.get(model.path.as_str()).and_then(|list| list.get(slot)).copied(),
                };
                let matrix = shaders::create_instance_raw(position, rotation, scale, 0.0, 0).model_matrix;
                let mut simulation = super::particles::ParticleSystem::instantiate(system, &matrix);
                simulation.settle();
                renderer.add_group(world::particle_group(system, simulation, texture.clone(), bearer, f32::INFINITY, location));
            }
        }
    }

    // Le relief d'un petit monde, déjà en coordonnées du lieu : une instance à l'identité par lot.
    let relief = relief.map(|relief| {
        for lot in relief.lots {
            stats.triangles += lot.indices.len() / 3;
            let texture = renderer.textures.get(&lot.texture).unwrap_or_else(|| renderer.textures.default_bind_group());
            renderer.add_group(GroupUpload {
                vertices: lot.vertices,
                indices: lot.indices,
                texture,
                blend: if lot.decal { nif::BlendMode::Alpha } else { nif::BlendMode::Opaque },
                layer: if lot.decal { Layer::GroundDecal } else { Layer::Solid },
                two_sided: false,
                instances: vec![shaders::identity_instance(0.0, lot.flags)],
                instance_spheres: vec![lot.sphere],
                mobile: Vec::new(),
                particles: None,
                animation: nif::SubMeshAnimation::default(),
                visible_from: 0.0,
                visible_to: f32::INFINITY,
                fade_band: super::LOD_FADE_BAND,
                location,
            });
        }
        renderer.set_ground(location, relief.heights.clone());
        relief.heights
    });

    // La scène animée, dont les emplacements se réservent avant le tri des lots, qui est aussi ce
    // qui construit leur index. Un petit monde a son plan de marche, comme la Mojave, et 358 des 388 pièces
    // aussi. Sans lui, leurs 2 809 habitants restaient plantés à leur place toute la journée.
    let own = |mesh: &&esm::NavMesh| match interior.open {
        true => mesh.worldspace == cell,
        false => mesh.worldspace == 0 && mesh.cell == cell,
    };
    let walkable: Vec<&esm::NavMesh> = contents.nav_meshes.iter().filter(own).collect();
    let cast = match rigs {
        // Même vide : un compagnon du joueur peut y entrer avec lui.
        Some(rigs) => {
            let textures = &renderer.textures;
            let mut cast = Cast::assemble(
                rigs,
                prepared.iter().map(|m| (m.path.as_str(), &m.submeshes[..], &m.rest[..])),
                &|path| textures.get(path),
                &opaque_textures,
                people,
                handle_base,
                // Aucun fondu, comme pour le reste de la pièce.
                &|_| (f32::INFINITY, super::LOD_FADE_BAND),
                Arc::new(Navigation::build(&walkable)),
            );
            cast.set_seats(world::seats_of(vfs, contents, &interior.references));
            cast.set_posts(contents, &interior.references);
            cast.reserve(renderer, location);
            Some(cast)
        }
        _ => None,
    };
    renderer.finalize_scene();

    let mut atmosphere = Atmosphere::indoors(&interior.lighting);
    atmosphere.key = Some(room_light(&atmosphere, &lights));
    atmosphere.look = contents.looks.get(&interior.look).copied();

    let name = match interior.name.is_empty() {
        true => interior.editor_id.clone(),
        false => interior.name.clone(),
    };
    println!(
        "[Cellule] « {name} » lue en {spent:.2?} et montée en {:.2?} : {} référence(s), {} modèle(s) ({} illisible(s)), \
         {} sous-maillage(s), {} triangle(s), {} texture(s) neuve(s) et {} déjà là, \
         {} coque(s) solide(s), {} habitant(s) ({} sans corps), {} script(s), {} lumière(s), \
         lumière moyenne {:.2} contre 0,46 dehors à midi.",
        started.elapsed(),
        stats.references,
        stats.models,
        stats.models_missing,
        stats.submeshes,
        stats.triangles,
        stats.textures_new,
        stats.textures_reused,
        stats.solid_bodies,
        stats.actors,
        stats.actors_without_body,
        stats.scripted,
        lights.len(),
        atmosphere.key.unwrap_or_default(),
    );

    Ok(Mounted {
        location,
        relief,
        name,
        collision,
        physics,
        debris,
        strays,
        fixtures,
        props,
        reachables,
        lights,
        emitters,
        atmosphere,
        seam,
        openings,
        cast,
    })
}

/// La boîte d'un modèle visible.
fn bounds_of(submeshes: &[nif::NifSubMesh]) -> Option<([f32; 3], [f32; 3])> {
    submeshes.iter().flat_map(|sub| &sub.positions).fold(None, |bounds, p| {
        let (low, high) = bounds.unwrap_or((*p, *p));
        Some((std::array::from_fn(|a| low[a].min(p[a])), std::array::from_fn(|a| high[a].max(p[a]))))
    })
}

/// La lumière moyenne d'une pièce : son ambiance, plus ce que ses lampes y versent.
///
/// C'est ce sur quoi l'exposition se règle, et il fallait le calculer plutôt que le déduire du
/// ciel. Une cellule close n'a pas de soleil : la formule du dehors n'y voyait que l'ambiance —
/// 0,16 dans le Prospector Saloon — et ouvrait l'exposition à quatre fois et demie celle de midi.
/// Tout ce que les artistes ont peint lumineux débordait alors au blanc : les fenêtres du saloon
/// partaient en nappe, et leur bloom noyait la pièce.
///
/// Une pièce sans lampe reste sombre, ce qui est le comportement voulu : une grotte est une
/// grotte. Ce sont bien les lampes qui font la différence, pas une constante de confort.
fn room_light(atmosphere: &Atmosphere, lights: &[SceneLight]) -> f32 {
    /// Part d'une lampe que reçoit une surface quelconque de la pièce.
    ///
    /// Le même raisonnement que pour le soleil dehors, et la même valeur : une lampe n'éclaire ni
    /// tout ce qui est loin d'elle, ni ce qui lui tourne le dos.
    const LAMP_SHARE: f32 = 0.4;

    let luminance = |c: [f32; 3]| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
    let ambient = luminance(atmosphere.ambient);
    if lights.is_empty() {
        return ambient;
    }
    // La moyenne, et non la somme : vingt lampes réparties dans une salle n'éclairent pas un point
    // vingt fois plus qu'une seule. Ce qu'on cherche est le niveau d'un endroit éclairé de la
    // pièce, pas le flux total qu'elle contient.
    // La couleur porte déjà le multiplicateur d'intensité du record (`FNAM`).
    let lamps: f32 = lights.iter().map(|light| luminance(light.color)).sum();
    ambient + lamps / lights.len() as f32 * LAMP_SHARE
}

/// Ce que toute référence apporte, qu'elle porte un corps ou un meuble : son script, ce qu'on peut
/// en faire, la lumière qu'elle émet et le son qu'elle fait.
fn collect(
    contents: &esm::EsmContents,
    machine: &mut script::Machine,
    reference: &esm::Reference,
    reachables: &mut Reachables,
    lights: &mut Vec<SceneLight>,
    mounts: &mut world::LampMounts,
    emitters: &mut Vec<Emitter>,
    stats: &mut MountStats,
) {
    if let Some(&script) = contents.object_scripts.get(&reference.base_id) {
        machine.place(reference, script);
        stats.scripted += 1;
    }

    if let Some(item) = world::activatable(contents, reference) {
        reachables.add(item);
    }

    if let Some(light) = contents.lights.get(&reference.base_id) {
        lights.push(scene_light(light, reference, mounts));
    }

    let emitted = contents
        .sounds
        .contains_key(&reference.base_id)
        .then_some(reference.base_id)
        .or_else(|| {
            contents.object_sounds.get(&reference.base_id).map(|s| s.looping).filter(|&s| s != 0)
        });
    if let Some(sound) = emitted {
        emitters.push(Emitter { sound, position: reference.position, form: reference.form_id });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_room_reads_new_normals_once_within_its_budget() {
        use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
        let known = HashSet::from(["bleu|toile".to_string()]);
        let keys = ["mur|pierre", "porte|pierre", "jaune|toile", "chaux", "bois||cube"];
        let reads = AtomicUsize::new(0);
        let read = |path: &str| {
            assert_eq!(path, "pierre");
            reads.fetch_add(1, Relaxed);
            Some(vec![1; 12])
        };
        assert!(room_normals(keys.into_iter(), &known, 0, read).is_empty());
        assert_eq!(reads.load(Relaxed), 0);
        let found = room_normals(keys.into_iter(), &known, 12, read);
        assert_eq!(reads.load(Relaxed), 1);
        assert_eq!(found["pierre"], vec![1; 12]);
        assert!(room_normals(keys.into_iter(), &known, 11, read).is_empty());
        let many = ["a|un", "b|deux", "c|trois"];
        assert_eq!(room_normals(many.into_iter(), &known, 20, |_| Some(vec![0; 9])).len(), 2);
    }

    #[test]
    fn reused_diffuses_keep_their_opacity_only_when_known() {
        let paths = ["bois.dds", "grille.dds", "grille.dds", "verre.dds", "absente.dds"].map(String::from);
        let (opaque, pierced) = reuse_opacity(paths.iter(), |path| match path {
            "bois.dds" => Some(Opacity::Solid),
            "grille.dds" => Some(Opacity::Pierced),
            "verre.dds" => Some(Opacity::Other),
            _ => None,
        });
        assert_eq!(opaque, HashSet::from(["bois.dds".to_string()]));
        assert_eq!(pierced, HashSet::from(["grille.dds".to_string()]));
    }
}
