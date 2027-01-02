//! Le sang : la brume, les gouttes et les taches.
//!
//! Le jeu peint une gerbe de sang sur un carré. Ici elle se compose de trois choses, chacune à sa
//! façon : une **brume** en volume, que le regard traverse et que le soleil ombre comme il ombre une
//! fumée ([`super::puffs`]), des **gouttes** qui suivent chacune leur chute, et les **taches** qu'elles
//! laissent là où elles tombent.
//!
//! Où tombe une goutte se calcule une seule fois, quand elle part ([`Fall::trace`]) : sa trajectoire ne
//! dépend plus que de l'âge. Trois cents gouttes en l'air ne coûtent donc aucun rayon par image, et
//! une capture rejoue la même gerbe quel que soit le nombre d'images.

use std::collections::VecDeque;

use wgpu::util::DeviceExt;

use super::camera::{Camera, vec3_cross as cross, vec3_dot as dot, vec3_normalize as unit};
use super::effects::{Shape, Sprite};
use super::particles;
use super::puffs;
use super::shaders::{InstanceRaw, MATERIAL_PARTICLE};
use crate::game::collision::CollisionWorld;
use crate::game::terrain::HeightField;

type V = [f32; 3];

/// La pesanteur des gouttes : celle des objets libres.
const GRAVITY: f32 = 686.0;
/// Une brume retombe à peine : ses gouttelettes sont trop fines.
const SETTLE: f32 = 70.0;
/// Freinage de la brume, par seconde : elle s'arrête en un tiers de seconde.
const DRAG: f32 = 4.5;
const MISTS: usize = 96;
const DROPS: usize = 640;
const STAINS: usize = 220;
/// Une tache reste deux minutes, puis s'efface en dix secondes.
const DRY: f32 = 120.0;
const FADE: f32 = 10.0;
/// Au-delà, ni goutte ni tache ne couvrirait un pixel.
const SEEN: f32 = 3_000.0;
/// Le nombre de rectangles qu'il peut ajouter à ceux des impacts.
pub(super) const SPRITES: usize = DROPS + STAINS;

/// Une goutte ne tombe pas plus longtemps que cela.
const LONGEST: f32 = 1.6;

/// La chute d'une goutte : d'où elle part, à quelle vitesse, et où elle s'arrête.
#[derive(Clone, Copy, Debug)]
pub struct Fall {
    from: V,
    velocity: V,
    /// Combien de temps elle vole, et la surface qu'elle rencontre : point et normale.
    time: f32,
    lands: Option<(V, V)>,
}

fn flight(from: V, velocity: V, t: f32) -> V {
    [from[0] + velocity[0] * t, from[1] + velocity[1] * t, from[2] + velocity[2] * t - 0.5 * GRAVITY * t * t]
}

impl Fall {
    pub fn trace(solid: &CollisionWorld, ground: Option<&HeightField>, from: V, velocity: V) -> Self {
        /// Des cordes de plus en plus longues : la goutte file droit au départ.
        const STEPS: [f32; 9] = [0.05, 0.12, 0.2, 0.3, 0.42, 0.58, 0.8, 1.1, LONGEST];
        let (mut at, mut then) = (from, 0.0);
        for t in STEPS {
            let next = flight(from, velocity, t);
            let way: V = std::array::from_fn(|k| next[k] - at[k]);
            let far = dot(way, way).sqrt();
            if far > 1e-3 {
                let way = way.map(|v| v / far);
                if let Some((hit, normal, _)) = solid.ray_surface(at, way, far, ground) {
                    let point = std::array::from_fn(|k| at[k] + way[k] * hit);
                    return Self { from, velocity, time: then + (t - then) * hit / far, lands: Some((point, normal)) };
                }
            }
            (at, then) = (next, t);
        }
        Self { from, velocity, time: LONGEST, lands: None }
    }

    /// La même chute, vue de l'autre côté d'une porte ouverte.
    pub fn carried(mut self, seam: &super::windows::Seam) -> Self {
        (self.from, self.velocity) = (seam.carry(self.from), seam.outward(self.velocity));
        self.lands = self.lands.map(|(at, normal)| (seam.carry(at), seam.outward(normal)));
        self
    }
}

