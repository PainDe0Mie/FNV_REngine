//! Anticrénelage temporel : l'image se construit sur plusieurs images.
//!
//! # Le principe
//!
//! Un pixel ne regarde la scène qu'en son centre. Un câble de Goodsprings, un grillage, une touffe
//! de sauge y tombent ou n'y tombent pas, et la réponse change au moindre pas : c'est le
//! fourmillement. Ici la caméra se décale à chaque image d'une fraction de pixel, selon une suite
//! qui en couvre toute la surface, et l'image affichée est la moyenne de ce que les précédentes ont
//! vu. Le pixel finit par connaître la part exacte qu'un câble y occupe.
//!
//! # Retrouver un point d'une image à l'autre
//!
//! Moyenner suppose de savoir où était, à l'image d'avant, ce qu'on voit maintenant. Trois cas :
//!
//! * **le décor fixe** : la profondeur du pixel donne sa position, et la caméra d'avant la projette ;
//! * **les plantes** : elles ploient dans le shader, d'après l'heure seule. Le pixel retient sa prise
//!   au vent (`SceneOutput::surface`, troisième composante) et l'on refait le calcul à l'heure
//!   d'avant, sans redessiner un brin d'herbe ;
//! * **ce qui bouge de soi-même** — habitants, bras du joueur, objets lancés, portes, drapeaux :
//!   aucune formule ne le dit. On garde les sommets et les matrices de l'image précédente, et une
//!   passe redessine ces seuls lots pour écrire leur déplacement. Une poignée d'appels de dessin.
//!
//! Tout est calculé **relativement à l'œil**. Les coordonnées de la Mojave dépassent cent mille
//! unités, où un `f32` ne distingue plus que le centième : c'est déjà un dixième de pixel sur un mur
//! proche, et une image immobile se flouterait toute seule.
//!
//! # Ne pas croire le passé
//!
//! Un mur que découvre un passant n'a pas d'historique. Plutôt que de le deviner, on ramène
//! l'historique dans la plage de couleurs des neuf pixels voisins : ce qui n'a plus rien à voir avec
//! ce qu'on a sous les yeux ne laisse pas de traînée.

use super::camera::{Camera, Mat4, mat4_mul};
use super::shaders::{self, ModelVertex};
use super::{DrawGroup, Renderer, SCENE_FORMAT, Scale, Targets, fsr3};
use std::cell::Cell;
use std::collections::HashMap;

const MOTION_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rg16Float;

/// Longueur de la suite de décalages. Seize positions quadrillent le pixel au quart ; davantage
/// demanderait à l'historique une mémoire plus longue que celle qu'on lui laisse.
const PHASES: u32 = 16;

/// Au-delà de ce déplacement en une image, la caméra n'a pas marché : elle a été posée ailleurs.
const CUT: f32 = 300.0;

/// Au-delà, le mouvement propre d'un objet couvre trop peu de pixels pour qu'on le redessine.
const REACH: f32 = 9000.0;

/// Échelle, anticrénelage temporel et FSR 3 pour une image fixe. Les vignettes
/// se font en une passe : sans autre image à moyenner, viser le centre du pixel.
pub(super) fn for_still(width: u32, settings: (Scale, bool, bool)) -> (Scale, bool, bool) {
    let (scale, enabled, _) = settings;
    if enabled && width >= 640 { settings } else { (scale.without_memory(), false, false) }
}

/// Seule la dernière phase produit une image. Sans historique elle doit aussi être la première.
pub(super) fn still_phases(width: u32, height: u32, (scale, enabled, upscaling): (Scale, bool, bool)) -> u32 {
    if !enabled {
        return 1;
    }
    // Un tour de décalages laisse encore les câbles en pointillés dans la grille de FSR 3.
    if upscaling { 2 * fsr3::phases(scale.size(width, height).0, width) } else { PHASES }
}

