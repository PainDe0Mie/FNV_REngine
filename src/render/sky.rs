//! Les textures que le ciel emprunte au jeu : les quatre couches de nuages que déclare la météo,
//! et les huit phases de la lune que déclare le climat.
//!
//! Elles ne passent pas par le cache du `TextureManager`, qui range une texture par bind group
//! parce que c'est ainsi que se dessinent les matériaux du décor : un lot, une texture. Le ciel
//! fait l'inverse — un seul triangle plein écran qui échantillonne cinq images d'un coup — et lui
//! faut donc un bind group à lui, que ce module tient à jour.

use crate::formats::esm::{MOON_PHASES, cloud_layer};
use crate::render::texture::{self, PreparedTexture, TextureManager};
use crate::vfs::VirtualFileSystem;

/// Le second point d'entrée partage le triangle, les projections et
/// les textures du ciel d'origine. Un seul est dessiné par image.
pub(super) fn shader() -> String {
    super::shaders::sky_shader() + include_str!("atmosphere.wgsl")
}

/// Combien de textures le shader de ciel échantillonne : les couches de nuages, plus la lune.
const TEXTURE_COUNT: usize = cloud_layer::COUNT + 1;

/// Emplacement de la lune dans le bind group, juste après les couches de nuages.
const MOON_SLOT: usize = cloud_layer::COUNT;

pub struct SkyTextures {
    pub layout: wgpu::BindGroupLayout,
    pub bind_group: wgpu::BindGroup,
    /// Répétition et filtrage trilinéaire : les nuages carrelent le dôme.
    wrap: wgpu::Sampler,
    /// Bords maintenus : la lune est un vignettage posé une seule fois, pas un carrelage.
    clamp: wgpu::Sampler,
    /// Une vue par couche de nuages, dans l'ordre de dessin de `cloud_layer`.
    clouds: [wgpu::TextureView; cloud_layer::COUNT],
    /// Les phases de Masser restent dans l'ordre du calendrier, même si un fichier manque.
    moons: [wgpu::TextureView; MOON_PHASES.len()],
    empty: wgpu::TextureView,
    /// Phase actuellement liée, pour ne reconstruire le bind group que quand elle change.
    phase: usize,
}

impl SkyTextures {
    /// Un ciel sans texture : tout est transparent, donc rien ne se dessine.
    ///
    /// C'est l'état du démarrage et du mode démo, où aucun plugin n'est lu. Le pipeline de ciel a
    /// besoin d'un bind group valide dès sa création, bien avant qu'une météo soit connue.
    pub fn empty(device: &wgpu::Device, queue: &wgpu::Queue, textures: &mut TextureManager) -> Self {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Sky Texture Bind Group Layout"),
            entries: &std::array::from_fn::<_, { TEXTURE_COUNT + 2 }, _>(|i| {
                wgpu::BindGroupLayoutEntry {
                    binding: i as u32,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: match i {
                        0 | 1 => wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        _ => wgpu::BindingType::Texture {
                            multisampled: false,
                            view_dimension: wgpu::TextureViewDimension::D2,
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        },
                    },
                    count: None,
                }
            }),
        });

        let sampler = |label, mode| {
            device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some(label),
                address_mode_u: mode,
                address_mode_v: mode,
                address_mode_w: mode,
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                mipmap_filter: wgpu::MipmapFilterMode::Linear,
                ..Default::default()
            })
        };
        let wrap = sampler("Sampler nuages", wgpu::AddressMode::Repeat);
        let clamp = sampler("Sampler lune", wgpu::AddressMode::ClampToEdge);

        let empty = blank(device, queue, textures);
        let clouds = std::array::from_fn(|_| empty.clone());
        let moons = std::array::from_fn(|_| empty.clone());

        let bind_group = build_bind_group(device, &layout, &wrap, &clamp, &clouds, &moons[0]);
        Self { layout, bind_group, wrap, clamp, clouds, moons, empty, phase: 0 }
    }

    /// Charge les textures de la météo et du climat en cours.
    ///
    /// Une couche dont la texture manque garde son image vide, et disparaît donc au lieu de faire
    /// échouer le chargement. Le cas se produit pour de vrai : `NVWastelandClearNight` réclame
    /// `sky\NVWastelandStarfieldSky.dds`, qui n'est dans aucune archive du jeu.
    pub fn load(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        textures: &mut TextureManager,
        vfs: &VirtualFileSystem,
        cloud_paths: &[String; cloud_layer::COUNT],
        phase: usize,
    ) {
        // Une météo n'envoie que ce qui change. La lune traverse les changements
        // de temps. Les nuages qui n'ont plus de couche rendent leur place.
        let mounted = textures.source.as_deref().is_some_and(|source| std::ptr::eq(source, vfs));
        textures.sky_views.retain(|path, _| mounted
            && (MOON_PHASES.contains(&path.as_str()) || cloud_paths.contains(path)));
        let mut load_one = |path: &str| -> Option<wgpu::TextureView> {
            if path.is_empty() {
                return None;
            }
            if let Some(view) = textures.sky_views.get(path) {
                return Some(view.clone());
            }
            let bytes = vfs.read_texture(path).ok()?;
            let prepared = texture::prepare(bytes, textures.supports_bc())?;
            let view = textures.upload(device, queue, path, prepared)?;
            if mounted {
                textures.sky_views.insert(path.to_owned(), view.clone());
            }
            Some(view)
        };

        // Une couche manquante doit aussi effacer celle de la météo précédente.
        let mut layer = |path: &str| load_one(path).unwrap_or_else(|| self.empty.clone());
        self.clouds = std::array::from_fn(|i| layer(&cloud_paths[i]));
        self.moons = MOON_PHASES.map(layer);

        self.phase = phase % self.moons.len();
        self.rebuild(device);
        // Deux couches du même ciel peuvent partager une seule image.
        let views: std::collections::HashSet<_> = self.clouds.iter().chain(&self.moons).collect();
        textures.sky_bytes = views.into_iter().map(texture::view_bytes).sum();

        // Nommer chaque couche par son rôle plutôt que par son numéro : c'est la seule façon de
        // voir d'un coup d'œil qu'une météo a bien son plafond bas et pas seulement des anneaux.
        let name = |i: usize| if self.clouds[i] == self.empty { "(rien)" } else { &cloud_paths[i] };
        println!(
            "[Ciel] Nuages : plafond haut {}, horizon {} et {}, plafond bas {} ; \
             {} phase(s) de lune, phase {} montrée.",
            name(cloud_layer::UPPER),
            name(cloud_layer::HORIZON_NEAR),
            name(cloud_layer::HORIZON_FAR),
            name(cloud_layer::LOWER),
            self.moons.iter().filter(|view| **view != self.empty).count(),
            self.phase,
        );
    }

    /// Fait suivre la phase de la lune. Ne coûte rien tant qu'elle ne change pas.
    pub fn set_phase(&mut self, device: &wgpu::Device, phase: usize) {
        let phase = phase % self.moons.len();
        if phase != self.phase {
            self.phase = phase;
            self.rebuild(device);
        }
    }

    fn rebuild(&mut self, device: &wgpu::Device) {
        let moon = &self.moons[self.phase];
        self.bind_group =
            build_bind_group(device, &self.layout, &self.wrap, &self.clamp, &self.clouds, moon);
    }
}

