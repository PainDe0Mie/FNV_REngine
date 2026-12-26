//! Les creux et les bosses des surfaces, tirés des cartes de normales du jeu.
//!
//! Le jeu n'a pas de carte de hauteurs. Mais ses cartes de normales disent la pente en chaque point,
//! et une pente s'intègre : la hauteur dont la pente s'en approche le plus se calcule d'un trait par
//! transformée de Fourier (Frankot et Chellappa, 1988). La texture se répétant, la transformée aussi,
//! le résultat n'a pas de couture.
//!
//! Le calcul se fait à l'écart, une texture à la fois. La carte naît plate et se remplit quand elle
//! est prête : aucun chargement ne l'attend. Le shader y suit ensuite le regard (`relief.wgsl`).

use super::fills::{Fills, Level};
use super::texture::PreparedTexture;
use crate::formats::dds::DdsFormat;

/// Côté le plus grand des cartes. Un pavé de brique tient sur trente texels ; les détails plus fins
/// n'ont presque pas de hauteur, et la carte de normales les éclaire déjà.
const SIDE: u32 = 256;
/// Creux le plus profond, en part du côté de la texture.
const DEEPEST: f32 = 0.024;
/// Amplitude qui le vaut. Sur les 1 447 cartes de murs et de sols du jeu, la médiane est à 0,0056, la
/// terre de Goodsprings à 0,012 et une carte sur dix passe 0,031 : à l'échelle vraie, un joint de
/// brique ferait un centimètre et ne se verrait pas. Les creux sont donc exagérés, les faibles plus
/// que les forts, sans que leur ordre change.
const AMPLE: f32 = 0.016;
/// Sous cette profondeur, la surface est plate et le shader n'a rien à y chercher.
const FLAT: f32 = 0.0012;
/// Carré de l'ondulation, en tours par texture, dont il ne reste que la moitié.
const FINEST: f32 = 48.0 * 48.0;
/// Le même creux en unités : neuf centimètres. Au-delà, le bord des objets trahit l'illusion.
const MOST: f32 = 6.0;
/// Distance où le relief s'efface, en unités : vingt-quatre mètres.
const RANGE: f32 = 1700.0;

pub(super) fn shader() -> String {
    format!(
        "const RELIEF_DEEP: f32 = {DEEPEST:?};\nconst RELIEF_MOST: f32 = {MOST:?};\nconst RELIEF_RANGE: f32 = {RANGE:?};\n{}",
        include_str!("relief.wgsl")
    )
}

