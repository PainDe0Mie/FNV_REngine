//! Ce qui se brise : une bouteille en tessons, un membre en lambeaux.
//!
//! Le jeu d'origine n'a rien pour le verre — une balle y pousse la bouteille, entière — et tire ses
//! lambeaux de chair d'une poignée de modèles tout faits. Ici, un objet de verre se casse suivant sa
//! propre forme : ses triangles se partagent entre une quinzaine de germes semés à sa surface, et
//! chaque tesson devient un corps que la physique fait tomber. Les lambeaux passent par le même
//! chemin, un modèle du jeu par corps.
//!
//! Tous les morceaux d'une casse qui partagent une texture tiennent dans **un** emplacement du
//! casting, dont les sommets sont recalculés tant qu'un morceau bouge : une bouteille cassée coûte un
//! appel de dessin, et rien du tout une fois ses tessons au repos.

use std::collections::VecDeque;
use std::sync::{Arc, Weak};

use super::shaders::{self, ModelVertex};
use super::world::{self, arsenal, Sway};
use super::{bust, texture, CastPart, Renderer};
use crate::formats::esm::EsmContents;
use crate::formats::nif::{self, NifModel, RigidBodyMotion};
use crate::game::collision::CollisionWorld;
use crate::game::physics::{PhysicsWorld, Walker};
use crate::game::terrain::HeightField;
use crate::vfs::VirtualFileSystem;

type V = [f32; 3];
type Matrix = [[f32; 4]; 4];

/// Emplacements de rendu par lieu : autant de casses que de textures à la fois. Au-delà, la plus
/// ancienne s'efface.
const SLOTS: usize = 28;
/// Emplacements de ce que le joueur jette : une arme en demande un par texture, et l'on vide volontiers son
/// sac chez soi.
const KEPT: usize = 160;
/// Tessons d'une bouteille.
const SHARDS: usize = 16;
/// Au-delà, des débris ne se voient plus.
const SEEN: f32 = 4_000.0;

/// Une forme découpée : le morceau auquel tient chacun de ses sommets.
pub struct Skin {
    vertices: Vec<ModelVertex>,
    of: Vec<u16>,
    indices: Vec<u32>,
    texture: Arc<wgpu::BindGroup>,
    alpha_threshold: f32,
    flags: u32,
    opacity: u8,
    emissive: f32,
}

/// Un morceau à lancer : sa boîte dans le repère de son modèle, où est ce modèle, et son élan.
pub struct Piece {
    pub bounds: (V, V),
    pub at: Matrix,
    pub velocity: V,
    pub spin: V,
}

struct Shown {
    slot: usize,
    skin: Skin,
}

struct Burst {
    /// Tant que la fusée ou le détonateur attend, le numéro du corps doit rester le sien.
    charge: Weak<u32>,
    bodies: Vec<u32>,
    shown: Vec<Shown>,
    /// L'origine de ses sommets, pour qu'ils gardent leur précision au bout de la carte.
    anchor: V,
    moving: bool,
}

/// Du plus ancien au plus récent, sans sacrifier une charge encore en jeu.
/// Si tout ne tient pas, garder aussi les autres débris en place.
fn to_sweep<'a>(wanted: usize, mut free: usize, old: impl Iterator<Item = (&'a Weak<u32>, usize)>) -> Option<Vec<usize>> {
    let mut ranks = Vec::new();
    for (i, (charge, slots)) in old.enumerate() {
        if free >= wanted {
            break;
        }
        if charge.strong_count() == 0 {
            ranks.push(i);
            free += slots;
        }
    }
    (free >= wanted).then_some(ranks)
}

/// Les débris d'un lieu.
#[derive(Default)]
pub struct Debris {
    first: usize,
    slots: usize,
    /// Ce qui doit rester, et son corps : voir [`Debris::keep`].
    kept: Vec<(u32, u32)>,
    free: Vec<usize>,
    bursts: VecDeque<Burst>,
    world: PhysicsWorld,
    /// De quoi varier deux casses du même objet, sans hasard.
    count: u32,
}

