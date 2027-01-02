//! Effets brefs déclenchés par le jeu. Un impact garde son point, sa normale et
//! son âge. Recalculer les trajectoires à cet âge permet de rejouer le même tir
//! à 30 ou à 144 images/s et de prendre une capture sans avancer la simulation.
//! Ces effets ne remplacent pas les systèmes de particules des modèles NIF.

#[path = "tracks.rs"]
mod tracks;

use super::Renderer;
use super::blood::{self, Blood};
use crate::formats::esm::explosion::Look;
use super::camera::{
    Camera, FrameUniform, MAX_LIGHTS, vec3_cross as cross, vec3_dot as dot, vec3_normalize as unit,
};
use std::f32::consts::TAU;

type V = [f32; 3];
const UP: V = [0., 0., 1.];
// Un coup de fusil à pompe ne doit pas effacer immédiatement toutes les traces.
// Le tampon GPU peut contenir 64 explosions simultanées, le cas le plus chargé.
const MAX_EVENTS: usize = 64;
const CAPACITY: usize = MAX_EVENTS * 48 + blood::SPRITES + tracks::LIMIT;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    Dirt,
    Stone,
    Wood,
    Metal,
    Glass,
    Water,
    Blood,
    Muzzle,
    Explosion,
}

impl std::str::FromStr for Effect {
    type Err = String;
    fn from_str(tag: &str) -> Result<Self, String> {
        Ok(match tag.to_lowercase().as_str() {
            "terre" => Self::Dirt,
            "pierre" => Self::Stone,
            "bois" => Self::Wood,
            "métal" | "metal" => Self::Metal,
            "verre" => Self::Glass,
            "eau" => Self::Water,
            "sang" => Self::Blood,
            "canon" => Self::Muzzle,
            "explosion" => Self::Explosion,
            _ => return Err(format!("Effet inconnu « {tag} ».")),
        })
    }
}

impl From<u8> for Effect {
    /// Numéros de matière Havok du terrain. L'organique peut aussi être un arbuste.
    fn from(material: u8) -> Self {
        match material {
            0 | 10 | 19 => Self::Stone,
            3 => Self::Glass,
            5 | 11 | 13 | 15..=17 => Self::Metal,
            7 => Self::Blood,
            8 => Self::Water,
            9 | 12 => Self::Wood,
            _ => Self::Dirt,
        }
    }
}

#[derive(Clone, Copy)]
struct Event {
    kind: Effect,
    at: V,
    normal: V,
    age: f32,
    mark: bool,
    /// L'échelle d'une explosion, et de quoi elle est faite.
    size: f32,
    look: Look,
}

/// Le rayon d'une grenade à fragmentation, celle dont le dessin a la taille un.
const GRENADE: f32 = 900.;

impl Effect {
    pub fn duration_ms(self) -> u16 {
        match self {
            Effect::Muzzle => 240,
            Effect::Water => 780,
            Effect::Explosion => 2200,
            Effect::Blood | Effect::Glass => 650,
            _ => 8000,
        }
    }
}

impl Event {
    fn life(self) -> f32 {
        match self.kind {
            Effect::Metal | Effect::Dirt | Effect::Stone | Effect::Wood if !self.mark => 0.85,
            _ => f32::from(self.kind.duration_ms()) / 1000.,
        }
    }
}

fn along(p: V, d: V, t: f32) -> V {
    std::array::from_fn(|i| p[i] + d[i] * t)
}
fn scale(p: V, s: f32) -> V {
    p.map(|v| v * s)
}
fn basis(n: V) -> (V, V) {
    let x = unit(cross(n, if n[2].abs() > 0.95 { [1., 0., 0.] } else { UP }));
    (x, cross(n, x))
}

