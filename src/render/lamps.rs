//! Ombres portées des lampes d'une pièce : lesquelles en portent, et comment leurs cartes se
//! remplissent.
//!
//! Le jeu d'origine n'en a pas pour ses lampes : 7 113 des 7 780 lampes de ses intérieurs n'ont
//! aucun drapeau, et aucune ne porte celui de l'ombre. Sans elles un visage reçoit de tous les
//! côtés à la fois, y compris de la pièce voisine, et n'a plus ni nez ni arcade.
//!
//! # Deux cartes par lampe
//!
//! - Le **décor** ne bouge presque jamais. Il est dessiné une fois dans un cube autour de la lampe
//!   et gardé ; seules les faces où quelque chose a bougé (une porte, un objet ramassé) se refont.
//! - Les **personnages** changent à chaque image, et ce sont eux qu'on regarde. Une face de cube
//!   leur donnerait un texel de 0,8 unité à deux cents unités, soit trois sur un nez. Chacun a
//!   donc, pour chaque lampe qui l'atteint, sa propre tuile cadrée au plus juste : un huitième
//!   d'unité en hauteur pour un corps debout, moins en largeur.
//!
//! Toutes les tuiles d'un morceau de corps partent dans un seul appel de dessin, une instance par
//! lampe : un habitant coûte ses quinze appels, qu'une lampe l'éclaire ou huit.
//!
//! # Le choix des lampes
//!
//! Une cellule compte huit lampes en médiane, cinquante au neuvième décile. Huit seulement ont une
//! ombre à la fois, choisies par ce qu'elles apportent autour de l'œil et sur les gens proches,
//! **jamais** d'après la direction du regard : tourner la tête ne change rien. Une lampe en place
//! garde un avantage sur sa rivale, et toute ombre qui vient ou s'en va le fait en fondu.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use super::camera::{vec3_cross, vec3_dot, vec3_normalize, FrameUniform, Mat4, SceneLight, MAX_LIGHTS};
use super::shaders::{InstanceRaw, ModelVertex};
use super::{distance2, Renderer};

/// Lampes qui portent une ombre en même temps.
pub(super) const SLOTS: usize = 8;

/// Côté d'une face de cube, en texels : 0,8 unité à deux cents unités de la lampe, un centimètre.
/// Les quarante-huit faces tiennent dans vingt-cinq mégaoctets.
const FACE: u32 = 512;

/// Tuiles de personnages, toutes lampes confondues, et leur découpage de l'atlas.
///
/// Une tuile est deux fois plus haute que large, comme un corps debout.
pub(super) const TILES: usize = 32;
const COLUMNS: usize = 8;
/// Celles que le soleil prend dehors, pour les gens les plus proches de l'œil.
const SUNNY: usize = 8;
/// Distances à l'œil entre lesquelles leur ombre fine s'efface : au-delà, un pixel vaut un texel des cascades.
const SUN_FADE: [f32; 2] = [550.0, 750.0];
const ATLAS: u32 = 4096;
const TILE: [u32; 2] = [ATLAS / COLUMNS as u32, ATLAS / (TILES / COLUMNS) as u32];

/// Seize bits : à trois cents unités le pas vaut 0,17 unité, bien moins qu'un texel.
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth16Unorm;

/// Prélèvements du plus grand filtre du shader.
const TAPS: usize = 16;

/// Plan proche des cubes, en unités. Ce qui est plus près que ça est l'ampoule elle-même.
const NEAR: f32 = 8.0;

/// Un décor plus petit que ça dont la sphère contient la lampe est son support : abat-jour, lustre,
/// projecteur (103 unités pour le plus grand du jeu). Il ne l'éteint pas.
///
/// Mesuré sur les 7 780 lampes des intérieurs, en lançant cent rayons depuis chacune : 226 étaient
/// bouchées aux trois quarts à moins de soixante unités, il en reste 19.
pub(super) const FIXTURE: f32 = 104.0;
pub(super) const FIXTURE_MARGIN: f32 = 12.0;

/// Faces de décor refaites par image au plus, hors arrivée dans un lieu.
const FACES_PER_FRAME: usize = 12;

/// Durée du fondu d'une ombre, en secondes.
const FADE: f32 = 0.6;

/// Avantage d'une lampe déjà choisie sur une rivale.
const LOYALTY: f32 = 1.35;

/// Saut de l'œil au-delà duquel on a changé d'endroit : plus rien à fondre.
const JUMP: f32 = 400.0;

/// Demi-ouverture maximale d'une tuile, en tangente : 136° pour une lampe posée contre quelqu'un.
const WIDEST: f32 = 2.5;

const ALL_FACES: u8 = 0b11_1111;