/// Un nombre dans [0, 1) qui ne dépend que de ses deux rangs.
fn roll(a: u32, b: u32) -> f32 {
    let mut x = a.wrapping_mul(0x9E37_79B9) ^ b.wrapping_mul(0x85EB_CA6B) ^ 0x2545_F491;
    x = (x ^ (x >> 15)).wrapping_mul(0x2C1B_3C6D);
    x = (x ^ (x >> 12)).wrapping_mul(0x297A_2D39);
    ((x ^ (x >> 15)) >> 8) as f32 / (1u32 << 24) as f32
}

fn sub(a: V, b: V) -> V {
    std::array::from_fn(|k| a[k] - b[k])
}

fn length(v: V) -> f32 {
    v.iter().map(|x| x * x).sum::<f32>().sqrt()
}

fn grown(bounds: &mut Option<(V, V)>, p: V) {
    let (low, high) = bounds.get_or_insert((p, p));
    for k in 0..3 {
        low[k] = low[k].min(p[k]);
        high[k] = high[k].max(p[k]);
    }
}

fn turned(m: &Matrix, v: V) -> V {
    std::array::from_fn(|k| m[0][k] * v[0] + m[1][k] * v[1] + m[2][k] * v[2])
}

fn placed(m: &Matrix, p: V) -> V {
    let v = turned(m, p);
    std::array::from_fn(|k| v[k] + m[3][k])
}

/// Coupe les triangles plus longs que `limit`, au plus trois fois : sans cela, l'étiquette d'une
/// bouteille, faite de six grands panneaux, partirait d'une seule pièce.
fn divided(vertices: &mut Vec<ModelVertex>, indices: &[u32], limit: f32) -> Vec<[u32; 3]> {
    let mut todo: Vec<([u32; 3], u8)> = indices.chunks_exact(3).map(|t| ([t[0], t[1], t[2]], 0)).collect();
    let mut done = Vec::with_capacity(todo.len());
    while let Some((t, depth)) = todo.pop() {
        let edge = |k: usize| length(sub(vertices[t[k] as usize].position, vertices[t[(k + 1) % 3] as usize].position));
        let longest = (0..3).max_by(|&a, &b| edge(a).total_cmp(&edge(b))).unwrap_or(0);
        if depth >= 6 || edge(longest) <= limit {
            done.push(t);
            continue;
        }
        let (a, b, c) = (t[longest], t[(longest + 1) % 3], t[(longest + 2) % 3]);
        let (p, q) = (vertices[a as usize], vertices[b as usize]);
        let middle = vertices.len() as u32;
        vertices.push(ModelVertex {
            position: std::array::from_fn(|k| (p.position[k] + q.position[k]) * 0.5),
            normal: std::array::from_fn(|k| (p.normal[k] + q.normal[k]) * 0.5),
            uv: std::array::from_fn(|k| (p.uv[k] + q.uv[k]) * 0.5),
            color: std::array::from_fn(|k| ((p.color[k] as u16 + q.color[k] as u16) / 2) as u8),
        });
        todo.extend([([a, middle, c], depth + 1), ([middle, b, c], depth + 1)]);
    }
    done
}

