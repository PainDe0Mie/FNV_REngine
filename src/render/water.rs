//! Montage des nappes et lecture du fond opaque. Aucun tampon plein écran supplémentaire.
use super::{GroupUpload, Layer, Layers, Renderer, SCENE_FORMAT, shaders, world::transform_point};
use crate::formats::{
    esm::{
        self, CELL_SIZE,
        water::{Profile, Source},
    },
    nif,
};
use crate::vfs::VirtualFileSystem;
use std::collections::{BTreeMap, HashMap};

pub(super) struct Background {
    pub scene: wgpu::Texture,
    pub(super) scratch: wgpu::Texture,
    /// La copie du décor plein sert aussi à l'anticrénelage, même sans eau.
    pub(super) watched: bool,
    pub bind: wgpu::BindGroup,
}

impl Background {
    pub fn new(
        device: &wgpu::Device,
        width: u32,
        height: u32,
        depth: &wgpu::TextureView,
        layout: &wgpu::BindGroupLayout,
        rings: &wgpu::TextureView,
    ) -> (Self, wgpu::TextureView, wgpu::TextureView) {
        let color = |label, usage| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: SCENE_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING
                    | usage,
                view_formats: &[],
            })
        };
        let scene = color("Scène", wgpu::TextureUsages::COPY_SRC);
        // Le composite réécrit intégralement Image après la scène. Avant cela,
        // on peut y figer la couleur du fond sans risque de rétroaction.
        let scratch = color("Image", wgpu::TextureUsages::COPY_DST);
        let src = scene.create_view(&Default::default());
        let dst = scratch.create_view(&Default::default());
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Fond avant eau"),
            layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(depth),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&dst),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(rings),
                },
            ],
        });
        (
            Self {
                scene,
                scratch,
                watched: false,
                bind,
            },
            src,
            dst,
        )
    }
}

pub(super) fn resume<'a>(
    encoder: &'a mut wgpu::CommandEncoder,
    targets: &'a Layers,
) -> wgpu::RenderPass<'a> {
    let background = &targets.water;
    encoder.copy_texture_to_texture(
        background.scene.as_image_copy(),
        background.scratch.as_image_copy(),
        background.scene.size(),
    );
    add_to(encoder, targets)
}

/// Une passe qui ajoute à l'image, sans la copier d'abord.
pub(super) fn add_to<'a>(encoder: &'a mut wgpu::CommandEncoder, targets: &'a Layers) -> wgpu::RenderPass<'a> {
    let load = |view| {
        Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Load,
                store: wgpu::StoreOp::Store,
            },
        })
    };
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("Eau et transparences"),
        color_attachments: &[load(&targets.scene), load(&targets.surface)],
        // Lecture seule : la même profondeur sert au test matériel et à la réfraction.
        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
            view: &targets.depth,
            depth_ops: None,
            stencil_ops: None,
        }),
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    })
}

#[derive(Clone, Copy, Debug, Default)]
struct Level {
    height: f32,
    color: [f32; 3],
    near: f32,
    density: f32,
    /// Le genre de cette eau (`WATR`), pour qui y entre ou la boit.
    kind: u32,
}

impl Level {
    fn new(height: f32, p: &Profile, fog: bool) -> Self {
        let [near, far, amount] = p.submerged;
        let near = near.clamp(0., 10000.);
        Self {
            height,
            color: p.deep.map(|c| c as f32 / 255.),
            near,
            density: if fog {
                5. * amount.clamp(0., 3.) / (far - near).clamp(64., 50000.)
            } else {
                0.
            },
            kind: 0,
        }
    }

    fn of(self, kind: u32) -> Self {
        Self { kind, ..self }
    }
}

#[derive(Default)]
pub(super) struct Levels {
    /// Par lieu à ciel ouvert, puis par cellule.
    grid: HashMap<(u16, (i32, i32)), Level>,
    rooms: HashMap<u16, Level>,
    patches: HashMap<u16, Vec<Patch>>,
}