/// Les six faces d'un cube : droite, haut, avant, dans l'ordre et l'orientation que la carte
/// graphique attend à la lecture.
const FACES: [[[f32; 3]; 3]; 6] = [
    [[0.0, 0.0, -1.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0]],
    [[0.0, 0.0, 1.0], [0.0, 1.0, 0.0], [-1.0, 0.0, 0.0]],
    [[1.0, 0.0, 0.0], [0.0, 0.0, -1.0], [0.0, 1.0, 0.0]],
    [[1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, -1.0, 0.0]],
    [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
    [[-1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, -1.0]],
];

type Sphere = ([f32; 3], f32);

// ==============================================================================================
// Le choix
// ==============================================================================================

/// Une lampe qui porte une ombre, ou qui la perd.
struct Slot {
    position: [f32; 3],
    radius: f32,
    /// Part de l'ombre montrée, de 0 à 1.
    weight: f32,
    /// Elle fait partie des lampes retenues ; sinon elle finit de s'éteindre.
    wanted: bool,
    /// Faces du décor à refaire, un bit chacune.
    stale: u8,
    /// Ses six faces ont été dessinées au moins une fois.
    drawn: bool,
}

impl Slot {
    fn is(&self, light: &SceneLight) -> bool {
        self.position == light.position && self.radius == light.radius
    }
}

#[derive(Default)]
struct Roster {
    slots: [Option<Slot>; SLOTS],
    eye: Option<[f32; 3]>,
}

/// Ce que l'ombre d'une lampe apporterait à l'image.
///
/// La part du décor est l'angle sous lequel on voit sa flaque de lumière. Celle des gens compte
/// davantage : c'est sur un visage qu'une ombre manque le plus.
fn usefulness(light: &SceneLight, eye: [f32; 3], people: &[Sphere]) -> f32 {
    /// Au-delà, une ombre de lampe ne couvre plus que quelques pixels.
    const REACH: f32 = 1600.0;
    let away = distance2(light.position, eye).sqrt();
    // Sans référence, c'est l'éclairage d'un menu : le Reflectron règle le sien.
    if light.form == 0 || away > light.radius + REACH {
        return 0.0;
    }
    let scene = (light.radius / away.max(light.radius * 0.5)).powi(2);
    let faces: f32 = people
        .iter()
        .map(|&(at, _)| {
            let lit = 1.0 - distance2(at, light.position) / (light.radius * light.radius);
            lit.max(0.0) * 8.0 / (1.0 + distance2(at, eye) / (250.0 * 250.0))
        })
        .sum();
    luminance(light.color) * (scene + faces)
}

fn luminance(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

impl Roster {
    /// Refait le choix. Rend `true` à l'arrivée quelque part, où tout doit être prêt d'emblée.
    fn update(&mut self, lights: &[SceneLight], eye: [f32; 3], people: &[Sphere], dt: f32) -> bool {
        let arrived = self.eye.is_none_or(|before| distance2(before, eye) > JUMP * JUMP);
        self.eye = Some(eye);
        // Une lampe qu'un script vient d'éteindre n'a plus rien à ombrer.
        for slot in &mut self.slots {
            if slot.as_ref().is_some_and(|s| !lights.iter().any(|light| s.is(light))) {
                *slot = None;
            }
        }

        let mut ranked: Vec<(f32, &SceneLight)> = lights
            .iter()
            .map(|light| {
                let kept = self.slots.iter().flatten().any(|slot| slot.wanted && slot.is(light));
                (usefulness(light, eye, people) * if kept && !arrived { LOYALTY } else { 1.0 }, light)
            })
            .filter(|(score, _)| *score > 0.0)
            .collect();
        ranked.sort_by(|a, b| b.0.total_cmp(&a.0));
        ranked.truncate(SLOTS);

        let step = dt.max(0.0) / FADE;
        for slot in &mut self.slots {
            let Some(s) = slot else { continue };
            s.wanted = ranked.iter().any(|(_, light)| s.is(light));
            s.weight = match (s.wanted, arrived) {
                (wanted, true) => f32::from(wanted),
                (true, _) if s.drawn => (s.weight + step).min(1.0),
                (true, _) => 0.0,
                (false, _) => (s.weight - step).max(0.0),
            };
            if !s.wanted && s.weight <= 0.0 {
                *slot = None;
            }
        }
        for (_, light) in ranked {
            if self.slots.iter().flatten().any(|slot| slot.is(light)) {
                continue;
            }
            // Pas de place : la sortante finit d'abord son fondu.
            let Some(free) = self.slots.iter_mut().find(|slot| slot.is_none()) else { break };
            *free = Some(Slot {
                position: light.position,
                radius: light.radius,
                weight: f32::from(arrived),
                wanted: true,
                stale: ALL_FACES,
                drawn: false,
            });
        }
        arrived
    }

    /// Quelque chose a bougé ici : les faces qui le voient sont à refaire.
    fn touch(&mut self, (at, radius): Sphere) {
        for slot in self.slots.iter_mut().flatten() {
            for face in 0..6 {
                slot.stale |= u8::from(face_sees(face, slot.position, slot.radius, at, radius)) << face;
            }
        }
    }

    /// Les faces à dessiner pour cette image.
    fn take_faces(&mut self, limit: usize) -> Vec<(usize, usize)> {
        let mut taken = Vec::new();
        for (number, slot) in self.slots.iter_mut().enumerate() {
            let Some(slot) = slot else { continue };
            for face in 0..6 {
                if slot.stale & (1 << face) != 0 && taken.len() < limit {
                    slot.stale &= !(1 << face);
                    taken.push((number, face));
                }
            }
            slot.drawn |= slot.stale == 0;
        }
        taken
    }
}

// ==============================================================================================
// La géométrie
// ==============================================================================================

/// Cette sphère peut-elle s'inscrire dans cette face du cube ?
fn face_sees(face: usize, lamp: [f32; 3], reach: f32, at: [f32; 3], radius: f32) -> bool {
    in_reach(lamp, reach, (at, radius)) && on_face(face, lamp, at, radius)
}

fn in_reach(lamp: [f32; 3], reach: f32, (at, radius): Sphere) -> bool {
    radius > 0.0 && distance2(lamp, at) <= (reach + radius).powi(2)
}

fn on_face(face: usize, lamp: [f32; 3], at: [f32; 3], radius: f32) -> bool {
    let to: [f32; 3] = std::array::from_fn(|a| at[a] - lamp[a]);
    let [right, up, ahead] = FACES[face].map(|axis| vec3_dot(axis, to));
    let slack = radius * std::f32::consts::SQRT_2;
    ahead + slack >= right.abs() && ahead + slack >= up.abs()
}

/// Cette pièce de décor est-elle le support de la lampe ?
fn is_fixture(lamp: [f32; 3], (at, radius): Sphere) -> bool {
    radius <= FIXTURE && distance2(lamp, at) < (radius + FIXTURE_MARGIN).powi(2)
}

/// Vue en perspective depuis `eye`, d'ouvertures `tan`, profondeur de 0 à 1.
fn view(eye: [f32; 3], [right, up, ahead]: [[f32; 3]; 3], tan: [f32; 2], near: f32, far: f32) -> Mat4 {
    let k = far / (far - near);
    let row = |axis: [f32; 3], scale: f32| [axis[0] * scale, axis[1] * scale, axis[2] * scale, -vec3_dot(axis, eye) * scale];
    let (x, y, w) = (row(right, 1.0 / tan[0]), row(up, 1.0 / tan[1]), row(ahead, 1.0));
    let mut m = [0.0; 16];
    for c in 0..4 {
        m[c * 4] = x[c];
        m[c * 4 + 1] = y[c];
        m[c * 4 + 2] = w[c] * k;
        m[c * 4 + 3] = w[c];
    }
    m[14] -= near * k;
    m
}

/// Le cadrage d'un personnage vu d'une lampe.
struct Framing {
    axis: [f32; 3],
    tan: [f32; 2],
    matrix: Mat4,
}

/// Cadre un personnage de centre `center` d'après les coins des boîtes de ses morceaux.
///
/// L'axe suit le centre, qui ne respire pas, et l'ouverture va par crans : les texels ne glissent
/// donc pas sur un visage immobile.
fn frame_person(lamp: [f32; 3], reach: f32, center: [f32; 3], corners: &[[f32; 3]]) -> Framing {
    const NOTCHES: f32 = 32.0;
    let axis = vec3_normalize(std::array::from_fn(|a| center[a] - lamp[a]));
    let reference = if axis[2].abs() > 0.98 { [0.0, 1.0, 0.0] } else { [0.0, 0.0, 1.0] };
    let right = vec3_normalize(vec3_cross(axis, reference));
    let up = vec3_cross(right, axis);
    let mut tan = [0.0f32; 2];
    let mut nearest = f32::MAX;
    for corner in corners {
        let to: [f32; 3] = std::array::from_fn(|a| corner[a] - lamp[a]);
        let depth = vec3_dot(axis, to);
        nearest = nearest.min(depth);
        for (tan, side) in tan.iter_mut().zip([right, up]) {
            *tan = tan.max(vec3_dot(side, to).abs() / depth.max(1.0));
        }
    }
    let tan = tan.map(|t| ((t * 1.03 * NOTCHES).ceil() / NOTCHES).clamp(1.0 / NOTCHES, WIDEST));
    let near = (nearest * 0.9).clamp(2.0, reach * 0.9);
    Framing { axis, tan, matrix: view(lamp, [right, up, axis], tan, near, reach * 1.05) }
}

/// Cadre un personnage vu du soleil, dont les rayons sont parallèles. Rend aussi les demi-côtés du cadre.
fn frame_sunlit(light: [f32; 3], center: [f32; 3], corners: &[[f32; 3]]) -> (Mat4, [f32; 2]) {
    const NOTCH: f32 = 4.0;
    let axis = vec3_normalize(light.map(|v| -v));
    let reference = if axis[2].abs() > 0.98 { [0.0, 1.0, 0.0] } else { [0.0, 0.0, 1.0] };
    let right = vec3_normalize(vec3_cross(axis, reference));
    let up = vec3_cross(right, axis);
    let half = [right, up, axis].map(|side| {
        let most = corners.iter().map(|c| vec3_dot(side, std::array::from_fn(|a| c[a] - center[a])).abs()).fold(1.0, f32::max);
        ((most * 1.03 / NOTCH).ceil() * NOTCH).min(512.0)
    });
    let mut m = [0.0; 16];
    for (row, (side, half)) in [right, up, axis].into_iter().zip(half).enumerate() {
        // La profondeur va de 0 à 1, les deux autres de -1 à 1.
        let (scale, middle) = if row == 2 { (0.5 / half, 0.5) } else { (1.0 / half, 0.0) };
        for c in 0..3 {
            m[c * 4 + row] = side[c] * scale;
        }
        m[12 + row] = middle - vec3_dot(side, center) * scale;
    }
    m[15] = 1.0;
    (m, [half[0], half[1]])
}

/// La tuile `number` : son coin et sa taille dans l'atlas, en coordonnées de texture.
fn tile_place(number: usize) -> ([f32; 2], [f32; 2]) {
    let size = TILE.map(|side| side as f32 / ATLAS as f32);
    ([(number % COLUMNS) as f32 * size[0], (number / COLUMNS) as f32 * size[1]], size)
}

/// Resserre une vue sur sa tuile de l'atlas.
fn into_tile(m: &Mat4, number: usize) -> Mat4 {
    let (corner, size) = tile_place(number);
    let offset = [corner[0] * 2.0 + size[0] - 1.0, 1.0 - corner[1] * 2.0 - size[1]];
    let mut out = *m;
    for c in 0..4 {
        for a in 0..2 {
            out[c * 4 + a] = m[c * 4 + a] * size[a] + m[c * 4 + 3] * offset[a];
        }
    }
    out
}

/// La boîte d'un nuage de sommets.
pub(super) fn bounds(vertices: &[ModelVertex]) -> [[f32; 3]; 2] {
    let (mut min, mut max) = ([f32::MAX; 3], [f32::MIN; 3]);
    for vertex in vertices {
        for a in 0..3 {
            min[a] = min[a].min(vertex.position[a]);
            max[a] = max[a].max(vertex.position[a]);
        }
    }
    [min, max]
}

/// Un personnage en scène : sa sphère, et les lots qui le composent.
struct Person {
    sphere: Sphere,
    groups: Vec<u32>,
    corners: Vec<[f32; 3]>,
}

/// Un couple lampe et personnage qui mérite une tuile.
struct Pair {
    slot: usize,
    person: usize,
    importance: f32,
    weight: f32,
}

/// Choisit les tuiles. La dernière place ne se gagne ni ne se perd d'un coup : l'ombre d'un couple
/// s'efface à mesure que son importance rejoint celle du premier exclu.
fn share_tiles(mut pairs: Vec<Pair>, most: usize) -> Vec<Pair> {
    pairs.sort_by(|a, b| b.importance.total_cmp(&a.importance));
    let floor = pairs.get(most).map_or(0.0, |pair| pair.importance);
    pairs.truncate(most);
    for pair in &mut pairs {
        pair.weight *= ((pair.importance - floor) / (0.4 * floor).max(1e-6)).clamp(0.0, 1.0);
    }
    pairs.retain(|pair| pair.weight > 0.0);
    // Le shader parcourt les tuiles d'une lampe d'affilée.
    pairs.sort_by_key(|pair| pair.slot);
    pairs
}

// ==============================================================================================
// La carte graphique
// ==============================================================================================

/// Ce que lit le shader d'éclairage. Voir `lamps.wgsl`.
#[repr(C)]
#[derive(Copy, Clone, bytemuck::Pod, bytemuck::Zeroable)]
struct Uniform {
    /// Première tuile, nombre de tuiles, plan proche, plan lointain.
    slots: [[f32; 4]; SLOTS],
    matrix: [Mat4; TILES],
    /// xyz = axe de la tuile, w = distance de la lampe au personnage.
    axis: [[f32; 4]; TILES],
    /// xy = coin dans l'atlas, z = poids, w = texel à une unité de la lampe.
    place: [[f32; 4]; TILES],
    /// xy = ce que vaut une unité à une unité de la lampe, en coordonnées d'atlas.
    scale: [[f32; 4]; TILES],
    disk: [[f32; 4]; TAPS],
    /// Première tuile du soleil, nombre de tuiles. L'axe d'une telle tuile est la sphère du personnage.
    sun: [f32; 4],
}

const VIEWS: usize = TILES + SLOTS * 6;

/// Les cartes, et de quoi les remplir.
pub(super) struct Maps {
    cube: wgpu::TextureView,
    faces: Vec<wgpu::TextureView>,
    atlas: wgpu::TextureView,
    uniform: wgpu::Buffer,
    /// Une matrice par tuile puis par face ; l'instance dit laquelle est la sienne.
    views: wgpu::Buffer,
    views_bind: wgpu::BindGroup,
    solid: wgpu::RenderPipeline,
    cutout: wgpu::RenderPipeline,
    people: wgpu::RenderPipeline,
    instances: wgpu::Buffer,
}

impl Maps {
    pub(super) fn new(device: &wgpu::Device, textures: &wgpu::BindGroupLayout) -> Self {
        let texture = |label, width, height, layers| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width, height, depth_or_array_layers: layers },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
        };
        let layers = SLOTS as u32 * 6;
        let cubes = texture("Ombres des lampes (décor)", FACE, FACE, layers);
        let faces = (0..layers)
            .map(|layer| {
                cubes.create_view(&wgpu::TextureViewDescriptor {
                    dimension: Some(wgpu::TextureViewDimension::D2),
                    base_array_layer: layer,
                    array_layer_count: Some(1),
                    ..Default::default()
                })
            })
            .collect();
        let cube = cubes.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::CubeArray),
            ..Default::default()
        });
        let atlas = texture("Ombres des lampes (personnages)", ATLAS, ATLAS, 1).create_view(&Default::default());

        let buffer = |label, size, usage| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage: usage | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let uniform = buffer("Lampes à ombre", std::mem::size_of::<Uniform>() as u64, wgpu::BufferUsages::UNIFORM);
        let views = buffer("Vues des lampes", (VIEWS * std::mem::size_of::<Mat4>()) as u64, wgpu::BufferUsages::UNIFORM);
        let instances = buffer("Projeteurs des lampes", 256, wgpu::BufferUsages::VERTEX);
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Vues des lampes"),
            entries: &[entry(0, wgpu::ShaderStages::VERTEX, UNIFORM)],
        });
        let views_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Vues des lampes"),
            layout: &layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: views.as_entire_binding() }],
        });

        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Shader des ombres de lampe"),
            source: wgpu::ShaderSource::Wgsl(caster_shader().into()),
        });
        let build = |label: &str, fragment: Option<&'static str>, bias: wgpu::DepthBiasState| {
            let groups = [Some(&layout), Some(textures)];
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: &groups[..1 + usize::from(fragment.is_some())],
                immediate_size: 0,
            });
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs_main"),
                    compilation_options: Default::default(),
                    buffers: &[Some(ModelVertex::desc()), Some(InstanceRaw::desc())],
                },
                fragment: fragment.map(|entry_point| wgpu::FragmentState {
                    module: &module,
                    entry_point: Some(entry_point),
                    compilation_options: Default::default(),
                    targets: &[],
                }),
                // Les deux faces : un vêtement et une cloison n'en ont souvent qu'une.
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: FORMAT,
                    depth_write_enabled: Some(true),
                    depth_compare: Some(wgpu::CompareFunction::Less),
                    stencil: wgpu::StencilState::default(),
                    bias,
                }),
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let bias = wgpu::DepthBiasState { constant: 1, slope_scale: 1.5, clamp: 0.0 };
        Self {
            solid: build("Ombre de lampe (plein)", None, bias),
            cutout: build("Ombre de lampe (découpe)", Some("fs_cutout"), bias),
            people: build("Ombre de lampe (personnage)", Some("fs_person"), bias),
            cube,
            faces,
            atlas,
            uniform,
            views,
            views_bind,
            instances,
        }
    }

    /// Ce que ces cartes ajoutent au groupe de liaison des ombres.
    pub(super) fn entries(&self) -> [wgpu::BindGroupEntry<'_>; 3] {
        [
            wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&self.cube) },
            wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(&self.atlas) },
            wgpu::BindGroupEntry { binding: 5, resource: self.uniform.as_entire_binding() },
        ]
    }

    pub(super) fn layout_entries() -> [wgpu::BindGroupLayoutEntry; 3] {
        let depth = |view_dimension| wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Depth,
            view_dimension,
            multisampled: false,
        };
        [
            entry(3, wgpu::ShaderStages::FRAGMENT, depth(wgpu::TextureViewDimension::CubeArray)),
            entry(4, wgpu::ShaderStages::FRAGMENT, depth(wgpu::TextureViewDimension::D2)),
            entry(5, wgpu::ShaderStages::FRAGMENT, UNIFORM),
        ]
    }
}