/// Partage un modèle entre des germes semés sur lui. Rend, par forme, ses sommets, leur morceau et ses
/// triangles, puis la boîte de chaque morceau.
fn shattered(shapes: &[(Vec<ModelVertex>, Vec<u32>)], pieces: usize, salt: u32) -> (Vec<(Vec<ModelVertex>, Vec<u16>, Vec<u32>)>, Vec<Option<(V, V)>>) {
    let mut whole = None;
    shapes.iter().flat_map(|(vertices, _)| vertices).for_each(|v| grown(&mut whole, v.position));
    let Some((low, high)) = whole else { return (Vec::new(), Vec::new()) };
    let size = length(sub(high, low)).max(1e-3);
    let cut: Vec<(Vec<ModelVertex>, Vec<[u32; 3]>)> = shapes
        .iter()
        .map(|(vertices, indices)| {
            let mut vertices = vertices.clone();
            let triangles = divided(&mut vertices, indices, size * 0.14);
            (vertices, triangles)
        })
        .collect();
    let centre = |vertices: &[ModelVertex], t: &[u32; 3]| -> V {
        std::array::from_fn(|k| t.iter().map(|&i| vertices[i as usize].position[k]).sum::<f32>() / 3.0)
    };
    let middles: Vec<V> = cut.iter().flat_map(|(vertices, triangles)| triangles.iter().map(|t| centre(vertices, t))).collect();
    if middles.is_empty() {
        return (Vec::new(), Vec::new());
    }
    // Chaque germe est le mieux dégagé de six tirages : des tessons de tailles voisines, sans être égaux.
    let mut seeds: Vec<V> = Vec::with_capacity(pieces);
    for n in 0..pieces as u32 {
        let near = |p: V| seeds.iter().map(|&s| length(sub(p, s))).fold(f32::INFINITY, f32::min);
        let best = (0..6u32)
            .map(|k| middles[((roll(salt ^ (n * 7 + k), n + 1) * middles.len() as f32) as usize).min(middles.len() - 1)])
            .max_by(|&a, &b| near(a).total_cmp(&near(b)));
        seeds.extend(best);
    }
    let mut bounds = vec![None; seeds.len()];
    let skins = cut
        .into_iter()
        .map(|(vertices, triangles)| {
            let (mut out, mut of, mut indices) = (Vec::new(), Vec::new(), Vec::new());
            for t in &triangles {
                let middle = centre(&vertices, t);
                let owner = (0..seeds.len())
                    .min_by(|&a, &b| length(sub(middle, seeds[a])).total_cmp(&length(sub(middle, seeds[b]))))
                    .unwrap_or(0);
                for &i in t {
                    grown(&mut bounds[owner], vertices[i as usize].position);
                    indices.push(out.len() as u32);
                    out.push(vertices[i as usize]);
                    of.push(owner as u16);
                }
            }
            (out, of, indices)
        })
        .collect();
    (skins, bounds)
}

/// Lit un modèle que rien n'avait chargé, prêt à être mis en morceaux.
pub fn model(vfs: &VirtualFileSystem, path: &str) -> Option<NifModel> {
    let read = vfs.read_mesh(path).map_err(|e| e.to_string());
    match read.and_then(|bytes| nif::parse(&bytes).map_err(|e| e.to_string())) {
        Ok(mut model) => {
            texture::key_materials(&mut model);
            Some(model)
        }
        Err(e) => {
            eprintln!("[Débris] Modèle illisible ({e}) : {path}");
            None
        }
    }
}

impl Debris {
    /// À appeler avant le tri des lots, comme pour tout emplacement du casting.
    pub(super) fn reserve(renderer: &mut Renderer, location: u16, gravity: f32) -> Self {
        Self::with_slots(renderer, location, gravity, SLOTS)
    }

    /// Le même, pour les objets jetés.
    pub(super) fn reserve_kept(renderer: &mut Renderer, location: u16, gravity: f32) -> Self {
        Self::with_slots(renderer, location, gravity, KEPT)
    }

    fn with_slots(renderer: &mut Renderer, location: u16, gravity: f32, slots: usize) -> Self {
        let first = renderer.reserve_cast(slots, location);
        let mut world = PhysicsWorld::new(gravity);
        // Seize tessons nés l'un dans l'autre se repousseraient au lieu de tomber.
        world.ignore_each_other();
        Self { first, slots, kept: Vec::new(), free: (0..slots).collect(), bursts: VecDeque::new(), world, count: 0 }
    }

    /// Combien de morceaux bougent encore.
    pub fn restless(&self) -> usize {
        self.world.awake_count()
    }

