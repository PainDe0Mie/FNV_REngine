//! Le sable et la terre en relief : de vraies bosses sous les pieds, et leur grain.
//!
//! Le jeu donne une hauteur tous les 128 unités, près de deux mètres, et une image collée entre les
//! deux. Autour de l'œil, chaque carreau est ici redécoupé en 128 triangles que le shader soulève
//! (`soil.wgsl`). Le relief ne dépend que de la place dans le monde : le fond et les couches peintes
//! par-dessus se soulèvent donc ensemble, sans se disputer la profondeur.
//!
//! Les cartes d'ombre, les rayons et la marche gardent le sol du jeu : les bosses montent donc plus qu'elles
//! ne creusent, et les pieds s'enfoncent un peu, comme dans du sable, au lieu de flotter.
//!
//! Ce qui se soulève vient de la matière que le plugin donne à chaque texture de sol : le sable (18), la
//! terre et l'herbe (2 et 4). Le bitume reste lisse, et la roche aussi (10), sauf où l'eau dépose : la moitié
//! des rives du lac Mead sont peintes en « roche de canyon », même celles où l'on entre dans l'eau à pied.

use super::fills::Level;
use super::{Cluster, DrawGroup, GroupUpload, ModelVertex, Renderer, ripples::half, shaders::{self, InstanceRaw}};
use crate::game::terrain::HeightField;
use rayon::prelude::*;
use std::collections::HashMap;

/// Côté d'un carreau du jeu.
const TILE: f32 = 128.0;
/// Rayon du disque redécoupé, en carreaux. Le centre avance par pas de [`STRIDE`], et les bosses finissent de
/// s'aplatir ([`FADE`]) avant le bord, où qu'en soit l'œil.
const REACH: i32 = 9;
const STRIDE: i32 = 2;
/// Du centre au coin le plus lointain du disque.
const SPREAD: f32 = (REACH + 1) as f32 * TILE;
/// Découpes par côté de carreau : un sommet tous les vingt-trois centimètres. Deux fois plus fin, les triangles
/// lointains ne faisaient plus qu'un pixel de haut et chacun recalculait l'éclairage de ses voisins.
const CUTS: usize = 8;
/// Points de la fenêtre des matières : quatre mille unités de chaque côté.
const SIDE: usize = 65;
/// Distances entre lesquelles les bosses s'aplatissent.
const FADE: [f32; 2] = [480.0, 870.0];
/// Du creux à la crête, en unités : treize centimètres dans le sable, huit dans la terre.
const SWELL: [f32; 2] = [9.0, 5.5];
/// Pentes entre lesquelles le sable cesse de tenir : dix-huit et trente-quatre degrés, son talus naturel.
const REPOSE: [f32; 2] = [0.32, 0.67];
/// Hauteurs au-dessus de l'eau entre lesquelles les crues n'ont plus rien laissé.
const FLOOD: [f32; 2] = [45.0, 150.0];
/// Sans eau.
const DRY: f32 = -1.0e6;

/// Côté des images de relief, et ce qu'elles couvrent : bosses, rides du vent, mottes, grains.
const GRID: usize = 512;
const SPANS: [f32; 4] = [1024.0, 512.0, 256.0, 48.0];
/// Ce que couvre l'image des plaques, et le nombre de plaques par côté de ses quatre bruits.
/// Les images de relief, les plaques, puis le grain de la peau, de la toile, du cuir et des cheveux : voir
/// [`super::skin::grain`] et [`super::fabric`].
const LAYERS: u32 = SPANS.len() as u32 + 5;
const PATCHES: (f32, [i32; 4]) = (4096.0, [9, 10, 11, 17]);

/// Les traces et le sol lisent le même relief, dans les mêmes images.
pub(super) fn height_shader() -> String {
    format!(
        "const SOIL_SIDE: i32 = {SIDE};\nconst SOIL_TILE: f32 = {TILE:?};\nconst SOIL_STEP: f32 = {:?};\nconst SOIL_FADE: vec2<f32> = vec2<f32>({:?}, {:?});\n\
         const SOIL_SWELL: vec2<f32> = vec2<f32>({:?}, {:?});\n\
         const SOIL_SPANS: vec4<f32> = vec4<f32>({:?}, {:?}, {:?}, {:?});\nconst SOIL_PATCHES: f32 = {:?};\nconst FLAG_FINE: u32 = {}u;\n{}",
        TILE / CUTS as f32, FADE[0], FADE[1], SWELL[0], SWELL[1], SPANS[0], SPANS[1], SPANS[2], SPANS[3], PATCHES.0,
        shaders::MATERIAL_FINE,
        include_str!("soil_height.wgsl"),
    )
}

pub(super) fn shader() -> String {
    height_shader() + include_str!("soil.wgsl")
}

/// Des carreaux voisins d'une même ligne, peints pareil.
struct Run {
    x: i16,
    y: i16,
    len: u16,
    /// L'opacité des quatre coins, ou les masques d'une bande de transition.
    paint: [u8; 4],
}

/// Ce qu'un lot de sol peint, carreau par carreau : de quoi le redessiner en plus fin.
pub(super) struct Cover {
    runs: Vec<Run>,
    /// Répétitions de la texture par unité.
    tiling: f32,
    sphere: ([f32; 3], f32),
    border: bool,
}