/// La suite de Halton : des points bien répartis quel que soit le moment où on l'arrête.
fn halton(mut index: u32, base: u32) -> f32 {
    let (mut value, mut part) = (0.0, 1.0);
    while index > 0 {
        part /= base as f32;
        value += part * (index % base) as f32;
        index /= base;
    }
    value
}

/// Le décalage d'une phase, en pixels, dans [-0,5, 0,5[.
fn offset(phase: u32) -> [f32; 2] {
    let n = phase + 1;
    [halton(n, 2) - 0.5, halton(n, 3) - 0.5]
}

/// Ce qu'il faut retenir d'une image pour la suivante.
#[derive(Clone, Copy)]
struct Past {
    /// Projection et rotation, l'œil à l'origine.
    around: Mat4,
    eye: [f32; 3],
    forward: [f32; 3],
    place: u16,
    time: f32,
}

/// Images sans bouger au bout desquelles un corps rend ses anciens sommets. Il les reprend à son
/// premier mouvement.
const IDLE: u64 = 128;

/// Les sommets d'un lot à l'image d'avant.
struct Shape {
    before: wgpu::Buffer,
    model: Model,
    frame: u64,
}

/// Rend les sommets d'avant de ce qui ne bouge plus : un corps couché, ou resté dans un lieu qu'on a
/// quitté. Sept lieux visités en gardaient 230 Mio, qui ne servaient plus à rien.
fn shed(shapes: &mut HashMap<usize, Shape>, frame: u64) {
    if frame.is_multiple_of(IDLE) {
        shapes.retain(|_, shape| shape.frame + IDLE > frame);
    }
}

struct Draw {
    group: usize,
    deformed: bool,
    instances: std::ops::Range<u32>,
}

/// Matrice d'une instance, par colonnes.
type Model = [[f32; 4]; 4];

/// Matrices d'une instance, maintenant puis avant, relatives à l'œil actuel.
type Pair = [Model; 2];

pub(super) struct Temporal {
    layout: wgpu::BindGroupLayout,
    resolve: wgpu::RenderPipeline,
    motion_layout: wgpu::BindGroupLayout,
    motion: wgpu::RenderPipeline,
    /// Écrit les entrées de FSR 3 : mouvement de chaque pixel et masque.
    travel: wgpu::RenderPipeline,
    pub enabled: bool,
    /// FSR 3 fait l'accumulation à la place de `fs_resolve`.
    pub upscaling: bool,
    /// Longueur de la suite de décalages, et finesse de lecture des textures qu'elle permet.
    phases: u32,
    finer: f32,
    frame: u64,
    past: Option<Past>,
    /// Décalage de l'image en cours, en coordonnées d'écran normalisées. Nul quand rien n'accumule.
    jitter: [f32; 2],
    /// 0 = éteint, 1 = sans passé utilisable, 2 = avec.
    state: f32,
    shapes: HashMap<usize, Shape>,
    bodies: HashMap<(usize, usize), Model>,
    pairs: wgpu::Buffer,
    draws: Vec<Draw>,
}

/// Les cibles qui n'existent que si l'anticrénelage est allumé : 28 octets par pixel.
pub(super) struct History {
    /// L'image composée de cette phase, avant accumulation.
    pub fresh: wgpu::TextureView,
    motion: wgpu::TextureView,
    motion_bind: wgpu::BindGroup,
    kept: [wgpu::Texture; 2],
    views: [wgpu::TextureView; 2],
    binds: [wgpu::BindGroup; 2],
    turn: Cell<usize>,
    /// Les cibles de FSR 3, s'il est choisi.
    pub upscaled: Option<fsr3::Upscaled>,
}

