//! Gestion des textures GPU : décodage, mise en cache et upload.
//!
//! Trois corrections importantes par rapport à la version précédente, qui appelait
//! `image::load_from_memory(...).to_rgba8()` puis uploadait un unique niveau non compressé :
//!
//! 1. **Les blocs compressés partent tels quels vers le GPU.** Une diffuse 1024x1024 en DXT1
//!    occupe 512 Ko de VRAM au lieu de 4 Mo, et on économise la décompression CPU de chaque
//!    texture au chargement.
//! 2. **On conserve les mips à partir de la qualité choisie.** Sans eux, le sol et les objets
//!    lointains scintillaient à chaque mouvement de caméra, et chaque pixel affiché tapait dans
//!    une texture pleine résolution — le pire cas pour le cache de texture du GPU.
//! 3. **Les textures sont dédupliquées par chemin.** Des centaines de modèles partagent les
//!    mêmes textures de béton, de sable ou de métal ; elles n'étaient chargées, décodées et
//!    uploadées qu'une fois par modèle.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Weak};

use crate::formats::dds::{self, DdsFormat};

mod coverage;
pub(super) mod stream;

// Une image de menu peut aussi servir au décor, avec une autre résolution.
pub(super) const UI_PREFIX: &str = "ui:";

/// Une texture décodée côté CPU, prête à être uploadée. Volontairement `Send` : la préparation
/// (lecture VFS + décodage) tourne sur les threads rayon, l'upload sur le thread GPU.
pub enum PreparedTexture {
    /// Cas courant : données par blocs, transmises sans transformation.
    Dds(dds::DdsImage),
    /// Repli pour les formats que `dds` ne gère pas ou les fichiers non-DDS.
    Rgba8 { width: u32, height: u32, pixels: Vec<u8> },
}

/// À conserver avec la couleur moyenne pour retrouver le même matériau derrière chaque porte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Opacity {
    Solid,
    Pierced,
    Other,
}

impl PreparedTexture {
    pub(super) fn opacity(&self) -> Opacity {
        if !self.has_alpha() {
            Opacity::Solid
        } else if self.is_pierced() {
            Opacity::Pierced
        } else {
            Opacity::Other
        }
    }

    /// La texture porte-t-elle une transparence exploitable ? Voir `DdsImage::has_alpha`.
    ///
    /// Le repli RGBA8 en a toujours un : soit le fichier en avait un, soit `image` l'a rempli
    /// d'opaque, et dans les deux cas l'alpha échantillonné veut dire ce qu'il dit.
    pub fn has_alpha(&self) -> bool {
        match self {
            PreparedTexture::Dds(img) => img.has_alpha,
            PreparedTexture::Rgba8 { .. } => true,
        }
    }

    /// Pleine, à quelques trous francs près. Voir `DdsImage::is_pierced`.
    pub fn is_pierced(&self) -> bool {
        matches!(self, PreparedTexture::Dds(img) if img.is_pierced())
    }
}

/// Le même lecteur de couleurs que pour le relief et le même alpha que
/// pour les découpes. Les blocs en bordure débordent sur les petits niveaux.
fn transfer<'a>(image: &dds::DdsImage, w: u32, h: u32, blocks: &'a [u8]) -> std::borrow::Cow<'a, [u8]> {
    let format = image.format;
    if image.upload_format() == format {
        return std::borrow::Cow::Borrowed(blocks);
    }
    let mut dst = vec![0; image.upload_size(w, h)];
    let (width, height) = (w as usize, h as usize);
    let bc1 = format == DdsFormat::Bc1;
    let stride = if bc1 { 8 } else { 16 };
    let across = width.div_ceil(4);
    for (i, block) in blocks.chunks_exact(stride).enumerate() {
        let x = i % across * 4;
        let y = i / across * 4;
        let rgb = super::relief::colors(&block[stride - 8..], bc1);
        let alpha = coverage::block_alpha(format, block);
        for row in 0..4.min(height - y) {
            for col in 0..4.min(width - x) {
                let n = row * 4 + col;
                let at = 4 * ((y + row) * width + x + col);
                // Le code 3 d'un DXT1 transparent est du noir transparent.
                if !bc1 || alpha[n] != 0 {
                    let [r, g, b] = rgb[n].map(|v| (v * 255.0 + 0.5) as u8);
                    dst[at..at + 4].copy_from_slice(&[r, g, b, alpha[n]]);
                }
            }
        }
    }
    std::borrow::Cow::Owned(dst)
}

/// Décode des octets de texture. Purement CPU, sans accès GPU : appelable en parallèle.
///
/// `supports_bc` indique si le GPU sait échantillonner les formats par blocs. Dans le cas
/// contraire, garder toute la chaîne de niveaux des textures DXT.
pub fn prepare(mut bytes: Vec<u8>, supports_bc: bool) -> Option<PreparedTexture> {
    if let Some(img) = dds::parse_or_keep(&mut bytes, true) {
        if img.is_cube() { return None; }
        return Some(PreparedTexture::Dds(img.for_upload(supports_bc)?));
    }

    // Formats de remplacement et DDS que notre lecteur ne reconnaît pas.
    let decoded = image::load_from_memory(&bytes).ok()?.into_rgba8();
    let (width, height) = decoded.dimensions();
    Some(PreparedTexture::Rgba8 { width, height, pixels: decoded.into_raw() })
}

/// Les reflets lisent six faces complètes et carrées, dans l'ordre du fichier.
fn prepare_cube(bytes: Vec<u8>, supports_bc: bool) -> Option<PreparedTexture> {
    let image = dds::parse(bytes)?;
    if !image.is_cube() { return None; }
    Some(PreparedTexture::Dds(image.for_upload(supports_bc)?))
}

/// Traduit un format DDS en format wgpu. Les diffuses sont interprétées en sRGB (elles ont été
/// peintes dans cet espace), les canaux techniques (BC4/BC5, normal maps) restent linéaires.
fn wgpu_format(format: DdsFormat, srgb: bool) -> wgpu::TextureFormat {
    use wgpu::TextureFormat as F;
    match (format, srgb) {
        (DdsFormat::Bc1, true) => F::Bc1RgbaUnormSrgb,
        (DdsFormat::Bc1, false) => F::Bc1RgbaUnorm,
        (DdsFormat::Bc2, true) => F::Bc2RgbaUnormSrgb,
        (DdsFormat::Bc2, false) => F::Bc2RgbaUnorm,
        (DdsFormat::Bc3, true) => F::Bc3RgbaUnormSrgb,
        (DdsFormat::Bc3, false) => F::Bc3RgbaUnorm,
        (DdsFormat::Bc4, _) => F::Bc4RUnorm,
        (DdsFormat::Bc5, _) => F::Bc5RgUnorm,
        (DdsFormat::Rgba8, true) => F::Rgba8UnormSrgb,
        (DdsFormat::Rgba8, false) => F::Rgba8Unorm,
    }
}

// Le cache et les lots transportent déjà des clés virtuelles (visages, interface).
// Le séparateur est interdit dans un nom de fichier Windows. Un chemin simple
// reste une diffuse seule, notamment pour le terrain, l'interface et le LOD.
pub(super) fn key_materials(model: &mut crate::formats::nif::NifModel) {
    for sub in &mut model.submeshes {
        let relief = super::relief::has_relief(sub);
        let mat = &mut sub.material;
        // Éteinte au repos, une enseigne s'allumera : il lui faut sa carte.
        let lit = sub.animation.glow.is_some() || !sub.animation.orders.is_empty();
        let emits = lit || super::materials::emittance(mat) != 0.0;
        let Some(key) = &mut mat.diffuse else { continue };
        let threshold = (mat.alpha_threshold.unwrap_or(0.0) * 255.0).round() as u8;
        let glow = mat.glow.as_deref().filter(|_| emits);
        if mat.normal.is_some() || mat.environment.is_some() || threshold != 0 || glow.is_some() {
            key.push('|');
            key.push_str(mat.normal.as_deref().unwrap_or(""));
        }
        if mat.environment.is_some() || threshold != 0 || glow.is_some() || relief {
            key.push('|');
            key.push_str(mat.environment.as_deref().unwrap_or(""));
            key.push('|');
            key.push_str(mat.environment_mask.as_deref().unwrap_or(""));
            key.push('|');
            key.push_str(&threshold.to_string());
        }
        if glow.is_some() || relief {
            key.push('|');
            key.push_str(glow.unwrap_or(""));
        }
        // Une dalle et du sable peuvent partager exactement les mêmes images.
        // Seul le groupe change. Les peaux gardent leur clé diffuse|normale.
        if relief {
            key.push_str("|relief");
        }
    }
}

#[derive(Debug, PartialEq)]
struct MaterialKey<'a> {
    diffuse: &'a str,
    normal: Option<&'a str>,
    cube: Option<&'a str>,
    mask: Option<&'a str>,
    threshold: u8,
    /// Là où la surface émet de la lumière.
    glow: Option<&'a str>,
    relief: bool,
}

impl<'a> MaterialKey<'a> {
    fn parse(key: &'a str) -> Self {
        let mut fields = key.split('|');
        let diffuse = fields.next().unwrap_or_default();
        let normal = fields.next().filter(|s| !s.is_empty());
        let cube = fields.next().filter(|s| !s.is_empty());
        let mask = fields.next().filter(|s| !s.is_empty() && cube.is_some());
        let threshold = fields.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        let glow = fields.next().filter(|s| !s.is_empty());
        let relief = fields.next() == Some("relief");
        Self { diffuse, normal, cube, mask, threshold, glow, relief }
    }
}

pub(super) fn material_paths(key: &str) -> (&str, Option<&str>) {
    let material = MaterialKey::parse(key);
    (material.diffuse, material.normal)
}

/// Ce que le monde doit lire. Comme dans `diffuse_views`, deux matériaux partagent
/// leurs pixels si le chemin et le seuil de découpe sont les mêmes. Chacun garde
/// sa clé complète pour le relief, les reflets et la texture de près.
pub(super) fn scene_images<'a>(keys: impl Iterator<Item = &'a str>) -> (Vec<Vec<&'a str>>, HashSet<&'a str>) {
    let mut colors = HashMap::new();
    let mut normals = HashSet::new();
    for key in keys {
        let material = MaterialKey::parse(key);
        colors.entry((material.diffuse, material.threshold)).or_insert_with(Vec::new).push(key);
        if let Some(path) = material.normal {
            normals.insert(path);
        }
    }
    (colors.into_values().collect(), normals)
}

/// Un canal alpha ne suffit pas : une silhouette entièrement pleine ou vide ne doit
/// jamais remplacer un arbre. Vérifier seulement les quelques images candidates.
pub(super) fn silhouette(key: &str, image: &PreparedTexture) -> bool {
    let threshold = MaterialKey::parse(key).threshold;
    let both = |alpha: &[u8]| alpha.iter().any(|&a| a < threshold) && alpha.iter().any(|&a| a >= threshold);
    match image {
        PreparedTexture::Dds(img) if img.has_alpha && !matches!(img.format, DdsFormat::Bc4 | DdsFormat::Bc5) => {
            img.mip(0).is_some_and(|(w, h, bytes)| both(&coverage::plane(img.format, w as usize, h as usize, bytes)))
        }
        PreparedTexture::Rgba8 { pixels, .. } => {
            pixels.chunks_exact(4).any(|p| p[3] < threshold) && pixels.chunks_exact(4).any(|p| p[3] >= threshold)
        }
        _ => false,
    }
}