impl Cover {
    /// Relit les triangles d'un lot. Les deux moitiés d'un carreau se suivent, et les carreaux aussi.
    pub(super) fn of(upload: &GroupUpload) -> Self {
        let border = upload.instances[0].flags & shaders::MATERIAL_BORDER != 0;
        let mut runs = Vec::new();
        read_tiles(&upload.vertices, &upload.indices, border, &mut runs);
        runs.shrink_to_fit();
        let far = upload.vertices.iter().max_by(|a, b| a.position[0].abs().total_cmp(&b.position[0].abs()));
        let tiling = far.filter(|v| v.position[0] != 0.0).map_or(1.0 / 256.0, |v| v.uv[0] / v.position[0]);
        Self { runs, tiling, sphere: upload.instance_spheres[0], border }
    }
}

fn read_tiles(vertices: &[ModelVertex], indices: &[u32], border: bool, runs: &mut Vec<Run>) {
    let mut triangles = indices.chunks_exact(3).peekable();
    while let Some(triangle) = triangles.next() {
        let corners = [0, 1, 2].map(|i| &vertices[triangle[i] as usize]);
        // TerrainGrid::patch écrit SO, SE, NO puis SE, NE, NO. Les deux indices de la diagonale
        // permettent de reconnaître un carreau entier, même entre deux triangles isolés.
        let other = triangles.next_if(|next| next[0] == triangle[1] && next[2] == triangle[2]);
        let low = match other {
            Some(_) => [corners[0].position[0], corners[0].position[1]],
            None => std::array::from_fn(|a| corners.iter().map(|v| v.position[a]).fold(f32::MAX, f32::min)),
        };
        let [x, y] = low.map(|v| (v / TILE).round() as i16);
        if !runs.last().is_some_and(|run| run.len == 1 && (run.x, run.y) == (x, y)) {
            merge(runs);
            runs.push(Run { x, y, len: 1, paint: [0; 4] });
        }
        let paint = &mut runs.last_mut().unwrap().paint;
        if let Some(next) = other {
            let [sw, se, nw] = corners;
            debug_assert!(se.position[0] > sw.position[0] && se.position[1] == sw.position[1]);
            debug_assert!(nw.position[1] > sw.position[1] && nw.position[0] == sw.position[0]);
            *paint = if border {
                nw.color
            } else {
                [sw.color[3], se.color[3], nw.color[3], vertices[next[1] as usize].color[3]]
            };
            continue;
        }
        for corner in corners {
            let side = |a: usize| usize::from(corner.position[a] - low[a] > TILE * 0.5);
            match border {
                true => *paint = corner.color,
                false => paint[side(0) + 2 * side(1)] = corner.color[3],
            }
        }
    }
    merge(runs);
}

/// Le dernier carreau rejoint la suite qui le précède, s'il la prolonge à l'identique.
fn merge(runs: &mut Vec<Run>) {
    let [.., before, last] = &mut runs[..] else { return };
    let even = |paint: &[u8; 4]| paint.iter().all(|&p| p == paint[0]);
    if last.len == 1 && before.y == last.y && i32::from(before.x) + i32::from(before.len) == i32::from(last.x)
        && before.paint == last.paint && even(&last.paint)
    {
        before.len += 1;
        runs.pop();
    }
}

/// Le carreau à redécouper : un carré unité, coupé dans le même sens que ceux du jeu.
fn patch() -> (Vec<ModelVertex>, Vec<u32>) {
    let row = CUTS as u32 + 1;
    let at = |i: u32| i as f32 / CUTS as f32;
    let vertices = (0..row * row)
        .map(|i| ModelVertex { position: [at(i % row), at(i / row), 0.0], normal: [0.0, 0.0, 1.0], uv: [0.0; 2], color: shaders::OPAQUE_WHITE })
        .collect();
    let indices = (0..CUTS as u32 * CUTS as u32)
        .flat_map(|i| {
            let a = i / CUTS as u32 * row + i % CUTS as u32;
            [a, a + 1, a + row, a + 1, a + row + 1, a + row]
        })
        .collect();
    (vertices, indices)
}

/// Les couches d'un carreau suivent toutes les mêmes hauteurs. Relever une seule fois
/// les coins du carré, avec un point de plus sur chaque bord pour prendre la pente.
fn corners(ground: &HeightField, [cx, cy]: [i32; 2]) -> impl Fn(i32, i32) -> Option<f32> {
    const WIDTH: usize = (2 * REACH + 3) as usize;
    let (west, south) = (cx - REACH - 1, cy - REACH - 1);
    let heights: [[_; WIDTH]; WIDTH] = std::array::from_fn(|j| {
        std::array::from_fn(|i| ground.corner(west + i as i32, south + j as i32))
    });
    move |x, y| heights[(y - south) as usize][(x - west) as usize]
}

/// Un carreau à dessiner. Ses quatre hauteurs, ses quatre pentes et son opacité tiennent dans la place de
/// la matrice et de la teinte : le pipeline du décor sert tel quel. Voir `fine_ground` dans `soil.wgsl`.
fn instance(corner: &impl Fn(i32, i32) -> Option<f32>, x: i32, y: i32, paint: [u8; 4], tiling: f32, flags: u32) -> Option<(InstanceRaw, ([f32; 3], f32))> {
    let mut heights = [0.0; 4];
    let mut slopes = [[0.0; 2]; 4];
    for (i, (height, slope)) in heights.iter_mut().zip(&mut slopes).enumerate() {
        let (x, y) = (x + i as i32 % 2, y + i as i32 / 2);
        let here = corner(x, y)?;
        *height = here;
        // La même différence centrée que `TerrainGrid::normal_at`, à un seul côté au bord du monde.
        let along = |dx: i32, dy: i32| match (corner(x - dx, y - dy), corner(x + dx, y + dy)) {
            (Some(a), Some(b)) => (b - a) / (2.0 * TILE),
            (Some(a), None) => (here - a) / TILE,
            (None, Some(b)) => (b - here) / TILE,
            _ => 0.0,
        };
        *slope = [along(1, 0), along(0, 1)];
    }
    let [low, high] = [heights.iter().copied().fold(f32::MAX, f32::min), heights.iter().copied().fold(f32::MIN, f32::max)];
    let corner = [x as f32 * TILE, y as f32 * TILE];
    let half = (high - low) * 0.5 + SWELL[0];
    let sphere = ([corner[0] + TILE * 0.5, corner[1] + TILE * 0.5, (low + high) * 0.5], (TILE * TILE * 0.5 + half * half).sqrt());
    let raw = InstanceRaw {
        model_matrix: [
            heights,
            [slopes[0][0], slopes[0][1], slopes[1][0], slopes[1][1]],
            [slopes[2][0], slopes[2][1], slopes[3][0], slopes[3][1]],
            [corner[0], corner[1], 0.0, 1.0],
        ],
        flags,
        tint: paint,
        uv_matrix: [tiling, 0.0, 0.0, tiling],
        ..Default::default()
    };
    Some((raw, sphere))
}