struct Patch {
    level: Level,
    triangles: Vec<[[f32; 3]; 3]>,
}

fn triangle_height([a, b, c]: [[f32; 3]; 3], x: f32, y: f32) -> Option<f32> {
    let det = (b[0] - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (b[1] - a[1]);
    if det.abs() < 1e-6 {
        return None;
    }
    let u = ((x - a[0]) * (c[1] - a[1]) - (y - a[1]) * (c[0] - a[0])) / det;
    let v = ((y - a[1]) * (b[0] - a[0]) - (x - a[0]) * (b[1] - a[1])) / det;
    (u >= 0. && v >= 0. && u + v <= 1.).then_some(a[2] + u * (b[2] - a[2]) + v * (c[2] - a[2]))
}

impl Levels {
    fn at(&self, here: u16, x: f32, y: f32) -> Option<Level> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let cell = (
            (x / CELL_SIZE).floor() as i32,
            (y / CELL_SIZE).floor() as i32,
        );
        let mut best = self
            .rooms
            .get(&here)
            .or_else(|| self.grid.get(&(here, cell)))
            .copied();
        if let Some(patches) = self.patches.get(&here) {
            for patch in patches {
                if let Some(h) = patch
                    .triangles
                    .iter()
                    .find_map(|t| triangle_height(*t, x, y))
                {
                    if best.is_none_or(|b| h >= b.height) {
                        best = Some(Level {
                            height: h,
                            ..patch.level
                        })
                    }
                }
            }
        }
        best
    }
    /// La hauteur de l'eau en ce point, et la prise qu'elle offre au vent : celle de `vs_water`.
    pub fn surface(&self, here: u16, x: f32, y: f32) -> Option<(f32, f32)> {
        let cell = ((x / CELL_SIZE).floor() as i32, (y / CELL_SIZE).floor() as i32);
        let wide = self.grid.get(&(here, cell)).map(|l| l.height);
        self.at(here, x, y).map(|l| (l.height, if wide == Some(l.height) { 1. } else { 0.12 }))
    }

    /// Le milieu où baigne l'œil : sa teinte, puis sa surface et son absorption.
    pub fn uniform(&self, here: u16, [x, y, z]: [f32; 3]) -> [[f32; 4]; 2] {
        let Some(l) = self.at(here, x, y).filter(|l| z < l.height) else {
            return [[0.; 4]; 2];
        };
        let [r, g, b] = l.color;
        [[r, g, b, 1.], [l.height, l.near, l.density, 0.]]
    }
}

impl Renderer {
    /// Surface la plus haute du lieu courant, sans test de terrain ou de collision.
    pub fn water_height_at(&self, x: f32, y: f32) -> Option<f32> {
        self.water.at(self.here, x, y).map(|l| l.height)
    }

    /// La même, avec le genre de l'eau (`WATR`).
    pub fn water_at(&self, x: f32, y: f32) -> Option<(f32, u32)> {
        self.water.at(self.here, x, y).map(|l| (l.height, l.kind))
    }
}

#[derive(Default)]
struct Mesh {
    points: Vec<[f32; 3]>,
    indices: Vec<u32>,
}
impl Mesh {
    fn plane() -> Self {
        Self {
            points: vec![
                [-0.5, -0.5, 0.],
                [0.5, -0.5, 0.],
                [0.5, 0.5, 0.],
                [-0.5, 0.5, 0.],
            ],
            indices: vec![0, 1, 2, 0, 2, 3],
        }
    }
    fn read(vfs: &VirtualFileSystem, path: &str) -> Option<Self> {
        let model = nif::parse(&vfs.read_mesh(path).ok()?).ok()?;
        let mut mesh = Self::default();
        for part in model.submeshes {
            let base = mesh.points.len() as u32;
            if part
                .indices
                .iter()
                .any(|&i| i as usize >= part.positions.len())
            {
                continue;
            }
            mesh.points.extend(part.positions);
            mesh.indices
                .extend(part.indices.into_iter().map(|i| i + base));
        }
        (!mesh.indices.is_empty()).then_some(mesh)
    }
}

