//! L'œil s'habitue à la lumière : voir [`Adaptation`].
//!
//! L'exposition de base vient du ciel ou des lampes de la pièce (`Renderer::exposure`). Elle est stable,
//! mais aveugle à ce qu'on regarde : l'ombre d'un porche et le désert en plein midi avaient la même, et
//! passer d'une cave au soleil ne se voyait pas. Une mesure de l'image la corrige ici, en restant douce :
//! elle ne rattrape qu'une part de l'écart, dans des bornes étroites, et met du temps à le faire. Balayer
//! l'horizon ne fait donc pas respirer la scène, et une cave reste une cave.
//!
//! La mesure porte sur la scène **avant** exposition : la correction ne se mesure jamais elle-même, et ne
//! peut pas osciller. Elle revient au processeur avec une ou deux images de retard, ce qui ne se voit pas
//! sur une adaptation qui dure une seconde, et garde une seule exposition pour toutes les passes.

use std::sync::mpsc::{Receiver, Sender, channel};

use super::Renderer;
use super::night::Lighting;
use crate::game::sky::Atmosphere;

/// Cases du relevé, et la clarté qu'elles couvrent, en puissances de deux.
const BINS: usize = 64;
const DARKEST: f32 = -12.0;
const SPAN: f32 = 20.0;
const BYTES: u64 = (BINS * 4) as u64;

/// Ce qu'on écarte du relevé avant d'en faire la moyenne : les noirs, qui ne disent rien de la lumière
/// (un ciel de nuit, une porte ouverte sur le vide), et les sources vives.
const DROPPED: (f32, f32) = (0.25, 0.05);

/// Clarté moyenne d'une image, exposition de base comprise, en puissances de deux. À Goodsprings, −1,8 à
/// midi, −2,8 à 17 h, −3,3 au couchant et −5,5 à minuit : une seule valeur éclaircissait le soir de moitié.
/// Sous un toit, de −5,1 dans l'Abri 22 à −2,2 dans le couloir du Doc.
const NOON: f32 = -1.7;
const LOW_SUN: f32 = -3.2;
const NIGHT: f32 = -5.3;
const ROOM: f32 = -3.5;

/// Part de l'écart rattrapée, et bornes de la correction, en puissances de deux.
const SHARE: f32 = 0.4;
const RANGE: (f32, f32) = (-0.6, 0.7);

/// Secondes pour rattraper 63 % de l'écart, vers le clair puis vers le sombre. Un œil met une demi-heure
/// à voir dans le noir : le jeu n'attend pas.
const CLOSING: f32 = 0.45;
const OPENING: f32 = 1.3;

/// D'un lieu à l'autre, la part de l'écart de lumière que l'œil ressent d'abord, et sa borne. De la salle
/// du saloon au midi de Goodsprings, la lumière est multipliée par cinq : le désert paraît deux fois trop clair, puis se pose.
const SURPRISE: f32 = 0.5;
const DAZZLE: f32 = 1.1;

/// Où en est l'œil. Les valeurs sont en puissances de deux : 1 double la lumière.
#[derive(Default)]
struct Pupil {
    gain: f32,
    goal: f32,
    /// Clarté moyenne de la dernière image mesurée.
    seen: Option<f32>,
    /// Le lieu et sa lumière à l'image d'avant.
    before: Option<(u16, f32)>,
    time: f32,
}

impl Pupil {
    /// Passe à l'image prise à `time` dans le lieu `place`, qui reçoit `light`. `base` est l'exposition de
    /// ce lieu, et `wanted` la clarté qu'on attend de son image : voir [`wanted`].
    fn follow(&mut self, time: f32, place: u16, light: f32, base: f32, wanted: f32) {
        let dt = (time - self.time).max(0.0);
        self.time = time;
        if let Some((from, was)) = self.before.replace((place, light))
            && from != place
        {
            self.gain += surprise(was, light);
        }
        let Some(seen) = self.seen else { return };
        self.goal = goal(seen + base.max(1e-4).log2(), wanted);
        let pace = if self.goal < self.gain { CLOSING } else { OPENING };
        self.gain += (self.goal - self.gain) * (1.0 - (-dt / pace).exp());
    }
}