impl Temporal {
    pub fn new(device: &wgpu::Device, frame_layout: &wgpu::BindGroupLayout) -> Self {
        let read = |binding: u32, sample_type| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture { sample_type, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
            count: None,
        };
        let depth = wgpu::TextureSampleType::Depth;
        let color = |filterable| wgpu::TextureSampleType::Float { filterable };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Historique Layout"),
            entries: &[
                read(0, depth),
                read(1, color(false)),
                read(2, color(false)),
                read(3, color(false)),
                read(4, color(false)),
                read(5, color(false)),
                read(6, color(true)),
                wgpu::BindGroupLayoutEntry {
                    binding: 7,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let motion_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Mouvements Layout"),
            entries: &[read(0, depth)],
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Shader anticrénelage temporel"),
            source: wgpu::ShaderSource::Wgsl(shaders::temporal_shader().into()),
        });
        let position = |location| wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x3, offset: 0, shader_location: location };
        let (now, before) = ([position(0)], [position(1)]);
        let vertices = |attributes| wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<ModelVertex>() as u64,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes,
        };
        let pair = wgpu::vertex_attr_array![
            2 => Float32x4, 3 => Float32x4, 4 => Float32x4, 5 => Float32x4,
            6 => Float32x4, 7 => Float32x4, 8 => Float32x4, 9 => Float32x4
        ];
        let build = |label, group: &wgpu::BindGroupLayout, vertex, buffers: &[Option<wgpu::VertexBufferLayout>], fragment, format| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some(label),
                    bind_group_layouts: &[Some(frame_layout), Some(group)],
                    immediate_size: 0,
                })),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some(vertex),
                    compilation_options: Default::default(),
                    buffers,
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(fragment),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL })],
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let instances = wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<Pair>() as u64,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &pair,
        };
        let travel = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Mouvements complets"),
            layout: Some(&device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("Mouvements complets"),
                bind_group_layouts: &[Some(frame_layout), Some(&layout)],
                immediate_size: 0,
            })),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_travel"),
                compilation_options: Default::default(),
                targets: &[Some(MOTION_FORMAT.into()), Some(fsr3::MASK_FORMAT.into())],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        Self {
            travel,
            resolve: build("Anticrénelage temporel", &layout, "vs_main", &[], "fs_resolve", SCENE_FORMAT),
            motion: build(
                "Mouvements",
                &motion_layout,
                "vs_motion",
                &[Some(vertices(&now)), Some(vertices(&before)), Some(instances)],
                "fs_motion",
                MOTION_FORMAT,
            ),
            layout,
            motion_layout,
            enabled: true,
            upscaling: false,
            phases: PHASES,
            finer: 1.0,
            frame: 1,
            past: None,
            jitter: [0.0; 2],
            state: 0.0,
            shapes: HashMap::new(),
            bodies: HashMap::new(),
            pairs: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Mouvements"),
                size: 16 * std::mem::size_of::<Pair>() as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            draws: Vec::new(),
        }
    }

    /// Les lots viennent d'être renumérotés, ou jetés.
    pub fn forget(&mut self) {
        self.shapes.clear();
        self.bodies.clear();
        self.draws.clear();
    }

    /// Les cibles viennent d'être refaites : l'image suivante repart de rien.
    pub fn restart(&mut self) {
        self.past = None;
    }

    /// L'œil passe une porte ouverte : ce qu'on voyait se retrouve dans l'autre repère, au même endroit de
    /// l'image. Sans cela, le crénelage reviendrait d'un coup à chaque seuil.
    pub fn carry(&mut self, seam: &super::windows::Seam, place: u16) {
        let Some(past) = &mut self.past else { return };
        // Colonne par colonne : ce que devient chaque axe d'ici, vu du repère d'avant.
        let mut back = super::camera::mat4_identity();
        for axis in 0..3 {
            let mut one = [0.0; 3];
            one[axis] = 1.0;
            back[axis * 4..axis * 4 + 3].copy_from_slice(&seam.inward(one));
        }
        past.around = mat4_mul(&past.around, &back);
        past.eye = seam.carry(past.eye);
        past.forward = seam.outward(past.forward);
        past.place = place;
    }

    /// Rang de l'image, pour qui veut un hasard différent à chacune ; toujours le même si rien
    /// n'accumule, où un grain qui bouge se verrait.
    pub fn rank(&self) -> f32 {
        if self.enabled { (self.frame % 1024) as f32 } else { 0.0 }
    }

    /// Un emplacement change d'occupant : ses anciens sommets ne sont plus ceux du même corps.
    pub fn replaced(&mut self, group: usize) {
        self.shapes.remove(&group);
    }

    /// À appeler juste avant de réécrire les sommets d'un lot : met de côté ceux qu'on vient
    /// d'afficher. Plusieurs pas de simulation pour une seule image n'en gardent que le premier.
    pub(super) fn deforming(&mut self, device: &wgpu::Device, index: usize, vertices: &mut wgpu::Buffer, model: Model) {
        if !self.enabled {
            return;
        }
        let frame = self.frame;
        let shape = self.shapes.entry(index).or_insert_with(|| Shape { before: twin(device, vertices), model, frame: 0 });
        if shape.frame == frame {
            return;
        }
        if shape.before.size() != vertices.size() {
            shape.before = twin(device, vertices);
        }
        std::mem::swap(&mut shape.before, vertices);
        (shape.model, shape.frame) = (model, frame);
    }

    /// À appeler avant de déplacer une instance.
    pub fn moving(&mut self, group: usize, instance: usize, model: Model) {
        if self.enabled {
            self.bodies.entry((group, instance)).or_insert(model);
        }
    }

    /// Le décalage, la caméra d'avant et la phase, dans l'uniforme d'image.
    pub fn write(&self, uniform: &mut super::camera::FrameUniform, camera: &Camera) {
        uniform.around = camera.around();
        uniform.past = uniform.around;
        uniform.temporal = [self.jitter[0], self.jitter[1], uniform.camera_pos[3], self.state];
        if self.state == 0.0 {
            return;
        }
        uniform.phase[0] = (self.frame % u64::from(self.phases)) as f32;
        uniform.menu[1] = self.finer;
        uniform.menu[2] = f32::from(self.upscaling);
        for column in uniform.view_proj.chunks_exact_mut(4) {
            column[0] += self.jitter[0] * column[3];
            column[1] += self.jitter[1] * column[3];
        }
        if let Some(past) = self.past.filter(|_| self.state > 1.0) {
            let mut shift = super::camera::mat4_identity();
            for (axis, value) in shift[12..15].iter_mut().enumerate() {
                *value = camera.position[axis] - past.eye[axis];
            }
            uniform.past = mat4_mul(&past.around, &shift);
            uniform.temporal[2] = past.time;
        }
    }

    fn draws<'a>(&'a self, groups: &'a [DrawGroup]) -> impl Iterator<Item = (&'a Draw, &'a DrawGroup)> {
        self.draws.iter().filter_map(|draw| Some((draw, groups.get(draw.group)?)))
    }
}