/// Le chargement du monde traite les images en parallèle. Les pièces utilisent
/// le même traitement à la demande avant l'envoi au GPU.
pub(super) fn adjust_coverage(key: &str, prepared: &mut PreparedTexture) -> usize {
    let threshold = MaterialKey::parse(key).threshold;
    match prepared {
        PreparedTexture::Dds(img) if threshold > 0 && img.has_alpha => coverage::correct(img, threshold),
        _ => 0,
    }
}

pub struct TextureManager {
    pub(super) source: Option<Arc<crate::vfs::VirtualFileSystem>>,
    /// Nuages et phases de lune du ciel courant, à la qualité de la scène.
    pub(super) sky_views: HashMap<String, wgpu::TextureView>,
    // Chaque fichier est envoyé une seule fois, même si plusieurs couples le citent.
    // GrassWastelandComp01 apparaît avec deux seuils (100 et 128) à Goodsprings.
    diffuse_views: HashMap<(String, u8), wgpu::TextureView>,
    cube_views: HashMap<String, Option<wgpu::TextureView>>,
    mask_views: HashMap<String, Option<wgpu::TextureView>>,
    black_cube: wgpu::TextureView,
    normal_views: HashMap<String, Option<wgpu::TextureView>>,
    /// Les creux tirés de ces cartes, pour celles qui en ont. Voir [`super::relief`].
    hollow_views: HashMap<String, wgpu::TextureView>,
    /// Normales dont au moins une matière de cette scène réclame les creux.
    hollow_paths: std::collections::HashSet<String>,
    level: wgpu::TextureView,
    /// Cartes de normales sans canal alpha : le bind group le signale par un masque plein.
    unmasked: std::collections::HashSet<String>,
    maskless: wgpu::TextureView,
    glow_views: HashMap<String, Option<wgpu::TextureView>>,
    white: wgpu::TextureView,
    black: wgpu::TextureView,
    flat: wgpu::TextureView,
    pub layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    /// Ensemble des textures et seuil de découpe du matériau.
    cache: HashMap<String, Arc<wgpu::BindGroup>>,
    /// Texture blanche 1x1, pour tout matériau sans diffuse ou dont la texture a échoué.
    default: Arc<wgpu::BindGroup>,
    supports_bc: bool,
    uploaded_bytes: u64,
    /// Images sans vue dans les tables de matériaux.
    water_bytes: u64,
    pub(super) sky_bytes: u64,
    /// Où en était ce compte au dernier envoi, et de quoi l'attendre. Voir [`Self::ship`].
    shipped: (u64, Option<wgpu::SubmissionIndex>),
    // Le choix ne s'applique qu'en relisant tout le cache, ou en le vidant. Sinon
    // deux objets chargés dans la même pièce pourraient garder des qualités différentes.
    side: u32,
    pub(super) next_side: u32,
    /// Ce que gardent toutes les textures du décor, où qu'elles soient. Au-delà, seules celles qui
    /// entourent le joueur : voir [`stream`].
    base: u32,
    /// Nombre d'images prévues pour la prochaine scène.
    planned: Option<usize>,
    /// Estimation initiale du quartier et poids de ses images, pièces comprises.
    scene: Option<SceneImages>,
    /// Ce que les textures du décor peuvent occuper sur la carte, en octets.
    pub(super) memory: u64,
    /// La taille des fichiers déjà envoyés, et ce qu'on en a gardé.
    sources: HashMap<String, Source>,
    /// Combien d'images cette scène a déjà réclamées avant une relecture.
    previous_count: usize,
    /// Des matières entières, pour ce qui se dessine hors du décor : le Pip-Boy, un portrait.
    whole: HashMap<String, Arc<wgpu::BindGroup>>,
    /// Vues propres aux matières portées. Une normale (None) et une couleur (Some(seuil))
    /// ne se lisent pas de la même manière, même quand elles partagent un fichier.
    worn: HashMap<(String, Option<u8>), wgpu::TextureView>,
    /// Les fichiers ont changé : un pack vient d'arriver.
    outdated: bool,
    /// Le côté que la prochaine relecture ne dépassera pas. Voir [`Self::shrink`].
    ceiling: Option<u32>,
    /// Une tenue entière a quitté le cache sans imposer de relecture du décor.
    pub(super) repaint_pending: bool,
    pub(super) near: stream::Loader,
    /// Ce qui se calcule à l'écart et attend d'être envoyé.
    pub(super) fills: super::fills::Fills,
    /// La clé de chaque ancienne texture encore employée ailleurs. La référence faible réserve
    /// son adresse. Seul le cache garde la version courante, même après plusieurs relectures.
    renewed: HashMap<usize, (Weak<wgpu::BindGroup>, String)>,
    tints: HashMap<String, ([f32; 3], Opacity)>,
    /// La couleur et la lueur de chaque matière, par l'adresse de son groupe. Voir [`super::trace`].
    painted: std::sync::Mutex<HashMap<usize, (Weak<wgpu::BindGroup>, [wgpu::TextureView; 2])>>,
}