/// La clarté qu'on attend d'une image sous ce ciel, ou de celle d'une pièce.
fn wanted(sky: &Atmosphere) -> f32 {
    if sky.key.is_some() {
        return ROOM;
    }
    let day = LOW_SUN + (NOON - LOW_SUN) * (sky.sun_direction[2] / 0.93).clamp(0.0, 1.0);
    day + (NIGHT - day) * Lighting::new(sky).darkness()
}

/// La correction qui convient à une image de clarté `level`, une fois exposée.
fn goal(level: f32, wanted: f32) -> f32 {
    ((wanted - level) * SHARE).clamp(RANGE.0, RANGE.1)
}

/// Ce que gagne en clarté apparente un lieu qui reçoit `to` pour un œil habitué à `from`. Le retour vaut
/// exactement l'opposé : passer une porte ouverte ne fait donc pas sauter l'image.
fn surprise(from: f32, to: f32) -> f32 {
    ((to.max(1e-3) / from.max(1e-3)).log2() * SURPRISE).clamp(-DAZZLE, DAZZLE)
}

/// La clarté moyenne d'un relevé, en puissances de deux.
fn average(counts: &[u32; BINS]) -> Option<f32> {
    let total = counts.iter().map(|&n| n as f32).sum::<f32>();
    let (low, high) = (total * DROPPED.0, total * (1.0 - DROPPED.1));
    let (mut passed, mut kept, mut sum) = (0.0, 0.0, 0.0);
    for (bin, &count) in counts.iter().enumerate() {
        let next = passed + count as f32;
        let part = (next.min(high) - f32::max(passed, low)).max(0.0);
        sum += part * (DARKEST + (bin as f32 + 0.5) * SPAN / BINS as f32);
        kept += part;
        passed = next;
    }
    (kept > 0.0).then(|| sum / kept)
}

type Read = (wgpu::Buffer, bool);

pub(super) struct Adaptation {
    pub enabled: bool,
    pupil: Pupil,
    /// La fenêtre a montré une image : une capture montre alors l'œil tel qu'il est, sans l'habituer.
    pub live: bool,
    pipeline: wgpu::ComputePipeline,
    layout: wgpu::BindGroupLayout,
    counts: wgpu::Buffer,
    /// Tampons de lecture libres, celui que l'image en cours remplit, et ceux que la carte rend.
    free: Vec<wgpu::Buffer>,
    filling: Option<wgpu::Buffer>,
    send: Sender<Read>,
    done: Receiver<Read>,
}

