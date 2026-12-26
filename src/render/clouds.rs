//! Des nuages en volume, et leur ombre sur le désert.
//!
//! Le jeu peint ses nuages sur un plafond. Ici, un tapis de cumulus flotte à treize cents mètres : on
//! le traverse du regard, on y compte la lumière de l'astre, et le même tapis assombrit le sol qu'il
//! survole. La météo dit quelle part du ciel il couvre ; ses voiles d'altitude restent peints.
//!
//! # Une carte du ciel plutôt qu'une passe par image
//!
//! Suivre chaque rayon de l'écran à travers le tapis demanderait des dizaines de lectures par pixel.
//! Un nuage à un kilomètre change peu en une demi-seconde : on dessine donc tout le ciel dans une carte,
//! une tuile par image. Deux cartes finies se fondent l'une dans l'autre pendant que la
//! troisième se fait, et chacune est relue en tenant compte du vent et des pas du joueur. Le coût ne
//! dépend ni de la définition de l'écran ni de la direction du regard.
//!
//! # Le tapis se répète
//!
//! Tous les 7,5 km, plus loin que la Mojave n'est large. Son ombre tient donc dans une seule texture qui
//! se répète avec lui, et suit le vent par un simple décalage.

use rayon::prelude::*;

use super::camera::FrameUniform;
use crate::game::sky::Atmosphere;

/// Altitude de la base, puis épaisseur, en unités. Les sommets de la Mojave sont sous 45 000.
const BASE: f32 = 90_000.0;
const THICK: f32 = 46_000.0;
/// Période du tapis.
const TILE: f32 = 524_288.0;
/// Côté de la carte du ciel, des tuiles qui la composent, et de la carte d'ombre.
const SIDE: u32 = 2048;
const PATCH: u32 = 256;
/// Premier ciel transitoire. La carte d'ombre garde sa définition intégrale.
const PREVIEW: u32 = SIDE / 4;
const SHADE: u32 = 1024;
/// Bandes de la carte d'ombre, refaites à tour de rôle.
const BANDS: u32 = 16;
/// Tuiles dessinées par image : une carte dure soixante-quatre images. Deux par image coûtaient 0,75 ms.
const PACE: u32 = 1;
const PATCHES: u32 = (SIDE / PATCH) * (SIDE / PATCH);
/// Le bord de la carte dépasse un peu l'horizon.
const EDGE: f32 = 1.02;
/// La plus forte lumière que la carte sait écrire.
const BRIGHT: f32 = 5.0;
/// Côté du bruit, et ses niveaux réduits.
const NOISE: usize = 128;
const LEVELS: usize = 6;
/// Vitesse du tapis par temps calme, en unités par seconde : onze mètres. La météo y ajoute la sienne.
const DRIFT: f32 = 780.0;
/// Secondes que met un nuage à changer entièrement de forme.
const LIFE: f64 = 1500.0;
/// Ce que l'ombre retire au plus de la lumière de l'astre.
const DARKEST: f32 = 0.82;

/// Les constantes et les lectures que partagent le ciel, l'eau, l'air et les modèles.
pub(super) fn reader_shader() -> String {
    format!(
        "const CLOUD_BASE: f32 = {BASE:?};\nconst CLOUD_TILE: f32 = {TILE:?};\nconst CLOUD_EDGE: f32 = {EDGE:?};\n\
         const CLOUD_BRIGHT: f32 = {BRIGHT:?};\nconst CLOUD_FARTHEST: f32 = 2400000.0;\n{}",
        include_str!("clouds_read.wgsl")
    )
}

