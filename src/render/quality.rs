//! Changer la finesse des modèles et des textures sans quitter la partie.
//!
//! Les deux réglages décident de ce qu'on met en mémoire vidéo, et le monde entier y est déjà quand
//! le joueur ouvre la pause. Recharger la partie coûterait dix secondes et un écran d'attente. Ici,
//! des fils à part relisent les fichiers, du plus proche du joueur au plus lointain, et chaque
//! image remplace ce qui est prêt, dans la limite de [`PLAYING`] ou de [`PAUSED`]. Ce qui n'est pas encore remplacé
//! garde son ancienne version : rien ne disparaît en attendant.
//!
//! Un nouveau choix en cours de route abandonne le travail lancé et repart de ce qui est à l'écran.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvError, SyncSender, TryRecvError, sync_channel};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};


use super::texture::{self, PreparedTexture};
use super::world::{self, Cast, HEAD_BONE, Rigs, Shape, Sway};
use super::{DrawGroup, ModelVertex, Renderer, face, rocks};
use crate::formats::{esm::EsmContents, nif};
use crate::vfs::VirtualFileSystem;

/// Ce que les remplacements peuvent prendre à une image pendant qu'on joue. À soixante images par
/// seconde il en reste douze millisecondes pour le jeu.
pub const PLAYING: Duration = Duration::from_millis(4);
/// Le même temps en pause, où rien ne bouge : le choix se voit trois fois plus vite.
pub const PAUSED: Duration = Duration::from_millis(12);

/// Résultats prêts d'avance. Une peau de 1 024 texels pèse 1,4 Mo décodée : seize gardent la file
/// pleine sans que la mémoire suive la taille de la carte.
const AHEAD: usize = 16;

/// Niveau d'un lieu dont une partie seulement a été remplacée : il ne vaut aucun réglage.
const MIXED: u8 = u8::MAX;

/// De quoi relire un modèle comme le chargement l'a lu.
pub(super) struct Recipe {
    pub path: String,
    /// Une coiffure, accrochée à l'os de la tête.
    pub on_head: bool,
    /// Porté par un habitant.
    pub worn: bool,
}

/// D'où vient la géométrie d'un lot : une forme d'un modèle de son lieu.
#[derive(Clone, Copy)]
pub(super) struct Origin {
    pub model: u32,
    pub part: u32,
    pub sway: Sway,
    /// La version creusée d'une roche, celle de près.
    pub near: bool,
    /// Cette version de près a été taillée au palier « Ultra ».
    pub carved: bool,
}

/// Les modèles d'un lieu, et la finesse qu'ils ont en mémoire vidéo.
struct Shelf {
    level: u8,
    rigs: Option<Rigs>,
    recipes: Vec<Recipe>,
}

/// Un lot à refaire, et le nombre d'indices qu'il a : la même finesse donne le même nombre, et une
/// forme que le lissage laisse intacte aussi.
struct Want {
    origin: Origin,
    count: u32,
}

/// Ce qu'on attend d'un modèle : ses lots, et ses formes que la scène animée habille.
#[derive(Default)]
struct Order {
    model: usize,
    wants: Vec<Want>,
    bodies: Vec<(usize, u32)>,
}

struct Refined {
    model: usize,
    groups: Vec<(u32, bool, Vec<ModelVertex>, Vec<u32>)>,
    shapes: Vec<Shape>,
}

struct Models {
    location: u16,
    level: u8,
    job: Job<Refined>,
}

pub(super) struct Repainted {
    key: String,
    image: PreparedTexture,
    opacity: texture::Opacity,
    normal: Option<(String, Option<PreparedTexture>)>,
}

#[derive(Default)]
pub(super) struct Quality {
    shelves: HashMap<u16, Shelf>,
    models: Option<Models>,
    pub(super) textures: Option<Job<Repainted>>,
}

/// Un travail en arrière-plan. Le lâcher suffit à l'arrêter.
pub(super) struct Job<T> {
    inbox: Receiver<T>,
    _alive: Arc<()>,
    started: Instant,
    replaced: usize,
}