/// Un tampon de sommets de la même taille. Son contenu est indifférent : il va être réécrit.
fn twin(device: &wgpu::Device, like: &wgpu::Buffer) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("Sommets d'avant"),
        size: like.size(),
        usage: like.usage(),
        mapped_at_creation: false,
    })
}

/// Une matrice dont l'origine est l'œil.
fn seen_from(eye: [f32; 3], model: &Model) -> Model {
    let mut out = *model;
    for axis in 0..3 {
        out[3][axis] -= eye[axis];
    }
    out
}

impl History {
    /// `views` : profondeur, surfaces, scène, fond opaque.
    /// `output` : la taille de l'écran, si FSR 3 doit y mener.
    pub fn new(
        device: &wgpu::Device, temporal: &Temporal, views: [&wgpu::TextureView; 4], sampler: &wgpu::Sampler,
        size: wgpu::Extent3d, output: Option<(u32, u32)>,
    ) -> Self {
        let make = |label, format, more| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | more,
                view_formats: &[],
            })
        };
        let none = wgpu::TextureUsages::empty();
        let view = |texture: &wgpu::Texture| texture.create_view(&Default::default());
        let fresh = view(&make("Image de la phase", SCENE_FORMAT, none));
        let motion = view(&make("Mouvements", MOTION_FORMAT, none));
        let kept = ["Historique A", "Historique B"].map(|label| make(label, SCENE_FORMAT, wgpu::TextureUsages::COPY_SRC));
        let kept_views = [view(&kept[0]), view(&kept[1])];
        let [depth, surface, scene, ground] = views;
        let binds = [1, 0].map(|other: usize| {
            let list = [depth, surface, &motion, &fresh, scene, ground, &kept_views[other]];
            let mut entries: Vec<_> = list
                .iter()
                .enumerate()
                .map(|(i, view)| wgpu::BindGroupEntry { binding: i as u32, resource: wgpu::BindingResource::TextureView(view) })
                .collect();
            entries.push(wgpu::BindGroupEntry { binding: 7, resource: wgpu::BindingResource::Sampler(sampler) });
            device.create_bind_group(&wgpu::BindGroupDescriptor { label: Some("Historique"), layout: &temporal.layout, entries: &entries })
        });
        let motion_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Mouvements"),
            layout: &temporal.motion_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(depth) }],
        });
        let upscaled = output.map(|output| fsr3::Upscaled::new(device, size, output, MOTION_FORMAT));
        Self { fresh, motion, motion_bind, kept, views: kept_views, binds, turn: Cell::new(0), upscaled }
    }
}