impl TextureManager {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue, supports_bc: bool, max_anisotropy: u16) -> Self {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Texture Bind Group Layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        multisampled: false,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        multisampled: false,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                texture_entry(4, wgpu::TextureViewDimension::Cube),
                texture_entry(5, wgpu::TextureViewDimension::D2),
                texture_entry(6, wgpu::TextureViewDimension::D2),
                texture_entry(7, wgpu::TextureViewDimension::D2),
            ],
        });

        // Filtrage trilinéaire + anisotropie : indispensable sur le sol du Mojave, vu à
        // rasance sur des dizaines de milliers d'unités.
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("Sampler diffus"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            address_mode_w: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            anisotropy_clamp: max_anisotropy.max(1),
            ..Default::default()
        });

        let white = solid_view(device, queue, [255; 4], true, false);
        let flat = solid_view(device, queue, [128, 128, 255, 0], false, false);
        let maskless = solid_view(device, queue, [255; 4], false, false);
        let black_cube = solid_view(device, queue, [0; 4], false, true);
        let level = solid_view(device, queue, [0; 4], false, false);
        let default = material_group(device, &layout, &sampler, [&white, &flat, &black_cube, &flat, &white, &level]);

        Self {
            source: None,
            sky_views: HashMap::new(),
            painted: Default::default(),
            diffuse_views: HashMap::new(),
            cube_views: HashMap::new(),
            mask_views: HashMap::new(),
            glow_views: HashMap::new(),
            white,
            black: solid_view(device, queue, [0, 0, 0, 255], true, false),
            black_cube,
            normal_views: HashMap::new(),
            hollow_views: HashMap::new(),
            hollow_paths: Default::default(),
            level,
            unmasked: Default::default(),
            maskless,
            flat,
            layout,
            sampler,
            cache: HashMap::new(),
            default,
            supports_bc,
            uploaded_bytes: 0,
            water_bytes: 0,
            sky_bytes: 0,
            shipped: (0, None),
            side: FULL,
            next_side: FULL,
            base: FULL,
            planned: None,
            scene: None,
            memory: 4 << 30,
            sources: HashMap::new(),
            previous_count: 0,
            whole: HashMap::new(),
            worn: HashMap::new(),
            outdated: false,
            ceiling: None,
            repaint_pending: false,
            near: stream::Loader::default(),
            fills: Default::default(),
            renewed: HashMap::new(),
            tints: HashMap::new(),
        }
    }

    /// Les textures du voisinage en place à leur pleine taille, et celles attendues.
    pub fn progress(&self) -> (usize, usize) {
        self.near.progress()
    }

    /// Le choix du joueur oblige à relire toutes les textures. Quand seul le voisinage change, non.
    pub(super) fn stale(&self) -> bool {
        self.outdated
            || self.side != self.next_side
                && (self.reload_base() != self.base || distant(self.side) != distant(self.next_side))
    }

    /// Demande de relire le décor deux fois plus petit, quand il déborde de sa place. Rend `false`
    /// s'il tient, ou s'il est déjà au plus petit.
    ///
    /// Le côté de départ se choisit sur le quartier chargé, mais chaque pièce visitée ajoute ses
    /// images et rien ne les rend : la carte finissait pleine après quelques lieux. Ce qui entoure
    /// le joueur retrouve sa finesse aussitôt, voir [`stream`].
    pub(super) fn shrink(&mut self) -> bool {
        if self.stale() || self.base <= SMALLEST || self.cache_bytes().0 <= self.memory {
            return false;
        }
        (self.outdated, self.ceiling) = (true, Some(self.base / 2));
        true
    }

    // Une relecture vide les sources puis les rapporte peu à peu. Si le joueur
    // change à nouveau de qualité, la partie déjà revenue ne suffit pas à les compter.
    fn scene_count(&self) -> usize {
        self.previous_count.max(self.sources.len())
    }

    // Le tiers restant permet notamment de recharger des détails de près.
    fn base_budget(&self) -> u64 {
        self.memory / 3 * 2
    }

    // Des centaines de petites images des pièces voisines ont pu arriver.
    // Si même les images entières tiennent dans le budget du décor, garder
    // le calcul initial. Sinon, compter toutes les sources comme d'habitude.
    fn reload_base(&self) -> u32 {
        let count = match &self.scene {
            Some(scene) if scene.whole <= self.base_budget() => scene.planned,
            _ => self.scene_count(),
        };
        self.base_for(count, self.next_side)
    }

    /// Le plus grand côté que `count` textures peuvent toutes garder.
    ///
    /// La carte entière en a plus de dix mille, relief compris. En 2K elles demandent quinze
    /// gigaoctets : le chargement s'arrêtait, faute de place, sur une carte de douze.
    fn base_for(&self, count: usize, side: u32) -> u32 {
        // Entre une opaque, à deux tiers d'octet par point avec ses niveaux, et une transparente, au double.
        let fits = |side: u32| count as u64 * u64::from(side).pow(2) <= self.base_budget();
        let mut base = side;
        while base > SMALLEST && !fits(base) {
            base /= 2;
        }
        base
    }

    /// Annonce une scène de `count` textures, et rend ce que chacune en gardera. Vaut dès [`Self::clear`].
    pub(super) fn plan(&mut self, count: usize) -> u32 {
        self.planned = Some(count);
        self.base_for(count, self.next_side)
    }

    /// Demande de relire toutes les textures.
    pub fn reread(&mut self) {
        // Avec un nouveau pack, les anciennes tailles ne garantissent plus rien.
        self.scene = None;
        self.outdated = true;
    }

    /// Adopte la qualité choisie, et rend les textures à relire. Le cache les garde en attendant ;
    /// ce qui s'y ajoute d'ici là a déjà la nouvelle qualité.
    pub(super) fn restart(&mut self) -> Vec<(String, Arc<wgpu::BindGroup>)> {
        self.previous_count = self.scene_count();
        let base = self.reload_base().min(self.ceiling.unwrap_or(u32::MAX)).max(SMALLEST.min(self.next_side));
        if let Some(scene) = &mut self.scene {
            // Certaines vues du tour précédent peuvent être encore en service.
            for (current, _) in scene.views.values_mut() {
                *current = 0;
            }
        }
        self.retire_whole();
        self.adopt_quality(base);
        self.cache.iter().filter(|(key, _)| !is_interface(key) && !key.starts_with(WATER_PREFIX)).map(|(key, group)| (key.clone(), group.clone())).collect()
    }

    /// Remplace une texture du cache. Rend l'ancienne et la nouvelle.
    pub(super) fn renew(
        &mut self, device: &wgpu::Device, queue: &wgpu::Queue, key: &str, image: PreparedTexture, opacity: Opacity,
    ) -> Option<(Arc<wgpu::BindGroup>, Arc<wgpu::BindGroup>)> {
        let old = self.get(key)?;
        let new = self.bind(device, queue, key, &image, true)?;
        self.near.offer(key);
        self.remember(key, &image, opacity, &new);
        self.renewed.insert(Arc::as_ptr(&old) as usize, (Arc::downgrade(&old), key.to_owned()));
        Some((old, new))
    }

    /// Remplace les bruits de l'eau, qui se lisent autrement que les matériaux. Il y en a trop peu
    /// pour les confier à un fil.
    pub(super) fn renew_water(
        &mut self, device: &wgpu::Device, queue: &wgpu::Queue, vfs: &crate::vfs::VirtualFileSystem,
    ) -> Vec<(Arc<wgpu::BindGroup>, Arc<wgpu::BindGroup>)> {
        let keys: Vec<String> = self.cache.keys().filter(|key| key.starts_with(WATER_PREFIX)).cloned().collect();
        let mut renewed = Vec::new();
        for key in keys {
            let Some(old) = self.cache.remove(&key) else { continue };
            match self.water_noise(device, queue, vfs, &key[WATER_PREFIX.len()..]) {
                Some(new) => renewed.push((old, new)),
                None => drop(self.cache.insert(key, old)),
            }
        }
        renewed
    }

    /// Ce qui a remplacé cette texture, si elle l'a été, même plusieurs fois.
    pub(super) fn current(&self, group: &Arc<wgpu::BindGroup>) -> Option<Arc<wgpu::BindGroup>> {
        let (_, key) = self.renewed.get(&(Arc::as_ptr(group) as usize))?;
        self.get(key)
    }

    /// Adopter les nouveaux matériaux avant de rendre les vues qui ne servent plus.
    pub(super) fn repaint<'a>(&mut self, parts: impl Iterator<Item = &'a mut Arc<wgpu::BindGroup>>) {
        for part in parts {
            if let Some(texture) = self.current(part) {
                *part = texture;
            }
        }
        self.repaint_pending = false;
        self.renewed.retain(|_, (old, _)| old.strong_count() > 0);
        self.sweep();
    }

    /// Range une carte de relief, sauf si une texture plus pressée l'a déjà fait lire.
    pub(super) fn keep_normal(
        &mut self, device: &wgpu::Device, queue: &wgpu::Queue, path: &str, image: Option<&PreparedTexture>,
    ) {
        if !self.normal_views.contains_key(path) {
            self.insert_normal(device, queue, path, image, true);
        }
    }

    pub fn supports_bc(&self) -> bool {
        self.supports_bc
    }

    pub fn default_bind_group(&self) -> Arc<wgpu::BindGroup> {
        self.default.clone()
    }

    pub fn cached_count(&self) -> usize {
        self.cache.len()
    }

    /// Somme des octets transmis au GPU depuis le dernier changement de scène.
    pub fn uploaded_bytes(&self) -> u64 {
        self.uploaded_bytes
    }

    /// Une texture RGBA réécrite à chaque image — celle d'une vidéo. Hors cache : son contenu
    /// change soixante fois plus souvent qu'on ne la crée.
    pub fn streamed(&self, device: &wgpu::Device, key: &str, width: u32, height: u32) -> (wgpu::Texture, Arc<wgpu::BindGroup>) {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(key),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = self.bound(device, [&view, &self.flat, &self.black_cube, &self.flat, &self.white, &self.level]);
        (texture, bind_group)
    }

    /// Récupère un bind group déjà en cache.
    /// Les chemins déjà en mémoire vidéo.
    /// Couleur moyenne d'une texture, en linéaire, et si elle a une transparence.
    pub(super) fn tint(&self, key: &str) -> Option<([f32; 3], bool)> {
        self.tints.get(key).map(|&(color, opacity)| (color, opacity != Opacity::Solid))
    }

    pub(super) fn opacity(&self, key: &str) -> Option<Opacity> {
        self.tints.get(key).map(|&(_, opacity)| opacity)
    }

    pub fn known(&self) -> std::collections::HashSet<String> {
        self.cache.keys().cloned().collect()
    }

    /// Range une image faite par le programme sous un nom, comme si elle venait d'un fichier.
    pub fn keep(&mut self, key: &str, image: Arc<wgpu::BindGroup>) {
        self.tints.remove(key);
        self.cache.insert(key.to_string(), image);
    }

    /// Oublie les textures dont le chemin satisfait `which` : ce qui les dessine encore les garde,
    /// et leur mémoire se libère avec lui.
    pub fn forget(&mut self, which: impl Fn(&str) -> bool) {
        // Le miroir compose une nouvelle peau à chaque retouche. Retirer seulement le
        // groupe laissait chaque couleur dans le cache des vues, et dans le budget du décor.
        let before = self.whole.len();
        for (key, _) in self.cache.extract_if(|key, _| which(key)) {
            self.tints.remove(&key);
            self.whole.remove(&key);
            let MaterialKey { diffuse, threshold, .. } = MaterialKey::parse(&key);
            if which(diffuse) {
                self.diffuse_views.remove(&(diffuse.to_owned(), threshold));
                self.sources.remove(diffuse);
                if let Some(scene) = &mut self.scene
                    && let Some((_, cost)) = scene.views.remove(diffuse)
                {
                    scene.whole -= cost;
                }
            }
        }
        if self.whole.len() != before {
            self.worn.retain(|(path, cut), _| self.whole.keys().any(|key| {
                let m = MaterialKey::parse(key);
                match cut {
                    Some(alpha) => path == m.diffuse && *alpha == m.threshold,
                    None => m.normal == Some(path.as_str()),
                }
            }));
        }
        self.sweep();
    }

    pub fn get(&self, key: &str) -> Option<Arc<wgpu::BindGroup>> {
        self.cache.get(key).cloned()
    }

    /// Un bruit de pente est linéaire, même lorsque son DDS est en RGBA8.
    pub(super) fn water_noise(
        &mut self, device: &wgpu::Device, queue: &wgpu::Queue, vfs: &crate::vfs::VirtualFileSystem, path: &str,
    ) -> Option<Arc<wgpu::BindGroup>> {
        let key = format!("{WATER_PREFIX}{}", path.to_ascii_lowercase());
        if let Some(group) = self.get(&key) {
            return Some(group);
        }
        let bytes = vfs.read_texture(path).ok()?;
        // Les bruits du jeu sont des DDS non compressés, disponibles même sans BC.
        let image = if self.supports_bc {
            prepare(bytes, true)?
        } else {
            dds::parse(bytes.clone())
                .filter(|img| !img.is_cube() && !img.format.is_block_compressed())
                .map(PreparedTexture::Dds)
                .or_else(|| prepare(bytes, false))?
        };
        let view = self.upload_levels(device, queue, path, &image, false, distant(self.side))?;
        self.water_bytes += view_bytes(&view);
        let group = self.bound(device, [&view, &self.flat, &self.black_cube, &self.flat, &self.white, &self.level]);
        self.cache.insert(key, group.clone());
        Some(group)
    }

    /// Uploade une texture préparée et la met en cache sous `key`. Si `key` est déjà connue, la
    /// version en cache est renvoyée sans rien uploader.
    pub fn insert(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        key: &str,
        mut prepared: PreparedTexture,
    ) -> Arc<wgpu::BindGroup> {
        if let Some(existing) = self.cache.get(key) {
            return existing.clone();
        }
        adjust_coverage(key, &mut prepared);
        let Some(bind_group) = self.bind(device, queue, key, &prepared, false) else {
            return self.default.clone();
        };
        self.remember(key, &prepared, prepared.opacity(), &bind_group);
        bind_group
    }

    /// La pièce a pu lire la normale sur son fil. Ne pas remplacer une carte
    /// déjà installée pendant ce temps, ni perdre ses creux si elle en demande.
    pub(super) fn room_normal(
        &mut self, device: &wgpu::Device, queue: &wgpu::Queue, key: &str, path: &str, data: Vec<u8>,
    ) {
        if self.source.is_some() && !self.cache.contains_key(key) && !self.normal_views.contains_key(path) {
            self.plan_hollows(std::iter::once(key));
            let image = prepare(data, self.supports_bc);
            self.insert_normal(device, queue, path, image.as_ref(), true);
        }
    }

    /// Comme [`Self::insert`], pour une texture du décor : elle garde la taille commune, et reprend la
    /// sienne quand le joueur s'approche.
    pub(super) fn insert_scenery(
        &mut self, device: &wgpu::Device, queue: &wgpu::Queue, key: &str, mut prepared: PreparedTexture, opacity: Opacity,
    ) {
        if !self.cache.contains_key(key) {
            adjust_coverage(key, &mut prepared);
            self.insert_ready(device, queue, key, &prepared, opacity);
        }
    }

    /// La matière à sa pleine taille, si elle est déjà en mémoire. Ce qui se dessine hors du décor n'a
    /// pas de distance : personne ne viendrait lui rendre ses détails.
    pub(super) fn get_whole(&self, key: &str) -> Option<Arc<wgpu::BindGroup>> {
        self.whole.get(key).or_else(|| self.cache.get(key).filter(|_| !self.reduced(key))).cloned()
    }

    /// Range une matière à sa pleine taille, à côté de la version réduite que le décor garde.
    pub(super) fn insert_whole(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, key: &str, mut prepared: PreparedTexture) -> Arc<wgpu::BindGroup> {
        // Même si la première à l'afficher est une arme en main, c'est la taille de fond qui
        // doit rester dans le cache commun. Sinon revenir à 1K y laisserait sa version 4K.
        let (diffuse, normal) = material_paths(key);
        let scenery = matches!(prepared, PreparedTexture::Dds(_))
            && !diffuse.contains(':') && !is_interface(diffuse) && !is_distant(diffuse);
        let read = normal.filter(|path| {
            !self.normal_views.contains_key(*path)
                || (self.reduced(path) && !self.worn.contains_key(&(path.to_string(), None)))
        });
        let relief = read.and_then(|path| {
            let image = self.source.as_ref().and_then(|vfs| vfs.read_texture(path).ok())
                .and_then(|bytes| prepare(bytes, self.supports_bc));
            // Une seule lecture pour le fond et la version de près.
            if !self.normal_views.contains_key(path) {
                self.plan_hollows(std::iter::once(key));
                self.insert_normal(device, queue, path, image.as_ref(), scenery);
            }
            image
        });
        adjust_coverage(key, &mut prepared);
        if !self.cache.contains_key(key) {
            let Some(group) = self.bind(device, queue, key, &prepared, scenery) else { return self.default.clone() };
            if scenery {
                self.near.offer(key);
            }
            self.remember(key, &prepared, prepared.opacity(), &group);
        }
        if !self.reduced(key) {
            return self.cache[key].clone();
        }
        // Le fond peut déjà avoir toute la couleur et ne manquer que de relief,
        // ou l'inverse. Les autres matières de la tenue réutilisent la même vue.
        let threshold = MaterialKey::parse(key).threshold;
        let sharper = self.reduced(diffuse);
        let color_key = (diffuse.to_owned(), Some(threshold));
        if sharper && !self.worn.contains_key(&color_key) {
            let PreparedTexture::Dds(image) = &prepared else { return self.cache[key].clone() };
            let Some(view) = stream::upload(device, queue, diffuse, image, true, self.side) else {
                return self.cache[key].clone();
            };
            self.worn.insert(color_key.clone(), view);
        }
        let relief_key = normal.filter(|path| self.reduced(path)).map(|path| (path.to_owned(), None));
        if let (Some(id), Some(PreparedTexture::Dds(image))) = (&relief_key, relief)
            && let Some(view) = stream::upload(device, queue, &id.0, &image, false, self.side)
        {
            self.worn.insert(id.clone(), view);
        }
        let sharp = relief_key.and_then(|id| self.worn.get(&id));
        if !sharper && sharp.is_none() {
            return self.cache[key].clone();
        }
        let color = if sharper {
            &self.worn[&color_key]
        } else {
            let Some(view) = self.diffuse_views.get(&(color_key.0, threshold)) else { return self.cache[key].clone() };
            view
        };
        let group = self.dress(device, key, color, sharp);
        self.whole.insert(key.to_owned(), group.clone());
        group
    }

    fn reduced(&self, key: &str) -> bool {
        let (diffuse, normal) = material_paths(key);
        let cut = |path: &str| self.sources.get(path).is_some_and(|s| s.held < s.side.min(self.side));
        cut(diffuse) || normal.is_some_and(cut)
    }

    fn remember(&mut self, key: &str, prepared: &PreparedTexture, opacity: Opacity, group: &Arc<wgpu::BindGroup>) {
        if let Some(tint) = average(prepared) {
            self.tints.insert(key.to_string(), (tint, opacity));
        }
        self.cache.insert(key.to_string(), group.clone());
    }

    pub(super) fn insert_ready(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        key: &str,
        prepared: &PreparedTexture,
        opacity: Opacity,
    ) -> Arc<wgpu::BindGroup> {
        if let Some(existing) = self.cache.get(key) {
            return existing.clone();
        }

        let Some(bind_group) = self.bind(device, queue, key, prepared, true) else {
            return self.default.clone();
        };

        self.near.offer(key);
        self.remember(key, prepared, opacity, &bind_group);
        bind_group
    }

    /// Le monde lit toutes les normales avant d'assembler les matériaux.
    pub(super) fn plan_hollows<'a>(&mut self, keys: impl Iterator<Item = &'a str>) {
        self.hollow_paths.extend(keys.filter_map(|key| {
            let material = MaterialKey::parse(key);
            material.normal.filter(|_| material.relief).map(str::to_owned)
        }));
    }

    pub(super) fn insert_normal(
        &mut self, device: &wgpu::Device, queue: &wgpu::Queue,
        path: &str, image: Option<&PreparedTexture>, scenery: bool,
    ) {
        let side = self.limit(path, scenery);
        let view = image.and_then(|image| self.upload_levels(device, queue, path, image, false, side));
        // Un DXT1 se lit à 1 partout : 4 050 des 7 609 cartes du jeu, trottoirs et béton en tête.
        if matches!(image, Some(PreparedTexture::Dds(img)) if img.format == DdsFormat::Bc1) {
            self.unmasked.insert(path.to_owned());
        }
        // Un chargement en lance des centaines : les prendre en route, plutôt que tous à la fin.
        self.fills.settle(queue, false);
        if self.hollow_paths.contains(path) {
            self.insert_hollows(device, path, image);
        }
        // Mémoriser aussi les fichiers absents pour éviter de les redemander à chaque matériau.
        self.normal_views.insert(path.to_owned(), view);
    }

    fn insert_hollows(&mut self, device: &wgpu::Device, path: &str, image: Option<&PreparedTexture>) {
        if let Some(view) = image.and_then(|image| super::relief::view_of(device, &mut self.fills, image)) {
            self.hollow_views.insert(path.to_owned(), view);
            // La normale et sa couleur étaient parfois déjà en place.
            // Les creux seuls ne font pas avancer le compteur d'envois.
            self.near.forget_footprint();
        }
    }

    /// Le côté que garde un fichier. Une peau de visage se compose en 512, trop petite pour y gagner.
    fn limit(&self, path: &str, scenery: bool) -> u32 {
        match scenery {
            _ if is_distant(path) => distant(self.side),
            true if path.contains(':') => self.side,
            true => self.base,
            false => self.side,
        }
    }

    pub(super) fn has_normal(&self, key: &str) -> bool {
        material_paths(key).1.and_then(|path| self.normal_views.get(path)).is_some_and(Option::is_some)
    }

    fn bind(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        key: &str,
        prepared: &PreparedTexture,
        scenery: bool,
    ) -> Option<Arc<wgpu::BindGroup>> {
        let MaterialKey { diffuse, normal, cube, mask, threshold, glow, relief } = MaterialKey::parse(key);
        if let Some(path) = cube && !self.cube_views.contains_key(path) {
            let view = self.environment_view(device, queue, path, true);
            self.cube_views.insert(path.to_owned(), view);
        }
        if let Some(path) = mask && !self.mask_views.contains_key(path) {
            let view = self.environment_view(device, queue, path, false);
            self.mask_views.insert(path.to_owned(), view);
        }
        if let Some(path) = glow && !self.glow_views.contains_key(path) {
            let image = self.source.as_ref()
                .and_then(|vfs| vfs.read_texture(path).ok())
                .and_then(|bytes| prepare(bytes, self.supports_bc));
            let view = image.and_then(|image| self.upload_levels(device, queue, path, &image, true, self.side.min(ACCESSORY)));
            self.glow_views.insert(path.to_owned(), view);
        }
        if let Some(path) = normal {
            let known = self.normal_views.contains_key(path);
            let first = relief && !self.hollow_paths.contains(path);
            if first {
                self.hollow_paths.insert(path.to_owned());
            }
            if !known || first {
                let image = self.source.as_ref()
                    .and_then(|vfs| vfs.read_texture(path).ok())
                    .and_then(|bytes| prepare(bytes, self.supports_bc));
                if known {
                    // Une nouvelle pièce réclame les creux d'une normale jusque-là
                    // réservée à un mur. Ne pas remplacer la normale déjà en place.
                    self.insert_hollows(device, path, image.as_ref());
                } else {
                    self.insert_normal(device, queue, path, image.as_ref(), scenery);
                }
            }
        }
        let variant = (diffuse.to_owned(), threshold);
        if !self.diffuse_views.contains_key(&variant) {
            let side = self.limit(diffuse, scenery);
            let view = self.upload_levels(device, queue, diffuse, prepared, true, side)?;
            self.diffuse_views.insert(variant.clone(), view);
        }
        Some(self.dress(device, key, &self.diffuse_views[&variant], None))
    }

    /// Assemble une matière dont les cartes sont déjà en mémoire, avec la couleur donnée, et la carte
    /// de normales si l'appelant en a une meilleure.
    fn dress(&self, device: &wgpu::Device, key: &str, view: &wgpu::TextureView, sharper: Option<&wgpu::TextureView>) -> Arc<wgpu::BindGroup> {
        let MaterialKey { normal, cube, mask, glow, relief, .. } = MaterialKey::parse(key);
        let blank = if normal.is_some_and(|p| self.unmasked.contains(p)) { &self.maskless } else { &self.flat };
        let level = normal.filter(|_| relief).and_then(|p| self.hollow_views.get(p)).unwrap_or(&self.level);
        let normal = sharper.or_else(|| self.normal_views.get(normal?)?.as_ref()).unwrap_or(&self.flat);
        let cube = cube.and_then(|p| self.cube_views.get(p)?.as_ref()).unwrap_or(&self.black_cube);
        let mask = mask.and_then(|p| self.mask_views.get(p)?.as_ref()).unwrap_or(blank);
        // Sans carte, toute la surface émet ; carte introuvable, rien n'émet.
        let glow = match glow {
            Some(path) => self.glow_views.get(path).and_then(Option::as_ref).unwrap_or(&self.black),
            None => &self.white,
        };
        self.bound(device, [view, normal, cube, mask, glow, level])
    }

    fn bound(
        &self, device: &wgpu::Device, views: [&wgpu::TextureView; 6],
    ) -> Arc<wgpu::BindGroup> {
        let group = material_group(device, &self.layout, &self.sampler, views);
        if super::trace::available(device) {
            let mut painted = self.painted.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            painted.insert(Arc::as_ptr(&group) as usize, (Arc::downgrade(&group), [views[0].clone(), views[4].clone()]));
        }
        group
    }

    /// La couleur et la lueur d'une matière, que les rayons lisent sans passer par son groupe.
    pub(super) fn views_of(&self, group: &Arc<wgpu::BindGroup>) -> [wgpu::TextureView; 2] {
        let painted = self.painted.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        painted.get(&(Arc::as_ptr(group) as usize)).map_or_else(|| [self.white.clone(), self.white.clone()], |(_, views)| views.clone())
    }

    pub(super) fn blank(&self) -> &wgpu::TextureView {
        &self.white
    }

    /// Une vue retient sa texture : celles que plus rien ne dessine rendent ici leur mémoire.
    pub(super) fn sweep(&self) {
        let mut painted = self.painted.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        painted.retain(|_, (group, _)| group.strong_count() > 0);
    }

    fn environment_view(
        &mut self, device: &wgpu::Device, queue: &wgpu::Queue, path: &str, cube: bool,
    ) -> Option<wgpu::TextureView> {
        let bytes = self.source.as_ref()?.read_texture(path).ok()?;
        let image = if cube {
            prepare_cube(bytes, self.supports_bc)?
        } else {
            prepare(bytes, self.supports_bc)?
        };
        // La couleur du cube vient du fichier sRGB. Un masque représente une intensité linéaire.
        self.upload_levels(device, queue, path, &image, cube, self.side.min(ACCESSORY))
    }

    pub(super) fn has_environment(&self, key: &str) -> bool {
        MaterialKey::parse(key).cube.and_then(|p| self.cube_views.get(p)).is_some_and(Option::is_some)
    }

    /// Uploade une texture et rend sa vue, sans bind group ni cache.
    ///
    /// C'est la voie du ciel : ses textures ne se dessinent pas une par une comme les matériaux du
    /// décor mais toutes ensemble dans un même bind group — quatre couches de nuages, la lune —
    /// que le shader échantillonne d'un seul tenant.
    pub fn upload(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        key: &str,
        prepared: PreparedTexture,
    ) -> Option<wgpu::TextureView> {
        self.upload_levels(device, queue, key, &prepared, true, distant(self.side))
    }

    /// Fait partir ce qui attend, par tranches de [`CONVOY`].
    ///
    /// Une texture passe par une copie que la carte garde jusqu'à l'envoi suivant. Un chargement
    /// n'envoyait rien avant sa première image, et tout y était donc en double.
    fn ship(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        if self.uploaded_bytes - self.shipped.0 < CONVOY {
            return;
        }
        let sent = queue.submit([]);
        if let Some(before) = self.shipped.1.replace(sent) {
            let _ = device.poll(wgpu::PollType::Wait { submission_index: Some(before), timeout: Some(std::time::Duration::from_millis(250)) });
        }
        self.shipped.0 = self.uploaded_bytes;
    }

    fn upload_levels(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        key: &str,
        prepared: &PreparedTexture,
        srgb: bool,
        side: u32,
    ) -> Option<wgpu::TextureView> {
        // Le tri des transparences a déjà vu l'alpha du niveau d'origine.
        // La réduction ne change que la texture créée, sans recopier ses pixels.
        let (format, width, height, levels) = match prepared {
            PreparedTexture::Dds(img) => {
                let levels = mip_levels(img, key, side)?;
                let (w, h, _) = img.mip(levels.start as usize)?;
                (wgpu_format(img.upload_format(), srgb), w, h, levels)
            }
            PreparedTexture::Rgba8 { width, height, .. } => {
                (wgpu_format(DdsFormat::Rgba8, srgb), *width, *height, 0..1)
            }
        };
        let cube = matches!(prepared, PreparedTexture::Dds(img) if img.is_cube());
        if width == 0 || height == 0 || width.max(height) > device.limits().max_texture_dimension_2d {
            return None;
        }

        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(key),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: if cube { 6 } else { 1 } },
            mip_level_count: levels.len() as u32,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });

        match prepared {
            PreparedTexture::Dds(img) => {
                let (whole, bytes) = img.whole();
                // whole inclut les niveaux retirés et les six faces des reflets.
                // Compter chaque vue, en RGBA si le DDS est décompressé.
                if let Some(scene) = &mut self.scene {
                    scene.add(key, bytes);
                }
                // Un relief réduit peut aussi servir de masque en pleine taille. Le
                // même chemin n'assure la pleine taille que si toutes ses vues l'ont.
                let held = width.max(height);
                let source = self.sources.entry(key.to_owned()).or_insert(Source { side: whole, bytes, held });
                source.held = source.held.min(held);
                for face in 0..if cube { 6 } else { 1 } {
                    for (target, source) in levels.clone().enumerate() {
                        let (w, h, data) = img.face_mip(face, source as usize)?;
                        let data = transfer(img, w, h, data);
                        write_level(queue, &texture, [face as u32, target as u32, 0], w, h, &data, img.upload_format());
                        self.uploaded_bytes += data.len() as u64;
                    }
                }
            }
            PreparedTexture::Rgba8 { width, height, pixels } => {
                write_level(queue, &texture, [0; 3], *width, *height, pixels, DdsFormat::Rgba8);
                self.uploaded_bytes += pixels.len() as u64;
                if let Some(scene) = &mut self.scene {
                    scene.add(key, pixels.len());
                }
            }
        }

        self.ship(device, queue);
        Some(view_of(&texture, cube))
    }

    /// Vide le cache (changement de scène). Les bind groups encore référencés par des groupes
    /// de rendu restent valides grâce au comptage de références.
    pub fn clear(&mut self) {
        self.cache.clear();
        self.tints.clear();
        self.renewed.clear();
        self.repaint_pending = false;
        self.hollow_paths.clear();
        self.previous_count = 0;
        let count = self.planned.take();
        self.scene = count.map(|planned| SceneImages { planned, ..Default::default() });
        self.adopt_quality(self.base_for(count.unwrap_or(0), self.next_side));
        // Les vues des rayons retiennent les anciennes couleurs jusqu'au prochain tri.
        self.sweep();
    }

    fn adopt_quality(&mut self, base: u32) {
        self.sky_views.clear();
        self.diffuse_views.clear();
        self.cube_views.clear();
        self.mask_views.clear();
        self.glow_views.clear();
        self.normal_views.clear();
        self.hollow_views.clear();
        self.unmasked.clear();
        self.sources.clear();
        self.whole.clear();
        self.worn.clear();
        self.uploaded_bytes = 0;
        self.water_bytes = 0;
        self.sky_bytes = 0;
        self.shipped.0 = 0;
        self.side = self.next_side;
        self.base = base;
        self.outdated = false;
        self.ceiling = None;
        self.near.clear();
    }
}