// Le fragment utilise les mêmes formes, dans le même ordre (effects.wgsl).
#[repr(u8)]
#[derive(Clone, Copy)]
pub(super) enum Shape {
    Smoke,
    Spark,
    Chip,
    Scar,
    Ring,
    Fire,
    Drop,
    /// Une goutte de sang, puis la tache qu'elle laisse : voir [`blood`].
    Blood,
    Stain,
    Sole,
    Barefoot,
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable, Debug, PartialEq)]
pub(super) struct Sprite {
    pub(super) centre: V,
    pub(super) u: V,
    pub(super) v: V,
    pub(super) tint: [f32; 4],
    pub(super) shape: f32,
    pub(super) seed: f32,
}

#[derive(Default)]
pub(super) struct Bursts {
    events: std::collections::VecDeque<Event>,
    sprites: Vec<Sprite>,
    pub(super) blood: Blood,
    tracks: tracks::Tracks,
}

impl Bursts {
    pub(super) fn clear(&mut self) {
        self.events.clear();
        self.sprites.clear();
        self.blood.clear();
        self.tracks.clear();
    }

    /// Le joueur passe une porte ouverte : tout reste où il le voyait.
    fn carry(&mut self, seam: &super::windows::Seam) {
        for event in &mut self.events {
            (event.at, event.normal) = (seam.carry(event.at), seam.outward(event.normal));
        }
        self.blood.carry(seam);
        self.tracks.carry(seam);
    }

    fn emit(&mut self, kind: Effect, at: V, normal: V, age: f32, mark: bool) {
        let norm = dot(normal, normal);
        if !at.iter().all(|v| v.is_finite()) || !norm.is_finite() || norm < 1e-10 {
            return;
        }
        let event = Event {
            kind,
            at,
            normal: unit(normal),
            age,
            mark,
            size: 1.,
            look: Look::Fire,
        };
        self.add(event);
    }

    fn add(&mut self, event: Event) {
        let age = event.age;
        if !(0.0..event.life()).contains(&age) {
            return;
        }
        if self.events.len() == MAX_EVENTS {
            self.events.pop_front();
        }
        self.events.push_back(event);
    }

    pub(super) fn advance(&mut self, dt: f32) {
        if dt.is_finite() && dt > 0. {
            self.blood.advance(dt);
            self.tracks.advance(dt);
            self.events.retain_mut(|e| {
                e.age += dt;
                e.age < e.life()
            });
        }
    }

    /// L'éclair éclaire aussi le mur voisin. Ne jamais retirer une lumière
    /// du décor pour lui faire une place dans la liste du shader.
    ///
    /// `through` : le lieu éclairé est celui que montre une porte ouverte, et les éclairs y sont portés.
    pub(super) fn light(&self, frame: &mut FrameUniform, through: Option<&super::windows::Seam>) {
        for e in self.events.iter().rev() {
            let (radius, power, duration) = match e.kind {
                Effect::Muzzle => (260., 4., 0.065),
                Effect::Explosion if e.look == Look::Smoke => continue,
                Effect::Explosion => (660. * e.size.sqrt(), 8. * e.size.sqrt(), 0.29 * e.size.sqrt()),
                _ => continue,
            };
            if e.age >= duration {
                continue;
            }
            let i = frame.light_count[0] as usize;
            if i >= MAX_LIGHTS {
                break;
            }
            let color = power * (1. - e.age / duration).powi(2);
            let [x, y, z] = through.map_or(e.at, |seam| seam.carry(e.at));
            frame.light_position[i] = [x, y, z, radius];
            let tone = match e.look {
                Look::Pulse => [0.3, 0.6, 1.],
                Look::Plasma => [0.25, 1., 0.35],
                _ => [1., 0.53, 0.16],
            };
            frame.light_color[i] = [color * tone[0], color * tone[1], color * tone[2], 2.];
            frame.light_count[0] += 1.0;
        }
    }