pub(super) fn shader() -> String {
    format!(
        "const BASE: f32 = {BASE:?};\nconst THICK: f32 = {THICK:?};\nconst TILE: f32 = {TILE:?};\nconst SIDE: f32 = {SIDE}.0;\n\
         const SHADE: f32 = {SHADE}.0;\nconst EDGE: f32 = {EDGE:?};\nconst BRIGHT: f32 = {BRIGHT:?};\n{}",
        include_str!("clouds.wgsl")
    )
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct SnapshotUniform {
    eye: [f32; 4],
    light: [f32; 4],
    projection: [f32; 4],
}

/// Le moment où une carte a été commencée.
#[derive(Clone, Copy, Default)]
struct Snapshot {
    drift: [f64; 2],
    eye: [f32; 3],
    preview: bool,
}

impl Snapshot {
    fn side(self) -> u32 {
        if self.preview { PREVIEW } else { SIDE }
    }

    fn scale(self) -> f32 {
        self.side() as f32 / SIDE as f32
    }
}

pub(super) struct Clouds {
    pub shadow_view: wgpu::TextureView,
    pub map_view: wgpu::TextureView,
    pub sampler: wgpu::Sampler,
    pages: [wgpu::TextureView; 3],
    uniform: wgpu::Buffer,
    bind: wgpu::BindGroup,
    sky: wgpu::RenderPipeline,
    shade: wgpu::RenderPipeline,
    noise: wgpu::Texture,
    /// Le bruit, qu'un fil prépare pendant le chargement.
    brewing: Option<std::thread::JoinHandle<Vec<Vec<u8>>>>,
    shots: [Snapshot; 3],
    /// Les deux cartes montrées, puis celle qu'on fait.
    order: [usize; 3],
    patch: u32,
    band: u32,
    drift: [f64; 2],
    age: f64,
    /// L'astre et la couverture des cartes montrées : un saut les refait d'un coup.
    drawn: Option<([f32; 3], f32)>,
    light: [f32; 3],
    cover: f32,
    strength: f32,
    /// Tout est à dessiner dans cette image.
    whole: bool,
    /// Une seule carte vaut quelque chose : la deuxième.
    alone: bool,
    pub enabled: bool,
    trial: bool,
}

/// Seuls les profils autorisés par le jeu peuvent recevoir l'aperçu.
/// Garder le choix explicite des premiers essais et permettre de le couper.
fn allow_preview(setting: Option<&std::ffi::OsStr>) -> bool {
    setting.is_none_or(|value| value == "1")
}

impl Clouds {
    pub fn new(device: &wgpu::Device) -> Self {
        let texture = |label, size: [u32; 3], levels, dimension, format, usage| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: size[2] },
                mip_level_count: levels,
                sample_count: 1,
                dimension,
                format,
                usage: usage | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
        };
        let target = wgpu::TextureUsages::RENDER_ATTACHMENT;
        let map = texture("Carte des nuages", [SIDE, SIDE, 3], 1, wgpu::TextureDimension::D2, wgpu::TextureFormat::Rgba8Unorm, target);
        let shadow = texture("Ombre des nuages", [SHADE, SHADE, 1], 1, wgpu::TextureDimension::D2, wgpu::TextureFormat::R8Unorm, target);
        let noise = texture(
            "Bruit des nuages", [NOISE as u32; 3], LEVELS as u32, wgpu::TextureDimension::D3, wgpu::TextureFormat::Rg8Unorm,
            wgpu::TextureUsages::COPY_DST,
        );
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("Nuages"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            address_mode_w: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Nuages"),
            size: std::mem::size_of::<SnapshotUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry { binding, visibility: wgpu::ShaderStages::FRAGMENT, ty, count: None };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Nuages"),
            entries: &[
                entry(0, wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }),
                entry(1, wgpu::BindingType::Texture {
                    multisampled: false,
                    view_dimension: wgpu::TextureViewDimension::D3,
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                }),
                entry(2, wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering)),
            ],
        });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Nuages"),
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniform.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&noise.create_view(&Default::default())) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&sampler) },
            ],
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Shader nuages"),
            source: wgpu::ShaderSource::Wgsl(shader().into()),
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Nuages"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = |entry_point, format: wgpu::TextureFormat| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("Nuages"),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState { module: &module, entry_point: Some("vs_main"), compilation_options: Default::default(), buffers: &[] },
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some(entry_point),
                    compilation_options: Default::default(),
                    targets: &[Some(format.into())],
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let page = |layer| {
            map.create_view(&wgpu::TextureViewDescriptor {
                dimension: Some(wgpu::TextureViewDimension::D2),
                base_array_layer: layer,
                array_layer_count: Some(1),
                ..Default::default()
            })
        };
        Self {
            shadow_view: shadow.create_view(&Default::default()),
            map_view: map.create_view(&wgpu::TextureViewDescriptor { dimension: Some(wgpu::TextureViewDimension::D2Array), ..Default::default() }),
            pages: [page(0), page(1), page(2)],
            sky: pipeline("fs_sky", wgpu::TextureFormat::Rgba8Unorm),
            shade: pipeline("fs_shadow", wgpu::TextureFormat::R8Unorm),
            sampler,
            uniform,
            bind,
            noise,
            brewing: std::thread::Builder::new().name("nuages".into()).spawn(noise_levels).ok(),
            shots: Default::default(),
            order: [0, 1, 2],
            patch: 0,
            band: 0,
            drift: [0.0; 2],
            age: 0.0,
            drawn: None,
            light: [0.0, 0.0, 1.0],
            cover: 0.0,
            strength: 0.0,
            whole: false,
            alone: true,
            enabled: true,
            trial: allow_preview(std::env::var_os("FNV_ESSAI_NUAGES").as_deref()),
        }
    }

    pub fn advance(&mut self, dt: f32, sky: &Atmosphere) {
        let [x, y, _] = sky.wind;
        let speed = f64::from(DRIFT * (0.7 + 1.6 * sky.clouds.iter().fold(0.0, |most: f32, layer| most.max(layer.speed))));
        for (drift, toward) in self.drift.iter_mut().zip([x, y]) {
            *drift += f64::from(toward) * speed * f64::from(dt);
        }
        self.age += f64::from(dt) / LIFE;
    }

    /// À appeler avant d'écrire l'uniforme de l'image : l'astre, la couverture, et la carte à montrer.
    pub fn prepare(&mut self, queue: &wgpu::Queue, sky: Option<&Atmosphere>, eye: [f32; 3], preview: bool) {
        let Some(sky) = sky.filter(|sky| self.enabled && sky.cover > 0.0) else {
            self.drawn = None;
            return;
        };
        if let Some(levels) = self.brewing.take() {
            let Ok(levels) = levels.join() else { return };
            for (level, texels) in levels.iter().enumerate() {
                upload(queue, &self.noise, level as u32, texels);
            }
        }
        // Le soleil couché éclaire encore un nuage par-dessous. La lune prend le relais ensuite.
        let by_day = sky.sun_direction[2] > -0.09;
        let star = if by_day { sky.sun_direction } else { sky.moon_direction };
        self.light = super::camera::vec3_normalize([star[0], star[1], star[2].max(0.05)]);
        self.cover = sky.cover;
        let power = if by_day { sky.daylight() } else { sky.moon_visibility };
        let high = smoothstep(0.03, 0.22, star[2]);
        // Un ciel bouché n'a pas d'ombres : sa météo a déjà éteint le soleil.
        self.strength = DARKEST * power * high * (1.0 - smoothstep(0.6, 0.85, self.cover));

        // Une capture ou un passage en haute qualité exige une carte entière immédiatement.
        // Si la surface a manqué après prepare, le dessin complet reste à faire.
        let preview = preview && self.trial;
        let upgrade = !preview && self.order[..2].iter().any(|&i| self.shots[i].preview);
        let jumped = self.whole || upgrade || self.drawn.is_none_or(|(light, cover)| {
            super::camera::vec3_dot(light, self.light) < 0.9985 || (cover - self.cover).abs() > 0.02
        }) || distance(self.shots[self.order[1]].eye, eye) > 0.25 * BASE;
        self.whole = jumped;
        if jumped {
            self.shots = [Snapshot { drift: self.drift, eye, preview: false }; 3];
            // La seule page visible avant la prochaine rotation. Garder la première tuile
            // et toutes les suivantes à pleine définition sur la troisième page.
            self.shots[self.order[1]].preview = preview;
            (self.patch, self.band, self.alone) = (0, 0, true);
        } else if self.patch >= PATCHES {
            self.order.rotate_left(1);
            (self.patch, self.alone) = (0, false);
        }
        self.drawn = Some((self.light, self.cover));
        if self.patch == 0 {
            self.shots[self.order[2]] = Snapshot { drift: self.drift, eye, preview: false };
            let scale = if self.whole { self.shots[self.order[1]].scale() } else { 1. };
            let wrap = |v: f64| v.rem_euclid(f64::from(TILE)) as f32;
            let uniform = SnapshotUniform {
                eye: [wrap(f64::from(eye[0]) - self.drift[0]), wrap(f64::from(eye[1]) - self.drift[1]), eye[2], self.cover],
                light: [self.light[0], self.light[1], self.light[2], self.age.rem_euclid(1.0) as f32],
                projection: [scale.recip(), 0., 0., 0.],
            };
            queue.write_buffer(&self.uniform, 0, bytemuck::bytes_of(&uniform));
        }
    }

    pub fn encode(&mut self, encoder: &mut wgpu::CommandEncoder) {
        if self.drawn.is_none() {
            return;
        }
        let mut pass = |view: &wgpu::TextureView, pipeline: &wgpu::RenderPipeline, areas: &mut dyn Iterator<Item = [u32; 4]>| {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Nuages"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                occlusion_query_set: None,
                multiview_mask: None,
                timestamp_writes: None,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &self.bind, &[]);
            for [x, y, width, height] in areas {
                pass.set_scissor_rect(x, y, width, height);
                pass.draw(0..3, 0..1);
            }
        };
        let tall = SHADE / BANDS;
        if std::mem::take(&mut self.whole) {
            let side = self.shots[self.order[1]].side();
            pass(&self.pages[self.order[1]], &self.sky, &mut std::iter::once([0, 0, side, side]));
            pass(&self.shadow_view, &self.shade, &mut std::iter::once([0, 0, SHADE, SHADE]));
            return;
        }
        let across = SIDE / PATCH;
        let patches = self.patch..(self.patch + PACE).min(PATCHES);
        self.patch = patches.end;
        pass(&self.pages[self.order[2]], &self.sky, &mut patches.map(|n| [n % across * PATCH, n / across * PATCH, PATCH, PATCH]));
        pass(&self.shadow_view, &self.shade, &mut std::iter::once([0, self.band * tall, SHADE, tall]));
        self.band = (self.band + 1) % BANDS;
    }

    /// Ce que les shaders doivent savoir, pour un œil dehors.
    pub fn write(&self, uniform: &mut FrameUniform, eye: [f32; 3]) {
        if self.drawn.is_none() {
            return;
        }
        let shift = |page: usize| -> [f32; 2] {
            let shot = &self.shots[page];
            std::array::from_fn(|axis| {
                let walked = f64::from(eye[axis]) - f64::from(shot.eye[axis]);
                ((walked - (self.drift[axis] - shot.drift[axis])) / f64::from(BASE + 0.4 * THICK - eye[2])) as f32
            })
        };
        let (a, b) = (shift(self.order[0]), shift(self.order[1]));
        let [x, y] = self.drift.map(|v| v.rem_euclid(f64::from(TILE)) as f32);
        uniform.clouds = [
            [self.light[0], self.light[1], self.light[2], self.strength],
            [x, y, if self.alone { 1.0 } else { self.patch as f32 / PATCHES as f32 }, 1.0],
            [a[0], a[1], b[0], b[1]],
            [self.order[0] as f32, self.order[1] as f32, self.shots[self.order[0]].scale(), self.shots[self.order[1]].scale()],
        ];
    }
}