    /// Casse un objet en tessons, frappé en `point` par un coup qui va vers `way`.
    #[allow(clippy::too_many_arguments)]
    pub fn shatter(
        &mut self,
        renderer: &mut Renderer,
        vfs: &VirtualFileSystem,
        contents: &EsmContents,
        model: &NifModel,
        at: Matrix,
        drift: V,
        point: V,
        way: V,
    ) {
        self.count = self.count.wrapping_add(1);
        let salt = self.count;
        let kept: Vec<_> = model.submeshes.iter().filter(|s| !s.dismember_cap && !s.indices.is_empty()).collect();
        let shapes: Vec<_> = kept.iter().map(|s| (world::build_vertices_swaying(s, Sway::None), s.indices.clone())).collect();
        let (skins, bounds) = shattered(&shapes, SHARDS, salt);
        let skins = skins
            .into_iter()
            .zip(&kept)
            .map(|((vertices, of, indices), sub)| Skin {
                vertices,
                of,
                indices,
                texture: bust::texture(renderer, vfs, contents, sub.material.diffuse.as_deref()),
                // Le verre du jeu est un mélange alpha très clair : le découper l'effacerait.
                alpha_threshold: match sub.material.blend {
                    nif::BlendMode::Opaque => arsenal::threshold(&sub.material),
                    _ => 0.02,
                },
                flags: world::material_flags(&sub.material),
                opacity: world::material_opacity(&sub.material),
                emissive: world::material_emissive(&sub.material),
            })
            .collect();
        let pieces = bounds
            .into_iter()
            .enumerate()
            .map(|(n, bounds)| {
                let bounds = bounds.unwrap_or_default();
                let n = n as u32;
                let middle = placed(&at, std::array::from_fn(|k| (bounds.0[k] + bounds.1[k]) * 0.5));
                let away = sub(middle, point);
                let far = length(away).max(0.5);
                let toss = |k: u32| roll(salt.wrapping_mul(31) + n, 40 + k) * 2.0 - 1.0;
                // La balle emporte ce qu'elle touche, et le reste s'ouvre autour du trou.
                let burst = 90.0 + 110.0 * roll(salt, n + 90);
                let swept = 190.0 / (1.0 + 0.25 * far);
                Piece {
                    bounds,
                    at,
                    velocity: std::array::from_fn(|k| {
                        drift[k] + away[k] / far * burst + way[k] * swept + toss(k as u32) * 45.0 + if k == 2 { 60.0 } else { 0.0 }
                    }),
                    spin: std::array::from_fn(|k| toss(7 + k as u32) * 16.0),
                }
            })
            .collect();
        let _ = self.launch(renderer, skins, pieces, RigidBodyMotion { mass: 0.15, friction: 0.55, restitution: 0.25, ..loose() });
    }

    /// Jette des modèles entiers, un corps par forme : os, dents, lambeaux.
    pub fn scatter(
        &mut self,
        renderer: &mut Renderer,
        vfs: &VirtualFileSystem,
        contents: &EsmContents,
        models: &[(&NifModel, Matrix)],
        from: V,
        push: V,
    ) {
        self.count = self.count.wrapping_add(1);
        let salt = self.count;
        let (mut skins, mut pieces) = (Vec::<(Option<String>, Skin)>::new(), Vec::new());
        for (model, at) in models {
            for sub_ in model.submeshes.iter().filter(|s| !s.dismember_cap && !s.indices.is_empty()) {
                let mut bounds = None;
                sub_.positions.iter().for_each(|&p| grown(&mut bounds, p));
                let Some(bounds) = bounds else { continue };
                let n = pieces.len() as u32;
                let vertices = world::build_vertices_swaying(sub_, Sway::None);
                let key = sub_.material.diffuse.clone();
                let rank = skins.iter().position(|(other, _)| *other == key).unwrap_or_else(|| {
                    skins.push((key, Skin {
                        vertices: Vec::new(),
                        of: Vec::new(),
                        indices: Vec::new(),
                        texture: bust::texture(renderer, vfs, contents, sub_.material.diffuse.as_deref()),
                        alpha_threshold: arsenal::threshold(&sub_.material),
                        flags: world::material_flags(&sub_.material),
                        opacity: world::material_opacity(&sub_.material),
                        emissive: world::material_emissive(&sub_.material),
                    }));
                    skins.len() - 1
                });
                let skin = &mut skins[rank].1;
                let base = skin.vertices.len() as u32;
                skin.of.resize(skin.of.len() + vertices.len(), n as u16);
                skin.vertices.extend(vertices);
                skin.indices.extend(sub_.indices.iter().map(|&i| base + i));

                let middle = placed(at, std::array::from_fn(|k| (bounds.0[k] + bounds.1[k]) * 0.5));
                let away = sub(middle, from);
                let far = length(away).max(1.0);
                let toss = |k: u32| roll(salt.wrapping_mul(17) + n, 40 + k) * 2.0 - 1.0;
                let burst = 70.0 + 130.0 * roll(salt, n + 90);
                let carried = 0.4 + 0.8 * roll(salt, n + 190);
                pieces.push(Piece {
                    bounds,
                    at: *at,
                    velocity: std::array::from_fn(|k| {
                        away[k] / far * burst + push[k] * carried + toss(k as u32) * 85.0 + if k == 2 { 120.0 } else { 0.0 }
                    }),
                    spin: std::array::from_fn(|k| toss(7 + k as u32) * 12.0),
                });
            }
        }
        let skins = skins.into_iter().map(|(_, skin)| skin).collect();
        let _ = self.launch(renderer, skins, pieces, RigidBodyMotion { mass: 2.0, friction: 0.9, restitution: 0.05, ..loose() });
    }