struct Mist {
    at: V,
    velocity: V,
    /// Son rayon en naissant et en finissant.
    size: [f32; 2],
    color: V,
    opacity: f32,
    age: f32,
    life: f32,
    seed: f32,
}

struct Drop {
    fall: Fall,
    width: f32,
    /// Le rayon de la tache qu'elle laisse, ou zéro.
    stain: f32,
    color: V,
    age: f32,
    seed: f32,
}

struct Stain {
    at: V,
    normal: V,
    size: f32,
    /// Le temps qu'elle met à s'étaler.
    spread: f32,
    color: V,
    age: f32,
    seed: f32,
}

#[derive(Default)]
pub struct Blood {
    mists: Vec<Mist>,
    drops: Vec<Drop>,
    stains: VecDeque<Stain>,
    instances: Vec<InstanceRaw>,
}

impl Blood {
    pub(super) fn clear(&mut self) {
        self.mists.clear();
        self.drops.clear();
        self.stains.clear();
    }

    /// Le joueur passe une porte ouverte : ce qui vole et ce qui tache reste où il le voyait.
    pub(super) fn carry(&mut self, seam: &super::windows::Seam) {
        for mist in &mut self.mists {
            (mist.at, mist.velocity) = (seam.carry(mist.at), seam.outward(mist.velocity));
        }
        self.drops = std::mem::take(&mut self.drops).into_iter().map(|drop| Drop { fall: drop.fall.carried(seam), ..drop }).collect();
        for stain in &mut self.stains {
            (stain.at, stain.normal) = (seam.carry(stain.at), seam.outward(stain.normal));
        }
    }

    /// Une bouffée de gouttelettes. `size` : son rayon en naissant, puis en finissant.
    pub fn mist(&mut self, at: V, velocity: V, size: [f32; 2], color: V, opacity: f32, life: f32, seed: f32) {
        if self.mists.len() < MISTS && at.iter().chain(&velocity).all(|v| v.is_finite()) {
            self.mists.push(Mist { at, velocity, size, color, opacity, age: 0.0, life: life.max(0.05), seed });
        }
    }

    pub fn drop(&mut self, fall: Fall, width: f32, stain: f32, color: V, seed: f32) {
        if self.drops.len() < DROPS {
            self.drops.push(Drop { fall, width, stain, color, age: 0.0, seed });
        }
    }

    pub fn stain(&mut self, at: V, normal: V, size: f32, spread: f32, color: V, seed: f32) {
        if self.stains.len() == STAINS {
            self.stains.pop_front();
        }
        self.stains.push_back(Stain { at, normal: unit(normal), size, spread, color, age: 0.0, seed });
    }

    pub(super) fn advance(&mut self, dt: f32) {
        if !(dt.is_finite() && dt > 0.0) {
            return;
        }
        self.mists.retain_mut(|m| {
            m.age += dt;
            m.age < m.life
        });
        self.stains.iter_mut().for_each(|s| s.age += dt);
        self.stains.retain(|s| s.age < DRY + FADE);
        let mut landed = Vec::new();
        self.drops.retain_mut(|d| {
            d.age += dt;
            if d.age < d.fall.time {
                return true;
            }
            if let Some((at, normal)) = d.fall.lands.filter(|_| d.stain > 0.0) {
                landed.push((at, normal, d.stain, d.color, d.seed));
            }
            false
        });
        for (at, normal, size, color, seed) in landed {
            self.stain(at, normal, size, 0.12, color, seed);
        }
    }