    fn prepare(&mut self, camera: &Camera) {
        self.sprites.clear();
        self.blood.sprites(camera, &mut self.sprites);
        self.tracks.sprites(camera, &mut self.sprites);
        if self.events.is_empty() && self.sprites.is_empty() {
            return;
        }
        let view = camera.screen_axes();
        let frustum = camera.frustum();
        for e in &self.events {
            // Les traces de balles durent huit secondes. Écarter celles
            // derrière soi avant de recalculer les trajectoires.
            let radius = match e.kind {
                Effect::Explosion => 800. * e.size,
                _ if e.age >= 0.85 => 6.,
                _ => 260.,
            };
            if frustum.intersects_sphere(e.at, radius) {
                e.draw(view, &mut self.sprites);
            }
        }
        // La couleur se mélange de l'arrière vers l'avant. Les transparences ne
        // doivent pas dépendre de l'ordre dans lequel les tirs ont été annoncés.
        let forward = camera.forward();
        let depth = |s: &Sprite| dot(s.centre, forward);
        self.sprites.sort_unstable_by(|a, b| {
            depth(b)
                .total_cmp(&depth(a))
                .then_with(|| a.shape.total_cmp(&b.shape))
                .then_with(|| a.seed.total_cmp(&b.seed))
        });
    }
}

impl Renderer {
    /// Le sang de l'endroit où l'on est.
    pub fn blood(&mut self) -> &mut Blood {
        &mut self.effects.bursts.blood
    }

    /// Coordonnées monde. La normale pointe hors de la matière, ou dans
    /// la direction du tir pour Muzzle. L'appel ne modifie ni la VM ni la visée.
    pub fn emit(&mut self, kind: Effect, point: V, normal: V) {
        self.emit_with_mark(kind, point, normal, true);
    }

    /// Sur un objet mobile, passer false pour projeter les éclats sans
    /// suspendre une trace dans le vide quand l'objet bouge ou disparaît.
    pub fn emit_with_mark(&mut self, kind: Effect, point: V, normal: V, mark: bool) {
        self.effects.bursts.emit(kind, point, normal, 0., mark);
        if kind == Effect::Water {
            self.stir(point, 11., 9.);
        }
    }

    /// Une explosion de ce rayon. Invisible, elle ne laisse rien à l'écran.
    pub fn explode(&mut self, at: V, radius: f32, look: Look) {
        if look == Look::Unseen || !at.iter().all(|v| v.is_finite()) {
            return;
        }
        let size = (radius / GRENADE).clamp(0.2, 3.);
        self.effects.bursts.add(Event { kind: Effect::Explosion, at, normal: UP, age: 0., mark: true, size, look });
    }

    /// La console peut regarder le résultat à un âge précis, sans avancer les
    /// autres effets, le jeu ou l'horloge du monde.
    pub fn preview_effect(&mut self, kind: Effect, age: f32) {
        let cam = self.camera();
        let d = cam.forward();
        let range = match kind {
            Effect::Muzzle => 68.,
            Effect::Explosion => 460.,
            _ => 180.,
        };
        let mut point = along(cam.position, d, range);
        if kind == Effect::Water {
            // Vue à l'horizontale, l'onde serait exactement sur la tranche.
            point[2] -= 36.;
        }
        let normal = match kind {
            Effect::Muzzle => d,
            Effect::Water | Effect::Explosion => UP,
            _ => scale(d, -1.0),
        };
        if age == 0.0 {
            self.emit(kind, point, normal);
        } else {
            self.effects.bursts.emit(kind, point, normal, age, true);
        }
    }
}