pub(super) fn layout(binding: u32, ty: wgpu::BindingType) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry { binding, visibility: wgpu::ShaderStages::VERTEX_FRAGMENT, ty, count: None }
}

pub(super) struct Soil {
    /// Le relief de chaque lieu qui en a un.
    places: HashMap<u16, HeightField>,
    window: wgpu::Texture,
    /// Les matières de la fenêtre courante, tant que le lieu et ses hauteurs restent les mêmes.
    texels: Vec<[f32; 4]>,
    pub window_view: wgpu::TextureView,
    pub grains_view: wgpu::TextureView,
    pub sampler: wgpu::Sampler,
    /// Le carré redécoupé, commun à tous les lots.
    patch: Option<(super::meshes::Piece, super::meshes::Piece, u32)>,
    /// Le lieu et le carreau autour desquels tout est posé.
    centre: Option<(u16, [i32; 2])>,
}

impl Soil {
    pub(super) fn new(device: &wgpu::Device, fills: &mut super::fills::Fills) -> Self {
        let window = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Matières du sol"),
            size: wgpu::Extent3d { width: SIDE as u32, height: SIDE as u32, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba32Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let grains = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Grain du sol"),
            size: wgpu::Extent3d { width: GRID as u32, height: GRID as u32, depth_or_array_layers: LAYERS },
            mip_level_count: GRID.ilog2() + 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let views = (window.create_view(&Default::default()), grains.create_view(&wgpu::TextureViewDescriptor { dimension: Some(wgpu::TextureViewDimension::D2Array), ..Default::default() }));
        // Le calcul se fait à l'écart : le sol naît plat et prend son relief bien avant la fin du chargement.
        let levels = grains.mip_level_count();
        fills.later(grains, move || {
            let one = |layer: u32| {
                let mut texels = layer_texels(layer as usize);
                let mut side = GRID;
                (0..levels).map(move |level| {
                    let bytes = texels.iter().flatten().flat_map(|&v| half(v).to_ne_bytes()).collect();
                    let done = Level { level, layer, size: [side as u32; 2], row: side as u32 * 8, bytes };
                    if side > 1 {
                        texels = halved(&texels, side);
                        side /= 2;
                    }
                    done
                })
            };
            (0..LAYERS).into_par_iter().flat_map_iter(one).collect()
        });
        Self {
            places: HashMap::new(),
            window,
            window_view: views.0,
            grains_view: views.1,
            sampler: device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("Grain du sol"),
                address_mode_u: wgpu::AddressMode::Repeat,
                address_mode_v: wgpu::AddressMode::Repeat,
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                mipmap_filter: wgpu::MipmapFilterMode::Linear,
                anisotropy_clamp: 4,
                ..Default::default()
            }),
            patch: None,
            centre: None,
            texels: Vec::new(),
        }
    }

    pub(super) fn clear(&mut self) {
        self.places.clear();
        self.patch = None;
        self.centre = None;
    }

    /// Le sol du jeu, là où le fin le remplace ? Le shader l'y efface, mais la passe de profondeur n'a pas de
    /// quoi : elle l'aurait posé devant. À 60 000 unités de l'origine, l'arrondi des sommets vaut plusieurs
    /// unités de profondeur dès qu'on est à dix mètres, et le sol fin s'y trouait.
    pub(super) fn replaces(&self, group: &DrawGroup) -> bool {
        let Some((here, centre)) = self.centre else { return false };
        group.location == here && group.fine.is_none() && group.instances[0].flags & shaders::MATERIAL_GROUND != 0
            && group.instance_spheres.first().is_some_and(|&([x, y, _], radius)| (x - centre[0] as f32 * TILE).hypot(y - centre[1] as f32 * TILE) < radius + SPREAD)
    }

    /// Ce que le shader lit : le carreau du centre et la portée du redécoupage. Une portée négative éteint tout.
    pub(super) fn uniform(&self, place: u16) -> [f32; 3] {
        match self.centre {
            Some((here, [x, y])) if here == place => [x as f32, y as f32, REACH as f32],
            _ => [0.0, 0.0, -1.0],
        }
    }
}

impl Renderer {
    /// La part de sable et de terre du carreau sous ce point, telle qu'on la dessine.
    pub(super) fn soft(&self, [x, y, _]: [f32; 3]) -> [f32; 2] {
        self.soil.places.get(&self.here).map_or([0.0; 2], |ground| {
            let [sand, earth, ..] = matter(ground, &self.water, self.here, (x / TILE).floor() as i32, (y / TILE).floor() as i32);
            [sand, earth]
        })
    }