/// La coque Havok appartient à tout le modèle. Dans une grotte, le sable et
/// une porte en bois peuvent donc figurer sur la même liste. La pierre (0)
/// est aussi la valeur par défaut de quantité de meubles.
pub(super) fn has_relief(sub: &crate::formats::nif::NifSubMesh) -> bool {
    use crate::formats::nif::BlendMode;
    let m = &sub.material;
    if m.normal.is_none() || m.blend != BlendMode::Opaque || m.alpha_threshold.is_some_and(|a| a > 0.0)
        || m.unlit || m.grass || m.hair || m.skin || m.eye || sub.skin.is_some() || !sub.animation.is_empty()
    {
        return false;
    }
    const SAND: u32 = 1 << 18;
    const STONE: u32 = 1 | 1 << 2 | 1 << 10 | 1 << 19;
    let sand = m.matters & SAND != 0;
    let mineral = m.matters & !(STONE | SAND) == 0;
    if m.matters == 0 || !sand && !mineral {
        return false;
    }
    // Le bit 11 de BSShaderFlags se rencontre notamment sur les parois
    // rocheuses. Avec le sable, il autorise aussi de petits raccords.
    let authored = sand || (mineral && m.shader_flags & (1 << 11) != 0);

    // Une coque en béton (19) habille aussi les bureaux en ruine. Quand
    // la coque *et* la brillance sont celles de l'exporteur par défaut,
    // on ne sait pas distinguer leur plafond crevé d'une roche.
    let unknown = m.matters == 1 && m.gloss == 10.0;
    if !authored && (unknown || m.matters & (1 << 19) != 0) {
        return false;
    }

    // Sur les matières ambiguës, chercher une surface modelée. Un plancher
    // incliné reste un plan. Sur une marche ou une corniche, les normales
    // changent entre les faces, sur un sol naturel elles varient aussi dans
    // la face. Pondérer par l'aire pour ignorer les biseaux et les raccords.
    let mut broad = 0.0;
    let mut broad_curved = 0.0;
    let mut area = 0.0;
    let mut curved = 0.0;
    let mut first = None;
    let mut bent = false;
    for &[i, j, k] in sub.indices.as_chunks::<3>().0 {
        let [a, b, c] = [i as usize, j as usize, k as usize];
        if a.max(b).max(c) >= sub.positions.len().min(sub.normals.len()) {
            return false;
        }
        let edge = |p: usize| std::array::from_fn(|d| sub.positions[p][d] - sub.positions[a][d]);
        let [x, y, z] = edge(b);
        let [u, v, w] = edge(c);
        let axis = [y * w - z * v, z * u - x * w, x * v - y * u];
        let size = super::distance2(axis, [0.0; 3]).sqrt();
        if size <= 1e-5 { continue; }
        let normal = axis.map(|n| n / size);
        let reference = *first.get_or_insert(normal);
        bent |= super::distance2(normal, reference).min(super::distance2(normal, reference.map(|n| -n))) > 0.0001;
        let varies = |i: usize, j: usize| super::distance2(sub.normals[i], sub.normals[j]) > 0.0025;
        area += size;
        let smooth = varies(a, b) || varies(b, c) || varies(c, a);
        if smooth { curved += size; }
        if size >= 32.0 * 32.0 {
            broad += size;
            if smooth { broad_curved += size; }
        }
    }
    // Deux fois l'aire. Ne pas confondre les petits objets avec le terrain.
    let side = if authored { 64.0 } else { 128.0 };
    let natural = authored || broad_curved > broad * 0.5;
    natural && bent && area >= 2.0 * side * side && curved > 0.5 * area
}

/// La carte des creux d'une carte de normales : 0 en surface, 1 au plus profond.
pub(super) fn view_of(device: &wgpu::Device, fills: &mut Fills, image: &PreparedTexture) -> Option<wgpu::TextureView> {
    let (width, height, bytes, format) = source(image)?;
    let levels = width.max(height).ilog2() + 1;
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("Creux d'une surface"),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: levels,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::R8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    let bytes = bytes.to_vec();
    fills.later(texture, move || {
        let Some(mut depths) = hollows(&slopes(&bytes, format, width as usize, height as usize), width as usize, height as usize) else { return Vec::new() };
        let (mut w, mut h) = (width, height);
        (0..levels)
            .map(|level| {
                let (less, half_w, half_h) = halved(&depths, w, h);
                let done = Level { level, layer: 0, size: [w, h], row: w, bytes: std::mem::replace(&mut depths, less) };
                (w, h) = (half_w, half_h);
                done
            })
            .collect()
    });
    Some(view)
}

/// Le premier niveau assez petit, s'il se prête à la transformée.
fn source(image: &PreparedTexture) -> Option<(u32, u32, &[u8], DdsFormat)> {
    let PreparedTexture::Dds(image) = image else { return None };
    if image.is_cube() || image.format == DdsFormat::Bc4 {
        return None;
    }
    let (w, h, bytes) = (0..image.mip_count() as usize).filter_map(|level| image.mip(level)).find(|(w, h, _)| *w.max(h) <= SIDE)?;
    (w.is_power_of_two() && h.is_power_of_two() && w.min(h) >= 16).then_some((w, h, bytes, image.format))
}

