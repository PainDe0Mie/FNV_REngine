//! Matériaux des quadrants LAND et bandes de transition. Les découpes suivent
//! exactement les triangles du sol, sans décalage vertical ni nouveau pipeline.
//!
//! Le jeu donne une texture de base par quadrant (`BTXT`) et rien pour passer de
//! l'une à l'autre : entre les cellules (-10, 7) et (-9, 7), le sable et le sol
//! craquelé se touchaient en ligne droite. Chaque quadrant reçoit donc, sur deux
//! intervalles de grille (256 unités) de part et d'autre, les matières de ses huit
//! voisins, fondues par `ground_weight` (ground.wgsl) sous les couches peintes.
//! 88 des 89 textures de sol ont une carte de normales (`TXST.TX01`), lue ici.
//!
//! Coût mesuré à 1080p (RTX 5070 Ti, carrière de la cellule (-9, 4), 240 images,
//! 4 passes alternées) : 3,12 → 3,34 ms vu de haut, 3,13 → 3,79 ms à hauteur
//! d'homme, où le relief des normales s'ajoute aux trois prises du pavage.
use super::{
    HEIGHTMAP_STEP, LAND_GRID, QUADRANT_SIDE, TerrainGrid, TerrainMesh, append_mesh, esm,
    land_quadrant_textures, quadrant_origin,
};
use std::collections::{BTreeMap, HashMap};

pub(in crate::render) fn materials(c: &esm::EsmContents) -> HashMap<u32, String> {
    c.land_textures
        .iter()
        .map(|(&id, path)| {
            // Le relief du terrain ne dépend pas du nom choisi par un pack.
            let key = match c.land_normals.get(&id) {
                Some(n) => format!("{path}|{n}|||0||relief"),
                None => path.clone(),
            };
            (id, key)
        })
        .collect()
}

/// Un lot de relief prêt à téléverser : sa texture, son maillage et sa sphère.
pub(in crate::render) struct Lot {
    pub texture: String,
    pub vertices: Vec<super::ModelVertex>,
    pub indices: Vec<u32>,
    /// Une couche peinte ou une bande de transition, posée sur la base.
    pub decal: bool,
    pub flags: u32,
    pub sphere: ([f32; 3], f32),
}

/// Le relief d'un petit monde : de quoi le dessiner, et de quoi y marcher.
#[derive(Default)]
pub(in crate::render) struct Relief {
    pub heights: super::HeightField,
    pub lots: Vec<Lot>,
    /// L'étendue gardée : ouest, est, sud, nord. L'eau s'y arrête aussi.
    pub bounds: [f32; 4],
}

/// Lit le relief d'un petit monde. Il est petit : tout y reste détaillé, sans version lointaine.
pub(in crate::render) fn relief(
    vfs: &crate::vfs::VirtualFileSystem,
    contents: &esm::EsmContents,
    world: u32,
    placed: &[esm::Reference],
) -> Relief {
    let mut bounds = esm::LandBounds::default();
    for reference in placed {
        bounds.include(reference.position);
    }
    let mut lands: Vec<&esm::Land> = contents
        .lands
        .iter()
        .filter(|land| land.worldspace == world && bounds.contains(land.grid))
        .collect();
    let esm::LandBounds { low, high } = bounds;
    lands.sort_by_key(|land| land.grid);
    let settings = super::game_settings(vfs);
    let tile = super::ground_tile_size(&settings);
    let keys = materials(contents);
    let map = Map::new(&lands, &keys, super::fallback_terrain_texture(vfs, &settings).as_deref());

    let edge = |cell: i32| cell as f32 * super::CELL_SIZE;
    let mut found = Relief {
        bounds: [edge(low[0]), edge(high[0].saturating_add(1)), edge(low[1]), edge(high[1].saturating_add(1))],
        ..Default::default()
    };
    for land in lands {
        let grid = map.grid(land, tile);
        found.heights.insert(land.grid, &grid.heights);
        found.heights.set_materials(
            land.grid,
            std::array::from_fn(|q| {
                land.base_textures[q]
                    .and_then(|id| contents.land_materials.get(&id).copied())
                    .unwrap_or(super::DEFAULT_MATERIAL)
            }),
        );
        let mut push = |texture: &str, mesh: TerrainMesh, decal: bool, flags: u32| {
            let (mut min, mut max) = ([f32::MAX; 3], [f32::MIN; 3]);
            super::terrain_bounds(&mesh, &mut min, &mut max);
            found.lots.push(Lot {
                texture: texture.to_owned(),
                vertices: mesh.vertices,
                indices: mesh.indices,
                decal,
                flags: super::shaders::MATERIAL_GROUND | flags,
                sphere: super::bounding_sphere_of(min, max),
            });
        };
        let paths = map.paths(land.grid);
        for (quadrant, mesh) in super::build_terrain_base(&grid, paths) {
            push(paths[quadrant].as_deref().unwrap_or_default(), mesh, false, 0);
        }
        // Les bandes de transition d'abord, les peintures par-dessus, comme dans la Mojave.
        let mut strips = Strips::new();
        map.strips(land.grid, &grid, &mut strips);
        for (texture, mesh) in strips {
            push(texture, mesh, true, super::shaders::MATERIAL_BORDER);
        }
        for (order, layer) in super::build_terrain_layers(land, &grid).into_iter().enumerate() {
            if let Some(texture) = keys.get(&layer.texture) {
                layer.mark(&mut found.heights, &contents.land_materials, land.grid, order);
                push(texture, layer.mesh, true, 0);
            }
        }
    }
    found
}