/// Volume utile des niveaux de la texture, sans l'alignement propre à la carte.
pub(super) fn view_bytes(view: &wgpu::TextureView) -> u64 {
    let t = view.texture();
    let (w, h) = (t.width(), t.height());
    let (bw, bh) = t.format().block_dimensions();
    let blocks: u64 = (0..t.mip_level_count()).map(|i| {
        u64::from((w >> i).max(1).div_ceil(bw)) * u64::from((h >> i).max(1).div_ceil(bh))
    }).sum();
    blocks * u64::from(t.format().block_copy_size(None).unwrap_or(0)) * u64::from(t.depth_or_array_layers())
}

/// Aucune limite de taille : le plus grand choix du joueur.
const FULL: u32 = 4096;
/// Ce qu'un chargement laisse attendre avant un envoi : le double en est la surcharge au plus.
const CONVOY: u64 = 128 << 20;
/// Ce qu'une texture garde au moins, même au bout de la carte. Les creux se calculent sur cette taille.
const SMALLEST: u32 = 256;
/// Les masques, les lueurs et les reflets, que rien n'affine de près. Ceux du jeu tiennent dedans.
const ACCESSORY: u32 = 1024;

#[derive(Default)]
struct SceneImages {
    planned: usize,
    whole: u64,
    /// Par fichier, poids des vues du tour en cours et maximum déjà compté.
    views: HashMap<String, (u64, u64)>,
}