    /// Le relief d'un lieu, d'où viennent ses matières et ses carreaux fins.
    pub(super) fn set_ground(&mut self, place: u16, heights: HeightField) {
        if !heights.is_empty() {
            self.soil.places.insert(place, heights);
            self.soil.centre = None;
        }
    }

    /// Ajoute, à côté d'un lot de sol, celui qui le redessine en plus fin autour de l'œil. Il naît vide.
    pub(super) fn add_fine_ground(&mut self, cover: Cover) {
        let Some(coarse) = self.groups.last() else { return };
        let (texture, blend, layer, location) = (coarse.texture.clone(), coarse.blend, coarse.layer, coarse.location);
        let flags = coarse.instances[0].flags | shaders::MATERIAL_FINE;
        let (vertices, indices, count) = match &self.soil.patch {
            Some(patch) => patch.clone(),
            None => {
                let (vertices, indices) = patch();
                let made = (
                    self.meshes.vertices(&self.device, &self.queue, &vertices),
                    self.meshes.indices(&self.device, &self.queue, &indices),
                    indices.len() as u32,
                );
                self.soil.patch = Some(made.clone());
                made
            }
        };
        self.groups.push(DrawGroup {
            // Des bornes à l'envers : la carte ne cherche pas à écarter ce lot, dont la boîte n'est pas là.
            bounds: [[1.0; 3], [0.0; 3]],
            instance_spheres: vec![cover.sphere],
            clusters: vec![Cluster { center: cover.sphere.0, radius: cover.sphere.1, max_radius: cover.sphere.1, range: 0..1 }],
            instances: vec![shaders::identity_instance(0.0, flags)],
            fine: Some(Box::new(cover)),
            ..DrawGroup::blank(vertices, indices, count, ((CUTS + 1) * (CUTS + 1)) as u32, texture, blend, layer, location)
        });
    }

    /// Repose les carreaux fins et la fenêtre des matières quand l'œil a changé de coin.
    pub(super) fn lay_soil(&mut self, eye: [f32; 3]) {
        let here = self.here;
        let wanted = (self.embossed && self.soil.places.contains_key(&here)).then(|| {
            (here, [eye[0], eye[1]].map(|v| (v / (TILE * STRIDE as f32)).round() as i32 * STRIDE))
        });
        if wanted == self.soil.centre {
            return;
        }
        let previous = self.soil.centre;
        self.soil.centre = wanted;
        let Some((_, centre)) = wanted else {
            self.groups.iter_mut().filter(|group| group.fine.is_some()).for_each(|group| group.active = 0);
            return;
        };
        let ground = self.soil.places[&here].clone();
        let corner = corners(&ground, centre);
        let middle = centre.map(|c| c as f32 * TILE);
        for group in &mut self.groups {
            let Some(cover) = &group.fine else { continue };
            group.active = 0;
            let ([x, y, _], radius) = cover.sphere;
            if group.location != here || (x - middle[0]).hypot(y - middle[1]) > radius + SPREAD {
                continue;
            }
            let flags = group.instances[0].flags;
            group.instances.truncate(1);
            group.instance_spheres.truncate(1);
            for run in &cover.runs {
                let (y, first) = (i32::from(run.y), i32::from(run.x));
                if !(centre[1] - REACH..centre[1] + REACH).contains(&y) {
                    continue;
                }
                let row = y as f32 + 0.5 - centre[1] as f32;
                for x in first.max(centre[0] - REACH)..(first + i32::from(run.len)).min(centre[0] + REACH) {
                    if (x as f32 + 0.5 - centre[0] as f32).hypot(row) >= REACH as f32 {
                        continue;
                    }
                    let Some((raw, sphere)) = instance(&corner, x, y, run.paint, cover.tiling, flags) else { continue };
                    if !cover.border && run.paint == [0; 4] {
                        continue;
                    }
                    if group.active < group.instances.len() {
                        (group.instances[group.active], group.instance_spheres[group.active]) = (raw, sphere);
                    } else {
                        group.instances.push(raw);
                        group.instance_spheres.push(sphere);
                    }
                    group.active += 1;
                }
            }
            group.clusters[0] = Cluster { center: [middle[0], middle[1], eye[2]], radius: 1.0e5, max_radius: TILE, range: 0..group.instances.len() };
        }

        let water = &self.water;
        self.soil.texels = window((here, centre), previous, &self.soil.texels, |x, y| {
            matter(&ground, water, here, x, y)
        });
        self.queue.write_texture(
            self.soil.window.as_image_copy(),
            bytemuck::cast_slice(&self.soil.texels),
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(SIDE as u32 * 16), rows_per_image: None },
            self.soil.window.size(),
        );
    }
}

/// Le sable et la terre d'un carreau, la hauteur de l'eau et si elle est ouverte.
fn matter(ground: &HeightField, water: &super::water::Levels, here: u16, x: i32, y: i32) -> [f32; 4] {
    let [sand, earth, rock] = ground.softness(x, y);
    // L'eau d'un carreau, ou à défaut celle d'un voisin : le bord d'un bassin tombe entre deux.
    let level = |dx: i32, dy: i32| water.surface(here, (x + dx) as f32 * TILE + TILE * 0.5, (y + dy) as f32 * TILE + TILE * 0.5);
    let near = [(0, 0), (1, 0), (-1, 0), (0, 1), (0, -1)].into_iter().find_map(|(dx, dy)| level(dx, dy));
    let (height, open) = near.unwrap_or((DRY, 0.0));
    [sand + rock * deposit(ground, x, y, height), earth, height, open]
}