const UNIFORM: wgpu::BindingType =
    wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None };

fn entry(binding: u32, visibility: wgpu::ShaderStages, ty: wgpu::BindingType) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry { binding, visibility, ty, count: None }
}

/// Un morceau à dessiner : son lot et ses instances dans le tampon des lampes.
struct Draw {
    group: u32,
    range: Range<u32>,
}

/// Les candidats restent dans l'ordre des lots. Une face ne reçoit qu'un
/// appel par lot visible, même si elle en écarte des instances au milieu.
fn face_draws(
    layer: usize,
    position: [f32; 3],
    nearby: &[(u32, &InstanceRaw, Sphere)],
    instances: &mut Vec<InstanceRaw>,
) -> Vec<Draw> {
    let mut draws: Vec<Draw> = Vec::new();
    for &(group, instance, (at, radius)) in nearby {
        if !on_face(layer % 6, position, at, radius) {
            continue;
        }
        let start = instances.len() as u32;
        instances.push(InstanceRaw { lod_fade: (TILES + layer) as f32, ..*instance });
        match draws.last_mut() {
            Some(last) if last.group == group => last.range.end += 1,
            _ => draws.push(Draw { group, range: start..start + 1 }),
        }
    }
    draws
}

/// L'état des ombres de lampe d'une image à l'autre, et ce qu'il y a à dessiner pour celle-ci.
#[derive(Default)]
pub(super) struct Lamps {
    roster: Roster,
    /// Le lieu et la scène que montrent les cartes.
    shown: Option<(u16, u64)>,
    clock: f32,
    /// Ce qui a bougé depuis la dernière image : par lot et instance, sa matrice et sa sphère d'avant.
    moved: HashMap<(u32, u32), ([[f32; 4]; 4], Sphere)>,
    instances: Vec<InstanceRaw>,
    faces: Vec<(usize, Vec<Draw>)>,
    people: Vec<Draw>,
}