const HALF: usize = QUADRANT_SIDE - 1;
// Deux intervalles de la grille de chaque côté (voir ground_weights dans ground.wgsl).
const BAND: usize = 2;
type Coord = (i32, i32);

struct Cell<'a> {
    land: &'a esm::Land,
    paths: [Option<String>; 4],
}

pub(super) struct Map<'a>(HashMap<Coord, Cell<'a>>);
pub(super) type Strips<'a> = BTreeMap<&'a str, TerrainMesh>;

impl<'a> Map<'a> {
    pub fn new(
        lands: &[&'a esm::Land],
        keys: &HashMap<u32, String>,
        fallback: Option<&str>,
    ) -> Self {
        Self(
            lands
                .iter()
                .map(|&land| {
                    let paths = land_quadrant_textures(land, keys)
                        .map(|p| p.or_else(|| fallback.map(str::to_owned)));
                    (land.grid, Cell { land, paths })
                })
                .collect(),
        )
    }

    pub fn paths(&self, cell: Coord) -> &[Option<String>; 4] {
        &self.0[&cell].paths
    }

    fn at(&self, (x, y): Coord) -> Option<&str> {
        let q = (y.rem_euclid(2) * 2 + x.rem_euclid(2)) as usize;
        self.0.get(&(x.div_euclid(2), y.div_euclid(2)))?.paths[q].as_deref()
    }

    pub fn grid(&self, land: &esm::Land, tile: f32) -> TerrainGrid {
        let mut grid = TerrainGrid::new(land, tile);
        let (x, y) = land.grid;
        for (i, key) in [(x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)]
            .into_iter()
            .enumerate()
        {
            if let Some(neighbor) = self.0.get(&key) {
                grid.border.0[i] = Some(slopes(&neighbor.land.heights, i));
            }
        }
        grid
    }

    pub fn strips<'b>(&'b self, cell: Coord, grid: &TerrainGrid, out: &mut Strips<'b>) {
        for q in 0..4 {
            let Some(base) = self.paths(cell)[q].as_deref() else {
                continue;
            };
            let (r, c) = quadrant_origin(q);
            let x = 2 * cell.0 + (c / HALF) as i32;
            let y = 2 * cell.1 + (r / HALF) as i32;
            // Une couronne de huit rectangles disjoints. Un bord droit
            // réplique ses deux matières de part et d'autre du milieu.
            let around: [&str; 9] = std::array::from_fn(|i| {
                self.at((x + (i % 3) as i32 - 1, y + (i / 3) as i32 - 1))
                    .unwrap_or(base)
            });
            if around.iter().all(|&s| s == base) {
                continue;
            }
            let spans = [
                (0, BAND, 0, 1),
                (BAND, HALF - BAND, 1, 1),
                (HALF - BAND, HALF, 1, 2),
            ];
            for (r0, r1, s, n) in spans {
                for (c0, c1, w, e) in spans {
                    let slots = [
                        around[s * 3 + w],
                        around[s * 3 + e],
                        around[n * 3 + w],
                        around[n * 3 + e],
                    ];
                    if slots.iter().all(|&p| p == base) {
                        continue;
                    }
                    for (i, &path) in slots.iter().enumerate() {
                        if path == base || slots[..i].contains(&path) {
                            continue;
                        }
                        let color = masks(&slots, base, path);
                        let mut mesh =
                            grid.patch(r + r0..r + r1 + 1, c + c0..c + c1 + 1, |_, _| 255);
                        for v in &mut mesh.vertices {
                            v.color = color
                        }
                        append_mesh(out.entry(path).or_default(), mesh);
                    }
                }
            }
        }
    }
}