/// La fenêtre avance de deux carreaux. Sur les 65 colonnes, seules les deux qui entrent
/// demandent de relire les matières et de chercher la rive. Le GPU reçoit toujours le carré entier.
fn window(
    (here, [cx, cy]): (u16, [i32; 2]),
    previous: Option<(u16, [i32; 2])>,
    old: &[[f32; 4]],
    sample: impl Fn(i32, i32) -> [f32; 4] + Sync,
) -> Vec<[f32; 4]> {
    let half = SIDE as i32 / 2;
    let overlap = previous.filter(|&(place, _)| place == here);
    (0..SIDE * SIDE).into_par_iter().map(|i| {
        let (x, y) = (cx - half + (i % SIDE) as i32, cy - half + (i / SIDE) as i32);
        if let Some((_, [ox, oy])) = overlap {
            let col = (i64::from(x) - i64::from(ox) + i64::from(half)) as usize;
            let row = (i64::from(y) - i64::from(oy) + i64::from(half)) as usize;
            if col < SIDE && row < SIDE {
                return old[row * SIDE + col];
            }
        }
        sample(x, y)
    }).collect()
}

// --- Le relief lui-même ---------------------------------------------------------------------------------

/// Hauteur, pente en X et en Y par unité, puis un ton propre à chaque caillou ou grain.
type Texel = [f32; 4];

fn layer_texels(layer: usize) -> Vec<Texel> {
    if layer == SPANS.len() {
        // Où souffle le vent, où s'amassent les cailloux : quatre bruits lus d'un coup, que le shader calculait
        // d'abord à chaque pixel et pour chaque couche peinte.
        return (0..GRID * GRID).map(|i| PATCHES.1.map(|cells| noise(i % GRID, i / GRID, cells, cells as u32))).collect();
    }
    let span = SPANS.get(layer).copied().unwrap_or(if layer > 5 { super::fabric::SPAN } else { super::skin::GRAIN });
    let (heights, tones) = match layer {
        0 => (swells(), None),
        1 => (wind_ripples(), None),
        2 => { let (h, t) = clods(); (h, Some(t)) }
        5 => { let (h, t) = super::skin::grain(GRID); (h, Some(t)) }
        6 => { let (h, t) = super::fabric::weave(GRID); (h, Some(t)) }
        7 => { let (h, t) = super::fabric::leather(GRID); (h, Some(t)) }
        8 => { let (h, t) = super::fabric::strands(GRID); (h, Some(t)) }
        _ => { let (h, t) = grains(); (h, Some(t)) }
    };
    let step = 2.0 * span / GRID as f32;
    let at = |x: usize, y: usize| heights[y % GRID * GRID + x % GRID];
    (0..GRID * GRID)
        .map(|i| {
            let (x, y) = (i % GRID, i / GRID);
            let dx = (at(x + 1, y) - at(x + GRID - 1, y)) / step;
            let dy = (at(x, y + 1) - at(x, y + GRID - 1)) / step;
            [heights[i], dx, dy, tones.as_ref().map_or(0.0, |t| t[i])]
        })
        .collect()
}

/// Ce que l'eau a laissé de sable sur la roche en ce point : tout près d'elle, et seulement où il tient.
fn deposit(ground: &HeightField, x: i32, y: i32, water: f32) -> f32 {
    let Some(here) = ground.corner(x, y) else { return 0.0 };
    let fall = |[from, to]: [f32; 2], v: f32| 1.0 - ((v - from) / (to - from)).clamp(0.0, 1.0);
    let side = |dx, dy| ground.corner(x + dx, y + dy).unwrap_or(here);
    let slope = (side(1, 0) - side(-1, 0)).hypot(side(0, 1) - side(0, -1)) / (2.0 * TILE);
    fall(FLOOD, here - water) * fall(REPOSE, slope)
}

fn halved(texels: &[Texel], side: usize) -> Vec<Texel> {
    let half = side / 2;
    (0..half * half)
        .map(|i| {
            let (x, y) = (i % half * 2, i / half * 2);
            let four = [(0, 0), (1, 0), (0, 1), (1, 1)].map(|(dx, dy)| texels[(y + dy) * side + x + dx]);
            std::array::from_fn(|c| four.iter().map(|t| t[c]).sum::<f32>() * 0.25)
        })
        .collect()
}

/// Un nombre de `[0, 1)` propre à une case.
pub(super) fn random(x: i32, y: i32, seed: u32) -> f32 {
    let mut h = (x as u32).wrapping_mul(0x9E37_79B1) ^ (y as u32).wrapping_mul(0x85EB_CA77) ^ seed.wrapping_mul(0xC2B2_AE3D);
    h = (h ^ h >> 15).wrapping_mul(0x2C1B_3C6D);
    h = (h ^ h >> 12).wrapping_mul(0x297A_2D39);
    ((h ^ h >> 15) >> 8) as f32 / (1u32 << 24) as f32
}

/// Bruit lissé qui se répète toutes les `cells` cases sur le côté de l'image.
pub(super) fn noise(x: usize, y: usize, cells: i32, seed: u32) -> f32 {
    let [u, v] = [x, y].map(|a| a as f32 * cells as f32 / GRID as f32);
    let (i, j) = (u.floor(), v.floor());
    let fade = |t: f32| t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
    let (s, t) = (fade(u - i), fade(v - j));
    let at = |dx: i32, dy: i32| random((i as i32 + dx) % cells, (j as i32 + dy) % cells, seed);
    let low = at(0, 0) + (at(1, 0) - at(0, 0)) * s;
    let high = at(0, 1) + (at(1, 1) - at(0, 1)) * s;
    low + (high - low) * t
}