/// La pente de la hauteur le long de u et de v, texel par texel.
fn slopes(bytes: &[u8], format: DdsFormat, width: usize, height: usize) -> Vec<[f32; 2]> {
    let mut out = vec![[0.0; 2]; width * height];
    let slope = |[x, y, z]: [f32; 3]| {
        let [x, y, z] = [x, y, z].map(|c| 2.0 * c - 1.0);
        let z = z.max(0.25);
        [(-x / z).clamp(-3.0, 3.0), (-y / z).clamp(-3.0, 3.0)]
    };
    if format == DdsFormat::Rgba8 {
        for (texel, to) in bytes.chunks_exact(4).zip(&mut out) {
            *to = slope([texel[0], texel[1], texel[2]].map(|c| f32::from(c) / 255.0));
        }
        return out;
    }
    let stride = if format == DdsFormat::Bc1 { 8 } else { 16 };
    let across = width.div_ceil(4);
    for (n, block) in bytes.chunks_exact(stride).enumerate() {
        let texels: [[f32; 2]; 16] = if format == DdsFormat::Bc5 {
            let (x, y) = (ramp(&block[..8]), ramp(&block[8..]));
            std::array::from_fn(|i| {
                let [a, b] = [x[i], y[i]].map(|c| 2.0 * c - 1.0);
                slope([x[i], y[i], 0.5 + 0.5 * (1.0 - a * a - b * b).max(0.0).sqrt()])
            })
        } else {
            colors(&block[stride - 8..], format == DdsFormat::Bc1).map(slope)
        };
        for (i, texel) in texels.into_iter().enumerate() {
            let (x, y) = (n % across * 4 + i % 4, n / across * 4 + i / 4);
            if x < width && y < height {
                out[y * width + x] = texel;
            }
        }
    }
    out
}

fn ramp(block: &[u8]) -> [f32; 16] {
    let (a, b) = (f32::from(block[0]) / 255.0, f32::from(block[1]) / 255.0);
    let codes = block[2..8].iter().rev().fold(0u64, |sum, &byte| sum << 8 | u64::from(byte));
    std::array::from_fn(|i| match (codes >> (3 * i) & 7) as f32 {
        0.0 => a,
        1.0 => b,
        c if a > b => ((8.0 - c) * a + (c - 1.0) * b) / 7.0,
        6.0 => 0.0,
        7.0 => 1.0,
        c => ((6.0 - c) * a + (c - 1.0) * b) / 5.0,
    })
}

pub(super) fn colors(block: &[u8], pierced: bool) -> [[f32; 3]; 16] {
    let raw = [u16::from_le_bytes([block[0], block[1]]), u16::from_le_bytes([block[2], block[3]])];
    let [a, b] = raw.map(|c| [f32::from(c >> 11) / 31.0, f32::from(c >> 5 & 63) / 63.0, f32::from(c & 31) / 31.0]);
    let mix = |t: f32| std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t);
    let palette = if pierced && raw[0] <= raw[1] { [a, b, mix(0.5), [0.5, 0.5, 1.0]] } else { [a, b, mix(1.0 / 3.0), mix(2.0 / 3.0)] };
    let codes = u32::from_le_bytes([block[4], block[5], block[6], block[7]]);
    std::array::from_fn(|i| palette[(codes >> (2 * i) & 3) as usize])
}

/// La profondeur sous le sommet des bosses, ou rien pour une surface plate.
fn hollows(slopes: &[[f32; 2]], width: usize, height: usize) -> Option<Vec<u8>> {
    let heights = integrated(slopes, width, height);
    let (low, top) = height_range(&heights);
    let range = top - low;
    let share = (range / AMPLE).min(1.0).powf(0.6) / range.max(1e-6);
    (range > FLAT).then(|| heights.iter().map(|h| (((top - h) * share).clamp(0.0, 1.0) * 255.0).round() as u8).collect())
}