    /// Les gouttes et les taches, avec les autres rectangles des effets.
    pub(super) fn sprites(&self, camera: &Camera, out: &mut Vec<Sprite>) {
        let eye = camera.position;
        let frustum = camera.frustum();
        let seen = |at: V, radius: f32| {
            let far: V = std::array::from_fn(|k| at[k] - eye[k]);
            dot(far, far) < SEEN * SEEN && frustum.intersects_sphere(at, radius)
        };
        let scale = |v: V, k: f32| v.map(|x| x * k);
        for s in self.stains.iter().filter(|s| seen(s.at, s.size * 1.5)) {
            let up = if s.normal[2].abs() > 0.95 { [1.0, 0.0, 0.0] } else { [0.0, 0.0, 1.0] };
            let x = unit(cross(s.normal, up));
            let y = cross(s.normal, x);
            let (sin, cos) = (s.seed * std::f32::consts::TAU).sin_cos();
            // Au mur, une tache coule : son grand axe reste vertical.
            let (sin, cos) = if s.normal[2].abs() < 0.7 { (0.0, 1.0) } else { (sin, cos) };
            let grown = s.size * (0.35 + 0.65 * (1.0 - (-3.0 * s.age / s.spread.max(0.01)).exp()));
            // Chacune un peu plus haut que la précédente : deux taches ne se disputent pas un pixel.
            let lift = 0.12 + 0.18 * s.seed;
            // Le sang brunit en séchant.
            let dried = (s.age / DRY).min(1.0);
            out.push(Sprite {
                centre: std::array::from_fn(|k| s.at[k] + s.normal[k] * lift),
                u: std::array::from_fn(|k| (x[k] * cos + y[k] * sin) * grown),
                v: std::array::from_fn(|k| (y[k] * cos - x[k] * sin) * grown),
                tint: [
                    s.color[0] * (1.0 - 0.45 * dried),
                    s.color[1] * (1.0 - 0.2 * dried),
                    s.color[2] * (1.0 - 0.4 * dried),
                    ((DRY + FADE - s.age) / FADE).clamp(0.0, 1.0),
                ],
                shape: Shape::Stain as u8 as f32,
                // La partie entière dit combien elle luit encore, mouillée.
                seed: s.seed.fract() + (8.0 * (1.0 - (s.age / 40.0).min(1.0))).floor(),
            });
        }
        let (right, up) = camera.screen_axes();
        for d in &self.drops {
            let at = flight(d.fall.from, d.fall.velocity, d.age);
            if !seen(at, 8.0) {
                continue;
            }
            let v = [d.fall.velocity[0], d.fall.velocity[1], d.fall.velocity[2] - GRAVITY * d.age];
            let far = (0..3).map(|k| (at[k] - eye[k]).powi(2)).sum::<f32>().sqrt();
            let (dx, dy) = (dot(v, right), dot(v, up));
            let mag = dx.hypot(dy);
            let (cos, sin) = if mag < 1e-3 { (1.0, 0.0) } else { (dx / mag, dy / mag) };
            let axis: V = std::array::from_fn(|k| right[k] * cos + up[k] * sin);
            let side: V = std::array::from_fn(|k| up[k] * cos - right[k] * sin);
            out.push(Sprite {
                centre: at,
                // Le filé d'une pose au centième, de part et d'autre du centre.
                u: scale(axis, d.width * (1.0 + (mag * 0.005 / d.width).min(3.0))),
                v: scale(side, d.width),
                // Contre l'œil, une goutte couvrirait le quart de l'écran.
                tint: [d.color[0], d.color[1], d.color[2], (d.age / 0.02).min(1.0) * ((far - 25.0) / 45.0).clamp(0.0, 1.0)],
                shape: Shape::Blood as u8 as f32,
                seed: d.seed,
            });
        }
    }

    fn mists(&mut self, camera: &Camera) -> &[InstanceRaw] {
        self.instances.clear();
        let frustum = camera.frustum();
        let mut order: Vec<(f32, InstanceRaw)> = Vec::with_capacity(self.mists.len());
        for m in &self.mists {
            let t = m.age / m.life;
            let glide = (1.0 - (-DRAG * m.age).exp()) / DRAG;
            let at: V = std::array::from_fn(|k| {
                m.at[k] + m.velocity[k] * glide - if k == 2 { 0.5 * SETTLE * m.age * m.age } else { 0.0 }
            });
            // Elle éclate, puis se dilate de moins en moins vite.
            let radius = m.size[0] + (m.size[1] - m.size[0]) * (1.0 - (1.0 - t).powi(3));
            if !frustum.intersects_sphere(at, radius) {
                continue;
            }
            let shown = m.opacity * (m.age / 0.03).min(1.0) * (1.0 - t).powf(1.3);
            let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
            let tint = [byte(m.color[0]), byte(m.color[1]), byte(m.color[2]), byte(shown)];
            let away: V = std::array::from_fn(|k| at[k] - camera.position[k]);
            let flags = puffs::VOLUME | MATERIAL_PARTICLE;
            order.push((dot(away, away), puffs::quad(at, radius * 1.08, at, radius, [t * 0.8, m.seed], tint, flags)));
        }
        order.sort_by(|a, b| b.0.total_cmp(&a.0));
        self.instances.extend(order.into_iter().map(|(_, instance)| instance));
        &self.instances
    }
}