fn smoothstep(from: f32, to: f32, x: f32) -> f32 {
    let t = ((x - from) / (to - from)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    (0..3).map(|i| (a[i] - b[i]).powi(2)).sum::<f32>().sqrt()
}

fn upload(queue: &wgpu::Queue, texture: &wgpu::Texture, level: u32, texels: &[u8]) {
    let side = (NOISE >> level) as u32;
    queue.write_texture(
        wgpu::TexelCopyTextureInfo { texture, mip_level: level, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
        texels,
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(2 * side), rows_per_image: Some(side) },
        wgpu::Extent3d { width: side, height: side, depth_or_array_layers: side },
    );
}

fn hash(cell: [usize; 3], salt: u32) -> [f32; 3] {
    let mut h = salt.wrapping_mul(0x9E37_79B9) ^ (cell[0] as u32).wrapping_mul(0x8DA6_B343)
        ^ (cell[1] as u32).wrapping_mul(0xD816_3841) ^ (cell[2] as u32).wrapping_mul(0xCB1A_B31F);
    std::array::from_fn(|_| {
        h ^= h >> 15;
        h = h.wrapping_mul(0x2C1B_3C6D);
        h ^= h >> 12;
        h = h.wrapping_mul(0x297A_2D39);
        h ^= h >> 15;
        (h >> 8) as f32 / (1 << 24) as f32
    })
}

/// Un réseau de points ou de pentes qui se répète après `cells` cases.
struct Lattice {
    cells: usize,
    points: Vec<[f32; 3]>,
}

impl Lattice {
    fn new(cells: usize, salt: u32) -> Self {
        let points = (0..cells.pow(3)).map(|i| hash([i % cells, i / cells % cells, i / cells / cells], salt)).collect();
        Self { cells, points }
    }

    fn at(&self, cell: [i32; 3]) -> [f32; 3] {
        let [x, y, z] = cell.map(|c| c.rem_euclid(self.cells as i32) as usize);
        self.points[x + self.cells * (y + self.cells * z)]
    }

    /// 1 sur un point du réseau, 0 loin de tous : des boules serrées les unes contre les autres.
    fn billows(&self, p: [f32; 3]) -> f32 {
        let q = p.map(|v| v * self.cells as f32);
        let cell = q.map(|v| v.floor() as i32);
        let mut nearest = f32::MAX;
        for n in 0..27 {
            let c = [cell[0] + n % 3 - 1, cell[1] + n / 3 % 3 - 1, cell[2] + n / 9 - 1];
            let point = self.at(c);
            let d: f32 = (0..3).map(|a| (c[a] as f32 + point[a] - q[a]).powi(2)).sum();
            nearest = nearest.min(d);
        }
        1.0 - nearest.sqrt().min(1.0)
    }

    /// Bruit de Perlin, autour de 0.
    fn slopes(&self, p: [f32; 3]) -> f32 {
        let q = p.map(|v| v * self.cells as f32);
        let cell = q.map(|v| v.floor() as i32);
        let f: [f32; 3] = std::array::from_fn(|a| q[a] - cell[a] as f32);
        let s = f.map(|t| t * t * t * (t * (t * 6.0 - 15.0) + 10.0));
        (0..8)
            .map(|n| {
                let step = [n & 1, n >> 1 & 1, n >> 2];
                let slope = self.at(std::array::from_fn(|a| cell[a] + step[a]));
                let mut weight = 1.0;
                let mut value = 0.0;
                for a in 0..3 {
                    weight *= if step[a] == 1 { s[a] } else { 1.0 - s[a] };
                    value += (2.0 * slope[a] - 1.0) * (f[a] - step[a] as f32);
                }
                weight * value
            })
            .sum()
    }
}

/// Le bruit et ses niveaux réduits. Rouge : le corps des nuages. Vert : leurs volutes.
///
/// Le rouge est remis à parts égales entre 0 et 1, chaque valeur aussi fréquente que les autres. Un
/// seuil y découpe alors exactement la part de ciel que la météo demande.
fn noise_levels() -> Vec<Vec<u8>> {
    let slopes = [4, 8, 16].map(|cells| Lattice::new(cells, 7 + cells as u32));
    let billows = [6, 12, 24].map(|cells| Lattice::new(cells, 31 + cells as u32));
    let fbm = |values: [f32; 3]| 0.6 * values[0] + 0.28 * values[1] + 0.12 * values[2];
    let mut texels: Vec<[f32; 2]> = (0..NOISE.pow(3))
        .into_par_iter()
        .map(|i| {
            let p = [i % NOISE, i / NOISE % NOISE, i / NOISE / NOISE].map(|c| (c as f32 + 0.5) / NOISE as f32);
            let round = fbm(std::array::from_fn(|k| billows[k].billows(p)));
            let soft = fbm(std::array::from_fn(|k| slopes[k].slopes(p)));
            [soft + 0.75 * round, round]
        })
        .collect();
    for channel in 0..2 {
        let mut sorted: Vec<f32> = texels.iter().step_by(37).map(|t| t[channel]).collect();
        sorted.sort_unstable_by(f32::total_cmp);
        texels.par_iter_mut().for_each(|t| {
            t[channel] = sorted.partition_point(|&v| v < t[channel]) as f32 / sorted.len() as f32;
        });
    }
    let bytes = |texels: &[[f32; 2]]| texels.iter().flat_map(|t| t.map(|v| (v * 255.0).round() as u8)).collect::<Vec<u8>>();
    let mut levels = vec![bytes(&texels)];
    let mut side = NOISE;
    while levels.len() < LEVELS {
        let half = side / 2;
        texels = (0..half.pow(3))
            .into_par_iter()
            .map(|i| {
                let [x, y, z] = [i % half, i / half % half, i / half / half].map(|c| 2 * c);
                let mut sum = [0.0; 2];
                for n in 0..8 {
                    let t = texels[x + (n & 1) + side * (y + (n >> 1 & 1) + side * (z + (n >> 2)))];
                    sum = [sum[0] + t[0], sum[1] + t[1]];
                }
                sum.map(|v| v / 8.0)
            })
            .collect();
        side = half;
        levels.push(bytes(&texels));
    }
    levels
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_and_full_pages_keep_linear_sampling_inside_the_written_area() {
        // way.z reste positif. Pour chaque axe, |way.xy / (1 + way.z)| ne dépasse pas 1.
        for preview in [true, false] {
            let shot = Snapshot { preview, ..Snapshot::default() };
            let edge = (1. - 1. / EDGE) * 0.5;
            let texel = |uv: f32| uv * shot.scale() * SIDE as f32;
            assert!(texel(edge) >= 0.5);
            assert!(texel(1. - edge) <= shot.side() as f32 - 0.5);
            assert_eq!(shot.side(), if preview { PREVIEW } else { SIDE });
        }
    }

    #[test]
    fn the_first_sky_can_still_be_forced_to_full_size() {
        use std::ffi::OsStr;
        assert!(allow_preview(None));
        assert!(allow_preview(Some(OsStr::new("1"))));
        for value in ["0", "", "non"] {
            assert!(!allow_preview(Some(OsStr::new(value))));
        }
    }

    #[test]
    fn the_cloud_shader_is_valid() {
        use wgpu::naga::{front::wgsl, valid};
        let source = shader();
        let module = wgsl::parse_str(&source).unwrap_or_else(|e| panic!("{}", e.emit_to_string(&source)));
        valid::Validator::new(valid::ValidationFlags::all(), valid::Capabilities::all()).validate(&module).unwrap();
    }

    #[test]
    fn the_noise_is_even_and_repeats_without_a_seam() {
        let levels = noise_levels();
        assert_eq!(levels.iter().map(Vec::len).collect::<Vec<_>>(), [128, 64, 32, 16, 8, 4].map(|n: usize| 2 * n.pow(3)));
        let red = |x: usize, y: usize, z: usize| f32::from(levels[0][2 * (x + NOISE * (y + NOISE * z))]) / 255.0;
        // Un seuil découpe la part demandée.
        for part in [0.2, 0.5, 0.8] {
            let over = levels[0].iter().step_by(2).filter(|&&v| f32::from(v) / 255.0 > 1.0 - part).count();
            assert!((over as f32 / NOISE.pow(3) as f32 - part).abs() < 0.01);
        }
        // D'un bord à l'autre, le saut est celui de deux voisins.
        let mean = |a: usize, b: usize| {
            (0..NOISE * NOISE).map(|i| (red(a, i % NOISE, i / NOISE) - red(b, i % NOISE, i / NOISE)).abs()).sum::<f32>() / (NOISE * NOISE) as f32
        };
        assert!(mean(0, NOISE - 1) < 1.6 * mean(64, 63), "{} contre {}", mean(0, NOISE - 1), mean(64, 63));
    }
}