impl Lamps {
    /// Une instance du décor va changer de place ou disparaître.
    pub(super) fn moving(&mut self, group: usize, instance: usize, model: [[f32; 4]; 4], sphere: Sphere) {
        if self.shown.is_some() {
            self.moved.entry((group as u32, instance as u32)).or_insert((model, sphere));
        }
    }

    /// Refait tout le décor, quelques faces par image : les lots viennent d'être renumérotés, ou
    /// leur géométrie ou leur texture remplacée. L'ancienne ombre reste montrée en attendant.
    ///
    /// À appeler une fois le remplacement fini, pas à chaque image : sinon les dernières faces de
    /// la liste n'auraient jamais leur tour.
    pub(super) fn redraw(&mut self) {
        self.moved.clear();
        for slot in self.roster.slots.iter_mut().flatten() {
            slot.stale = ALL_FACES;
        }
    }

    /// L'image préparée n'a pas été dessinée (fenêtre redimensionnée) : les faces qu'elle devait
    /// refaire manquent encore, et une carte vide éteindrait sa lampe.
    pub(super) fn not_drawn(&mut self) {
        self.redraw();
        self.roster.eye = None;
    }

    /// Dit au shader quelles lampes de l'image ont une ombre, et avec quel poids.
    pub(super) fn write(&self, frame: &mut FrameUniform, place: u16) {
        if self.shown.is_none_or(|(shown, _)| shown != place) {
            return;
        }
        for light in 0..(frame.light_count[0] as usize).min(MAX_LIGHTS) {
            let [x, y, z, radius] = frame.light_position[light];
            let found = self.roster.slots.iter().enumerate().find_map(|(number, slot)| {
                let slot = slot.as_ref()?;
                (slot.position == [x, y, z] && slot.radius == radius && slot.weight > 0.0).then_some((number, slot.weight))
            });
            if let Some((number, weight)) = found {
                let eased = weight * weight * (3.0 - 2.0 * weight);
                frame.lamp_shadow[light / 4][light % 4] = number as f32 + 1.0 + 0.99 * eased;
            }
        }
    }
}

impl Renderer {
    /// Allume ou éteint les ombres des lampes.
    pub fn set_lamp_shadows(&mut self, enabled: bool) {
        self.lamp_shadows = enabled;
        if !enabled {
            self.lamps = Lamps::default();
        }
        self.write_camera_uniform();
    }

    /// Les personnages en scène, d'après leurs emplacements : tous les morceaux d'un même corps
    /// portent la même sphère.
    fn people_on_stage(&self, place: u16) -> Vec<Person> {
        let mut found: Vec<Person> = Vec::new();
        for &number in &self.cast {
            let group = &self.groups[number as usize];
            let sphere = group.instance_spheres[0];
            // Les bras en vue subjective ont leur sphère sur l'œil : ils flottent devant la caméra,
            // et leur ombre au mur n'aurait pas de corps.
            if group.active == 0 || group.location != place || group.unlit || distance2(sphere.0, self.camera.position) < 1.0 {
                continue;
            }
            let model = &group.instances[0].model_matrix;
            let [min, max] = group.bounds;
            if min[0] > max[0] {
                continue;
            }
            let corners = (0..8).map(|k| {
                let corner = std::array::from_fn(|a| if k >> a & 1 == 0 { min[a] } else { max[a] });
                super::world::transform_point(model, corner)
            });
            match found.iter_mut().find(|person| person.sphere == sphere) {
                Some(person) => {
                    person.groups.push(number);
                    person.corners.extend(corners);
                }
                None => found.push(Person { sphere, groups: vec![number], corners: corners.collect() }),
            }
        }
        found
    }