impl Event {
    fn draw(self, (right, up): (V, V), out: &mut Vec<Sprite>) {
        use Effect::*;
        let Self {
            kind,
            at,
            normal: n,
            age: t,
            mark,
            size: whole,
            look,
        } = self;
        let (x, y) = basis(n);
        // Même point, même gerbe. Aucune dépendance à l'ordre des tirs ni au
        // générateur du jeu. Ne pas sauter de tirage aléatoire selon l'âge.
        let mut seed = at
            .into_iter()
            .fold(0x9747_b28c_u32, |h, v| h.rotate_left(9) ^ v.to_bits());
        let mut random = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) as f32 / 16_777_216.
        };
        let radial = |angle: f32| {
            let (s, c) = (angle * TAU).sin_cos();
            along(scale(x, c), y, s)
        };
        let mut put = |shape: Shape, centre, u, v, rgb: V, a: f32, seed| {
            if a > 0. {
                out.push(Sprite {
                    centre,
                    u,
                    v,
                    tint: [rgb[0], rgb[1], rgb[2], a],
                    shape: shape as u8 as f32,
                    seed,
                });
            }
        };
        // Seules les traces sèches restent à leur place. Décaler le disque de
        // la paroi pour que son plan ne coïncide pas avec celui de la pierre.
        if mark && matches!(kind, Stone | Metal | Wood | Dirt) {
            let r = if kind == Dirt { 5. } else { 3.5 };
            put(
                Shape::Scar,
                along(at, n, 0.14),
                scale(x, r),
                scale(y, r),
                [0.055, 0.035, 0.022],
                (self.life() - t).min(0.9),
                random(),
            );
            if t >= 0.85 {
                return;
            }
        }
        if kind == Water || kind == Explosion {
            let a = if kind == Water { t / self.life() } else { t / 0.35 };
            let r = 3. + a * if kind == Water { 45. } else { 200. * whole };
            put(
                Shape::Ring,
                along(at, n, 0.45),
                scale(x, r),
                scale(y, r),
                if kind == Water {
                    [0.65, 0.85, 1.]
                } else {
                    match look {
                        Look::Pulse => [0.45, 0.75, 1.],
                        Look::Plasma => [0.45, 1., 0.5],
                        Look::Smoke => [0.35; 3],
                        _ => [1., 0.64, 0.38],
                    }
                },
                // Le rond lui-même est dans l'eau, voir `render::ripples` : il n'en reste que l'écume.
                (1. - a) * if kind == Water { 0.25 } else { 0.85 },
                0.,
            );
        }
        if kind == Muzzle {
            let a = t / 0.065;
            let r = 8. + 3. * a;
            put(
                Shape::Fire,
                along(at, n, 8. + a * 8.),
                scale(right, r),
                scale(up, r),
                [5., 2.3, 0.5],
                1. - a,
                random(),
            );
            // Quatre langues de flamme dans le cône du canon. Le côté
            // de chaque ruban reste perpendiculaire à la vue.
            for i in 0..4 {
                let axis = along(n, radial(i as f32 / 4. + 0.04), 0.65);
                let u = scale(axis, r * (0.9 + 0.5 * random()));
                let v = scale(unit(cross(u, cross(right, up))), 1.6);
                put(Shape::Spark, along(at, u, 1.), u, v, [4., 1.8, 0.22], 1. - a, random());
            }
        }
        // Les volutes dérivent vers le haut. Leur vitesse initiale décroît
        // rapidement. Le feu baisse avant que la fumée ne se disperse.
        let (clouds, duration, size, color) = match kind {
            Explosion => match look {
                Look::Pulse => (4, 0.9, 80. * whole, [0.3, 0.42, 0.6]),
                Look::Plasma => (7, 1.5, 80. * whole, [0.16, 0.42, 0.16]),
                Look::Smoke => (9, 2.2, 80. * whole, [0.5, 0.49, 0.46]),
                _ => (9, 2.2, 80. * whole, [0.14, 0.11, 0.095]),
            },
            Dirt => (6, 0.85, 14., [0.63, 0.43, 0.24]),
            Stone => (5, 0.66, 10., [0.57, 0.54, 0.48]),
            Wood => (3, 0.54, 8., [0.54, 0.34, 0.15]),
            Muzzle => (3, 0.24, 5., [0.51, 0.49, 0.44]),
            Metal => (2, 0.45, 6., [0.38, 0.36, 0.35]),
            _ => (0, 1., 0., [0.; 3]),
        };
        let a = t / duration;
        for _ in 0..clouds {
            let drift = along(scale(radial(random()), random()), n, 0.15 + random() * 0.65);
            let centre = along(along(at, drift, size * (0.25 + 1.8 * a.sqrt())), UP, size * a * a * 1.4);
            let r = size * (0.32 + a.sqrt()) * (0.75 + 0.65 * random());
            let noise = random();
            put(
                Shape::Smoke,
                centre,
                scale(right, r),
                scale(up, r),
                color,
                (if kind == Explosion { 0.85 } else { 0.56 }) * (1. - a),
                noise,
            );
            if kind == Explosion && look != Look::Smoke {
                let hot = 1. - t / (0.22 + random() * 0.38);
                put(
                    Shape::Fire,
                    centre,
                    scale(right, r * 1.23),
                    scale(up, r * 1.23),
                    match look {
                        Look::Pulse => [0.3, 0.7 + 0.5 * hot, 2.6],
                        Look::Plasma => [0.2, 2.2, 0.35 + 0.3 * hot],
                        _ => [2.5, 0.12 + 0.38 * hot, 0.014],
                    },
                    hot,
                    noise,
                );
            }
        }
        // Trajectoires balistiques en unités du monde. Le grand axe suit la
        // vitesse projetée à l'écran, même si le tir est vu de profil.
        let (shape, count, rgb, speed, width, trail, lifetime) = match kind {
            Metal => (Shape::Spark, 18, [5.6, 2.3, 0.27], 310., 0.55, 0.023, 0.41),
            Explosion => {
                let rgb = match look {
                    Look::Pulse => [1.2, 3., 6.],
                    Look::Plasma => [0.9, 6., 1.2],
                    _ => [6., 1.8, 0.13],
                };
                (Shape::Spark, if look == Look::Smoke { 0 } else { 26 }, rgb, 440. * whole.sqrt(), 1.5 * whole.sqrt(), 0.035, 0.93)
            }
            Muzzle => (Shape::Spark, 6, [6., 2.6, 0.42], 180., 0.32, 0.012, 0.10),
            Water => (Shape::Drop, 23, [0.60, 0.82, 1.], 215., 1.21, 0.011, 0.67),
            Blood => (Shape::Drop, 16, [0.48, 0.009, 0.004], 152., 1.35, 0.012, 0.65),
            Glass => (Shape::Chip, 13, [0.67, 0.91, 1.], 158., 1.23, 0.01, 0.65),
            Wood => (Shape::Chip, 12, [0.49, 0.25, 0.075], 160., 0.71, 0.021, 0.48),
            Stone => (Shape::Chip, 9, [0.29, 0.27, 0.23], 120., 1.18, 0.004, 0.45),
            Dirt => (Shape::Chip, 9, [0.25, 0.15, 0.06], 90., 0.85, 0.005, 0.34),
        };
        if t >= lifetime {
            return;
        }
        for _ in 0..count {
            let lateral = scale(radial(random()), if kind == Water { 0.42 } else { 1. });
            let velocity = scale(along(lateral, n, 0.28 + random()), speed * (0.35 + 0.65 * random()));
            let length = lifetime * (0.5 + 0.5 * random());
            let w = width * (0.42 + 0.84 * random());
            let grain = random();
            let offset = along(scale(velocity, t), UP, -343. * t * t);
            if t >= length || dot(offset, n) < 0. {
                continue;
            }
            let v = along(velocity, UP, -686. * t);
            let (dx, dy) = (dot(v, right), dot(v, up));
            let mag = dx.hypot(dy);
            let (cos, sin) = if mag < 1e-5 { (1., 0.) } else { (dx / mag, dy / mag) };
            let u = scale(along(scale(right, cos), up, sin), w + mag * trail);
            let side = scale(along(scale(right, -sin), up, cos), w);
            put(
                shape,
                along(at, offset, 1.),
                u,
                side,
                scale(rgb, 0.62 + 0.76 * grain),
                (2. - 2. * t / length).min(1.),
                grain,
            );
        }
    }
}