    /// Lance un modèle entier, d'un seul bloc, et rend son corps : une grenade, une mine.
    #[allow(clippy::too_many_arguments)]
    pub fn toss(
        &mut self,
        renderer: &mut Renderer,
        vfs: &VirtualFileSystem,
        contents: &EsmContents,
        model: &NifModel,
        from: V,
        velocity: V,
        still: bool,
    ) -> Option<Arc<u32>> {
        let (bounds, skins) = Self::rigid(renderer, vfs, contents, by_texture(model, true), self.slots)?;
        let spin = if still { [0.0; 3] } else { [velocity[1] * -0.01, velocity[0] * 0.01, 2.0] };
        let at = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [from[0], from[1], from[2], 1.0]];
        let piece = Piece { bounds, at, velocity, spin };
        let friction = if still { 1.5 } else { 0.6 };
        let motion = RigidBodyMotion { mass: 1.5, friction, restitution: 0.3, ..loose() };
        let burst = self.launch(renderer, skins, vec![piece], motion)?;
        let body = Arc::new(*burst.bodies.first()?);
        burst.charge = Arc::downgrade(&body);
        Some(body)
    }

    /// Lancer ou déposer un objet utilise un seul corps. Une mine peut avoir
    /// plus de formes que de places, mais ses formes de même matière se dessinent ensemble.
    fn rigid(
        renderer: &mut Renderer, vfs: &VirtualFileSystem, contents: &EsmContents,
        groups: Vec<Vec<&nif::NifSubMesh>>, room: usize,
    ) -> Option<((V, V), Vec<Skin>)> {
        if groups.is_empty() || room < groups.len() {
            return None;
        }
        let mut bounds = None;
        let mut skins = Vec::new();
        for group in groups {
            let material = &group[0].material;
            let (mut vertices, mut indices) = (Vec::new(), Vec::new());
            for sub in &group {
                sub.positions.iter().for_each(|&p| grown(&mut bounds, p));
                let base = vertices.len() as u32;
                vertices.extend(world::build_vertices_swaying(sub, Sway::None));
                indices.extend(sub.indices.iter().map(|&i| base + i));
            }
            skins.push(Skin {
                of: vec![0; vertices.len()],
                vertices,
                indices,
                texture: bust::texture(renderer, vfs, contents, material.diffuse.as_deref()),
                alpha_threshold: arsenal::threshold(material),
                flags: world::material_flags(material),
                opacity: world::material_opacity(material),
                emissive: world::material_emissive(material),
            });
        }
        Some((bounds?, skins))
    }

    /// Reste-t-il de quoi garder ce modèle sans rien balayer ?
    pub fn has_room(&self, model: &NifModel) -> bool {
        self.free.len() >= by_texture(model, false).len().max(1)
    }

    /// Pose un modèle qui doit rester : un objet jeté. Rend son corps, ou `None` s'il n'y a plus de place.
    #[allow(clippy::too_many_arguments)]
    pub fn keep(
        &mut self,
        renderer: &mut Renderer,
        vfs: &VirtualFileSystem,
        contents: &EsmContents,
        model: &NifModel,
        form: u32,
        at: Matrix,
        velocity: V,
    ) -> Option<u32> {
        let (bounds, skins) = Self::rigid(renderer, vfs, contents, by_texture(model, false), self.free.len())?;
        let piece = Piece { bounds, at, velocity, spin: [0.0; 3] };
        let motion = RigidBodyMotion { mass: 3.0, friction: 0.9, restitution: 0.1, ..loose() };
        let body = *self.launch(renderer, skins, vec![piece], motion)?.bodies.first()?;
        self.kept.push((form, body));
        Some(body)
    }

    /// Ce qui est gardé, et son corps.
    pub fn held(&self) -> &[(u32, u32)] {
        &self.kept
    }

    pub fn release(&mut self, renderer: &mut Renderer, form: u32) {
        if let Some(rank) = self.kept.iter().position(|&(other, _)| other == form) {
            let (_, body) = self.kept.remove(rank);
            if let Some(rank) = self.bursts.iter().position(|b| b.bodies.contains(&body)) {
                self.remove_burst(renderer, rank);
            }
        }
    }

    pub fn pose(&self, body: u32) -> Matrix {
        self.world.model_matrix(body)
    }

    /// Ce qui bouge encore : la chose, son corps, sa pose et son centre.
    pub fn rolling(&self) -> Vec<(u32, u32, Matrix, V)> {
        let awake = self.kept.iter().filter(|&&(_, body)| self.world.is_awake(body));
        awake.map(|&(form, body)| (form, body, self.world.model_matrix(body), self.world.bounding_sphere(body).0)).collect()
    }

    /// Après un changement de lieu, un autre corps peut déjà porter le même numéro.
    fn charge_rank(&self, body: &Arc<u32>) -> Option<usize> {
        self.bursts.iter().position(|b| b.charge.as_ptr() == Arc::as_ptr(body))
    }

    pub fn whereabouts(&self, body: &Arc<u32>) -> Option<V> {
        self.charge_rank(body).map(|_| self.world.bounding_sphere(**body).0)
    }

    /// Sa vitesse, s'il est encore là.
    pub fn velocity(&self, body: &Arc<u32>) -> Option<V> {
        self.charge_rank(body).map(|_| self.world.velocity(**body))
    }

    /// Fait disparaître un morceau lancé : la grenade a éclaté.
    pub fn vanish(&mut self, renderer: &mut Renderer, body: &Arc<u32>) {
        let Some(rank) = self.charge_rank(body) else { return };
        self.remove_burst(renderer, rank);
    }

    fn remove_burst(&mut self, renderer: &mut Renderer, rank: usize) {
        let Some(burst) = self.bursts.remove(rank) else { return };
        for shown in &burst.shown {
            renderer.fill_cast_slot(self.first + shown.slot, None);
            self.free.push(shown.slot);
        }
        burst.bodies.iter().for_each(|&body| self.world.discard(body));
    }

    fn launch(
        &mut self, renderer: &mut Renderer, skins: Vec<Skin>, pieces: Vec<Piece>, motion: RigidBodyMotion,
    ) -> Option<&mut Burst> {
        if pieces.is_empty() || skins.is_empty() || skins.len() > self.slots {
            return None;
        }
        let old = self.bursts.iter().map(|b| (&b.charge, b.shown.len()));
        for (removed, rank) in to_sweep(skins.len(), self.free.len(), old)?.into_iter().enumerate() {
            self.remove_burst(renderer, rank - removed);
        }
        let anchor = [pieces[0].at[3][0], pieces[0].at[3][1], pieces[0].at[3][2]];
        let bodies = pieces
            .iter()
            .map(|piece| {
                let body = self.world.add_at(&motion, piece.bounds, &piece.at);
                self.world.throw(body, piece.velocity, piece.spin);
                body
            })
            .collect();
        let mut burst = Burst { charge: Weak::new(), bodies, shown: Vec::new(), anchor, moving: true };
        for skin in skins {
            let Some(slot) = self.free.pop() else { break };
            let (vertices, sphere) = burst.posed(&self.world, &skin);
            let mut instance = shaders::create_instance_raw(anchor, [0.0; 3], 1.0, skin.alpha_threshold, skin.flags);
            instance.tint[3] = skin.opacity;
            instance.emissive = skin.emissive;
            renderer.fill_cast_slot(
                self.first + slot,
                Some(CastPart {
                    vertices: &vertices,
                    indices: &skin.indices,
                    texture: skin.texture.clone(),
                    two_sided: true,
                    instance,
                    sphere,
                    visible_to: SEEN,
                    fade_band: super::LOD_FADE_BAND,
                }),
            );
            burst.shown.push(Shown { slot, skin });
        }
        self.bursts.push_back(burst);
        self.bursts.back_mut()
    }

    /// Voir [`PhysicsWorld::bar`].
    pub fn bar(&mut self, sill: Option<crate::game::physics::Pane>) {
        self.world.bar(sill);
    }

    /// Fait tomber ce qui vole encore, et redessine ce qui a bougé.
    pub fn step(&mut self, renderer: &mut Renderer, dt: f32, walker: Walker, solid: &CollisionWorld, ground: Option<&HeightField>) {
        self.world.step(dt, walker, solid, ground);
        for burst in &mut self.bursts {
            let moving = burst.bodies.iter().any(|&body| self.world.is_awake(body));
            // Une fois de plus après l'arrêt : la dernière image doit être celle du repos.
            if !moving && !burst.moving {
                continue;
            }
            burst.moving = moving;
            for shown in &burst.shown {
                let (vertices, sphere) = burst.posed(&self.world, &shown.skin);
                renderer.reskin_cast(self.first + shown.slot, &vertices, sphere, None);
            }
        }
    }

    /// Balaie tout : une autre partie commence.
    pub fn clear(&mut self, renderer: &mut Renderer) {
        for shown in self.bursts.drain(..).flat_map(|burst| burst.shown) {
            renderer.fill_cast_slot(self.first + shown.slot, None);
            self.free.push(shown.slot);
        }
        self.world.clear();
        self.kept.clear();
    }
}