/// Ramène entre 0 et 1, sans laisser les rares extrêmes écraser le reste.
fn stretched(mut values: Vec<f32>) -> Vec<f32> {
    let mut sorted = values.clone();
    sorted.sort_unstable_by(f32::total_cmp);
    let (low, high) = (sorted[sorted.len() / 200], sorted[sorted.len() - 1 - sorted.len() / 200]);
    for v in &mut values {
        let t = ((*v - low) / (high - low).max(1e-6)).clamp(0.0, 1.0);
        *v = t * t * (3.0 - 2.0 * t);
    }
    values
}

/// Les bosses larges, de trois mètres et demi à une trentaine de centimètres.
fn swells() -> Vec<f32> {
    stretched((0..GRID * GRID).map(|i| {
        let (x, y) = (i % GRID, i / GRID);
        [(4, 0.8), (9, 0.75), (19, 0.6), (41, 0.3)].iter().map(|&(cells, weight)| weight * noise(x, y, cells, cells as u32)).sum()
    }).collect())
}

/// Les rides que le vent creuse, tous les vingt centimètres à peu près.
///
/// Un bruit dont on ne garde que les ondes presque parallèles, d'un seul côté du spectre : sa phase dit où
/// l'on est sur la ride, et ses zéros sont les fourches où deux rides se rejoignent, comme dans le vrai
/// sable. Une sinusoïde déformée n'en a jamais.
fn wind_ripples() -> Vec<f32> {
    /// Rides par côté, et leur dispersion en longueur et en direction.
    const PEAK: f32 = 36.0;
    const SPREAD: [f32; 2] = [4.5, 6.5];
    let mut waves = vec![[0.0f32; 2]; GRID * GRID];
    for ky in -24i32..=24 {
        for kx in 18i32..=54 {
            let far = ((kx as f32 - PEAK) / SPREAD[0]).powi(2) + (ky as f32 / SPREAD[1]).powi(2);
            let weight = (-0.5 * far).exp();
            let turn = random(kx, ky, 77) * std::f32::consts::TAU;
            waves[ky.rem_euclid(GRID as i32) as usize * GRID + kx as usize] = [weight * turn.cos(), weight * turn.sin()];
        }
    }
    super::relief::transform_2d(&mut waves, GRID, GRID, true);
    let mean = waves.iter().map(|[a, b]| a.hypot(*b)).sum::<f32>() / waves.len() as f32;
    waves.iter().map(|&[re, im]| {
        let phase = im.atan2(re) / std::f32::consts::TAU + 0.5;
        // Deux tiers de montée douce au vent, un tiers de chute à l'abri.
        let climb = if phase < 0.66 { phase / 0.66 } else { (1.0 - phase) / 0.34 };
        let profile = climb * climb * (3.0 - 2.0 * climb);
        let force = (re.hypot(im) / mean).min(1.0);
        0.5 + (profile - 0.5) * force
    }).collect()
}

/// La terre : des miettes, et des cailloux de un à neuf centimètres posés dedans. Hauteurs en unités.
fn clods() -> (Vec<f32>, Vec<f32>) {
    let mut heights: Vec<f32> = (0..GRID * GRID).map(|i| {
        let (x, y) = (i % GRID, i / GRID);
        0.55 * noise(x, y, 23, 5) + 0.42 * noise(x, y, 59, 6) + 0.20 * noise(x, y, 131, 7)
    }).collect();
    let mut tones = vec![0.0; GRID * GRID];
    let per = GRID as f32 / SPANS[2];
    for stone in 0..2600 {
        let draw = |k| random(stone, k, 31);
        // Beaucoup de petits, quelques gros.
        let radius = 0.75 + 5.2 * draw(0).powi(5);
        let centre = [draw(1), draw(2)].map(|v| v * GRID as f32);
        let (turn, flat) = (draw(3) * std::f32::consts::TAU, 0.62 + 0.38 * draw(4));
        let (sin, cos) = turn.sin_cos();
        let reach = (radius * per * 1.3).ceil() as i32;
        for dy in -reach..=reach {
            for dx in -reach..=reach {
                let (u, v) = (dx as f32 / per, dy as f32 / per);
                let (u, v) = (u * cos + v * sin, (v * cos - u * sin) / flat);
                // Un contour cabossé plutôt qu'un galet.
                let angle = v.atan2(u);
                let edge = radius * (1.0 + 0.13 * (3.0 * angle + 6.0 * draw(5)).sin() + 0.08 * (5.0 * angle + 6.0 * draw(6)).sin());
                let far = u.hypot(v) / edge;
                if far >= 1.0 {
                    continue;
                }
                let place = (centre[1] as i32 + dy).rem_euclid(GRID as i32) as usize * GRID + (centre[0] as i32 + dx).rem_euclid(GRID as i32) as usize;
                let top = 0.55 + radius * 0.55 * (1.0 - far.powi(4)).sqrt();
                if top > heights[place] {
                    heights[place] = top;
                    tones[place] = 0.15 + 0.85 * draw(7);
                }
            }
        }
    }
    (heights, tones)
}