impl SceneImages {
    // Une pièce peut ajouter des fichiers au milieu d'une relecture.
    // Garder les anciens tant qu'ils manquent, sans compter deux fois
    // le même mur à chaque changement de qualité.
    fn add(&mut self, path: &str, bytes: usize) {
        let (current, counted) = self.views.entry(path.to_owned()).or_default();
        *current += bytes as u64;
        if *current > *counted {
            self.whole += *current - *counted;
            *counted = *current;
        }
    }
}

/// Un fichier : son plus grand côté, les octets de tous ses niveaux, et le côté gardé.
#[derive(Clone, Copy)]
struct Source {
    side: u32,
    bytes: usize,
    held: u32,
}

/// Le ciel, les effets et le paysage lointain sont vus de loin par nature : ils restent entiers, sauf
/// si le joueur a choisi les plus petites textures.
fn distant(side: u32) -> u32 {
    if side < ACCESSORY { side } else { FULL }
}

/// Une image dont la distance du modèle ne dit pas la taille utile.
fn is_distant(path: &str) -> bool {
    path.split(['/', '\\']).any(|part| ["lod", "landscapelod", "effects", "sky"].iter().any(|name| part.eq_ignore_ascii_case(name)))
}

/// Le bruit d'une eau, sous une clé à part : le même fichier peut servir d'image ordinaire.
const WATER_PREFIX: &str = "water|";

// Les canaux sRGB arrivent sur 5 ou 6 bits (DXT) ou 8 bits (RGBA).
// Convertir chaque valeur possible une seule fois, sans arrondir le RGB565 sur 8 bits.
fn linear_table<const N: usize>() -> [f32; N] {
    std::array::from_fn(|i| {
        let v = i as f32 / (N - 1) as f32;
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    })
}

/// La couleur moyenne d'une image, en linéaire.
///
/// Un des derniers niveaux a déjà fait la moyenne : soixante-quatre blocs y suffisent. Des formats
/// compressés on ne lit que les deux couleurs extrêmes de chaque bloc, dont le milieu est la
/// moyenne à quelques pour cent près.
fn average(prepared: &PreparedTexture) -> Option<[f32; 3]> {
    const SAMPLES: usize = 64;
    static RGBA: LazyLock<[f32; 256]> = LazyLock::new(linear_table);
    static DXT: LazyLock<([f32; 32], [f32; 64])> = LazyLock::new(|| (linear_table(), linear_table()));
    let mut sum = [0.0f32; 3];
    let mut count = 0.0f32;
    let mut take = |rgb: [f32; 3]| {
        for (total, value) in sum.iter_mut().zip(rgb) {
            *total += value;
        }
        count += 1.0;
    };
    let raw = |data: &[u8], take: &mut dyn FnMut([f32; 3])| {
        let table = &*RGBA;
        let texels = data.len() / 4;
        for i in (0..texels).step_by((texels / SAMPLES).max(1)) {
            take(std::array::from_fn(|c| table[usize::from(data[4 * i + c])]));
        }
    };
    match prepared {
        PreparedTexture::Rgba8 { pixels, .. } => raw(pixels, &mut take),
        PreparedTexture::Dds(img) => {
            let (_, _, data) = (0..img.mip_count() as usize)
                .rev()
                .filter_map(|level| img.mip(level))
                .find(|(w, h, _)| *w.min(h) >= 16)
                .or_else(|| img.mip(0))?;
            if !img.format.is_block_compressed() {
                raw(data, &mut take);
            } else {
                let (rb, g) = &*DXT;
                let (size, at) = if img.format == DdsFormat::Bc1 { (8, 0) } else { (16, 8) };
                let blocks = data.len() / size;
                for i in (0..blocks).step_by((blocks / SAMPLES).max(1)) {
                    for end in 0..2 {
                        let from = i * size + at + 2 * end;
                        let c = usize::from(u16::from_le_bytes([data[from], data[from + 1]]));
                        take([rb[c >> 11], g[c >> 5 & 63], rb[c & 31]]);
                    }
                }
            }
        }
    }
    (count > 0.0).then(|| sum.map(|v| v / count))
}

fn is_interface(key: &str) -> bool {
    key.starts_with(UI_PREFIX)
        || key
            .split(['/', '\\'])
            .any(|part| ["menus", "fonts", "interface"].iter().any(|name| part.eq_ignore_ascii_case(name)))
}

/// Seul le premier niveau doit avoir des dimensions multiples du bloc pour
/// créer la texture. Les suivants restent utiles au loin, jusqu'au texel 1×1.
/// On commence au premier niveau dont le plus grand côté tient dans `side`.
fn mip_levels(img: &dds::DdsImage, key: &str, side: u32) -> Option<std::ops::Range<u32>> {
    let end = img.mip_count();
    let mut aligned = end;
    if img.format.is_block_compressed() {
        aligned = (0..end)
            .take_while(|&i| img.mip(i as usize).is_some_and(|(w, h, _)| w % 4 == 0 && h % 4 == 0))
            .count() as u32;
        // Une image entière de moins d'un bloc peut se transférer en RGBA.
        if aligned == 0 && !img.upload_format().is_block_compressed() {
            aligned = end;
        }
    }
    let last = aligned.checked_sub(1)?;
    // Les menus et les polices gardent exactement leur échantillonnage.
    if is_interface(key) {
        return Some(0..aligned);
    }
    let fits = |&i: &u32| img.mip(i as usize).is_some_and(|(w, h, _)| w.max(h) <= side);
    Some((0..last).find(fits).unwrap_or(last)..end)
}