impl Renderer {
    /// Choisit le décalage de l'image qui vient et dit si l'historique peut servir. `output` est
    /// la taille de sortie, avant réduction.
    pub(super) fn begin_phase(&mut self, output: (u32, u32), fresh_start: bool) {
        let size = self.scale.size(output.0, output.1);
        self.height_drawn = size.1;
        let (here, camera) = (self.here, &self.camera);
        let temporal = &mut self.temporal;
        if !temporal.enabled {
            (temporal.jitter, temporal.state) = ([0.0; 2], 0.0);
            return;
        }
        temporal.phases = if temporal.upscaling { fsr3::phases(size.0, output.0) } else { PHASES };
        // Un demi-niveau de détail plus fin sous l'anticrénelage. FSR 3 rend en plus la finesse que
        // l'image réduite n'a pas. AMD conseille un niveau entier : mesuré à 67 % à Goodsprings, le
        // sol scintille alors davantage et l'image s'éloigne de celle à 100 % (3,88 contre 3,46).
        temporal.finer = 0.7071 * if temporal.upscaling { size.0 as f32 / output.0.max(1) as f32 } else { 1.0 };
        let [x, y] = offset((temporal.frame % u64::from(temporal.phases)) as u32);
        temporal.jitter = [2.0 * x / size.0 as f32, 2.0 * y / size.1 as f32];
        let forward = camera.forward();
        let follows = temporal.past.is_some_and(|past| {
            past.place == here
                && super::distance2(past.eye, camera.position) < CUT * CUT
                && super::camera::vec3_dot(past.forward, forward) > 0.3
        });
        temporal.state = if follows && !fresh_start { 2.0 } else { 1.0 };
    }

    /// L'image est soumise : elle devient le passé de la suivante.
    pub(super) fn end_phase(&mut self) {
        self.temporal.frame += 1;
        shed(&mut self.temporal.shapes, self.temporal.frame);
        self.temporal.bodies.clear();
        self.temporal.past = self.temporal.enabled.then(|| Past {
            around: self.camera.around(),
            eye: self.camera.position,
            forward: self.camera.forward(),
            place: self.here,
            time: self.elapsed,
        });
    }