/// Les grains du sable, de trois à cinq millimètres : assez gros pour se voir à ses pieds.
fn grains() -> (Vec<f32>, Vec<f32>) {
    const CELLS: i32 = 150;
    let size = GRID as f32 / CELLS as f32;
    (0..GRID * GRID).map(|i| {
        let (x, y) = ((i % GRID) as f32 / size, (i / GRID) as f32 / size);
        let (cx, cy) = (x as i32, y as i32);
        let mut best = (f32::MAX, 0.0);
        for (dx, dy) in (-1..=1).flat_map(|dy| (-1..=1).map(move |dx| (dx, dy))) {
            let cell = [(cx + dx).rem_euclid(CELLS), (cy + dy).rem_euclid(CELLS)];
            let at = [cx + dx, cy + dy];
            let centre: [f32; 2] = std::array::from_fn(|a| at[a] as f32 + 0.15 + 0.7 * random(cell[0], cell[1], 50 + a as u32));
            let far = (centre[0] - x).hypot(centre[1] - y);
            if far < best.0 {
                best = (far, random(cell[0], cell[1], 60));
            }
        }
        (0.10 * (1.0 - (best.0 / 0.75).min(1.0).powi(2)), best.1)
    }).unzip()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::formats::esm::LAND_GRID;

    /// Un lot de deux lignes de trois carreaux, à l'ouest de l'origine. `alpha` donne l'opacité de chaque point.
    fn upload(flags: u32, alpha: impl Fn(usize, usize) -> u8) -> (Vec<ModelVertex>, Vec<u32>, u32) {
        let vertices = (0..12)
            .map(|i| {
                let (col, row) = (i % 4, i / 4);
                let position = [(col as f32 - 5.0) * TILE, (row as f32 + 2.0) * TILE, 7.0];
                ModelVertex { position, normal: [0.0, 0.0, 1.0], uv: [position[0] / 256.0, position[1] / 256.0], color: [3, 5, 255, alpha(col, row)] }
            })
            .collect();
        let indices = [0u32, 1, 2, 4, 5, 6].iter().flat_map(|&a| [a, a + 1, a + 4, a + 1, a + 5, a + 4]).collect();
        (vertices, indices, flags)
    }

    fn cover((vertices, indices, flags): (Vec<ModelVertex>, Vec<u32>, u32)) -> Vec<(i16, i16, u16, [u8; 4])> {
        let border = flags & shaders::MATERIAL_BORDER != 0;
        let mut runs = Vec::new();
        read_tiles(&vertices, &indices, border, &mut runs);
        runs.iter().map(|run| (run.x, run.y, run.len, run.paint)).collect()
    }

    #[test]
    fn a_ground_batch_is_read_back_tile_by_tile() {
        // Un fond uni : une suite par ligne.
        assert_eq!(cover(upload(shaders::MATERIAL_GROUND, |_, _| 255)), [(-5, 2, 3, [255; 4]), (-5, 3, 3, [255; 4])]);
        // Une couche peinte à l'est : chaque coin garde son opacité, dans l'ordre SO, SE, NO, NE.
        let painted = cover(upload(shaders::MATERIAL_GROUND, |col, row| (col * 10 + row) as u8));
        assert_eq!(painted.len(), 6);
        assert_eq!(painted[4], (-4, 3, 1, [11, 21, 12, 22]));
        // Une bande de transition porte ses masques, les mêmes aux quatre coins.
        let strip = cover(upload(shaders::MATERIAL_GROUND | shaders::MATERIAL_BORDER, |_, _| 255));
        assert_eq!(strip[0], (-5, 2, 1, [3, 5, 255, 255]));
    }

    #[test]
    fn a_missing_triangle_leaves_its_corner_bare() {
        let (vertices, mut indices, flags) = upload(shaders::MATERIAL_GROUND, |col, _| if col == 0 { 200 } else { 0 });
        // Le chargement retire les triangles tout à fait transparents.
        indices.truncate(3);
        assert_eq!(cover((vertices, indices, flags)), [(-5, 2, 1, [200, 0, 200, 0])]);
    }

    #[test]
    fn ground_pairs_keep_their_paint_between_two_half_tiles() {
        let (mut vertices, indices, flags) = upload(shaders::MATERIAL_GROUND, |col, row| (10 * col + row + 1) as u8);
        // Il reste la moitié NE du premier carreau, le deuxième entier puis la moitié SO du dernier.
        // Les numéros des sommets peuvent changer sans déplacer les coins du carreau.
        vertices.reverse();
        let last = vertices.len() as u32 - 1;
        let indices = indices[3..15].iter().map(|&i| last - i).collect();
        assert_eq!(cover((vertices, indices, flags)), [
            (-5, 2, 1, [0, 11, 2, 12]),
            (-4, 2, 1, [11, 21, 12, 22]),
            (-3, 2, 1, [21, 31, 22, 0]),
        ]);
    }

    #[test]
    fn fine_tiles_start_from_the_corners_of_the_game() {
        let mut heights = [[0.0; LAND_GRID]; LAND_GRID];
        for (row, line) in heights.iter_mut().enumerate() {
            line.iter_mut().enumerate().for_each(|(col, h)| *h = 8.0 * col as f32 - 16.0 * row as f32);
        }
        let mut ground = HeightField::default();
        ground.insert((0, 0), &heights);
        let corner = corners(&ground, [0, 0]);
        let (raw, (centre, radius)) = instance(&corner, 3, 4, [1, 2, 3, 4], 1.0 / 256.0, 0).unwrap();
        assert_eq!(raw.model_matrix[0], [-40.0, -32.0, -56.0, -48.0]);
        assert_eq!(raw.model_matrix[1], [0.0625, -0.125, 0.0625, -0.125]);
        assert_eq!(raw.model_matrix[3], [384.0, 512.0, 0.0, 1.0]);
        assert_eq!(centre, [448.0, 576.0, -44.0]);
        assert!(radius > 90.5);
        // Au bord du monde connu, la pente se prend d'un seul côté ; au-delà, rien à redécouper.
        assert_eq!(instance(&corner, 0, 0, [255; 4], 1.0, 0).unwrap().0.model_matrix[1][0], 0.0625);
        assert!(instance(&corners(&ground, [32, 0]), 32, 0, [255; 4], 1.0, 0).is_none());
    }

    #[test]
    fn nearby_corners_match_across_cell_edges_and_at_the_last_slope_sample() {
        let mut ground = HeightField::default();
        for gx in [-1, 0] {
            let heights = std::array::from_fn(|y| std::array::from_fn(|x| {
                (x as i32 + 32 * gx + 5 * y as i32) as f32
            }));
            ground.insert((gx, 0), &heights);
        }
        for [x, y] in [[-32, 12], [-1, 0], [1, 16], [22, 31]] {
            let corner = corners(&ground, [x, y]);
            let edge = REACH + 1;
            for j in y - edge..=y + edge {
                for i in x - edge..=x + edge {
                    assert_eq!(corner(i, j), ground.corner(i, j));
                }
            }
        }
    }

    #[test]
    fn water_leaves_sand_on_gentle_rock_only() {
        let bank = |slope: f32| {
            let mut heights = [[0.0; LAND_GRID]; LAND_GRID];
            heights.iter_mut().for_each(|line| line.iter_mut().enumerate().for_each(|(col, h)| *h = slope * TILE * col as f32));
            let mut ground = HeightField::default();
            ground.insert((0, 0), &heights);
            ground
        };
        assert_eq!(deposit(&bank(0.1), 2, 5, 0.0), 1.0);
        assert_eq!(deposit(&bank(0.1), 2, 5, 400.0), 1.0, "sous l'eau aussi");
        assert_eq!(deposit(&bank(0.1), 20, 5, 0.0), 0.0, "trop haut pour une crue");
        assert_eq!(deposit(&bank(0.9), 5, 5, 576.0), 0.0, "trop raide");
        assert_eq!(deposit(&bank(0.1), 2, 5, DRY), 0.0, "pas d'eau");
        assert_eq!(deposit(&bank(0.1), 90, 5, 0.0), 0.0, "rien de chargé");
    }

    #[test]
    fn the_patch_is_cut_along_the_diagonal_of_the_game() {
        let (vertices, indices) = patch();
        assert_eq!((vertices.len(), indices.len()), (81, 384));
        for triangle in indices.chunks_exact(3) {
            // Un triangle à cheval sur la diagonale sud-est – nord-ouest arrondirait l'arête du terrain.
            let sides = [0, 1, 2].map(|i| { let p = vertices[triangle[i] as usize].position; p[0] + p[1] - 1.0 });
            assert!(sides.iter().all(|&s| s <= 1e-6) || sides.iter().all(|&s| s >= -1e-6), "{sides:?}");
        }
    }

    #[test]
    fn the_relief_repeats_without_a_seam_and_never_goes_down() {
        for (layer, (most, steepest)) in [(1.0, 0.05), (1.0, 0.8), (6.0, 9.0), (0.11, 2.0)].into_iter().enumerate() {
            let texels = layer_texels(layer);
            assert!(texels.iter().all(|t| t[0] >= 0.0 && t[0] <= most), "couche {layer}");
            assert!(texels.iter().all(|t| t[1].abs() < steepest && t[2].abs() < steepest), "couche {layer}");
            let mean = texels.iter().map(|t| t[0]).sum::<f32>() / texels.len() as f32;
            assert!(mean > 0.1 * most * 0.5, "couche {layer} : {mean}");
            // Le raccord ne se distingue pas du reste.
            let jump = |x: usize| (0..GRID).map(|y| (texels[y * GRID + x][0] - texels[y * GRID + (x + 1) % GRID][0]).abs()).sum::<f32>();
            let usual = (0..GRID).step_by(16).map(jump).sum::<f32>() / 32.0;
            assert!(jump(GRID - 1) < 2.0 * usual, "couche {layer}");
        }
    }

    #[test]
    fn a_moving_window_reads_only_new_tiles_and_keeps_each_bank_in_place() {
        use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
        let sample = |x: i32, y: i32| [x as f32, y as f32, if x > y { DRY } else { 10.0 }, 1.0];
        let mut at = (1, [-2, 0]);
        let mut old = window(at, None, &[], sample);
        for (dx, dy) in [(2, 0), (0, -2), (-2, 2), (-6, -4), (64, 64), (0, 65), (119, -170)] {
            let next = (1, [at.1[0] + dx, at.1[1] + dy]);
            let reads = AtomicUsize::new(0);
            let moved = window(next, Some(at), &old, |x, y| {
                reads.fetch_add(1, Relaxed);
                sample(x, y)
            });
            let kept = |step: i32| SIDE.saturating_sub(step.unsigned_abs() as usize);
            assert_eq!(reads.load(Relaxed), SIDE * SIDE - kept(dx) * kept(dy));
            assert_eq!(moved, window(next, None, &[], sample));
            (at, old) = (next, moved);
        }
    }

    #[test]
    fn new_or_reloaded_ground_never_inherits_water_from_the_previous_window() {
        let lake = vec![[0.0, 0.0, 42.0, 1.0]; SIDE * SIDE];
        let dry = [0.0, 1.0, DRY, 0.0];
        for previous in [Some((3, [0, 0])), None] {
            let result = window((4, [0, 0]), previous, &lake, |_, _| dry);
            assert_eq!(result, vec![dry; SIDE * SIDE]);
        }
    }

    #[test]
    fn fine_tiles_stay_ahead_of_the_eye() {
        // Au pire, l'œil est à un demi-pas du centre dans les deux sens, et le carreau manquant montre son coin.
        let ahead = (REACH as f32 - (STRIDE as f32 * 0.5 + 0.5) * std::f32::consts::SQRT_2) * TILE;
        assert!(ahead >= FADE[1], "{ahead}");
    }
}