/// De quoi dessiner la brume : un carré, et une instance par bouffée.
pub(super) struct MistBuffers {
    vertices: wgpu::Buffer,
    indices: wgpu::Buffer,
    instances: wgpu::Buffer,
    count: u32,
}

impl MistBuffers {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        let (vertices, indices) = particles::quad_mesh();
        let filled = |contents: &[u8], usage| device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("Brume de sang"), contents, usage });
        Self {
            vertices: filled(bytemuck::cast_slice(&vertices), wgpu::BufferUsages::VERTEX),
            indices: filled(bytemuck::cast_slice(&indices), wgpu::BufferUsages::INDEX),
            instances: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Brume de sang"),
                size: (MISTS * size_of::<InstanceRaw>()) as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            count: 0,
        }
    }

    pub(super) fn prepare(&mut self, blood: &mut Blood, camera: &Camera, queue: &wgpu::Queue) {
        let instances = blood.mists(camera);
        self.count = instances.len() as u32;
        if self.count > 0 {
            queue.write_buffer(&self.instances, 0, bytemuck::cast_slice(instances));
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Le pipeline des bouffées et ses groupes sont déjà posés.
    pub(super) fn draw(&self, pass: &mut wgpu::RenderPass<'_>, stats: &mut super::FrameStats) {
        pass.set_vertex_buffer(0, self.vertices.slice(..));
        pass.set_vertex_buffer(1, self.instances.slice(..));
        pass.set_index_buffer(self.indices.slice(..), wgpu::IndexFormat::Uint32);
        pass.draw_indexed(0..6, 0, 0..self.count);
        stats.draw_calls += 1;
        stats.triangles += 2 * self.count;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn floor() -> CollisionWorld {
        let mut world = CollisionWorld::default();
        let corners = vec![[-500.0, -500.0, 0.0], [500.0, -500.0, 0.0], [500.0, 500.0, 0.0], [-500.0, 500.0, 0.0]];
        let shape = world.add_shape(&corners, &[[0, 1, 2], [0, 2, 3]]).unwrap();
        world.place(shape, [0.0; 3], [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]], 1.0);
        world
    }

    #[test]
    fn a_drop_stains_the_floor_where_its_fall_ends() {
        let fall = Fall::trace(&floor(), None, [0.0, 0.0, 100.0], [120.0, 0.0, 60.0]);
        let (at, normal) = fall.lands.expect("le sol est dessous");
        assert!(at[2].abs() < 0.1 && normal[2] > 0.9, "{at:?} {normal:?}");
        // La corde coupe un peu l'arc : à quelques unités du point exact.
        let exact = (60.0 + (3600.0f32 + 2.0 * GRAVITY * 100.0).sqrt()) / GRAVITY;
        assert!((at[0] - 120.0 * exact).abs() < 6.0, "{} contre {}", at[0], 120.0 * exact);

        let mut blood = Blood::default();
        blood.drop(fall, 1.0, 4.0, [0.2, 0.0, 0.0], 0.5);
        blood.advance(fall.time * 0.5);
        assert_eq!((blood.drops.len(), blood.stains.len()), (1, 0));
        blood.advance(fall.time);
        assert_eq!((blood.drops.len(), blood.stains.len()), (0, 1));
        blood.advance(DRY + FADE);
        assert!(blood.stains.is_empty());
    }

    #[test]
    fn a_drop_over_the_void_leaves_nothing() {
        let fall = Fall::trace(&CollisionWorld::default(), None, [0.0; 3], [0.0, 0.0, 10.0]);
        assert!(fall.lands.is_none() && fall.time == LONGEST);
    }
}