struct Batch<'a> {
    mesh: Mesh,
    profile: &'a Profile,
    noise: &'a str,
    location: u16,
    instances: Vec<shaders::InstanceRaw>,
    spheres: Vec<([f32; 3], f32)>,
}
impl<'a> Batch<'a> {
    fn new(mesh: Mesh, profile: &'a Profile, noise: &'a str, location: u16) -> Self {
        Self {
            mesh,
            profile,
            noise,
            location,
            instances: Vec::new(),
            spheres: Vec::new(),
        }
    }
    fn push(&mut self, center: [f32; 3], rotation: [f32; 3], scale: f32, flags: Option<u32>) {
        let p = self.profile;
        let reflect = flags.map_or(p.reflective, |f| f & 1 != 0);
        let refract = flags.is_none_or(|f| f & 0x200 != 0);
        // Le pipeline dédié réutilise le format d'instance existant. Voir vs_water.
        let mut instance = shaders::create_instance_raw(center, rotation, scale, p.amplitude, 0);
        let [near, far, amount] = p.fog;
        let start = near.clamp(0., 5000.);
        // Les plans proches négatifs accélèrent l'absorption, sans teinter le bord sec.
        let density = (1. + (-near).clamp(0., 1000.) * 0.0005) * amount.clamp(0., 3.)
            / (far - start).clamp(40., 20000.);
        instance.uv_matrix = [
            start,
            density,
            p.sun_power,
            if refract { p.distortion / 600. } else { 0. },
        ];
        instance.uv_offset = p.drift;
        instance.emissive = p.noise_scale;
        let [r, g, b] = p.deep;
        instance.tint = [
            r,
            g,
            b,
            if reflect {
                (p.reflectivity * 255.) as u8
            } else {
                0
            },
        ];
        let radius = self
            .mesh
            .points
            .iter()
            .map(|[x, y, z]| x * x + y * y + z * z)
            .fold(0., f32::max)
            .sqrt()
            * scale.abs();
        self.instances.push(instance);
        self.spheres.push((center, radius));
    }
    fn upload(self, r: &mut Renderer, vfs: &VirtualFileSystem) {
        let p = self.profile;
        let noise = [self.noise, p.noise.as_str()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .find_map(|s| r.textures.water_noise(&r.device, &r.queue, vfs, s));
        let [red, g, b] = p.shallow;
        let vertices = self
            .mesh
            .points
            .into_iter()
            .map(|position| shaders::ModelVertex {
                position,
                normal: p.reflection.map(|c| c as f32 / 255.),
                uv: [p.fresnel, f32::from(noise.is_some())],
                color: [red, g, b, p.opacity],
            })
            .collect();
        r.add_group(GroupUpload {
            vertices,
            indices: self.mesh.indices,
            texture: noise.unwrap_or_else(|| r.textures.default_bind_group()),
            blend: nif::BlendMode::Opaque,
            layer: Layer::Water,
            two_sided: true,
            instances: self.instances,
            instance_spheres: self.spheres,
            mobile: Vec::new(),
            particles: None,
            animation: Default::default(),
            visible_from: 0.,
            visible_to: f32::INFINITY,
            fade_band: 0.,
            location: self.location,
        });
    }
}

fn resolve<'a>(cell: &'a Source, world: &'a Source) -> (u32, &'a str) {
    // XCWT remplace le type du monde, y compris son bruit par défaut.
    let kind = if cell.kind == 0 {
        world.kind
    } else {
        cell.kind
    };
    let noise = if cell.noise.is_empty() && cell.kind == 0 {
        &world.noise
    } else {
        &cell.noise
    };
    (kind, noise)
}