    /// Hors de la partie : une vignette ne doit pas laisser son cadrage à l'image suivante.
    pub(super) fn apart<T>(&mut self, draw: impl FnOnce(&mut Self) -> T) -> T {
        // La capture a ses propres cibles. Ses phases ne doivent ni avancer
        // la suite des décalages du jeu ni oublier les mouvements déjà notés.
        let t = &mut self.temporal;
        let (past, bodies) = (t.past.take(), std::mem::take(&mut t.bodies));
        let phase = (t.frame, t.phases, t.jitter, t.state, t.finer);
        let result = draw(self);
        let t = &mut self.temporal;
        (t.frame, t.phases, t.jitter, t.state, t.finer) = phase;
        (t.past, t.bodies) = (past, bodies);
        result
    }

    /// Liste ce qui a bougé de soi-même parmi les lots visibles.
    pub(super) fn gather_motion(&mut self) {
        let eye = self.camera.position;
        let temporal = &mut self.temporal;
        temporal.draws.clear();
        if temporal.state < 2.0 {
            return;
        }
        let near = |sphere: &([f32; 3], f32)| sphere.1 > 0.0 && super::distance2(sphere.0, eye) < (REACH + sphere.1).powi(2);
        let mut pairs: Vec<Pair> = Vec::new();
        for (&index, shape) in &temporal.shapes {
            let Some(group) = self.groups.get(index).filter(|g| shape.frame == temporal.frame && !g.ranges[0].is_empty()) else {
                continue;
            };
            let start = pairs.len() as u32;
            for (instance, sphere) in group.instances[..group.active].iter().zip(&group.instance_spheres) {
                if near(sphere) {
                    let before = if group.cast.is_some() { &shape.model } else { &instance.model_matrix };
                    pairs.push([seen_from(eye, &instance.model_matrix), seen_from(eye, before)]);
                }
            }
            if pairs.len() as u32 > start {
                temporal.draws.push(Draw { group: index, deformed: true, instances: start..pairs.len() as u32 });
            }
        }
        for (&(index, instance), before) in &temporal.bodies {
            let Some(group) = self.groups.get(index).filter(|g| !g.ranges[0].is_empty() && g.layer.writes_depth()) else { continue };
            let Some((now, sphere)) = group.instances.get(instance).zip(group.instance_spheres.get(instance)) else { continue };
            if now.model_matrix == *before || !near(sphere) {
                continue;
            }
            let start = pairs.len() as u32;
            pairs.push([seen_from(eye, &now.model_matrix), seen_from(eye, before)]);
            temporal.draws.push(Draw { group: index, deformed: false, instances: start..start + 1 });
        }
        if !pairs.is_empty() {
            let usage = wgpu::BufferUsages::VERTEX;
            Self::write_growing(&self.device, &self.queue, &mut temporal.pairs, "Mouvements", usage, bytemuck::cast_slice(&pairs));
        }
    }

    /// Les mouvements, puis l'accumulation, dont le résultat remplace `Targets::image`.
    pub(super) fn accumulate(&self, encoder: &mut wgpu::CommandEncoder, targets: &Targets, history: &History) -> u32 {
        let temporal = &self.temporal;
        let mut calls = 1;
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Mouvements"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &history.motion,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color { r: 16.0, g: 16.0, b: 0.0, a: 0.0 }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            occlusion_query_set: None,
            multiview_mask: None,
            timestamp_writes: None,
        });
        if !temporal.draws.is_empty() {
            pass.set_pipeline(&temporal.motion);
            pass.set_bind_group(0, &self.camera_bind_group, &[]);
            pass.set_bind_group(1, &history.motion_bind, &[]);
            pass.set_vertex_buffer(2, temporal.pairs.slice(..));
            for (draw, group) in temporal.draws(&self.groups) {
                let before = match temporal.shapes.get(&draw.group).filter(|_| draw.deformed) {
                    Some(shape) => shape.before.slice(..),
                    None => group.vertex_buffer.slice(),
                };
                pass.set_vertex_buffer(0, group.vertex_buffer.slice());
                pass.set_vertex_buffer(1, before);
                pass.set_index_buffer(group.index_buffer.slice(), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(0..group.num_indices, 0, draw.instances.clone());
                calls += 1;
            }
        }
        drop(pass);

        let turn = history.turn.get();
        history.turn.set(1 - turn);
        if let Some(upscaled) = &history.upscaled {
            self.upscale(encoder, targets, history, upscaled, &history.binds[turn]);
            return calls + 1;
        }
        let black = wgpu::LoadOp::Clear(wgpu::Color::BLACK);
        self.fullscreen(encoder, "Anticrénelage temporel", &temporal.resolve, &history.binds[turn], &history.views[turn], black);
        let image = &targets.layers.water.scratch;
        encoder.copy_texture_to_texture(history.kept[turn].as_image_copy(), image.as_image_copy(), image.size());
        calls
    }
}