fn build_bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    wrap: &wgpu::Sampler,
    clamp: &wgpu::Sampler,
    clouds: &[wgpu::TextureView; cloud_layer::COUNT],
    moon: &wgpu::TextureView,
) -> wgpu::BindGroup {
    let entries: [wgpu::BindGroupEntry; TEXTURE_COUNT + 2] = std::array::from_fn(|i| {
        let resource = match i {
            0 => wgpu::BindingResource::Sampler(wrap),
            1 => wgpu::BindingResource::Sampler(clamp),
            _ if i - 2 == MOON_SLOT => wgpu::BindingResource::TextureView(moon),
            _ => wgpu::BindingResource::TextureView(&clouds[i - 2]),
        };
        wgpu::BindGroupEntry { binding: i as u32, resource }
    });

    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("Sky Texture Bind Group"),
        layout,
        entries: &entries,
    })
}

/// Un pixel entièrement transparent : une couche qui le porte ne peint rien.
fn blank(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    textures: &mut TextureManager,
) -> wgpu::TextureView {
    let prepared = PreparedTexture::Rgba8 { width: 1, height: 1, pixels: vec![0, 0, 0, 0] };
    textures
        .upload(device, queue, "ciel:vide", prepared)
        .expect("une texture 1x1 est toujours uploadable")
}

#[test]
fn an_absent_layer_clears_the_previous_sky_and_keeps_the_lunar_calendar() {
    let Some(gpu) = crate::render::Gpu::take() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut textures = TextureManager::new(&device, &queue, false, 1);
    let mut sky = SkyTextures::empty(&device, &queue, &mut textures);
    let cloud = textures.blank().clone();
    sky.clouds.fill(cloud.clone());
    let mut paths = std::array::from_fn(|_| String::new());
    paths[0] = "couche_absente.dds".into();

    sky.load(&device, &queue, &mut textures, &VirtualFileSystem::default(), &paths, 4);
    assert!(sky.clouds.iter().all(|view| *view != cloud));
    assert_eq!(sky.phase, 4);
    sky.set_phase(&device, MOON_PHASES.len() + 2);
    assert_eq!(sky.phase, 2);
}

#[test]
fn a_new_weather_keeps_the_moon_until_the_pack_changes() {
    let Some(gpu) = crate::render::Gpu::take() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut textures = TextureManager::new(&device, &queue, false, 1);
    let mut sky = SkyTextures::empty(&device, &queue, &mut textures);
    let vfs = std::sync::Arc::new(VirtualFileSystem::default());
    textures.source = Some(vfs.clone());
    let moon = textures.blank().clone();
    textures.sky_views.insert(MOON_PHASES[4].to_owned(), moon.clone());
    textures.sky_views.insert("pluie.dds".into(), moon.clone());

    let paths = std::array::from_fn(|_| String::new());
    sky.load(&device, &queue, &mut textures, &vfs, &paths, 4);
    assert_eq!(sky.moons[4], moon);
    assert!(!textures.sky_views.contains_key("pluie.dds"));

    textures.reread();
    textures.restart();
    sky.load(&device, &queue, &mut textures, &vfs, &paths, 4);
    assert_ne!(sky.moons[4], moon);
}