/// Oublie les niveaux que la carte n'aura pas : la carte entière en 2K en tenait quinze gigaoctets.
pub(super) fn shrink(key: &str, prepared: &mut PreparedTexture, base: u32) {
    let path = material_paths(key).0;
    if let PreparedTexture::Dds(image) = prepared
        && !path.contains(':') && !is_distant(path)
        && let Some(levels) = mip_levels(image, path, base)
    {
        image.trim(levels.start);
    }
}

fn write_level(
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    [face, level, top]: [u32; 3],
    width: u32,
    height: u32,
    data: &[u8],
    format: DdsFormat,
) {
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: level,
            origin: wgpu::Origin3d { x: 0, y: top, z: face },
            aspect: wgpu::TextureAspect::All,
        },
        data,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(format.bytes_per_row(width)),
            rows_per_image: Some(format.rows(height)),
        },
        // Un mip BC1 de 2×2 occupe un bloc physique de 4×4. La copie porte
        // sur le bloc entier, le shader voit toujours les dimensions logiques.
        wgpu::Extent3d { width, height, depth_or_array_layers: 1 }.physical_size(texture.format()),
    );
}

fn texture_entry(binding: u32, dimension: wgpu::TextureViewDimension) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            multisampled: false,
            view_dimension: dimension,
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
        },
        count: None,
    }
}

fn view_of(texture: &wgpu::Texture, cube: bool) -> wgpu::TextureView {
    texture.create_view(&wgpu::TextureViewDescriptor {
        dimension: cube.then_some(wgpu::TextureViewDimension::Cube),
        ..Default::default()
    })
}

fn solid_view(device: &wgpu::Device, queue: &wgpu::Queue, rgba: [u8; 4], srgb: bool, cube: bool) -> wgpu::TextureView {
    let size = wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: if cube { 6 } else { 1 } };
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("Texture neutre"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu_format(DdsFormat::Rgba8, srgb),
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });

    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &rgba.repeat(size.depth_or_array_layers as usize),
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4), rows_per_image: Some(1) },
        size,
    );

    view_of(&texture, cube)
}