impl<T: Send + 'static> Job<T> {
    /// `work` reçoit de quoi savoir si on l'attend encore, et où envoyer ses résultats.
    fn start(work: impl FnOnce(Weak<()>, SyncSender<T>) + Send + 'static) -> Option<Self> {
        let (send, inbox) = sync_channel(AHEAD);
        let alive = Arc::new(());
        let wanted = Arc::downgrade(&alive);
        std::thread::Builder::new()
            .name("qualite".into())
            .spawn(move || work(wanted, send))
            .inspect_err(|e| eprintln!("[Qualité] Fil de préparation indisponible ({e})."))
            .ok()?;
        Some(Self { inbox, _alive: alive, started: Instant::now(), replaced: 0 })
    }

    /// Ce qui est prêt, tant que `budget` n'est pas dépensé, et si le travail est fini. Sans
    /// budget, attend tout.
    fn take(&mut self, budget: Option<Duration>, mut apply: impl FnMut(T)) -> bool {
        let started = Instant::now();
        while budget.is_none_or(|budget| started.elapsed() < budget) {
            let next = match budget.is_none() {
                true => self.inbox.recv().map_err(|RecvError| TryRecvError::Disconnected),
                false => self.inbox.try_recv(),
            };
            match next {
                Ok(item) => {
                    self.replaced += 1;
                    apply(item);
                }
                Err(TryRecvError::Empty) => return false,
                Err(TryRecvError::Disconnected) => return true,
            }
        }
        false
    }
}

/// Fait `make` sur chaque rang, dans l'ordre, sur un quart des cœurs : le reste est au jeu, qui
/// tourne pendant ce temps.
fn spread<T: Send>(count: usize, wanted: &Weak<()>, send: &SyncSender<T>, make: impl Fn(usize) -> Option<T> + Sync) {
    let next = AtomicUsize::new(0);
    let threads = std::thread::available_parallelism().map_or(1, |n| (n.get() / 4).max(1));
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                while wanted.strong_count() > 0 {
                    let rank = next.fetch_add(1, Ordering::Relaxed);
                    if rank >= count {
                        return;
                    }
                    if let Some(item) = make(rank)
                        && send.send(item).is_err()
                    {
                        return;
                    }
                }
            });
        }
    });
}

/// La distance de l'œil au plus proche exemplaire d'un lot.
fn distance(group: &DrawGroup, eye: [f32; 3]) -> f32 {
    let near = group.clusters.iter().map(|c| super::distance2(c.center, eye).sqrt() - c.radius);
    near.fold(f32::INFINITY, f32::min).max(0.0)
}

fn carves(level: u8) -> bool {
    level >= nif::refine::ULTRA
}

/// Relit un modèle et le met en pose comme au chargement. `None` si rien n'a changé.
fn refine(vfs: &VirtualFileSystem, contents: &EsmContents, shelf: (&Recipe, Option<&Rigs>), tints: &face::SkinTints, order: &Order) -> Option<Refined> {
    let (recipe, rigs) = shelf;
    let model = face::read_model(vfs, contents, &recipe.path, tints).ok()?;
    refine_loaded(model, recipe, rigs, tints, order)
}

fn refine_loaded(mut model: nif::NifModel, recipe: &Recipe, rigs: Option<&Rigs>, tints: &face::SkinTints, order: &Order) -> Option<Refined> {
    let size = |part: usize| model.submeshes.get(part).map(|sub| sub.indices.len() as u32);
    let wants: Vec<&Want> = order.wants.iter()
        .filter(|w| {
            // Un pack rechargé peut fournir un modèle avec moins de pièces.
            let Some(count) = size(w.origin.part as usize) else { return false };
            // La version de près d'une roche ne change qu'en passant par le palier qui la taille.
            if w.origin.near { w.origin.carved != carves(tints.detail) } else { count != w.count }
        })
        .collect();
    let bodies: HashSet<usize> =
        order.bodies.iter().filter(|&&(part, count)| size(part).is_some_and(|n| n != count)).map(|b| b.0).collect();
    if wants.is_empty() && bodies.is_empty() {
        return None;
    }
    let mut rest = Vec::new();
    if let Some(rig) = rigs.and_then(|rigs| rigs.for_model(&recipe.path)) {
        if !bodies.is_empty() {
            rest = world::living_shapes(rig, &model, recipe.on_head, recipe.worn, &tints.motion, &recipe.path);
        }
        match recipe.on_head {
            true => rig.attach(&mut model, HEAD_BONE, rig.idle.start),
            false => rig.pose(&mut model, rig.idle.start, recipe.worn),
        };
    }
    let groups = wants.iter().map(|w| {
        let sub = &model.submeshes[w.origin.part as usize];
        let vertices = world::build_vertices_swaying(sub, w.origin.sway);
        let (vertices, indices) = match w.origin.near {
            true => rocks::near(&vertices, &sub.indices, (&model.submeshes, w.origin.part as usize), tints.detail),
            false => (vertices, sub.indices.clone()),
        };
        (w.origin.part, w.origin.near, vertices, indices)
    });
    Some(Refined {
        model: order.model,
        groups: groups.collect(),
        shapes: rest.into_iter().filter(|s| bodies.contains(&s.sub)).map(|s| Shape::new(&model.submeshes[s.sub], s)).collect(),
    })
}