impl Adaptation {
    pub fn new(device: &wgpu::Device) -> Self {
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry { binding, visibility: wgpu::ShaderStages::COMPUTE, ty, count: None };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Clarté Layout"),
            entries: &[
                entry(0, wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                }),
                entry(1, wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: false },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                }),
            ],
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Shader clarté"),
            source: wgpu::ShaderSource::Wgsl(shader().into()),
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("Clarté de l'image"),
            layout: Some(&device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("Clarté"),
                bind_group_layouts: &[Some(&layout)],
                immediate_size: 0,
            })),
            module: &module,
            entry_point: Some("measure"),
            compilation_options: Default::default(),
            cache: None,
        });
        let buffer = |label, usage| device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size: BYTES, usage, mapped_at_creation: false });
        let (send, done) = channel();
        Self {
            enabled: false,
            pupil: Pupil::default(),
            live: false,
            pipeline,
            layout,
            counts: buffer("Relevé de clarté", wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST),
            // Une image en cours, deux en vol. S'il en manque, l'image suivante mesurera.
            free: (0..3).map(|_| buffer("Lecture de la clarté", wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST)).collect(),
            filling: None,
            send,
            done,
        }
    }

    /// Éteinte, elle oublie : la rallumer repart de ce qu'on regarde alors.
    pub fn set(&mut self, enabled: bool) {
        if self.enabled != enabled {
            self.enabled = enabled;
            self.pupil = Pupil { time: self.pupil.time, ..Default::default() };
        }
    }

    /// Le facteur que l'œil ajoute à l'exposition, et celui auquel il tend.
    pub fn factors(&self) -> (f32, f32) {
        if self.enabled { (self.pupil.gain.exp2(), self.pupil.goal.exp2()) } else { (1.0, 1.0) }
    }

    /// Relève la clarté de l'image composée, avant exposition.
    pub fn encode(&mut self, device: &wgpu::Device, encoder: &mut wgpu::CommandEncoder, image: &wgpu::TextureView) {
        if !self.enabled || self.filling.is_some() {
            return;
        }
        let Some(read) = self.free.pop() else { return };
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Clarté"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(image) },
                wgpu::BindGroupEntry { binding: 1, resource: self.counts.as_entire_binding() },
            ],
        });
        encoder.clear_buffer(&self.counts, 0, None);
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("Clarté"), timestamp_writes: None });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &bind, &[]);
        pass.dispatch_workgroups(GROUPS.0, GROUPS.1, 1);
        drop(pass);
        encoder.copy_buffer_to_buffer(&self.counts, 0, &read, 0, BYTES);
        self.filling = Some(read);
    }

    /// Demande la lecture du relevé, une fois ses commandes envoyées. Dit s'il y en avait un.
    pub fn sent(&mut self) -> bool {
        let Some(read) = self.filling.take() else { return false };
        let (send, buffer) = (self.send.clone(), read.clone());
        read.slice(..).map_async(wgpu::MapMode::Read, move |result| {
            let _ = send.send((buffer, result.is_ok()));
        });
        true
    }

    /// Prend les relevés arrivés.
    fn collect(&mut self) {
        while let Ok(read) = self.done.try_recv() {
            self.take(read);
        }
    }

    fn take(&mut self, (buffer, ready): Read) {
        if ready {
            if let Ok(mapped) = buffer.slice(..).get_mapped_range() {
                let mut counts = [0u32; BINS];
                counts.copy_from_slice(bytemuck::cast_slice(&mapped));
                let first = self.pupil.seen.is_none();
                self.pupil.seen = average(&counts).or(self.pupil.seen);
                // Au chargement, l'œil est déjà fait au lieu : la première mesure s'applique d'un coup.
                if first {
                    self.pupil.time = f32::NEG_INFINITY;
                }
            }
            buffer.unmap();
        }
        self.free.push(buffer);
    }
}

impl Renderer {
    /// Fait avancer l'œil jusqu'à l'image qui se prépare.
    pub(super) fn accustom(&mut self) {
        if !self.adaptation.enabled {
            return;
        }
        self.adaptation.collect();
        let light = Lighting::new(&self.atmosphere);
        // Sans la correction que le joueur demande : l'œil la lui reprendrait.
        let base = light.exposure(&self.atmosphere);
        self.adaptation.pupil.follow(self.elapsed, self.here, light.received(&self.atmosphere), base, wanted(&self.atmosphere));
    }

    /// Pour une capture : attend le relevé de la phase envoyée et y habitue l'œil tout de suite.
    pub(super) fn accustom_now(&mut self) -> Result<(), &'static str> {
        if self.adaptation.sent() {
            let read = self.offscreen.wait(&self.device, &self.adaptation.done)?;
            self.adaptation.take(read);
            if !self.adaptation.live {
                self.adaptation.pupil.time = f32::NEG_INFINITY;
            }
            self.accustom();
        }
        Ok(())
    }

    /// Ce qu'un autre lieu paraît en plus clair, vu d'ici, à un œil fait à la lumière d'ici.
    pub(super) fn contrast(&self, sky: &Atmosphere) -> f32 {
        if !self.adaptation.enabled {
            return 1.0;
        }
        let light = |sky: &Atmosphere| Lighting::new(sky).received(sky);
        surprise(light(&self.atmosphere), light(sky)).exp2()
    }

    /// Dit où en est l'œil, pour la console.
    pub(crate) fn adaptation_report(&self) -> String {
        let pupil = &self.adaptation.pupil;
        let Some(seen) = pupil.seen.filter(|_| self.adaptation.enabled) else { return "Exposition fixe.".into() };
        let base = Lighting::new(&self.atmosphere).exposure(&self.atmosphere);
        format!(
            "Exposition {base:.2} × {:.2}, vers {:.2} ; clarté de l'image {:.2} pour {:.2} attendus.",
            pupil.gain.exp2(), pupil.goal.exp2(), seen + base.max(1e-4).log2(),
            wanted(&self.atmosphere),
        )
    }
}