impl Renderer {
    /// L'accumulation par FSR 3 : ses entrées, puis le filtre. `Targets::image` est déjà sa sortie.
    fn upscale(
        &self, encoder: &mut wgpu::CommandEncoder, targets: &Targets, history: &History,
        upscaled: &fsr3::Upscaled, inputs: &wgpu::BindGroup,
    ) {
        let into = |view| {
            Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
            })
        };
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Mouvements complets"),
            color_attachments: &[into(&upscaled.travel), into(&upscaled.mask)],
            ..Default::default()
        });
        pass.set_pipeline(&self.temporal.travel);
        pass.set_bind_group(0, &self.camera_bind_group, &[]);
        pass.set_bind_group(1, inputs, &[]);
        pass.draw(0..3, 0..1);
        drop(pass);

        let temporal = &self.temporal;
        let size = upscaled.travel.texture().size();
        let since = temporal.past.map_or(0.0, |past| (self.elapsed - past.time) * 1000.0);
        upscaled.encode(&self.device, encoder, &history.fresh, &targets.layers.depth, fsr3::Shot {
            // Les coordonnées normalisées montent, les lignes de l'image descendent.
            jitter: [0.5 * temporal.jitter[0] * size.width as f32, -0.5 * temporal.jitter[1] * size.height as f32],
            reset: temporal.state < 2.0,
            elapsed: if since > 0.0 { since.clamp(1.0, 100.0) } else { 1000.0 / 60.0 },
            near: self.camera.znear,
            far: self.camera.zfar,
            fovy: self.camera.fovy,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::camera::FrameUniform;

    #[test]
    fn a_body_that_stops_moving_gives_its_old_vertices_back() {
        let Some(gpu) = crate::render::Gpu::take() else { return };
        let shape = |frame| Shape { before: gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: None, size: 64, usage: wgpu::BufferUsages::VERTEX, mapped_at_creation: false,
        }), model: [[0.0; 4]; 4], frame };
        let mut shapes = HashMap::from([(0, shape(3 * IDLE)), (1, shape(3 * IDLE - 9)), (2, shape(1))]);
        shed(&mut shapes, 3 * IDLE + 1);
        assert_eq!(shapes.len(), 3, "un tri de temps en temps suffit");
        shed(&mut shapes, 3 * IDLE);
        assert_eq!(shapes.len(), 2);
        assert!(!shapes.contains_key(&2));
    }

    #[test]
    fn only_a_still_with_history_can_skip_intermediate_output() {
        use crate::game::display::Upscaler;
        let mut scale = Scale::default();
        for fsr in [false, true] {
            if fsr {
                scale.set_upscaler(Upscaler::Fsr3);
            }
            for width in [384, 639, 640, 1920] {
                for enabled in [false, true] {
                    let shot = for_still(width, (scale, enabled, fsr));
                    let phases = still_phases(width, 360, shot);
                    assert_eq!(phases > 1, shot.1);
                    if !shot.1 {
                        assert_eq!(phases, 1);
                    } else if fsr {
                        assert_eq!(phases, 2 * fsr3::phases(scale.size(width, 360).0, width));
                    } else {
                        assert_eq!(phases, PHASES);
                    }
                }
            }
        }
    }

    #[test]
    fn a_thumbnail_needs_neither_jitter_nor_history() {
        use crate::game::display::Upscaler;
        let plain = Scale::default();
        assert_eq!(for_still(384, (plain, true, false)), (plain, false, false));
        assert_eq!(for_still(640, (plain, true, false)), (plain, true, false));
        assert_eq!(for_still(1920, (plain, false, false)), (plain, false, false));

        let mut scale = plain;
        scale.set_upscaler(Upscaler::Fsr3);
        let (one, smooth, upscale) = for_still(639, (scale, true, true));
        assert_eq!((one.percent(), one.upscaler()), (scale.percent(), Upscaler::Fsr1));
        assert!(!smooth && !upscale);
        assert_eq!(for_still(640, (scale, true, true)), (scale, true, true));
        scale.set_percent(100);
        assert_eq!(for_still(384, (scale, true, true)), (plain, false, false));
    }

    #[test]
    fn the_offsets_cover_the_pixel_evenly_and_average_to_its_centre() {
        let all: Vec<_> = (0..PHASES).map(offset).collect();
        assert!(all.iter().flatten().all(|v| (-0.5..0.5).contains(v)));
        for axis in 0..2 {
            let mean = all.iter().map(|o| o[axis]).sum::<f32>() / PHASES as f32;
            assert!(mean.abs() < 0.05, "la moyenne décale l'image de {mean} pixel");
        }
        for quadrant in 0..4 {
            let count = all.iter().filter(|o| usize::from(o[0] >= 0.0) + 2 * usize::from(o[1] >= 0.0) == quadrant).count();
            assert!((3..=5).contains(&count), "{count} échantillons dans le quart {quadrant}");
        }
    }

    #[test]
    fn the_temporal_shader_validates_and_shares_the_frame_layout() {
        use wgpu::naga::{TypeInner, front::wgsl, valid};
        let source = shaders::temporal_shader();
        let module = wgsl::parse_str(&source).unwrap_or_else(|e| panic!("{}", e.emit_to_string(&source)));
        valid::Validator::new(valid::ValidationFlags::all(), valid::Capabilities::all()).validate(&module).unwrap();
        let frame = module.types.iter().find(|(_, t)| t.name.as_deref() == Some("Frame")).unwrap().1;
        let TypeInner::Struct { span, .. } = frame.inner else { panic!("Frame n'est pas une structure") };
        assert_eq!(span as usize, std::mem::size_of::<FrameUniform>());
    }

    /// Loin de l'origine, tourner d'un angle minuscule déplace l'image d'autant, sans à-coup.
    #[test]
    fn a_slow_turn_far_from_the_origin_moves_the_picture_evenly() {
        let mut camera = Camera::spawn([-70_500.0, 98_411.3, 8_500.0], 16.0 / 9.0, 100_000.0);
        let forward = camera.forward();
        let point: [f32; 4] = std::array::from_fn(|i| if i < 3 { forward[i] * 4000.0 + camera.position[i] } else { 1.0 });
        let start = camera.yaw;
        let mut place = |k: usize| {
            camera.yaw = start + k as f32 * 1e-4;
            let m = camera.build_view_projection_matrix();
            let r: [f32; 4] = std::array::from_fn(|i| (0..4).map(|k| m[k * 4 + i] * point[k]).sum());
            r[0] / r[3] * 960.0
        };
        let at: Vec<f32> = (0..40).map(&mut place).collect();
        let steps: Vec<f32> = at.windows(2).map(|w| w[1] - w[0]).collect();
        let mean = steps.iter().sum::<f32>() / steps.len() as f32;
        assert!(mean.abs() > 0.03, "{mean}");
        assert!(steps.iter().all(|s| (s - mean).abs() < 0.02), "{steps:?}");
    }
}