    /// La pièce dont les lampes portent une ombre, l'œil tel qu'il y est, et ces lampes : celle où l'on
    /// est, ou celle qu'on voit par une porte ouverte. Ses ombres sont ainsi déjà là quand on y entre.
    ///
    /// Dehors, le soleil et la lune ont leurs cascades ; les lampes y sont rares et le décor sans bornes.
    fn lamp_room(&self) -> Option<(u16, [f32; 3], &[SceneLight])> {
        if !self.open_air {
            return Some((self.here, self.camera.position, &self.lights));
        }
        let beyond = self.passage.as_ref().filter(|passage| passage.place != 0)?;
        Some((beyond.place, beyond.looks.first()?.seam.carry(self.camera.position), &beyond.lights))
    }

    /// Choisit les lampes, et prépare ce que leurs cartes ont à redessiner.
    pub(super) fn prepare_lamps(&mut self) {
        let room = self.lamp_room().filter(|(.., lights)| self.lamp_shadows && !lights.is_empty());
        let room = room.map(|(room, eye, lights)| (room, eye, lights.to_vec()));
        let sun = self.shadow_frame.as_ref().filter(|frame| self.open_air && frame.strength > 0.0).map(|frame| frame.light);
        let mut lamps = std::mem::take(&mut self.lamps);
        let place = room.as_ref().map(|&(room, ..)| (room, self.scene_epoch));
        if lamps.shown != place {
            lamps = Lamps { shown: place, ..Default::default() };
        }
        lamps.instances.clear();
        lamps.faces.clear();
        lamps.people.clear();
        if room.is_some() || sun.is_some() {
            let mut views = vec![super::camera::mat4_identity(); VIEWS];
            let mut uniform: Uniform = bytemuck::Zeroable::zeroed();
            for (k, tap) in uniform.disk.iter_mut().enumerate() {
                // Spirale de Vogel : les premiers prélèvements d'une série plus longue restent répartis.
                let (sin, cos) = (k as f32 * 2.399_963).sin_cos();
                let near = ((k as f32 + 0.5) / TAPS as f32).sqrt();
                let half = ((k as f32 + 0.5) / (TAPS / 2) as f32).sqrt();
                *tap = [cos * near, sin * near, cos * half, sin * half];
            }
            if let Some((room, eye, lights)) = &room {
                self.light_room(&mut lamps, (*room, *eye, lights), if sun.is_some() { TILES - SUNNY } else { TILES }, &mut uniform, &mut views);
            }
            if let Some(light) = sun {
                self.sun_people(&mut lamps, light, &mut uniform, &mut views);
            }
            let maps = &mut self.shadows.lamps;
            self.queue.write_buffer(&maps.uniform, 0, bytemuck::bytes_of(&uniform));
            if !lamps.instances.is_empty() {
                self.queue.write_buffer(&maps.views, 0, bytemuck::cast_slice(&views));
                let bytes = bytemuck::cast_slice(&lamps.instances);
                Self::write_growing(&self.device, &self.queue, &mut maps.instances, "Projeteurs des lampes", wgpu::BufferUsages::VERTEX, bytes);
            }
        }
        self.lamps = lamps;
    }

    /// Les gens proches vus du soleil, chacun dans sa tuile. La première tranche des cartes du soleil compte
    /// 1,3 unité par texel : un nez, un col ou le bord d'un chapeau y disparaissent. Ici un texel en vaut 0,13.
    fn sun_people(&self, lamps: &mut Lamps, light: [f32; 3], uniform: &mut Uniform, views: &mut [Mat4]) {
        let eye = self.camera.position;
        let mut people: Vec<(f32, Person)> = self.people_on_stage(self.here).into_iter()
            .map(|person| (distance2(person.sphere.0, eye).sqrt(), person))
            .filter(|&(away, _)| away < SUN_FADE[1])
            .collect();
        people.sort_by(|a, b| a.0.total_cmp(&b.0));
        // Comme pour les lampes, la dernière tuile ne se gagne ni ne se perd d'un coup.
        let end = people.get(SUNNY).map_or(SUN_FADE[1], |next| next.0);
        people.truncate(SUNNY);
        let first = TILES - SUNNY;
        uniform.sun = [first as f32, people.len() as f32, 0.0, 0.0];
        for (k, (away, person)) in people.iter().enumerate() {
            let tile = first + k;
            let (center, radius) = person.sphere;
            let (matrix, half) = frame_sunlit(light, center, &person.corners);
            let (corner, size) = tile_place(tile);
            views[tile] = into_tile(&matrix, tile);
            uniform.matrix[tile] = matrix;
            uniform.axis[tile] = [center[0], center[1], center[2], radius];
            let fade = |from: f32, to: f32| ((to - away) / (to - from).max(1e-3)).clamp(0.0, 1.0);
            let texel = (2.0 * half[0] / TILE[0] as f32).max(2.0 * half[1] / TILE[1] as f32);
            uniform.place[tile] = [corner[0], corner[1], fade(SUN_FADE[0], SUN_FADE[1]).min(fade(0.85 * end, end)), texel];
            uniform.scale[tile] = [size[0] / (2.0 * half[0]), size[1] / (2.0 * half[1]), 0.0, 0.0];
            self.pose_for(lamps, person, &[tile]);
        }
    }

    /// Range un personnage parmi ce que la passe des tuiles dessine, une fois par tuile.
    fn pose_for(&self, lamps: &mut Lamps, person: &Person, tiles: &[usize]) {
        for &number in &person.groups {
            let group = &self.groups[number as usize];
            // Un œil est au fond de son orbite : c'est la paupière qui projette.
            if group.eye_point.is_some() || group.num_indices == 0 {
                continue;
            }
            let start = lamps.instances.len() as u32;
            lamps.instances.extend(tiles.iter().map(|&tile| InstanceRaw { lod_fade: tile as f32, ..group.instances[0] }));
            lamps.people.push(Draw { group: number, range: start..lamps.instances.len() as u32 });
        }
    }