impl Renderer {
    /// Retient de quoi relire les modèles d'un lieu qu'on vient de monter à la finesse `level`.
    pub(super) fn shelve(&mut self, location: u16, level: u8, rigs: Option<Rigs>, recipes: Vec<Recipe>) {
        self.quality.shelves.insert(location, Shelf { level, rigs, recipes });
    }

    /// Dit d'où viennent les lots ajoutés depuis le rang `from`. Une roche en ajoute deux, la
    /// version de près d'abord.
    pub(super) fn trace_groups(&mut self, from: usize, model: usize, part: usize, sway: Sway) {
        let added = self.groups.len().saturating_sub(from);
        for (rank, group) in self.groups.iter_mut().skip(from).enumerate() {
            let near = added == 2 && rank == 0;
            group.origin = Some(Origin { model: model as u32, part: part as u32, sway, near, carved: near && carves(face::detail()) });
        }
    }

    pub(super) fn forget_quality(&mut self) {
        self.quality = Quality::default();
    }

    /// Le lieu dont les modèles n'ont pas la finesse `level` : celui où l'on est d'abord.
    pub fn stale_models(&self, level: u8) -> Option<u16> {
        let shelves = &self.quality.shelves;
        let stale = |place: &u16| shelves.get(place).is_some_and(|shelf| shelf.level != level);
        // Un lieu commencé se finit avant d'en ouvrir un autre, sauf si l'on vient d'y entrer.
        let going = self.quality.models.as_ref().map(|m| m.location);
        [Some(self.here), going].into_iter().flatten().find(stale).or_else(|| shelves.keys().copied().filter(stale).min())
    }

    /// Avance le remplacement des modèles de `location`. `cast` est sa scène animée. Rend `true`
    /// si quelque chose a changé à l'écran.
    pub fn refine_models(&mut self, contents: &Arc<EsmContents>, location: u16, level: u8, mut cast: Option<&mut Cast>, budget: Option<Duration>) -> bool {
        if self.quality.models.as_ref().is_none_or(|m| (m.location, m.level) != (location, level)) {
            self.quality.models = None;
            let job = self.order_models(contents, location, level, cast.as_deref());
            let Some(shelf) = self.quality.shelves.get_mut(&location) else { return false };
            let Some(job) = job else {
                shelf.level = level;
                return false;
            };
            shelf.level = MIXED;
            self.quality.models = Some(Models { location, level, job });
        }
        let Some(mut models) = self.quality.models.take() else { return false };
        let mut fresh = HashMap::new();
        let mut changed = false;
        let done = models.job.take(budget, |refined| {
            for (part, near, vertices, indices) in refined.groups {
                let (bounds, corners) = (super::lamps::bounds(&vertices), vertices.len() as u32);
                let vertices = self.meshes.vertices(&self.device, &self.queue, &vertices);
                let count = indices.len() as u32;
                let leaves = super::cull::backwards(&indices);
                let indices = self.meshes.indices(&self.device, &self.queue, &indices);
                fresh.insert((refined.model as u32, part, near), (vertices, indices, count, corners, bounds, leaves));
            }
            if let Some(cast) = cast.as_deref_mut() {
                changed |= cast.reshape(refined.model, refined.shapes);
            }
        });
        if !fresh.is_empty() {
            changed = true;
            // Les deux versions d'une roche se relaient à la même distance, qui dépend du palier.
            let stones: HashSet<(u32, u32)> = fresh.keys().filter(|k| k.2).map(|k| (k.0, k.1)).collect();
            let whole = |g: &DrawGroup| g.origin.is_some_and(|o| !o.near && stones.contains(&(o.model, o.part)));
            let relays: HashMap<(u32, u32), (f32, f32)> = self.groups.iter().filter(|g| g.location == location && whole(g)).filter_map(|g| {
                let o = g.origin?;
                Some(((o.model, o.part), rocks::reach(level, g.visible_to - g.fade_band)?))
            }).collect();
            for group in self.groups.iter_mut().filter(|g| g.location == location && g.fabric.is_none()) {
                if let Some(o) = &mut group.origin
                    && let Some(&(start, band)) = relays.get(&(o.model, o.part))
                {
                    if o.near {
                        o.carved = carves(level);
                        (group.visible_to, group.fade_band) = (start + band, band);
                    } else {
                        group.visible_from = start;
                    }
                }
                if let Some(o) = group.origin
                    && let Some((vertices, indices, count, corners, bounds, leaves)) = fresh.remove(&(o.model, o.part, o.near))
                {
                    (group.vertex_buffer, group.index_buffer, group.num_indices, group.bounds) = (vertices, indices, count, bounds);
                    (group.num_vertices, group.tree) = (corners, None);
                    self.tracer.stale = true;
                    if group.leaves.is_some() {
                        group.leaves = Some(self.meshes.indices(&self.device, &self.queue, &leaves));
                    }
                }
            }
        }
        if done {
            println!(
                "[Qualité] Modèles au niveau {level} : {} remplacé(s) en {:.1?}.",
                models.job.replaced,
                models.job.started.elapsed()
            );
            if let Some(shelf) = self.quality.shelves.get_mut(&location) {
                shelf.level = level;
            }
            self.lamps.redraw();
        } else {
            self.quality.models = Some(models);
        }
        changed
    }