/// Un tampon de taille fixe, une seule soumission pour toutes les gerbes.
pub(super) struct Effects {
    pub(super) bursts: Bursts,
    pipeline: wgpu::RenderPipeline,
    buffer: wgpu::Buffer,
    pub(super) mist: blood::MistBuffers,
}

impl Effects {
    pub(super) fn new(device: &wgpu::Device, camera: &wgpu::BindGroupLayout) -> Self {
        let label = Some("Impacts");
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label,
            source: wgpu::ShaderSource::Wgsl(
                (super::shaders::frame_uniform() + &super::soil::height_shader() + include_str!("effects.wgsl")).into(),
            ),
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label,
            bind_group_layouts: &[Some(camera)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label,
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: size_of::<Sprite>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![0=>Float32x3,1=>Float32x3,2=>Float32x3,3=>Float32x4,4=>Float32,5=>Float32]
                })],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &super::scene_targets(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING, false)
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: super::DEPTH_FORMAT,
                depth_write_enabled: Some(false),
                depth_compare: Some(wgpu::CompareFunction::LessEqual),
                stencil:wgpu::StencilState::default(),
                bias:wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label,
            size: (CAPACITY * size_of::<Sprite>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            bursts: Bursts::default(),
            pipeline,
            buffer,
            mist: blood::MistBuffers::new(device),
        }
    }

    pub(super) fn prepare(&mut self, camera: &Camera, queue: &wgpu::Queue) {
        self.bursts.prepare(camera);
        self.mist.prepare(&mut self.bursts.blood, camera, queue);
        let sprites = &self.bursts.sprites;
        if !sprites.is_empty() {
            queue.write_buffer(&self.buffer, 0, bytemuck::cast_slice(sprites));
        }
    }

    pub(super) fn carry(&mut self, seam: &super::windows::Seam) {
        self.bursts.carry(seam);
    }

    /// Y a-t-il quelque chose à montrer à cette image ?
    pub(super) fn any(&self) -> bool {
        !self.bursts.sprites.is_empty()
    }

    pub(super) fn draw<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        camera: &'a wgpu::BindGroup,
        stats: &mut super::FrameStats,
    ) {
        let count = self.bursts.sprites.len() as u32;
        if count == 0 {
            return;
        }
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, camera, &[]);
        pass.set_vertex_buffer(0, self.buffer.slice(..));
        pass.draw(0..6, 0..count);
        stats.draw_calls += 1;
        stats.triangles += 2 * count;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Effect::*;

    const KINDS: [Effect; 9] = [Dirt, Stone, Wood, Metal, Glass, Water, Blood, Muzzle, Explosion];

    fn camera() -> Camera {
        let mut cam = Camera::spawn([0., 0., 32.], 16. / 9., 4096.);
        cam.yaw = 0.;
        cam.pitch = 0.;
        cam
    }

    #[test]
    fn material_follows_the_ground_table() {
        for (tag, effect) in [
            (0, Stone),
            (3, Glass),
            (7, Blood),
            (8, Water),
            (12, Wood),
            (16, Metal),
            (19, Stone),
            (255, Dirt),
        ] {
            assert_eq!(Effect::from(tag), effect);
        }
    }

    #[test]
    fn a_still_frame_replays_the_same_impact() {
        let mut live = Bursts::default();
        let mut preview = Bursts::default();
        for k in KINDS {
            live.emit(k, [40., 0., 0.], UP, 0., true);
            preview.emit(k, [40., 0., 0.], UP, 0.125, true);
        }
        for _ in 0..8 {
            live.advance(1. / 64.);
        }
        live.prepare(&camera());
        preview.prepare(&camera());
        assert!(!live.sprites.is_empty());
        assert_eq!(live.sprites, preview.sprites);
        live.advance(0.);
        live.prepare(&camera());
        assert_eq!(live.sprites, preview.sprites);
        live.advance(8.);
        live.prepare(&camera());
        assert!(live.sprites.is_empty() && live.events.is_empty());
    }

    #[test]
    fn only_a_mark_remains_parallel_to_the_wall() {
        let mut b = Bursts::default();
        let at = [48., 7., 32.];
        let normal = [-2., -3., 1.];
        b.emit(Metal, at, normal, 0.05, true);
        b.prepare(&camera());
        assert!(b.sprites.iter().any(|s| s.shape == Shape::Spark as u8 as f32));
        b.advance(1.);
        b.prepare(&camera());
        assert_eq!(b.sprites.len(), 1);
        let mark = b.sprites[0];
        assert_eq!(mark.shape, Shape::Scar as u8 as f32);
        assert!(dot(mark.u, normal).abs() < 1e-4 && dot(mark.v, normal).abs() < 1e-4);
        assert!(dot(mark.centre, normal) > dot(at, normal));
        b.clear();
        b.prepare(&camera());
        assert!(b.sprites.is_empty());
    }

    #[test]
    fn moving_objects_leave_no_mark_in_midair() {
        let mut b = Bursts::default();
        b.emit(Wood, [48., 7., 32.], UP, 0.08, false);
        b.prepare(&camera());
        assert!(b.sprites.iter().any(|s| s.shape == Shape::Chip as u8 as f32));
        assert!(!b.sprites.iter().any(|s| s.shape == Shape::Scar as u8 as f32));
        b.advance(1.);
        assert!(b.events.is_empty());
    }

    #[test]
    fn splashes_do_not_fall_through_water() {
        let mut b = Bursts::default();
        b.emit(Water, [120., 0., 5.], UP, 0., true);
        for _ in 0..45 {
            b.prepare(&camera());
            assert!(b.sprites.iter().any(|s| s.shape == Shape::Ring as u8 as f32));
            assert!(b.sprites.iter().all(|s| s.centre[2] >= 5.));
            b.advance(1. / 60.);
        }
    }

    #[test]
    fn a_flash_fades_without_stealing_a_scene_light() {
        let mut b = Bursts::default();
        b.emit(Muzzle, [12.; 3], UP, 0., true);
        b.emit(Explosion, [24.; 3], UP, 0., true);
        let mut f = FrameUniform::new();
        f.light_count[0] = (MAX_LIGHTS - 1) as f32;
        f.light_position[0] = [42.; 4];
        b.light(&mut f, None);
        assert_eq!(f.light_count[0], MAX_LIGHTS as f32);
        assert_eq!(f.light_position[0], [42.; 4]);
        assert_eq!(f.light_position[MAX_LIGHTS - 1][0], 24.);
        b.advance(0.1);
        let mut next = FrameUniform::new();
        b.light(&mut next, None);
        assert_eq!(next.light_count[0], 1.);
        assert!(next.light_color[0][0] < f.light_color[MAX_LIGHTS - 1][0]);
        b.advance(0.2);
        let mut end = FrameUniform::new();
        b.light(&mut end, None);
        assert_eq!(end.light_count[0], 0.);
    }

    #[test]
    fn invisible_surfaces_still_age() {
        let mut b = Bursts::default();
        b.emit(Metal, [-1024., 0., 32.], UP, 0., true);
        b.prepare(&camera());
        assert!(b.sprites.is_empty());
        b.advance(1.);
        let mut cam = camera();
        cam.yaw = std::f32::consts::PI;
        b.prepare(&cam);
        assert_eq!(b.sprites.len(), 1);
        assert_eq!(b.sprites[0].shape, Shape::Scar as u8 as f32);
    }

    #[test]
    fn bursts_fit_in_one_buffer_and_reject_invalid_impacts() {
        let mut b = Bursts::default();
        b.emit(Metal, [f32::NAN; 3], UP, 0., true);
        b.emit(Metal, [0.; 3], [0.; 3], 0., true);
        b.emit(Metal, [0.; 3], [f32::INFINITY; 3], 0., true);
        b.emit(Water, [0.; 3], UP, 1., true);
        assert!(b.events.is_empty());
        for k in KINDS {
            for i in 0..=MAX_EVENTS {
                b.emit(k, [i as f32, 0., 0.], UP, 0., true);
            }
            assert_eq!(b.events.len(), MAX_EVENTS);
            assert_eq!(b.events[0].at[0], 1.);
            b.prepare(&camera());
            assert!(!b.sprites.is_empty() && b.sprites.len() <= CAPACITY);
            assert!(
                b.sprites
                    .iter()
                    .all(|s| bytemuck::cast_ref::<Sprite, [f32; 15]>(s).iter().all(|v| v.is_finite()))
            );
        }
    }
}