    /// Les lampes d'une pièce : son décor là où il a changé, puis ses habitants, dans `most` tuiles au plus.
    fn light_room(
        &self,
        lamps: &mut Lamps,
        (room, eye, lights): (u16, [f32; 3], &[SceneLight]),
        most: usize,
        uniform: &mut Uniform,
        views: &mut [Mat4],
    ) {
        let dt = self.elapsed - lamps.clock;
        lamps.clock = self.elapsed;

        for ((group, instance), (model, sphere)) in std::mem::take(&mut lamps.moved) {
            let group = &self.groups[group as usize];
            let now = (group.instances[instance as usize].model_matrix, group.instance_spheres[instance as usize]);
            // Rendu puis repris dans la même image, comme la statue d'un habitant redistribué.
            if group.location == room && group.casts_shadow() && now != (model, sphere) {
                lamps.roster.touch(sphere);
                lamps.roster.touch(now.1);
            }
        }

        let people = self.people_on_stage(room);
        let spheres: Vec<Sphere> = people.iter().map(|person| person.sphere).collect();
        let arrived = lamps.roster.update(lights, eye, &spheres, dt);

        // --- Le décor, là où il a changé ---
        // Une lampe peut voir derrière le joueur. Prendre toute la pièce,
        // y compris ce qui n'est pas dans le champ de la caméra.
        let room = self.groups_at(room);
        let faces = lamps.roster.take_faces(if arrived { usize::MAX } else { FACES_PER_FRAME });
        let mut nearby = Vec::new();
        for batch in faces.chunk_by(|a, b| a.0 == b.0) {
            let number = batch[0].0;
            let Some(slot) = &lamps.roster.slots[number] else { continue };
            // Les faces d'une lampe ont toutes la même portée et le même
            // support. Ne parcourir le décor qu'une fois pour les six.
            nearby.clear();
            for index in room.clone() {
                let group = &self.groups[index];
                // Un ventilateur tourne : sa carte figée mentirait, il ne projette donc rien.
                let still = group.cast.is_none() && group.particles.is_none() && group.base_models.is_empty();
                if !still || !group.casts_shadow() {
                    continue;
                }
                for (instance, &sphere) in group.instances[..group.active].iter().zip(&group.instance_spheres) {
                    if in_reach(slot.position, slot.radius, sphere) && !is_fixture(slot.position, sphere) {
                        nearby.push((index as u32, instance, sphere));
                    }
                }
            }
            for &(_, face) in batch {
                let layer = number * 6 + face;
                views[TILES + layer] = view(slot.position, FACES[face], [1.0; 2], NEAR, slot.radius.max(NEAR * 2.0));
                let draws = face_draws(layer, slot.position, &nearby, &mut lamps.instances);
                lamps.faces.push((layer, draws));
            }
        }

        // --- Les personnages ---
        let mut pairs = Vec::new();
        for (number, slot) in lamps.roster.slots.iter().enumerate() {
            let Some(slot) = slot.as_ref().filter(|slot| slot.weight > 0.0) else { continue };
            uniform.slots[number] = [0.0, 0.0, NEAR, slot.radius.max(NEAR * 2.0)];
            let light = lights.iter().find(|light| slot.is(light)).map_or(0.0, |light| luminance(light.color));
            for (person, &(at, radius)) in spheres.iter().enumerate() {
                let gap = (distance2(at, slot.position).sqrt() - radius).max(0.0);
                if gap >= slot.radius {
                    continue;
                }
                let away = distance2(at, eye).sqrt();
                let importance = light * (1.0 - (gap / slot.radius).powi(2)) / (1.0 + (away / 250.0).powi(2));
                let weight = ((1500.0 - away) / 300.0).clamp(0.0, 1.0);
                if weight > 0.0 {
                    pairs.push(Pair { slot: number, person, importance, weight });
                }
            }
        }
        let mut tiles_of: Vec<Vec<usize>> = vec![Vec::new(); people.len()];
        for (tile, pair) in share_tiles(pairs, most).into_iter().enumerate() {
            let Some(slot) = &lamps.roster.slots[pair.slot] else { continue };
            let person = &people[pair.person];
            let framing = frame_person(slot.position, slot.radius, person.sphere.0, &person.corners);
            let (corner, size) = tile_place(tile);
            let texel = (2.0 * framing.tan[0] / TILE[0] as f32).max(2.0 * framing.tan[1] / TILE[1] as f32);
            views[tile] = into_tile(&framing.matrix, tile);
            uniform.matrix[tile] = framing.matrix;
            let away = distance2(person.sphere.0, slot.position).sqrt();
            uniform.axis[tile] = [framing.axis[0], framing.axis[1], framing.axis[2], away];
            uniform.place[tile] = [corner[0], corner[1], pair.weight, texel];
            uniform.scale[tile] = [size[0] / (2.0 * framing.tan[0]), size[1] / (2.0 * framing.tan[1]), 0.0, 0.0];
            let range = &mut uniform.slots[pair.slot];
            if range[1] == 0.0 {
                range[0] = tile as f32;
            }
            range[1] += 1.0;
            tiles_of[pair.person].push(tile);
        }
        for (person, tiles) in people.iter().zip(&tiles_of).filter(|(_, tiles)| !tiles.is_empty()) {
            self.pose_for(lamps, person, tiles);
        }
    }

    /// Remplit les cartes : une passe par face de décor à refaire, une pour tous les personnages.
    pub(super) fn encode_lamps(&self, encoder: &mut wgpu::CommandEncoder) -> u32 {
        let maps = &self.shadows.lamps;
        let mut calls = 0;
        for (layer, draws) in &self.lamps.faces {
            let mut pass = begin(encoder, &maps.faces[*layer]);
            calls += self.draw_casters(&mut pass, draws, |cutout| if cutout { &maps.cutout } else { &maps.solid });
        }
        // Personne en scène : aucune tuile n'est lue, l'atlas peut garder ce qu'il a.
        if !self.lamps.people.is_empty() {
            let mut pass = begin(encoder, &maps.atlas);
            calls += self.draw_casters(&mut pass, &self.lamps.people, |_| &maps.people);
        }
        calls
    }

    fn draw_casters<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        draws: &[Draw],
        pipeline: impl Fn(bool) -> &'a wgpu::RenderPipeline,
    ) -> u32 {
        pass.set_bind_group(0, &self.shadows.lamps.views_bind, &[]);
        pass.set_vertex_buffer(1, self.shadows.lamps.instances.slice(..));
        let mut current: Option<*const wgpu::RenderPipeline> = None;
        let mut texture = std::ptr::null();
        let mut bound = super::meshes::Bound::default();
        for draw in draws {
            let group = &self.groups[draw.group as usize];
            let wanted = pipeline(group.alpha_tested);
            if current != Some(std::ptr::from_ref(wanted)) {
                pass.set_pipeline(wanted);
                current = Some(std::ptr::from_ref(wanted));
                texture = std::ptr::null();
            }
            if (group.alpha_tested || group.cast.is_some()) && Arc::as_ptr(&group.texture) != texture {
                pass.set_bind_group(1, group.texture.as_ref(), &[]);
                texture = Arc::as_ptr(&group.texture);
            }
            group.draw(pass, &mut bound, draw.range.clone());
        }
        draws.len() as u32
    }
}

fn begin<'a>(encoder: &'a mut wgpu::CommandEncoder, target: &'a wgpu::TextureView) -> wgpu::RenderPass<'a> {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("Ombre de lampe"),
        color_attachments: &[],
        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
            view: target,
            depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Store }),
            stencil_ops: None,
        }),
        occlusion_query_set: None,
        multiview_mask: None,
        timestamp_writes: None,
    })
}

/// La partie du shader des modèles qui lit ces cartes.
pub(super) fn reader_shader() -> String {
    format!(
        "const LAMP_SLOTS: u32 = {SLOTS}u;\nconst LAMP_TILES: u32 = {TILES}u;\nconst LAMP_TAPS: u32 = {TAPS}u;\n\
         const LAMP_TILE = vec2<f32>({:?}, {:?});\nconst LAMP_ATLAS: f32 = {ATLAS}.0;\nconst LAMP_FACE: f32 = {FACE}.0;\n{}",
        TILE[0] as f32 / ATLAS as f32,
        TILE[1] as f32 / ATLAS as f32,
        include_str!("lamps.wgsl")
    )
}