/// Écarter les grains isolés aux deux extrémités. Il suffit de placer les hauteurs
/// aux 2e et 96e centiles à leur place dans le tableau.
fn height_range(heights: &[f32]) -> (f32, f32) {
    let n = heights.len();
    let mut ranks = heights.to_vec();
    let last = n * 24 / 25;
    let top = *ranks.select_nth_unstable_by(last, f32::total_cmp).1;
    let low = *ranks[..=last].select_nth_unstable_by(n / 50, f32::total_cmp).1;
    (low, top)
}

/// La hauteur, en part du plus grand côté, dont la pente est la plus proche de celle demandée.
fn integrated(slopes: &[[f32; 2]], width: usize, height: usize) -> Vec<f32> {
    // Les deux pentes sont réelles : une seule transformée complexe porte leur somme U + iV.
    let side = width.max(height) as f32;
    let mut grid: Vec<[f32; 2]> = slopes.to_vec();
    transform_2d(&mut grid, width, height, false);
    let mut out = vec![[0.0f32; 2]; grid.len()];
    for y in 0..height {
        for x in 0..width {
            if x == 0 && y == 0 {
                continue;
            }
            let [re, im] = grid[y * width + x];
            let [mre, mim] = grid[(height - y) % height * width + (width - x) % width];
            let u = [0.5 * (re + mre), 0.5 * (im - mim)];
            let v = [0.5 * (im + mim), 0.5 * (mre - re)];
            let turn = |i: usize, n: usize| if 2 * i > n { i as f32 - n as f32 } else if 2 * i == n { 0.0 } else { i as f32 };
            let (kx, ky) = (turn(x, width) * side / width as f32, turn(y, height) * side / height as f32);
            let k2 = kx * kx + ky * ky;
            if k2 == 0.0 {
                continue;
            }
            // Une erreur de pente pèse d'autant plus que l'ondulation est longue : les plus longues,
            // que rien ne montre dans la texture, sont retenues.
            // Les plus courtes font des parois plus raides que le regard, où la couleur s'étire.
            let kept = k2 / (k2 + 3.0) / (1.0 + k2 / FINEST) / (std::f32::consts::TAU * k2);
            out[y * width + x] = [(kx * u[1] + ky * v[1]) * kept, -(kx * u[0] + ky * v[0]) * kept];
        }
    }
    transform_2d(&mut out, width, height, true);
    let scale = 1.0 / (width * height) as f32;
    out.iter().map(|c| c[0] * scale).collect()
}

pub(super) fn transform_2d(grid: &mut [[f32; 2]], width: usize, height: usize, back: bool) {
    let twiddles = |n: usize| -> Vec<[f32; 2]> {
        let sign = if back { 1.0 } else { -1.0 };
        (0..n / 2).map(|i| { let a = sign * std::f32::consts::TAU * i as f32 / n as f32; [a.cos(), a.sin()] }).collect()
    };
    let turns = twiddles(width);
    for row in grid.chunks_exact_mut(width) {
        transform(row, &turns);
    }
    let turns = twiddles(height);
    let mut column = vec![[0.0; 2]; height];
    for x in 0..width {
        for y in 0..height {
            column[y] = grid[y * width + x];
        }
        transform(&mut column, &turns);
        for y in 0..height {
            grid[y * width + x] = column[y];
        }
    }
}

/// Transformée de Fourier rapide, sur une longueur puissance de deux.
fn transform(line: &mut [[f32; 2]], turns: &[[f32; 2]]) {
    let n = line.len();
    let shift = usize::BITS - n.trailing_zeros();
    for i in 0..n {
        let j = i.reverse_bits() >> shift;
        if i < j {
            line.swap(i, j);
        }
    }
    let mut half = 1;
    while half < n {
        for start in (0..n).step_by(2 * half) {
            for i in 0..half {
                let [c, s] = turns[i * (n / (2 * half))];
                let [ar, ai] = line[start + i];
                let [br, bi] = line[start + i + half];
                let (r, m) = (br * c - bi * s, br * s + bi * c);
                line[start + i] = [ar + r, ai + m];
                line[start + i + half] = [ar - r, ai - m];
            }
        }
        half *= 2;
    }
}