pub(super) fn mount_world(
    r: &mut Renderer,
    vfs: &VirtualFileSystem,
    c: &esm::EsmContents,
    world: u32,
    location: u16,
    [x0, x1, y0, y1]: [f32; 4],
) -> usize {
    let fallback = Profile::default();
    let default = Source::default();
    let source = c.water.worlds.get(&world).unwrap_or(&default);
    let mut batches = BTreeMap::new();
    let inside = |[x, y, _]: [f32; 3]| x >= x0 && x < x1 && y >= y0 && y < y1;
    let mut count = 0;
    for cell in c.waters.iter().filter(|w| w.worldspace == world) {
        let pos = [
            (cell.grid.0 as f32 + 0.5) * CELL_SIZE,
            (cell.grid.1 as f32 + 0.5) * CELL_SIZE,
            cell.height,
        ];
        if !inside(pos) {
            continue;
        }
        let (kind, noise) = resolve(&cell.source, source);
        let p = c.water.types.get(&kind).unwrap_or(&fallback);
        r.water
            .grid
            .insert((location, cell.grid), Level::new(cell.height, p, true).of(kind));
        let batch = batches
            .entry((kind, noise))
            .or_insert_with(|| Batch::new(Mesh::plane(), p, noise, location));
        batch.push(pos, [0.; 3], CELL_SIZE, None);
        count += 1;
    }
    for batch in batches.into_values() {
        batch.upload(r, vfs)
    }
    // Les bassins posés d'un petit monde sont ceux de son lieu, que `mount_room` pose déjà.
    if location == 0 {
        placed(
            r,
            vfs,
            c,
            0,
            c.references
                .iter()
                .filter(|a| a.worldspace == world && inside(a.position)),
        );
    }
    count
}

pub(super) fn mount_room(
    r: &mut Renderer,
    vfs: &VirtualFileSystem,
    c: &esm::EsmContents,
    cell: u32,
    location: u16,
    refs: &[esm::Reference],
) {
    if let Some((height, source)) = c.water.interiors.get(&cell) {
        let fallback = Profile::default();
        let p = c.water.types.get(&source.kind).unwrap_or(&fallback);
        r.water.rooms.insert(location, Level::new(*height, p, true).of(source.kind));
        let mut batch = Batch::new(Mesh::plane(), p, &source.noise, location);
        // Une pièce a son propre repère, sans grille XCLC.
        let extent = refs
            .iter()
            .map(|a| a.position[0].abs().max(a.position[1].abs()))
            .fold(0., f32::max);
        batch.push([0., 0., *height], [0.; 3], 2. * (extent + CELL_SIZE), None);
        batch.upload(r, vfs);
    }
    placed(r, vfs, c, location, refs.iter());
}