/// Dans l'ordre : couleur, normales, environnement, masque, lueur et creux.
fn material_group(
    device: &wgpu::Device, layout: &wgpu::BindGroupLayout, sampler: &wgpu::Sampler,
    [diffuse, normal, cube, mask, glow, level]: [&wgpu::TextureView; 6],
) -> Arc<wgpu::BindGroup> {
    Arc::new(device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("Diffuse et normale"),
        layout,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(diffuse) },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(sampler) },
            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(normal) },
            wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::Sampler(sampler) },
            wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(cube) },
            wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(mask) },
            wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::TextureView(glow) },
            wgpu::BindGroupEntry { binding: 7, resource: wgpu::BindingResource::TextureView(level) },
        ],
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn little_images_from_nearby_rooms_keep_the_initial_limit_when_there_is_space() {
        let Some(gpu) = crate::render::Gpu::take() else { return };
        let mut t = TextureManager::new(&gpu.device, &gpu.queue, false, 1);
        t.memory = 512 << 20;
        t.next_side = 1024;
        assert_eq!(t.plan(48), 1024);
        t.clear();
        // Les pièces ajoutent de petites images. Les compter toutes comme des
        // images 2K ferait passer de 2K à 1K au retour du réglage initial.
        let small = Source { side: 64, bytes: 4096, held: 64 };
        t.sources.extend((0..120).map(|n| (n.to_string(), small)));
        t.next_side = 4096;
        let budget = t.memory / 3 * 2;
        t.scene.as_mut().unwrap().add("sol", budget as usize);
        assert!(t.stale());
        t.restart();
        assert_eq!(t.base, 2048);
        // Une relecture à peine commencée ne perd pas le poids de la précédente.
        t.scene.as_mut().unwrap().add("mur", 1);
        t.next_side = 1024;
        t.restart();
        t.sources.insert("mur".into(), small);
        t.next_side = 4096;
        assert!(!t.stale());
        t.restart();
        assert_eq!(t.base, 1024);
        // Un autre quartier, puis un autre pack, ont chacun leur propre estimation.
        t.plan(48);
        t.clear();
        assert_eq!(t.base, 2048);
        t.sources.extend((0..120).map(|n| (n.to_string(), small)));
        t.reread();
        t.restart();
        assert_eq!(t.base, 1024);
    }

    #[test]
    fn a_reduced_image_still_counts_its_missing_levels_and_the_cost_of_unpacking() {
        let Some(gpu) = crate::render::Gpu::take() else { return };
        let (device, queue) = (&gpu.device, &gpu.queue);
        let mut t = TextureManager::new(device, queue, false, 1);
        t.plan(1);
        t.clear();
        let mut image = dds::DdsImage::from_levels(DdsFormat::Bc1,
            vec![(8, 8, vec![0; 32]), (4, 4, vec![0; 8])], false).for_upload(false).unwrap();
        image.trim(1);
        let prepared = PreparedTexture::Dds(image);
        for views in 1..=2 {
            t.upload_levels(device, queue, "mur.dds", &prepared, true, 4).unwrap();
            assert_eq!(t.scene.as_ref().unwrap().whole, views * (8 * 8 + 4 * 4) * 4);
        }
        // Les six faces du reflet figurent déjà dans la chaîne du DDS.
        let mut cube = dxt1(4);
        cube[112..116].copy_from_slice(&0xfe00u32.to_le_bytes());
        cube.resize(128 + 6 * 8, 0);
        let env = prepare_cube(cube, false).unwrap();
        let before = t.scene.as_ref().unwrap().whole;
        t.upload_levels(device, queue, "reflet.dds", &env, true, 4).unwrap();
        assert_eq!(t.scene.as_ref().unwrap().whole - before, 6 * 4 * 4 * 4);
    }

    #[test]
    fn a_new_room_during_a_reload_counts_the_wall_that_is_still_pending() {
        let Some(gpu) = crate::render::Gpu::take() else { return };
        let (device, queue) = (&gpu.device, &gpu.queue);
        let mut t = TextureManager::new(device, queue, false, 1);
        t.memory = 512 * 512 * 3 / 2;
        t.next_side = 512;
        t.plan(1);
        t.clear();
        let upload = |t: &mut TextureManager, key, w, h| {
            let level = (w, h, vec![0; (w * h * 4) as usize]);
            let image = dds::DdsImage::from_levels(DdsFormat::Rgba8, vec![level], false);
            t.upload_levels(device, queue, key, &PreparedTexture::Dds(image), true, 512).unwrap();
        };
        upload(&mut t, "sol.dds", 256, 128);
        upload(&mut t, "mur.dds", 256, 128);
        t.next_side = 256;
        t.restart();
        upload(&mut t, "sol.dds", 256, 128);
        t.next_side = 512;
        assert_eq!(t.reload_base(), 512); // Le sol a été remplacé, pas ajouté.
        upload(&mut t, "porte.dds", 1, 1);
        t.restart();
        assert_eq!(t.base, 256); // Les trois réunies dépassent la limite de quatre octets.
    }

    #[test]
    fn interrupting_a_reload_still_budgets_the_whole_scene() {
        let Some(gpu) = crate::render::Gpu::take() else { return };
        let (device, queue) = (&gpu.device, &gpu.queue);
        let mut textures = TextureManager::new(&device, &queue, false, 1);
        textures.memory = 512 << 20;
        textures.next_side = 1024;
        let image = Source { side: 2048, bytes: 4 << 20, held: 512 };
        textures.sources.extend((0..1024).map(|n| (n.to_string(), image)));
        textures.restart();
        assert_eq!(textures.base, 512);

        // Seule la première image est revenue. Augmenter la taille de près ne change
        // rien à la taille de fond, même si un nouveau pack oblige à tout relire.
        textures.sources.insert("0".into(), image);
        textures.next_side = 2048;
        assert!(!textures.stale());
        for _ in 0..2 {
            textures.reread();
            assert!(textures.stale());
            textures.restart();
            assert_eq!(textures.base, 512);
        }

        // La pièce suivante a son propre budget.
        textures.clear();
        textures.sources.insert("mur".into(), image);
        textures.restart();
        assert_eq!(textures.base, 2048);
    }

    #[test]
    fn replacing_a_texture_changes_the_light_it_reflects() {
        let Some(gpu) = crate::render::Gpu::take() else { return };
        let (device, queue) = (&gpu.device, &gpu.queue);
        let mut textures = TextureManager::new(&device, &queue, false, 1);
        let key = "mur.dds";
        let wall = |rgba: [u8; 4]| {
            PreparedTexture::Dds(dds::DdsImage::from_levels(DdsFormat::Rgba8, vec![(1, 1, rgba.to_vec())], rgba[3] < 255))
        };
        let red = wall([255, 0, 0, 128]);
        let first = textures.insert_ready(&device, &queue, key, &red, Opacity::Other);
        assert_eq!(textures.tint(key), Some(([1.0, 0.0, 0.0], true)));

        textures.reread();
        textures.restart();
        let blue = wall([0, 0, 255, 255]);
        let (_, fresh) = textures.renew(&device, &queue, key, blue, Opacity::Solid).unwrap();
        assert!(Arc::ptr_eq(&textures.current(&first).unwrap(), &fresh));
        assert_eq!(textures.tint(key), Some(([0.0, 0.0, 1.0], false)));
    }

    #[test]
    fn average_linearizes_native_channels_before_mixing() {
        let convert = |v: f32| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
        // Une extrémité noire, l'autre avec un vert sur 6 bits. Ne pas passer par du RGBA8.
        let endpoint = (1u16 << 11 | 41 << 5 | 17).to_le_bytes();
        let expected = [1.0 / 31.0, 41.0 / 63.0, 17.0 / 31.0].map(|v| convert(v) * 0.5);
        for fmt in [DdsFormat::Bc1, DdsFormat::Bc2, DdsFormat::Bc3] {
            let mut data = vec![0; fmt.bytes_per_row(4) as usize];
            let start = data.len() - 8;
            data[start..start + 2].copy_from_slice(&endpoint);
            let image = dds::DdsImage::from_levels(fmt, vec![(4, 4, data)], false);
            let actual = average(&PreparedTexture::Dds(image)).unwrap();
            assert!(actual.into_iter().zip(expected).all(|(a, b)| (a - b).abs() < 1e-7));
        }
        let pixels = vec![10, 11, 128, 255, 255, 0, 0, 0];
        let actual = average(&PreparedTexture::Rgba8 { width: 2, height: 1, pixels }).unwrap();
        let expected = [(convert(10.0 / 255.0) + 1.0) * 0.5, convert(11.0 / 255.0) * 0.5, convert(128.0 / 255.0) * 0.5];
        assert!(actual.into_iter().zip(expected).all(|(a, b)| (a - b).abs() < 1e-7));
    }

    #[test]
    fn changing_scene_keeps_only_the_ray_views_still_in_use() {
        let Some(gpu) = crate::render::Gpu::take() else { return };
        let mut t = TextureManager::new(&gpu.device, &gpu.queue, false, 1);
        let mut image = |key| {
            let (texture, group) = t.streamed(&gpu.device, key, 4, 4);
            t.keep(key, group.clone());
            // Même sans carte à rayons, enregistrer les vues comme le ferait bound.
            let id = Arc::as_ptr(&group) as usize;
            let views = [view_of(&texture, false), t.white.clone()];
            t.painted.get_mut().unwrap().insert(id, (Arc::downgrade(&group), views));
            (id, group)
        };
        let (wall_id, wall) = image("mur");
        let (menu_id, menu) = image("menu");
        drop(wall);
        t.clear();
        assert_eq!(t.views_of(&menu)[0].texture().width(), 4);
        assert!(!t.painted.get_mut().unwrap().contains_key(&wall_id));
        drop(menu);
        t.clear();
        assert!(!t.painted.get_mut().unwrap().contains_key(&menu_id));
    }

    #[test]
    fn a_late_actor_finds_the_latest_texture_without_pinning_intermediate_ones() {
        let Some(gpu) = crate::render::Gpu::take() else { return };
        let (device, queue) = (&gpu.device, &gpu.queue);
        let mut textures = TextureManager::new(&device, &queue, false, 1);
        let key = "veste.dds";
        let cloth = |v| PreparedTexture::Dds(dds::DdsImage::from_levels(DdsFormat::Rgba8, vec![(1, 1, vec![v, 0, 0, 255])], false));
        let first = textures.insert_ready(&device, &queue, key, &cloth(0), Opacity::Solid);
        let mut previous = Weak::new();

        // Le personnage garde la première tenue pendant plusieurs relectures.
        for red in [30, 60, 90] {
            textures.restart();
            let (_, fresh) = textures.renew(&device, &queue, key, cloth(red), Opacity::Solid).unwrap();
            assert!(Arc::ptr_eq(&textures.current(&first).unwrap(), &fresh));
            assert!(previous.upgrade().is_none());
            previous = Arc::downgrade(&fresh);
        }
        textures.clear();
        assert!(textures.current(&first).is_none());
        assert!(previous.upgrade().is_none());
    }

    #[test]
    fn only_menu_images_keep_their_sampling_and_quality() {
        for key in ["Interface/Pipboy/logo.dds", r"textures\menus\fond.dds"] {
            assert!(is_interface(key), "{key}");
        }
        for key in [r"textures\architecture\mur.dds", r"textures\armor\interfaces.dds"] {
            assert!(!is_interface(key), "{key}");
        }
    }

    #[test]
    fn adding_relief_does_not_reduce_the_texture_budget_of_the_whole_scene() {
        let flat = "sol.dds|n.dds";
        let raised = "sol.dds|n.dds|||0||relief";
        let cut = "sol.dds|n.dds|||128";
        let shiny = "sol.dds|p.dds|metal.dds";
        let (colors, normals) = scene_images([flat, raised, cut, shiny, "mur.dds|n.dds"].into_iter());
        assert_eq!(colors.len(), 3);
        assert_eq!(normals, HashSet::from(["n.dds", "p.dds"]));
        assert!(colors.iter().any(|keys| keys == &[flat, raised, shiny]));
        assert!(colors.iter().any(|keys| keys == &[cut]));
    }

    #[test]
    fn a_tree_silhouette_needs_both_sides_of_its_own_cutoff() {
        let key = "arbre.dds||||128";
        for (a, b, visible) in [(0, 127, false), (128, 255, false), (127, 128, true)] {
            let pixels = vec![0, 0, 0, a, 0, 0, 0, b];
            let dds = dds::DdsImage::from_levels(DdsFormat::Rgba8, vec![(2, 1, pixels.clone())], true);
            assert_eq!(silhouette(key, &PreparedTexture::Dds(dds)), visible);
            assert_eq!(silhouette(key, &PreparedTexture::Rgba8 { width: 2, height: 1, pixels }), visible);
        }
    }

    #[test]
    fn one_diffuse_can_have_distinct_normal_maps_or_none() {
        use crate::formats::nif::{NifModel, NifSubMesh};
        let mut model = NifModel::default();
        for path in [Some("metal_n.dds"), Some("bois_n.dds"), None] {
            let mut sub = NifSubMesh::default();
            sub.material.diffuse = Some("face:00000123:mur.dds".into());
            sub.material.normal = path.map(str::to_owned);
            model.submeshes.push(sub);
        }
        key_materials(&mut model);
        let keys: Vec<_> = model.submeshes.iter().map(|s| s.material.diffuse.as_deref().unwrap()).collect();
        assert_ne!(keys[0], keys[1]);
        assert_eq!(material_paths(keys[0]), (keys[2], Some("metal_n.dds")));
        assert_eq!(material_paths(keys[1]), (keys[2], Some("bois_n.dds")));
        assert_eq!(material_paths(keys[2]), ("face:00000123:mur.dds", None));
    }

    /// Une enseigne éteinte partage la clé de sa version sans carte ; allumée, elle a la sienne.
    #[test]
    fn a_lit_sign_carries_its_glow_map() {
        use crate::formats::nif::{NifModel, NifSubMesh};
        let mut model = NifModel::default();
        for lit in [1.0, 0.0] {
            let mut sub = NifSubMesh::default();
            sub.material.diffuse = Some("sign.dds".into());
            sub.material.normal = Some("sign_n.dds".into());
            sub.material.glow = Some("sign_e.dds".into());
            sub.material.emissive_color = [lit; 3];
            model.submeshes.push(sub);
        }
        key_materials(&mut model);
        let key = |i: usize| MaterialKey::parse(model.submeshes[i].material.diffuse.as_deref().unwrap());
        assert_eq!((key(0).glow, key(0).normal, key(0).cube), (Some("sign_e.dds"), Some("sign_n.dds"), None));
        assert_eq!(key(1).glow, None);
    }

    #[test]
    fn a_land_material_adds_relief_without_changing_the_lighting_maps() {
        let marked = MaterialKey::parse("a.dds|n.dds|chrome.dds|mask.dds|128|e.dds|relief");
        let normal = MaterialKey::parse("a.dds|n.dds|chrome.dds|mask.dds|128|e.dds");
        assert!(marked.relief);
        assert_eq!(MaterialKey { relief: false, ..marked }, normal);
        let mut data = crate::formats::esm::EsmContents::default();
        data.land_textures.insert(1, "mod/mur.dds".into());
        data.land_normals.insert(1, "mod/mur_n.dds".into());
        let ground = crate::render::world::ground::materials(&data);
        let key = MaterialKey::parse(&ground[&1]);
        assert!(key.relief);
        assert_eq!(key.normal, Some("mod/mur_n.dds"));
        assert!(!MaterialKey::parse("mod/mur.dds|mod/mur_n.dds").relief);
    }

    #[test]
    fn material_variants_keep_mask_and_cutoff_independent() {
        let key = MaterialKey::parse("a.dds||chrome.dds|metal.dds|100");
        assert_eq!(key.normal, None);
        assert_eq!(key.cube, Some("chrome.dds"));
        assert_eq!(key.mask, Some("metal.dds"));
        assert_eq!(key.threshold, 100);
        assert_ne!(key, MaterialKey::parse("a.dds||chrome.dds|metal.dds|128"));
        assert_eq!(MaterialKey::parse("a.dds|n.dds|cube.dds||0").mask, None);
        assert_eq!(material_paths("a.dds|n.dds|||128"), ("a.dds", Some("n.dds")));
    }

    #[test]
    fn normal_formats_are_linear_including_the_rgba_fallback() {
        for format in [DdsFormat::Bc1, DdsFormat::Bc2, DdsFormat::Bc3, DdsFormat::Rgba8] {
            assert!(wgpu_format(format, true).is_srgb());
            assert!(!wgpu_format(format, false).is_srgb());
        }
    }

    #[test]
    fn texture_quality_starts_on_a_block_and_keeps_the_smallest_mips() {
        let levels = [32u32, 16, 8, 4, 2, 1].map(|n| (n, n, vec![0; (n.div_ceil(4).pow(2) * 8) as usize]));
        let image = dds::DdsImage::from_levels(DdsFormat::Bc1, levels.to_vec(), true);
        for (side, first) in [(FULL, 0), (32, 0), (31, 1), (16, 1), (8, 2)] {
            assert_eq!(mip_levels(&image, "sol.dds", side), Some(first..6));
            assert_eq!(mip_levels(&image, "ui:sol.dds", side), Some(0..4));
        }
        let short = dds::DdsImage::from_levels(DdsFormat::Bc1, levels[2..].to_vec(), false);
        assert_eq!(mip_levels(&short, "sol.dds", 1), Some(1..4));
        let tiny = dds::DdsImage::from_levels(DdsFormat::Bc1, levels[4..].to_vec(), false);
        assert_eq!(mip_levels(&tiny, "sol.dds", 1), None);
    }

    #[test]
    fn a_narrow_texture_keeps_the_tail_even_if_the_short_side_is_under_four() {
        let levels = [(16, 8), (8, 4), (4, 2), (2, 1), (1, 1)];
        let format = DdsFormat::Bc3;
        let mips = levels.map(|(w, h)| (w, h, vec![0; (format.bytes_per_row(w) * format.rows(h)) as usize]));
        let image = dds::DdsImage::from_levels(format, mips.to_vec(), false);
        assert_eq!(mip_levels(&image, "sol.dds", 1), Some(1..5));
        assert_eq!(mip_levels(&image, "fonts/sol.dds", FULL), Some(0..2));
    }

    #[test]
    fn ui_and_fonts_keep_all_levels_even_outside_their_usual_folders() {
        let levels = [4u32, 2, 1].map(|n| (n, n, vec![0; (n * n * 4) as usize]));
        let image = dds::DdsImage::from_levels(DdsFormat::Rgba8, levels.to_vec(), true);
        for key in [r"Data\Textures\MeNuS\a", "textures/Fonts/b", "INTERFACE/c", "ui:mod/icon.dds"] {
            assert_eq!(mip_levels(&image, key, 1), Some(0..3));
        }
        assert_eq!(mip_levels(&image, "mod/icon.dds", 1), Some(2..3));
        assert_eq!(mip_levels(&image, "menus2/icon.dds", 2), Some(1..3));
    }

    fn dxt1(width: u8) -> Vec<u8> {
        let mut file = vec![0u8; 128 + width as usize / 4 * 8];
        file[..4].copy_from_slice(b"DDS ");
        file[4] = 124;
        file[8..12].copy_from_slice(&0x1007u32.to_le_bytes());
        file[12] = 4;
        file[16] = width;
        file[28] = 1;
        file[76] = 32;
        file[80] = 4;
        file[84..88].copy_from_slice(b"DXT1");
        file[108..112].copy_from_slice(&0x1000u32.to_le_bytes());
        file
    }

    #[test]
    fn fallback_keeps_dxt1_cutouts_only_in_three_color_blocks() {
        let mut file = dxt1(8);
        // Code 3 dans deux coins à gauche (trous) et partout à droite (couleur interpolée).
        file[128..136].copy_from_slice(&[0, 0, 255, 255, 3, 0, 0, 192]);
        file[136..144].copy_from_slice(&[255, 255, 0, 0, 255, 255, 255, 255]);
        let Some(PreparedTexture::Dds(img)) = prepare(file, false) else {
            panic!("DXT1 non décodé");
        };
        let (width, height, blocks) = img.mip(0).unwrap();
        let pixels = transfer(&img, width, height, blocks);
        assert_eq!((width, height, pixels.len()), (8, 4, 128));
        for (i, pixel) in pixels.chunks_exact(4).enumerate() {
            assert_eq!(pixel[3], if i == 0 || i == 27 { 0 } else { 255 }, "pixel {i}");
        }
    }

    #[test]
    fn software_decoding_keeps_the_material_class() {
        let check = |file: Vec<u8>, expected| {
            for bc in [true, false] {
                let Some(PreparedTexture::Dds(image)) = prepare(file.clone(), bc) else { panic!() };
                assert_eq!((image.format == DdsFormat::Bc1, image.has_alpha, image.is_pierced()), expected);
            }
        };
        let mut wall = dxt1(4);
        check(wall.clone(), (true, false, false));
        wall[132] = 3;
        check(wall, (true, true, false));
        for code in [b"DXT3", b"DXT5"] {
            let mut sheet = dxt1(4);
            sheet[84..88].copy_from_slice(code);
            sheet.resize(144, 0);
            sheet[128..136].fill(255);
            // Un trou franc sur seize texels, puis une vitre translucide.
            if code == b"DXT3" {
                sheet[128] = 240;
            } else {
                sheet[129] = 0;
                sheet[130..136].fill(0);
                sheet[130] = 1;
            }
            check(sheet.clone(), (false, true, true));
            sheet[128..136].fill(136);
            check(sheet, (false, true, false));
        }
    }

    #[test]
    fn a_cube_is_not_a_flat_picture_in_either_path() {
        let mut cube = dxt1(4);
        cube[112..116].copy_from_slice(&0xfe00u32.to_le_bytes());
        cube.resize(128 + 6 * 8, 0);
        assert!(dds::parse(cube.clone()).unwrap().is_cube());
        for bc in [true, false] {
            assert!(prepare(cube.clone(), bc).is_none());
        }
    }

    #[test]
    fn reflections_keep_six_distinct_faces_and_their_levels_without_bc() {
        let mut file = dxt1(4);
        file.truncate(128);
        file[28] = 2;
        file[112..116].copy_from_slice(&0xfe00u32.to_le_bytes());
        let colors = [0xf800u16, 0x07e0, 0x001f, 0xffe0, 0xf81f, 0x07ff];
        for c in colors {
            for rgb in [c, !c] {
                file.extend(rgb.to_le_bytes());
                file.extend([0; 6]);
            }
        }
        for bc in [false, true] {
            let Some(PreparedTexture::Dds(img)) = prepare_cube(file.clone(), bc) else { panic!() };
            assert_eq!(img.upload_format(), if bc { DdsFormat::Bc1 } else { DdsFormat::Rgba8 });
            assert_eq!(img.whole(), (4, if bc { 96 } else { 480 }));
            for (face, c) in colors.into_iter().enumerate() {
                for (level, color) in [c, !c].into_iter().enumerate() {
                    let (w, h, data) = img.face_mip(face, level).unwrap();
                    let sent = transfer(&img, w, h, data);
                    if bc {
                        assert_eq!(&sent[..2], &color.to_le_bytes());
                    } else {
                        let mut pixel = [0xf800, 0x07e0, 0x001f].map(|mask| if color & mask == 0 { 0 } else { 255 }).to_vec();
                        pixel.push(255);
                        assert_eq!(&*sent, pixel.repeat((w * h) as usize));
                    }
                }
            }
            assert!(prepare_cube(dxt1(4), bc).is_none());
            assert!(prepare_cube(file[..file.len() - 1].to_vec(), bc).is_none());
        }
    }

    #[test]
    fn fallback_preserves_each_authored_level_and_crops_partial_blocks() {
        for code in [b"DXT1", b"DXT3", b"DXT5"] {
            let mut file = dxt1(8);
            file[84..88].copy_from_slice(code);
            file.truncate(128);
            file[28] = 4;
            // Rouge/vert au premier niveau, bleu puis des couleurs sans rapport.
            for rgb in [0xf800u16, 0x07e0, 0x001f, 0xffff, 0x0000] {
                if code != b"DXT1" { file.extend([255; 8]); }
                file.extend(rgb.to_le_bytes());
                file.extend([0; 6]);
            }
            let Some(PreparedTexture::Dds(mut img)) = prepare(file, false) else { panic!() };
            assert_eq!(img.upload_format(), DdsFormat::Rgba8);
            assert_eq!(img.mip_count(), 4);
            assert_eq!(img.whole(), (8, (32 + 8 + 2 + 1) * 4));
            let pixels = |level| {
                let (w, h, bytes) = img.mip(level).unwrap();
                transfer(&img, w, h, bytes)
            };
            assert_eq!(&pixels(0)[..4], &[255, 0, 0, 255]);
            assert_eq!(&pixels(0)[16..20], &[0, 255, 0, 255]);
            assert_eq!(&*pixels(1), [0, 0, 255, 255].repeat(8));
            assert_eq!(&*pixels(2), [255; 8]);
            assert_eq!(&*pixels(3), [0, 0, 0, 255]);
            let before = (img.format, img.has_alpha, img.is_pierced(), img.whole());
            img.trim(2);
            assert_eq!(before, (img.format, img.has_alpha, img.is_pierced(), img.whole()));
            assert_eq!((img.width, img.height, img.mip_count()), (2, 1, 2));
        }
    }

    #[test]
    fn partial_rows_decode_identically_in_one_or_several_transfers() {
        for format in [DdsFormat::Bc1, DdsFormat::Bc2, DdsFormat::Bc3] {
            let row = format.bytes_per_row(7) as usize;
            let src: Vec<_> = (0..3 * row).map(|i| (i * 43 + 1) as u8).collect();
            let img = dds::DdsImage::from_levels(format, vec![(7, 10, src.clone())], true).for_upload(false).unwrap();
            assert_eq!(mip_levels(&img, "mur.dds", FULL), Some(0..1));
            let mut joined = Vec::new();
            for (block, height) in src.chunks_exact(row).zip([4, 4, 2]) {
                joined.extend_from_slice(&transfer(&img, 7, height, block));
            }
            assert_eq!(joined.len(), 7 * 10 * 4);
            assert_eq!(joined, &*transfer(&img, 7, 10, &src));
        }
    }

    #[test]
    fn block_texture_keeps_the_source_allocation_and_alpha() {
        // Un bloc DXT1 dont le premier texel est transparent.
        let mut file = dxt1(4);
        file[132] = 3;
        let first = file[128..].as_ptr();
        let prepared = prepare(file, true).unwrap();
        assert!(prepared.has_alpha());
        let PreparedTexture::Dds(image) = prepared else { panic!("blocs attendus") };
        let (w, h, pixels) = image.mip(0).unwrap();
        assert_eq!((w, h, pixels.len()), (4, 4, 8));
        assert_eq!(pixels.as_ptr(), first);
        assert_eq!(transfer(&image, w, h, pixels).as_ptr(), first);
    }

    #[test]
    fn the_mirror_can_drop_one_skin_without_losing_the_next() {
        let Some(gpu) = crate::render::Gpu::take() else { return };
        let (device, queue) = (&gpu.device, &gpu.queue);
        let mut textures = TextureManager::new(&device, &queue, false, 1);
        let skin = |v| PreparedTexture::Dds(dds::DdsImage::from_levels(DdsFormat::Rgba8, vec![(1, 1, vec![v, 0, 0, 255])], false));
        textures.plan(1);
        textures.clear();
        let old = "visage:ff000001:peau.dds|tete_n.dds";
        let next = "visage:ff000002:peau.dds|tete_n.dds";
        let held = textures.insert_whole(&device, &queue, old, skin(3));
        let visible = textures.insert_whole(&device, &queue, next, skin(8));
        textures.forget(|path| crate::render::face::is_skin_of(0xff000001, path));
        assert!(textures.get_whole(old).is_none());
        assert!(textures.tint(old).is_none());
        assert_eq!(textures.diffuse_views.len(), 1);
        assert_eq!(textures.sources.len(), 1);
        assert_eq!(textures.scene.as_ref().unwrap().whole, 4);
        assert!(textures.sources.contains_key(material_paths(next).0));
        assert!(textures.normal_views.contains_key("tete_n.dds"));
        assert!(Arc::ptr_eq(&visible, &textures.get_whole(next).unwrap()));
        assert_eq!(Arc::strong_count(&held), 1);
    }

    #[test]
    fn cached_opacity_distinguishes_a_cutout_from_glass() {
        // Seize texels DXT5. Le premier choisit la seconde borne (code 1).
        let sheet = |second| {
            let mut block = vec![0; 16];
            block[..3].copy_from_slice(&[255, second, 1]);
            let image = dds::DdsImage::from_levels(DdsFormat::Bc3, vec![(4, 4, block)], true);
            PreparedTexture::Dds(image)
        };
        assert_eq!(sheet(0).opacity(), Opacity::Pierced);
        assert_eq!(sheet(128).opacity(), Opacity::Other);
        let wood = dds::DdsImage::from_levels(DdsFormat::Bc1, vec![(4, 4, vec![0; 8])], false);
        assert_eq!(PreparedTexture::Dds(wood).opacity(), Opacity::Solid);
    }

    #[test]
    fn a_scene_that_overflows_is_read_again_at_half_the_size_until_the_smallest() {
        let Some(gpu) = crate::render::Gpu::take() else { return };
        let mut t = TextureManager::new(&gpu.device, &gpu.queue, false, 1);
        (t.memory, t.next_side) = (512 << 20, 1024);
        t.plan(48);
        t.clear();
        assert_eq!(t.base, 1024);
        t.water_bytes = 511 << 20;
        assert!(!t.shrink() && !t.stale(), "le décor tient");
        for side in [512, 256] {
            t.water_bytes = 513 << 20;
            assert!(t.shrink() && t.stale());
            assert!(!t.shrink(), "une seule relecture à la fois");
            t.restart();
            assert_eq!((t.base, t.side, t.stale()), (side, 1024, false));
        }
        t.water_bytes = 513 << 20;
        assert!(!t.shrink() && !t.stale(), "rien de plus petit");
        // Un autre quartier repart de sa propre estimation.
        t.plan(48);
        t.clear();
        assert_eq!(t.base, 1024);
    }

    #[test]
    fn textures_yield_what_the_rest_of_the_game_takes() {
        let room = crate::render::texture_room;
        const G: u64 = 1 << 30;
        assert_eq!(room(12 * G, 7 * G, 5 * G, 6 * G), 6 * G);
        // Quatre gigaoctets de plus dans les pièces visitées : il n'en reste que trois.
        assert_eq!(room(12 * G, 11 * G, 5 * G, 6 * G), 3 * G);
        assert_eq!(room(12 * G, 12 * G, G, 6 * G), 12 * G / 16);
        assert_eq!(room(12 * G, 0, G, 2 * G), 2 * G);
    }

    #[test]
    fn fallback_decodes_the_original_png_with_and_without_bc() {
        let pixels = [18, 51, 96, 152];
        let image = image::RgbaImage::from_pixel(1, 1, image::Rgba(pixels));
        let mut output = std::io::Cursor::new(Vec::new());
        image.write_to(&mut output, image::ImageFormat::Png).unwrap();
        for bc in [true, false] {
            let result = prepare(output.get_ref().clone(), bc);
            let Some(PreparedTexture::Rgba8 { width, height, pixels: rgba }) = result else {
                panic!("PNG non décodé");
            };
            assert_eq!((width, height), (1, 1));
            assert_eq!(rgba, pixels);
        }
    }
}