/// Le shader qui les remplit.
fn caster_shader() -> String {
    format!(
        "const VIEWS: u32 = {VIEWS}u;\nconst COLUMNS: u32 = {COLUMNS}u;\nconst TILE = vec2<u32>({}u, {}u);\n{}",
        TILE[0],
        TILE[1],
        include_str!("lamps_cast.wgsl")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lamp(form: u32, at: [f32; 3], radius: f32, color: f32) -> SceneLight {
        SceneLight {
            position: at, radius, color: [color; 3], falloff: 1.0, flicker: 0.0, flicker_speed: 0.0, phase: 0.0, form,
        }
    }

    fn project(m: &Mat4, p: [f32; 3]) -> [f32; 4] {
        std::array::from_fn(|r| m[r] * p[0] + m[4 + r] * p[1] + m[8 + r] * p[2] + m[12 + r])
    }

    /// La règle de lecture des cubes de WebGPU : axe dominant, puis `(sc, tc)`.
    fn cube_uv(d: [f32; 3]) -> (usize, [f32; 2]) {
        let a = d.map(f32::abs);
        let (face, sc, tc, ma) = if a[0] >= a[1] && a[0] >= a[2] {
            if d[0] > 0.0 { (0, -d[2], -d[1], a[0]) } else { (1, d[2], -d[1], a[0]) }
        } else if a[1] >= a[2] {
            if d[1] > 0.0 { (2, d[0], d[2], a[1]) } else { (3, d[0], -d[2], a[1]) }
        } else if d[2] > 0.0 {
            (4, d[0], -d[1], a[2])
        } else {
            (5, -d[0], -d[1], a[2])
        };
        (face, [(sc / ma + 1.0) / 2.0, (tc / ma + 1.0) / 2.0])
    }

    #[test]
    fn each_face_keeps_one_range_per_visible_group_after_other_faces() {
        let raw = InstanceRaw::default();
        let front = ([30., 0., 0.], 2.);
        let back = ([-30., 0., 0.], 2.);
        let near = [(7, &raw, front), (7, &raw, back), (7, &raw, front), (9, &raw, front)];
        let mut instances = Vec::new();
        let first = face_draws(7, [0.; 3], &near, &mut instances);
        assert_eq!(first.len(), 1);
        assert_eq!((first[0].group, first[0].range.clone()), (7, 0..1));
        let second = face_draws(6, [0.; 3], &near, &mut instances);
        assert_eq!(second.len(), 2);
        assert_eq!((second[0].group, second[0].range.clone()), (7, 1..3));
        assert_eq!((second[1].group, second[1].range.clone()), (9, 3..4));
        assert_eq!(instances[0].lod_fade, (TILES + 7) as f32);
        assert!(instances[1..].iter().all(|i| i.lod_fade == (TILES + 6) as f32));
        assert!(face_draws(8, [0.; 3], &near, &mut instances).is_empty());
    }

    #[test]
    fn cube_faces_are_drawn_where_the_card_reads_them() {
        let eye = [10.0, -20.0, 30.0];
        for i in 0..200 {
            let z = 1.0 - (2.0 * i as f32 + 1.0) / 200.0;
            let (sin, cos) = (i as f32 * 2.399_963).sin_cos();
            let q = (1.0 - z * z).sqrt();
            let d = [q * cos, q * sin, z];
            let (face, uv) = cube_uv(d);
            let p = std::array::from_fn(|a| eye[a] + d[a] * 100.0);
            let c = project(&view(eye, FACES[face], [1.0; 2], NEAR, 300.0), p);
            assert!(c[3] > 0.0);
            let drawn = [(c[0] / c[3] + 1.0) / 2.0, (1.0 - c[1] / c[3]) / 2.0];
            assert!((drawn[0] - uv[0]).abs() < 1e-3 && (drawn[1] - uv[1]).abs() < 1e-3, "{d:?} : {drawn:?} et {uv:?}");
            // La profondeur que le shader recalcule à partir de l'axe dominant.
            let major = d.iter().fold(0.0f32, |m, v| m.max(v.abs())) * 100.0;
            let expected = 300.0 / 292.0 - 300.0 * NEAR / (292.0 * major);
            assert!((c[2] / c[3] - expected).abs() < 1e-3);
            assert!(face_sees(face, eye, 300.0, p, 0.1));
        }
        assert!(!face_sees(0, [0.0; 3], 300.0, [-50.0, 0.0, 0.0], 10.0));
        assert!(!face_sees(0, [0.0; 3], 300.0, [400.0, 0.0, 0.0], 10.0), "hors de portée");
        assert!(!face_sees(0, [0.0; 3], 300.0, [50.0, 0.0, 0.0], 0.0), "objet escamoté");
    }

    /// Quelle que soit la hauteur du soleil, tout le corps tient dans la tuile, à 0,15 unité par texel au pire.
    #[test]
    fn a_person_fits_in_the_tile_of_the_sun() {
        let center = [70_000.0, -3_000.0, 8_065.0];
        let corners: Vec<[f32; 3]> = (0..8)
            .map(|k| std::array::from_fn(|a| center[a] + [20.0, 15.0, 65.0][a] * if k >> a & 1 == 0 { -1.0 } else { 1.0 }))
            .collect();
        for light in [[0.0, 0.0, 1.0], [0.6, 0.0, 0.8], [-0.7, 0.7, 0.12], [0.0, -1.0, 0.0]] {
            let light = vec3_normalize(light);
            let (matrix, half) = frame_sunlit(light, center, &corners);
            assert!(2.0 * half[1] / TILE[1] as f32 <= 0.15 && 2.0 * half[0] / TILE[0] as f32 <= 0.15, "{half:?}");
            let m = into_tile(&matrix, TILES - 1);
            let ([left, top], [w, h]) = tile_place(TILES - 1);
            for &corner in &corners {
                let c = project(&m, corner);
                let (u, v) = ((c[0] + 1.0) / 2.0, (1.0 - c[1]) / 2.0);
                assert!(c[3] == 1.0 && u >= left && u <= left + w && v >= top && v <= top + h, "{light:?} {corner:?}");
                assert!((0.0..=1.0).contains(&c[2]));
            }
            // Ce qui est plus près du soleil est plus près de zéro.
            let ahead = project(&m, std::array::from_fn(|a| center[a] + 5.0 * light[a]));
            assert!(ahead[2] < project(&m, center)[2]);
        }
    }

    #[test]
    fn a_person_fits_in_the_tile_wherever_the_lamp_hangs() {
        let corners: Vec<[f32; 3]> = (0..8)
            .map(|k| [if k & 1 == 0 { -20.0 } else { 20.0 }, if k & 2 == 0 { -15.0 } else { 15.0 }, if k & 4 == 0 { 0.0 } else { 130.0 }])
            .collect();
        for lamp in [[200.0, 0.0, 130.0], [0.0, 1.0, 300.0], [0.0, 0.0, 300.0], [-90.0, 60.0, 40.0]] {
            let framing = frame_person(lamp, 400.0, [0.0, 0.0, 65.0], &corners);
            for tile in [0, 7, 13, TILES - 1] {
                let m = into_tile(&framing.matrix, tile);
                let ([left, top], [w, h]) = tile_place(tile);
                for &corner in &corners {
                    let c = project(&m, corner);
                    let (u, v) = ((c[0] / c[3] + 1.0) / 2.0, (1.0 - c[1] / c[3]) / 2.0);
                    assert!(u >= left && u <= left + w && v >= top && v <= top + h, "{lamp:?} {corner:?}");
                    assert!((0.0..=1.0).contains(&(c[2] / c[3])));
                }
            }
        }
    }

    #[test]
    fn breathing_does_not_shift_the_texels_of_a_tile() {
        let lamp = [200.0, 40.0, 150.0];
        let frame = |top: f32| frame_person(lamp, 400.0, [0.0, 0.0, 65.0], &[[-20.0, 0.0, 0.0], [20.0, 0.0, top]]);
        assert_eq!(frame(130.0).tan, frame(130.4).tan);
        assert_eq!(frame(130.0).axis, frame(130.4).axis);
    }

    #[test]
    fn the_shade_of_a_lamp_does_not_put_it_out() {
        let bulb = [1246.0, 1891.0, 7562.0];
        assert!(is_fixture(bulb, ([1246.0, 1891.0, 7580.0], 45.0)), "le lustre de Doc");
        assert!(!is_fixture(bulb, ([1246.0, 1891.0, 7580.0], 300.0)), "la pièce autour de lui");
        assert!(!is_fixture(bulb, ([1246.0, 1800.0, 7480.0], 40.0)), "le fauteuil au-dessous");
    }

    #[test]
    fn a_chosen_lamp_keeps_its_shadow_and_changes_fade() {
        let mut lights: Vec<_> = (0..SLOTS as u32 + 1).map(|i| lamp(i + 1, [i as f32 * 60.0, 0.0, 0.0], 200.0, 1.0)).collect();
        let mut roster = Roster::default();
        assert!(roster.update(&lights, [0.0; 3], &[], 0.0), "on vient d'arriver");
        assert!(roster.slots.iter().flatten().all(|slot| slot.weight == 1.0), "rien à fondre à l'arrivée");
        roster.take_faces(usize::MAX);
        let chosen = |roster: &Roster| roster.slots.iter().flatten().filter(|s| s.wanted).map(|s| s.position[0] as i32).collect::<Vec<_>>();
        let before = chosen(&roster);
        assert!(!before.contains(&480), "la plus lointaine attend");

        // À peine plus utile : rien ne change.
        lights[SLOTS].color = [1.6; 3];
        assert!(!roster.update(&lights, [10.0, 0.0, 0.0], &[], 0.016));
        assert_eq!(chosen(&roster), before);

        // Franchement plus : l'ancienne s'éteint, puis la nouvelle vient, sans un saut.
        lights[SLOTS].color = [9.0; 3];
        let mut last: HashMap<i32, f32> = roster.slots.iter().flatten().map(|s| (s.position[0] as i32, s.weight)).collect();
        for _ in 0..120 {
            roster.update(&lights, [10.0, 0.0, 0.0], &[], 0.016);
            roster.take_faces(FACES_PER_FRAME);
            let now: HashMap<i32, f32> = roster.slots.iter().flatten().map(|s| (s.position[0] as i32, s.weight)).collect();
            for key in now.keys().chain(last.keys()) {
                let step = now.get(key).unwrap_or(&0.0) - last.get(key).unwrap_or(&0.0);
                assert!(step.abs() < 0.03, "l'ombre de {key} saute de {step}");
            }
            last = now;
        }
        assert_eq!(last.get(&480), Some(&1.0));
        assert_eq!(last.len(), SLOTS);
    }

    #[test]
    fn a_new_lamp_waits_for_its_six_faces() {
        let mut roster = Roster::default();
        roster.update(&[], [0.0; 3], &[], 0.0);
        let light = [lamp(1, [0.0; 3], 100.0, 1.0)];
        roster.update(&light, [0.0; 3], &[], 0.1);
        assert_eq!(roster.take_faces(4).len(), 4);
        roster.update(&light, [0.0; 3], &[], 0.1);
        assert_eq!(roster.slots.iter().flatten().next().unwrap().weight, 0.0, "deux faces manquent");
        assert_eq!(roster.take_faces(4).len(), 2);
        roster.update(&light, [0.0; 3], &[], 0.1);
        assert!(roster.slots.iter().flatten().next().unwrap().weight > 0.0);
        // Une porte s'ouvre du côté des X positifs : seules les faces qui la voient se refont.
        roster.touch(([60.0, 0.0, 0.0], 10.0));
        assert_eq!(roster.take_faces(6), vec![(0, 0)]);
        assert!(roster.slots.iter().flatten().next().unwrap().weight > 0.0, "l'ombre reste montrée");
    }

    #[test]
    fn lamps_beside_people_come_first_and_menus_have_none() {
        let far = lamp(1, [600.0, 0.0, 0.0], 200.0, 1.0);
        let person = ([560.0, 0.0, 0.0], 70.0);
        assert!(usefulness(&far, [300.0, 0.0, 0.0], &[person]) > 2.0 * usefulness(&far, [300.0, 0.0, 0.0], &[]));
        assert_eq!(usefulness(&lamp(0, [0.0; 3], 200.0, 1.0), [0.0; 3], &[]), 0.0);
        assert_eq!(usefulness(&far, [9000.0, 0.0, 0.0], &[]), 0.0);
    }

    #[test]
    fn the_last_tile_is_never_won_at_a_stroke() {
        let pairs = |last: f32| {
            let mut list: Vec<_> =
                (0..TILES).map(|i| Pair { slot: i % SLOTS, person: i, importance: 10.0, weight: 1.0 }).collect();
            list.push(Pair { slot: 0, person: TILES, importance: last, weight: 1.0 });
            share_tiles(list, TILES)
        };
        let shared = pairs(1.0);
        assert_eq!(shared.len(), TILES);
        assert!(shared.windows(2).all(|w| w[0].slot <= w[1].slot));
        assert!(shared.iter().all(|pair| pair.weight == 1.0));
        assert!(pairs(9.9).iter().all(|pair| pair.weight < 0.05), "presque à égalité, presque effacées");
    }

    /// Le monde se charge sur un autre fil, et le moteur de rendu l'y suit tout entier.
    #[test]
    fn lamp_shadows_can_change_thread() {
        fn sent<T: Send>() {}
        sent::<Lamps>();
        sent::<Maps>();
    }

    #[test]
    fn replaced_models_keep_the_old_shadow_until_redrawn() {
        let mut lamps = Lamps::default();
        lamps.roster.update(&[lamp(1, [0.0; 3], 100.0, 1.0)], [0.0; 3], &[], 0.0);
        assert_eq!(lamps.roster.take_faces(6).len(), 6);
        lamps.redraw();
        assert_eq!(lamps.roster.slots.iter().flatten().next().unwrap().weight, 1.0);
        assert_eq!(lamps.roster.take_faces(12).len(), 6);
    }

    /// Le shader de remplissage passe la validation, comme celui des modèles.
    #[test]
    fn the_caster_shader_is_valid() {
        use wgpu::naga::{front::wgsl, valid};
        let module = wgsl::parse_str(&caster_shader()).unwrap_or_else(|e| panic!("{}", e.emit_to_string(&caster_shader())));
        valid::Validator::new(valid::ValidationFlags::all(), valid::Capabilities::all()).validate(&module).unwrap();
    }
}