/// Groupes de 8 × 8 points : 9 216 points par image, quelle que soit sa taille.
const GROUPS: (u32, u32) = (16, 9);

fn shader() -> String {
    format!(
        "const BINS: f32 = {BINS}.0;\nconst DARKEST: f32 = {DARKEST:?};\nconst SPAN: f32 = {SPAN:?};\n\
         const GRID: vec2<f32> = vec2<f32>({}.0, {}.0);\n{}",
        GROUPS.0 * 8,
        GROUPS.1 * 8,
        r#"
@group(0) @binding(0) var t_image: texture_2d<f32>;
@group(0) @binding(1) var<storage, read_write> counts: array<atomic<u32>, u32(BINS)>;

@compute @workgroup_size(8, 8)
fn measure(@builtin(global_invocation_id) id: vec3<u32>) {
    let uv = (vec2<f32>(id.xy) + 0.5) / GRID;
    let size = vec2<f32>(textureDimensions(t_image));
    let color = max(textureLoad(t_image, vec2<i32>(uv * size), 0).rgb, vec3<f32>(0.0));
    let light = dot(color, vec3<f32>(0.2126, 0.7152, 0.0722));
    let level = clamp((log2(max(light, 1e-6)) - DARKEST) / SPAN * BINS, 0.0, BINS - 1.0);
    // Ce qu'on regarde compte plus que les bords : cinq fois au centre, une dans les coins.
    let away = distance(uv, vec2<f32>(0.5)) * 1.414;
    let weight = 1u + u32(round(4.0 * (1.0 - smoothstep(0.1, 0.8, away))));
    atomicAdd(&counts[u32(level)], weight);
}
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Laisse passer `seconds` à soixante images par seconde.
    fn wait(pupil: &mut Pupil, seconds: f32, place: u16, light: f32) {
        for _ in 0..(seconds * 60.0) as u32 {
            pupil.follow(pupil.time + 1.0 / 60.0, place, light, 1.0, ROOM);
        }
    }

    #[test]
    fn leaving_a_dark_room_dazzles_then_settles() {
        let mut pupil = Pupil { seen: Some(ROOM), ..Default::default() };
        wait(&mut pupil, 1.0, 3, 0.4);
        assert_eq!(pupil.gain, 0.0);
        wait(&mut pupil, 0.02, 0, 2.4);
        assert!(pupil.gain > 0.6, "{}", pupil.gain);
        let mut last = pupil.gain;
        for _ in 0..180 {
            wait(&mut pupil, 0.02, 0, 2.4);
            assert!(pupil.gain <= last && last - pupil.gain < 0.06);
            last = pupil.gain;
        }
        assert!(last < 0.01, "{last}");
        // Rentrer assombrit d'autant, et l'œil met plus de temps à s'y faire.
        wait(&mut pupil, 0.02, 3, 0.4);
        assert!(pupil.gain < -0.6);
        wait(&mut pupil, 1.0, 3, 0.4);
        assert!(pupil.gain < -0.2);
        wait(&mut pupil, 6.0, 3, 0.4);
        assert!(pupil.gain > -0.02);
    }

    #[test]
    fn an_open_door_shows_the_other_side_as_it_will_look_once_through() {
        for (here, there) in [(0.3, 2.4), (2.4, 0.3), (0.4, 0.2), (1.0, 1.0), (0.0, 9.0)] {
            let mut pupil = Pupil { seen: Some(ROOM), gain: 0.25, before: Some((1, here)), ..Default::default() };
            let seen_through = pupil.gain + surprise(here, there);
            pupil.follow(0.0, 2, there, 1.0, ROOM);
            assert!((pupil.gain - seen_through).abs() < 1e-6);
            assert_eq!(surprise(here, there), -surprise(there, here));
        }
    }

    #[test]
    fn the_correction_stays_partial_and_bounded() {
        for i in -120..80 {
            let level = i as f32 * 0.1;
            for wanted in [NOON, LOW_SUN, NIGHT, ROOM] {
                assert_eq!(goal(wanted, wanted), 0.0);
                let (now, next) = (goal(level, wanted), goal(level + 0.1, wanted));
                assert!((RANGE.0..=RANGE.1).contains(&now));
                // Une image plus claire le reste une fois corrigée.
                assert!(level + 0.1 + next > level + now);
            }
        }
    }

    #[test]
    fn the_evening_and_the_night_keep_their_darkness() {
        let at = |height: f32| wanted(&Atmosphere { sun_direction: [0.0, (1.0 - height * height).sqrt(), height], ..Default::default() });
        assert!((at(0.93) - NOON).abs() < 1e-3);
        assert_eq!(at(-0.93), NIGHT);
        let mut before = at(0.93);
        for i in (-90..93).rev() {
            let now = at(i as f32 * 0.01);
            assert!(now <= before && before - now < 0.12, "{now} après {before}");
            before = now;
        }
        assert_eq!(wanted(&Atmosphere { key: Some(0.4), ..Default::default() }), ROOM);
    }

    #[test]
    fn the_average_ignores_the_black_and_the_lamps() {
        assert_eq!(average(&[0; BINS]), None);
        let mut counts = [0; BINS];
        counts[30] = 700;
        let plain = average(&counts).unwrap();
        assert!((plain - (DARKEST + 30.5 * SPAN / BINS as f32)).abs() < 1e-4);
        counts[0] = 240;
        counts[60] = 45;
        assert!((average(&counts).unwrap() - plain).abs() < 1e-3);
    }

    #[test]
    fn a_switched_off_eye_changes_nothing_and_starts_afresh() {
        let Some(gpu) = crate::render::Gpu::take() else { return };
        let mut eye = Adaptation::new(&gpu.device);
        eye.set(true);
        (eye.pupil.gain, eye.pupil.seen) = (0.5, Some(-1.0));
        assert!(eye.factors().0 > 1.4);
        eye.set(false);
        assert_eq!(eye.factors(), (1.0, 1.0));
        eye.set(true);
        assert_eq!(eye.factors(), (1.0, 1.0));
        assert_eq!(eye.pupil.seen, None);
    }

    /// La carte range chaque clarté dans la case que le processeur relit, y compris le noir et l'infini.
    #[test]
    fn the_card_measures_what_the_image_holds() {
        let Some(gpu) = crate::render::Gpu::take() else { return };
        let (device, queue) = (&gpu.device, &gpu.queue);
        for light in [0.0f32, 0.02, 0.18, 1.0, 6.0, 1e4] {
            let mut eye = Adaptation::new(device);
            eye.set(true);
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: None,
                size: wgpu::Extent3d { width: 37, height: 21, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: super::super::SCENE_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            let view = texture.create_view(&Default::default());
            let mut encoder = device.create_command_encoder(&Default::default());
            let grey = wgpu::Color { r: light.into(), g: light.into(), b: light.into(), a: 1.0 };
            drop(encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(grey), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                occlusion_query_set: None,
                multiview_mask: None,
                timestamp_writes: None,
            }));
            eye.encode(device, &mut encoder, &view);
            let sent = queue.submit([encoder.finish()]);
            assert!(eye.sent());
            let _ = device.poll(wgpu::PollType::Wait { submission_index: Some(sent), timeout: None });
            eye.collect();
            let wanted = light.max(1e-6).log2().clamp(DARKEST, DARKEST + SPAN);
            let seen = eye.pupil.seen.unwrap();
            assert!((seen - wanted).abs() <= SPAN / BINS as f32, "{light} : {seen} pour {wanted}");
            assert_eq!(eye.free.len(), 3);
        }
    }
}