    fn order_models(&self, contents: &Arc<EsmContents>, location: u16, level: u8, cast: Option<&Cast>) -> Option<Job<Refined>> {
        let vfs = self.textures.source.clone()?;
        let shelf = self.quality.shelves.get(&location)?;
        let mut orders: Vec<(f32, Order)> = (0..shelf.recipes.len())
            .map(|model| (f32::INFINITY, Order { model, ..Default::default() }))
            .collect();
        for group in self.groups.iter().filter(|g| g.location == location && g.fabric.is_none()) {
            let Some(origin) = group.origin else { continue };
            let (near, order) = &mut orders[origin.model as usize];
            *near = near.min(distance(group, self.camera.position));
            order.wants.push(Want { origin, count: group.num_indices });
        }
        for (model, part, count) in cast.into_iter().flat_map(Cast::shapes) {
            orders[model].1.bodies.push((part, count));
        }
        orders.retain(|(_, order)| {
            let path = &shelf.recipes[order.model].path;
            let path = face::mesh_path(path);
            let stone = order.wants.iter().any(|w| w.origin.near && w.origin.carved != carves(level));
            !(order.wants.is_empty() && order.bodies.is_empty()) && (stone || nif::refine::reaches(path))
        });
        orders.sort_by(|a, b| a.0.total_cmp(&b.0));
        let recipes: Vec<(Recipe, Order)> = orders
            .into_iter()
            .map(|(_, order)| {
                let Recipe { path, on_head, worn } = &shelf.recipes[order.model];
                (Recipe { path: path.clone(), on_head: *on_head, worn: *worn }, order)
            })
            .collect();
        let (rigs, contents) = (shelf.rigs.clone(), contents.clone());
        Job::start(move |wanted, send| {
            // Le réglage est propre à chaque fil, et les teintes le retiennent pour les suivants.
            face::set_detail(level);
            let tints = face::SkinTints::new(recipes.iter().map(|(recipe, _)| recipe.path.as_str()));
            spread(recipes.len(), &wanted, &send, |rank| {
                let (recipe, order) = &recipes[rank];
                refine(&vfs, &contents, (recipe, rigs.as_ref()), &tints, order)
            });
        })
    }

    /// Reste-t-il des textures à relire ?
    pub fn prepare_textures(&mut self) -> bool {
        self.textures.stale() || self.quality.textures.is_some()
    }

    /// La qualité vient de changer, et rien n'est encore relu.
    pub fn textures_changed(&self) -> bool {
        self.textures.stale()
    }

    /// Avance le remplacement des textures. Rend `true` une fois tout en place.
    pub fn renew_textures(&mut self, contents: &Arc<EsmContents>, budget: Option<Duration>) -> bool {
        let starting = self.textures.stale();
        if starting {
            self.quality.textures = None;
            let job = self.order_textures(contents);
            self.quality.textures = job;
        }
        let Some(mut job) = self.quality.textures.take() else { return true };
        let mut fresh = HashMap::new();
        if starting && let Some(vfs) = self.textures.source.clone() {
            let water = self.textures.renew_water(&self.device, &self.queue, &vfs);
            fresh.extend(water.into_iter().map(|(old, new)| (Arc::as_ptr(&old), (old, new))));
        }
        let done = job.take(budget, |item| {
            if let Some((path, image)) = item.normal {
                self.textures.keep_normal(&self.device, &self.queue, &path, image.as_ref());
            }
            if let Some((old, new)) = self.textures.renew(&self.device, &self.queue, &item.key, item.image, item.opacity) {
                fresh.insert(Arc::as_ptr(&old), (old, new));
            }
        });
        if !fresh.is_empty() {
            self.tracer.stale = true;
            for group in &mut self.groups {
                if let Some((_, new)) = fresh.get(&Arc::as_ptr(&group.texture)) {
                    group.texture = new.clone();
                }
            }
        }
        if done {
            println!("[Qualité] {} texture(s) remplacée(s) en {:.1?}.", job.replaced, job.started.elapsed());
            // Les découpes des textures comptent aussi dans l'ombre.
            self.textures.sweep();
            self.lamps.redraw();
        } else {
            self.quality.textures = Some(job);
        }
        done
    }