fn placed<'a>(
    r: &mut Renderer,
    vfs: &VirtualFileSystem,
    c: &esm::EsmContents,
    location: u16,
    refs: impl Iterator<Item = &'a esm::Reference>,
) {
    let fallback = Profile::default();
    let mut batches = BTreeMap::new();
    for a in refs.filter(|a| !a.initially_disabled) {
        let Some(base) = c.water.placed.get(&a.base_id) else {
            continue;
        };
        let p = c.water.types.get(&base.kind).unwrap_or(&fallback);
        let Some(batch) = batches.entry(a.base_id).or_insert_with(|| {
            Mesh::read(vfs, &base.model).map(|m| Batch::new(m, p, "", location))
        }) else {
            continue;
        };
        batch.push(a.position, a.rotation, a.scale, Some(base.flags));
        // Même découpe au rendu et à l'immersion, y compris pour un bassin rond ou incliné.
        let matrix = &batch.instances.last().unwrap().model_matrix;
        let point = |i: u32| transform_point(matrix, batch.mesh.points[i as usize]);
        let triangles = batch
            .mesh
            .indices
            .chunks_exact(3)
            .map(|idx| [point(idx[0]), point(idx[1]), point(idx[2])])
            .collect();
        let level = Level::new(a.position[2], p, base.flags & 0x80000000 == 0).of(base.kind);
        r.water
            .patches
            .entry(location)
            .or_default()
            .push(Patch { level, triangles });
    }
    for batch in batches.into_values().flatten() {
        batch.upload(r, vfs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn overrides_are_scoped_to_the_cell() {
        let world = Source {
            kind: 3,
            noise: "monde".into(),
        };
        let mut cell = Source::default();
        assert_eq!(resolve(&cell, &world), (3, "monde"));
        cell.kind = 4;
        assert_eq!(resolve(&cell, &world), (4, ""));
        cell.noise = "locale".into();
        assert_eq!(resolve(&cell, &world), (4, "locale"));
    }

    #[test]
    fn immersion_follows_negative_cells_and_room_transitions() {
        let mut levels = Levels::default();
        let p = Profile::default();
        levels.grid.insert((0, (-1, 0)), Level::new(0., &p, true));
        assert_eq!(levels.at(0, -CELL_SIZE, 1.).unwrap().height, 0.);
        assert!(levels.at(0, 0., 1.).is_none());
        assert!(levels.at(0, f32::NAN, 1.).is_none());
        assert_eq!(levels.uniform(0, [-1., 1., 0.]), [[0.; 4]; 2]);
        assert!(levels.uniform(0, [-1., 1., -0.1])[1][2] > 0.);
        assert_eq!(levels.uniform(1, [-1., 1., -0.1]), [[0.; 4]; 2]);
        levels.rooms.insert(1, Level::new(8., &p, false));
        assert_eq!(levels.uniform(1, [-1., 1., -1.])[1][2], 0.);
    }

    #[test]
    fn tilted_patch_excludes_corners_and_overrides_lower_plane() {
        let mut levels = Levels::default();
        levels.rooms.insert(1, Level::default());
        let triangle = [[0., 0., 1.], [2., 0., 3.], [0., 2., 3.]];
        levels.patches.insert(
            1,
            vec![Patch {
                level: Level::default(),
                triangles: vec![triangle],
            }],
        );
        assert_eq!(levels.at(1, 0.5, 0.5).unwrap().height, 2.);
        assert_eq!(levels.at(1, 1.5, 1.5).unwrap().height, 0.);
        assert!(triangle_height([[0.; 3]; 3], 0., 0.).is_none());
    }

    #[test]
    #[ignore = "lit l'installation du jeu"]
    fn installed_water_sources_and_shapes() {
        let vfs = VirtualFileSystem::mount(crate::vfs::installed_data()).unwrap();
        let c = esm::load(&vfs.data_path().join(crate::DEFAULT_ESM)).unwrap();
        let ws = c
            .worldspaces
            .iter()
            .find(|w| w.editor_id == "WastelandNV")
            .unwrap()
            .form_id;
        let world = &c.water.worlds[&ws];
        let shore = c
            .waters
            .iter()
            .find(|s| s.worldspace == ws && s.grid == (13, 9))
            .unwrap();
        let (kind, _) = resolve(&shore.source, world);
        assert_ne!(kind, world.kind);
        assert_eq!(shore.height, 2600.);
        let p = &c.water.types[&kind];
        assert!(p.reflective && p.fog[1] > 0. && p.submerged[2] > 0.);
        assert!(
            super::super::texture::prepare(vfs.read_texture(&p.noise).unwrap(), true).is_some()
        );
        assert!(
            c.water
                .interiors
                .keys()
                .all(|id| c.interiors.contains_key(id))
        );
        assert!(!c.water.placed.is_empty());
        for base in c.water.placed.values() {
            assert!(c.water.types.contains_key(&base.kind));
            let m = Mesh::read(&vfs, &base.model).unwrap();
            assert!(m.indices.len() >= 3 && m.indices.len() % 3 == 0);
        }
    }
}