/// Les formes d'un modèle, par matière : un appel de dessin chacune.
fn by_texture(model: &NifModel, in_order: bool) -> Vec<Vec<&nif::NifSubMesh>> {
    fn key(s: &nif::NifSubMesh) -> (Option<&str>, u32, u32, u8, u32) {
        let m = &s.material;
        (m.diffuse.as_deref(), arsenal::threshold(m).to_bits(), world::material_flags(m), world::material_opacity(m), world::material_emissive(m).to_bits())
    }

    let mut groups: Vec<Vec<&nif::NifSubMesh>> = Vec::new();
    for sub in model.submeshes.iter().filter(|s| !s.dismember_cap && !s.indices.is_empty()) {
        // En vol, ne réunir que des formes contiguës, pour garder leur ordre.
        let n = if in_order { 1 } else { groups.len() };
        let material = key(sub);
        match groups.iter_mut().rev().take(n).find(|group| key(group[0]) == material) {
            Some(group) => group.push(sub),
            None => groups.push(vec![sub]),
        }
    }
    groups
}

/// Un corps libre ordinaire.
fn loose() -> RigidBodyMotion {
    RigidBodyMotion { mass: 1.0, friction: 0.5, restitution: 0.3, system: 4, dynamic: true }
}

impl Burst {
    /// Les sommets d'une forme là où sont ses morceaux, et la sphère qui les tient tous.
    fn posed(&self, world: &PhysicsWorld, skin: &Skin) -> (Vec<ModelVertex>, (V, f32)) {
        let mut models: Vec<Matrix> = self.bodies.iter().map(|&body| world.model_matrix(body)).collect();
        for m in &mut models {
            for k in 0..3 {
                m[3][k] -= self.anchor[k];
            }
        }
        let mut bounds = None;
        let vertices = skin
            .vertices
            .iter()
            .zip(&skin.of)
            .map(|(v, &piece)| {
                let m = &models[piece as usize];
                let position = placed(m, v.position);
                grown(&mut bounds, position);
                ModelVertex { position, normal: turned(m, v.normal), ..*v }
            })
            .collect();
        let (low, high) = bounds.unwrap_or_default();
        let centre = std::array::from_fn(|k| (low[k] + high[k]) * 0.5 + self.anchor[k]);
        (vertices, (centre, length(sub(high, low)) * 0.5 + 1.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Un tube de vingt pans, haut comme une bouteille.
    fn tube() -> (Vec<ModelVertex>, Vec<u32>) {
        let mut vertices = Vec::new();
        let mut indices = Vec::new();
        for k in 0..=20 {
            let (s, c) = (k as f32 * std::f32::consts::TAU / 20.0).sin_cos();
            for z in [0.0, 20.0] {
                vertices.push(ModelVertex { position: [3.0 * c, 3.0 * s, z], normal: [c, s, 0.0], uv: [0.0; 2], color: [255; 4] });
            }
        }
        for k in 0..20u32 {
            indices.extend([2 * k, 2 * k + 2, 2 * k + 1, 2 * k + 1, 2 * k + 2, 2 * k + 3]);
        }
        (vertices, indices)
    }

    fn area(vertices: &[ModelVertex], indices: &[u32]) -> f32 {
        indices
            .chunks_exact(3)
            .map(|t| {
                let [a, b, c] = [0, 1, 2].map(|k| vertices[t[k] as usize].position);
                let (u, v) = (sub(b, a), sub(c, a));
                0.5 * length([u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0]])
            })
            .sum()
    }

    #[test]
    fn flying_charges_keep_their_slots_until_the_last_owner_leaves() {
        let body = Arc::new(7);
        let charge = Arc::downgrade(&body);
        let shard = Weak::new();
        let sweep = |n| to_sweep(n, 1, [(&charge, 2), (&shard, 1), (&shard, 3)].into_iter());
        assert_eq!(sweep(1), Some(vec![]));
        assert_eq!(sweep(5), Some(vec![1, 2]));
        assert_eq!(sweep(6), None);
        drop(body);
        assert_eq!(sweep(3), Some(vec![0]));
        assert_eq!(sweep(8), None);
    }

    #[test]
    fn an_old_charge_cannot_remove_a_reused_body() {
        let previous = Arc::new(0);
        let current = Arc::new(0);
        let mut debris = Debris::default();
        debris.bursts.push_back(Burst {
            charge: Arc::downgrade(&current), bodies: vec![0], shown: Vec::new(), anchor: [0.; 3], moving: true,
        });
        assert_eq!(debris.charge_rank(&previous), None);
        assert_eq!(debris.charge_rank(&current.clone()), Some(0));
    }

    #[test]
    fn a_mine_can_have_more_shapes_than_slots() {
        let shape = nif::NifSubMesh { indices: vec![0, 1, 2], ..Default::default() };
        let mut model = NifModel { submeshes: vec![shape; 37], ..Default::default() };
        model.submeshes[12].material.alpha_threshold = Some(0.5);

        let counts = |in_order| by_texture(&model, in_order).iter().map(Vec::len).collect::<Vec<_>>();
        assert_eq!(counts(true), [12, 1, 24]);
        assert_eq!(counts(false), [36, 1]);
    }

    #[test]
    fn a_bottle_breaks_into_shards_that_keep_its_whole_surface() {
        let (vertices, indices) = tube();
        let before = area(&vertices, &indices);
        let (skins, bounds) = shattered(&[(vertices, indices)], SHARDS, 3);
        let (vertices, of, indices) = &skins[0];
        assert!((area(vertices, indices) - before).abs() < before * 1e-3);
        assert!(bounds.iter().flatten().count() >= SHARDS / 2, "des tessons, pas deux moitiés");
        // Aucun triangle n'est à cheval sur deux tessons, et aucun tesson n'est la bouteille.
        assert!(indices.chunks_exact(3).all(|t| of[t[0] as usize] == of[t[1] as usize] && of[t[0] as usize] == of[t[2] as usize]));
        assert!(bounds.iter().flatten().all(|(low, high)| high[2] - low[2] < 16.0));
    }

    #[test]
    fn two_breaks_of_the_same_bottle_differ_but_each_is_repeatable() {
        let cut = |salt| shattered(&[tube()], SHARDS, salt).1;
        assert_eq!(cut(5), cut(5));
        assert_ne!(cut(5), cut(6));
    }
}