fn halved(texels: &[u8], width: u32, height: u32) -> (Vec<u8>, u32, u32) {
    let (w, h) = ((width / 2).max(1), (height / 2).max(1));
    let at = |x: u32, y: u32| u32::from(texels[(y.min(height - 1) * width + x.min(width - 1)) as usize]);
    let out = (0..w * h)
        .map(|i| {
            let (x, y) = (2 * (i % w), 2 * (i / w));
            ((at(x, y) + at(x + 1, y) + at(x, y + 1) + at(x + 1, y + 1) + 2) / 4) as u8
        })
        .collect();
    (out, w, h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_two_heights_match_the_full_sort_even_on_a_plateau() {
        for (w, h) in [(16, 16), (32, 128), (256, 256)] {
            let mut field: Vec<_> = (0..w * h).map(|i| (i * 17 % 83) as f32 - 41.).collect();
            let mut expected = field.clone();
            expected.sort_unstable_by(f32::total_cmp);
            assert_eq!(height_range(&field), (expected[w * h / 50], expected[w * h * 24 / 25]));
            field.fill(2.);
            field[0] = -700.;
            field[w * h - 1] = 900.;
            assert_eq!(height_range(&field), (2., 2.));
        }
    }

    /// Des pentes connues rendent la hauteur dont elles viennent, sur un carré comme sur une bande.
    #[test]
    fn a_height_is_found_again_from_its_slopes() {
        use std::f32::consts::TAU;
        for (width, height) in [(128, 128), (128, 64)] {
            let side = width.max(height) as f32;
            let (a, b) = (0.01, 0.006);
            let at = |i: usize| ((i % width) as f32 / side, (i / width) as f32 / side);
            // Neuf ondulations sur u, huit sur v : la bande en porte quatre.
            let slopes: Vec<[f32; 2]> = (0..width * height)
                .map(|i| { let (u, v) = at(i); [a * 9.0 * TAU * (9.0 * TAU * u).cos(), -b * 8.0 * TAU * (8.0 * TAU * v).sin()] })
                .collect();
            let found = integrated(&slopes, width, height);
            for (i, h) in found.iter().enumerate() {
                let (u, v) = at(i);
                let wanted = a * (9.0 * TAU * u).sin() + b * (8.0 * TAU * v).cos();
                assert!((h - wanted).abs() < 0.0015, "{width}x{height}, texel {i} : {h} au lieu de {wanted}");
            }
        }
    }

    #[test]
    fn a_flat_surface_has_no_hollows_and_a_groove_is_deeper_than_its_edges() {
        assert!(hollows(&vec![[0.0; 2]; 64 * 64], 64, 64).is_none());
        // Un joint vertical : la surface descend vers la colonne 32, puis remonte.
        let slopes: Vec<[f32; 2]> = (0..64 * 64)
            .map(|i| match i % 64 { 28..=31 => [-0.8, 0.0], 33..=36 => [0.8, 0.0], _ => [0.0, 0.0] })
            .collect();
        let depth = hollows(&slopes, 64, 64).unwrap();
        // Les longues ondulations sont retenues : le plat remonte un peu, sans approcher le creux.
        assert!(depth[32] > 200 && depth[32] > 4 * depth[0], "{} et {}", depth[32], depth[0]);
    }

    #[test]
    fn blocks_give_back_their_slopes() {
        // Un bloc tout plat, puis un bloc penché vers u croissant : la hauteur y descend.
        let flat = [0xFF, 0x83, 0xFF, 0x83, 0, 0, 0, 0];
        let [x, y] = slopes(&flat, DdsFormat::Bc1, 4, 4)[5];
        assert!(x.abs() < 0.05 && y.abs() < 0.05, "{x} {y}");
        let color = (28u16 << 11 | 32 << 5 | 26).to_le_bytes();
        let tilted = [color[0], color[1], color[0], color[1], 0, 0, 0, 0];
        assert!(slopes(&tilted, DdsFormat::Bc1, 4, 4)[0][0] < -0.8);
    }

    fn surface() -> crate::formats::nif::NifSubMesh {
        let mut s = crate::formats::nif::NifSubMesh::default();
        s.positions = vec![[0., 0., 0.], [256., 0., 0.], [0., 256., 0.], [256., 256., 40.]];
        s.normals = vec![[0., 0., 1.], [0., -0.1, 0.995], [-0.1, 0., 0.995], [-0.1, -0.1, 0.99]];
        s.indices = vec![0, 1, 2, 2, 1, 3];
        s.material.normal = Some("textures/renomme/n.dds".into());
        s.material.diffuse = Some("textures/renomme/a.dds".into());
        s.material.matters = 1;
        s.material.gloss = 40.0;
        s
    }

    #[test]
    fn a_sloping_floor_and_an_upright_wall_stay_flat_even_with_smooth_normals() {
        let mut s = surface();
        for p in &mut s.positions { p[2] = 0.5 * p[0]; }
        assert!(!has_relief(&s));
        for p in &mut s.positions { p.swap(0, 2); }
        assert!(!has_relief(&s));
        s.material.matters = 1 << 9;
        s.material.normal = Some("textures/dungeons/caves/cavesandyfloor01_n.dds".into());
        assert!(!has_relief(&s));
    }

    #[test]
    fn a_road_cutout_and_a_stone_step_keep_their_edges() {
        let mut s = surface();
        s.material.alpha_threshold = Some(32.0 / 255.0);
        assert!(!has_relief(&s));
        s.material.alpha_threshold = None;
        s.normals.fill([0., 0., 1.]);
        assert!(!has_relief(&s));
    }

    #[test]
    fn broken_panels_and_sandy_seams_need_more_than_default_stone() {
        let mut s = surface();
        s.material.gloss = 10.0;
        assert!(!has_relief(&s));
        s.material.matters = 1 | 1 << 19;
        assert!(!has_relief(&s));
        s.material.matters = 1 << 2;
        assert!(has_relief(&s));
        for p in &mut s.positions { *p = p.map(|v| v * 0.375); }
        assert!(!has_relief(&s));
        s.material.matters = 1 << 18;
        assert!(has_relief(&s));
        s.material.matters = 1;
        s.material.shader_flags = 1 << 11;
        assert!(has_relief(&s));
        s.material.matters = 1 << 9;
        assert!(!has_relief(&s));
    }

    #[test]
    fn a_cave_and_a_wall_can_share_both_images_in_either_order() {
        use crate::render::texture::{key_materials, material_paths};
        for path in [r"Textures\Dungeons\Office\offrmwallinside01_n.dds", "mod/renomme.dds"] {
            let mut cave = surface();
            cave.material.normal = Some(path.into());
            // Pierre par défaut, pierre lourde, sable, et grotte avec porte.
            for matters in [1, 1 << 10, 1 << 18, 1 | 1 << 9 | 1 << 18] {
                cave.material.matters = matters;
                assert!(has_relief(&cave));
            }
            let mut wall = cave.clone();
            wall.material.matters = 1 << 9;
            assert!(!has_relief(&wall));
            for pair in [[cave.clone(), wall.clone()], [wall.clone(), cave.clone()]] {
                let mut model = crate::formats::nif::NifModel { submeshes: pair.into(), ..Default::default() };
                key_materials(&mut model);
                let key = |i: usize| model.submeshes[i].material.diffuse.as_deref().unwrap();
                assert_ne!(key(0), key(1));
                assert_eq!(material_paths(key(0)), material_paths(key(1)));
                assert_eq!(material_paths(key(0)).1, Some(path));
            }
        }
    }
}