// Les quatre bits désignent SO, SE, NO, NE. Le rouge sélectionne la matière
// courante, le vert toutes celles déjà dessinées, y compris le fond opaque.
// L'ordre lexicographique est celui des lots de Strips. Le shader divise le
// poids courant par le cumul pour que le mélange alpha conserve chaque part.
fn masks(slots: &[&str; 4], base: &str, path: &str) -> [u8; 4] {
    let (mut current, mut previous) = (0, 0);
    for (i, &p) in slots.iter().enumerate() {
        if p == path {
            current |= 1 << i
        }
        if p == base || p < path {
            previous |= 1 << i
        }
    }
    [current, previous, 255, 255]
}

// Une différence centrée exige le point suivant de l'autre cellule.
// VHGT donne directement la pente en X. Pour Y, on accumule la différence
// des deltas de deux lignes successives. Pas de seconde grille de hauteurs.
#[derive(Default)]
pub(super) struct Border([Option<[f32; LAND_GRID]>; 4]);

fn slopes(deltas: &[i8], side: usize) -> [f32; LAND_GRID] {
    let last = LAND_GRID - 1;
    let step = 8. / HEIGHTMAP_STEP;
    if side < 2 {
        let col = if side == 0 { last } else { 1 };
        return std::array::from_fn(|r| deltas[r * LAND_GRID + col] as f32 * step);
    }
    let row = if side == 2 { last } else { 1 };
    let mut rise = deltas[row * LAND_GRID] as f32;
    std::array::from_fn(|c| {
        if c > 0 {
            rise += deltas[row * LAND_GRID + c] as f32 - deltas[(row - 1) * LAND_GRID + c] as f32
        }
        rise * step
    })
}

impl Border {
    pub fn centered(&self, row: usize, col: usize, mut dx: f32, mut dy: f32) -> (f32, f32) {
        let last = LAND_GRID - 1;
        if col == 0 || col == last {
            if let Some(adj) = &self.0[usize::from(col == last)] {
                dx = (dx + adj[row]) * 0.5
            }
        }
        if row == 0 || row == last {
            if let Some(adj) = &self.0[2 + usize::from(row == last)] {
                dy = (dy + adj[col]) * 0.5
            }
        }
        (dx, dy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn land(grid: Coord, texture: u32, seed: u32) -> esm::Land {
        // Des deltas pseudo-aléatoires mais reproductibles, dans la plage d'un VHGT réel.
        let heights = (0..LAND_GRID * LAND_GRID)
            .map(|i| ((i as u32).wrapping_mul(2654435761).wrapping_add(seed) >> 27) as i8 - 16)
            .collect();
        esm::Land {
            worldspace: 1,
            grid,
            base_height: 100.0,
            heights,
            base_textures: [Some(texture); 4],
            layers: Vec::new(),
        }
    }

    #[test]
    fn neighbour_slopes_match_the_decoded_heights() {
        let neighbour = land((0, 0), 1, 7);
        let grid = TerrainGrid::new(&neighbour, 1.0);
        let (h, last, step) = (&grid.heights, LAND_GRID - 1, HEIGHTMAP_STEP);
        let close = |a: f32, b: f32| (a - b).abs() < 1e-3;
        for i in 0..LAND_GRID {
            // 0 : voisin à l'ouest, vu par sa dernière colonne ; 1 : à l'est, par sa première.
            assert!(close(slopes(&neighbour.heights, 0)[i], (h[i][last] - h[i][last - 1]) / step));
            assert!(close(slopes(&neighbour.heights, 1)[i], (h[i][1] - h[i][0]) / step));
            // 2 : voisin au sud, par sa dernière rangée ; 3 : au nord, par sa première.
            assert!(close(slopes(&neighbour.heights, 2)[i], (h[last][i] - h[last - 1][i]) / step));
            assert!(close(slopes(&neighbour.heights, 3)[i], (h[1][i] - h[0][i]) / step));
        }
    }

    #[test]
    fn only_a_change_of_base_texture_makes_a_strip() {
        let keys = HashMap::from([(1, "sable.dds".to_string()), (2, "craquele.dds".to_string())]);
        let same = [land((0, 0), 1, 1), land((1, 0), 1, 2)];
        let other = [land((0, 0), 1, 1), land((1, 0), 2, 2)];
        for (lands, expected) in [(&same, 0), (&other, 2)] {
            let refs: Vec<&esm::Land> = lands.iter().collect();
            let map = Map::new(&refs, &keys, None);
            let mut strips = Strips::new();
            for l in lands {
                let grid = map.grid(l, 1.0);
                map.strips(l.grid, &grid, &mut strips);
            }
            // Chaque côté de la frontière reçoit la matière de l'autre, en bande.
            assert_eq!(strips.len(), expected);
        }
    }

    #[test]
    fn masks_name_the_current_and_already_drawn_corners() {
        // SO, SE, NO, NE : la base à l'ouest, l'autre matière à l'est.
        let slots = ["a", "b", "a", "b"];
        assert_eq!(masks(&slots, "a", "b"), [0b1010, 0b0101, 255, 255]);
    }
}