    fn order_textures(&mut self, contents: &Arc<EsmContents>) -> Option<Job<Repainted>> {
        let vfs = self.textures.source.clone()?;
        self.textures.near.restore(&mut self.groups);
        let cached = self.textures.restart();
        self.textures.rebind_parts(&mut self.groups);
        let supports_bc = self.textures.supports_bc();
        let mut near: HashMap<*const wgpu::BindGroup, f32> = HashMap::new();
        for group in self.groups.iter().filter(|g| g.location == self.here) {
            let d = near.entry(Arc::as_ptr(&group.texture)).or_insert(f32::INFINITY);
            *d = d.min(distance(group, self.camera.position));
        }
        let mut keys: Vec<(f32, String)> = cached
            .into_iter()
            .map(|(key, group)| (near.get(&Arc::as_ptr(&group)).copied().unwrap_or(f32::INFINITY), key))
            .collect();
        keys.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        let contents = contents.clone();
        Job::start(move |wanted, send| {
            // Une carte de relief sert à plusieurs matériaux : le premier qui la réclame l'apporte.
            let claimed = Mutex::new(HashSet::new());
            spread(keys.len(), &wanted, &send, |rank| {
                let key = &keys[rank].1;
                let mut image = face::read_texture(&vfs, &contents, key, supports_bc)?;
                texture::adjust_coverage(key, &mut image);
                let normal = texture::material_paths(key).1.filter(|path| {
                    claimed.lock().unwrap_or_else(|e| e.into_inner()).insert(path.to_string())
                });
                let normal = normal.map(|path| {
                    let image = vfs.read_texture(path).ok().and_then(|bytes| texture::prepare(bytes, supports_bc));
                    (path.to_owned(), image)
                });
                Some(Repainted { key: key.clone(), opacity: image.opacity(), image, normal })
            });
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reloaded_rock_can_lose_a_piece_when_switching_to_or_from_ultra() {
        let recipe = Recipe { path: "rock.nif".into(), on_head: false, worn: false };
        let mut tints = face::SkinTints::new(std::iter::empty());
        let mut model = nif::NifModel::default();
        model.submeshes.push(nif::NifSubMesh {
            positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
            indices: vec![0, 1, 2],
            ..Default::default()
        });
        for (old, next) in [(2, 3), (3, 2)] {
            let lot = |part, near| Want {
                origin: Origin { model: 0, part, sway: Sway::None, near, carved: near && carves(old) },
                count: 3,
            };
            // La seconde pièce a disparu. La première doit toujours changer de relief.
            let mut order = Order { wants: vec![lot(1, true), lot(1, false)], ..Default::default() };
            tints.detail = next;
            assert!(refine_loaded(model.clone(), &recipe, None, &tints, &order).is_none());
            order.wants.extend([lot(0, true), lot(0, false)]);
            let result = refine_loaded(model.clone(), &recipe, None, &tints, &order).unwrap();
            assert!(matches!(result.groups.as_slice(), [(0, true, ..)]));
        }
    }

    /// Tout arrive une fois, et lâcher le travail arrête ses fils sans rien bloquer.
    #[test]
    fn a_job_delivers_everything_once_and_stops_when_dropped() {
        let mut job = Job::start(|wanted, send| spread(500, &wanted, &send, |n| (n % 5 != 0).then_some(n))).unwrap();
        let mut seen = Vec::new();
        assert!(job.take(None, |n| seen.push(n)));
        seen.sort_unstable();
        assert_eq!(seen, (0..500).filter(|n| n % 5 != 0).collect::<Vec<_>>());
        assert_eq!(job.replaced, 400);

        let (tell, told) = std::sync::mpsc::channel();
        let job = Job::start(move |wanted, send| {
            // Un travail qui n'aurait jamais rien à envoyer doit aussi voir qu'on ne l'attend plus.
            spread(usize::MAX / 2, &wanted, &send, |_| None::<u8>);
            let _ = tell.send(());
        });
        drop(job);
        assert!(told.recv_timeout(Duration::from_secs(5)).is_ok());
    }
}
