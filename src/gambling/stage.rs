//! La table sous l'œil : où elle se pose, d'où on la regarde, et ce qui l'éclaire.
//!
//! Les modèles des mini-jeux portent leur caméra et leurs lampes. La nôtre ne sait pas se pencher sur le
//! côté : elle reste droite, et c'est la table qui se tourne devant elle, d'autant que la caméra du
//! fichier était tournée au-dessus de la table. Tout se passe loin sous la cellule, comme le Reflectron.

use std::sync::Arc;

use crate::formats::nif::NifTransform;
use crate::render::machine::Machine;
use crate::render::shaders::ModelVertex;
use crate::render::{CastPart, Renderer, shaders};
use crate::vfs::VirtualFileSystem;

/// À quelle profondeur sous le joueur : hors de vue du décor.
const DEPTH: f32 = 20_000.0;

/// Aucune table ne s'étend plus loin de l'œil.
const REACH: f32 = 200.0;

pub(crate) type Vec3 = [f32; 3];

/// La caméra d'un modèle : d'où elle regarde, ses axes, et la moitié de son champ à une unité, en
/// largeur et en hauteur.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Lens {
    pub at: Vec3,
    pub right: Vec3,
    pub forward: Vec3,
    pub up: Vec3,
    pub half: [f32; 2],
}

fn cross(a: Vec3, b: Vec3) -> Vec3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn unit(v: Vec3) -> Vec3 {
    let length = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-6);
    v.map(|x| x / length)
}

impl Lens {
    /// Une caméra droite qui vise un point.
    pub fn toward(at: Vec3, target: Vec3, half: [f32; 2]) -> Self {
        let forward = unit(std::array::from_fn(|i| target[i] - at[i]));
        let right = unit(cross(forward, [0.0, 0.0, 1.0]));
        Self { at, right, forward, up: cross(right, forward), half }
    }

    /// Le champ vertical, en degrés, qui montre au moins ce que montrait la caméra du fichier.
    fn field(&self, aspect: f32) -> f32 {
        self.half[1].max(self.half[0] / aspect).atan().to_degrees() * 2.0
    }
}

/// Une lampe d'un modèle : sa place et sa couleur, force comprise. Les leurs ne faiblissent pas avec
/// la distance.
pub(crate) type Lamp = (Vec3, Vec3);

/// Éclaire un modèle une fois pour toutes, dans les couleurs de ses sommets. Les lampes de la cellule
/// n'arrivent pas jusqu'à lui.
pub(crate) fn bake(machine: &mut Machine, lamps: &[Lamp], ambient: f32) {
    machine.prepare(|_, _, vertices| {
        for vertex in vertices {
            let normal = unit(vertex.normal);
            for channel in 0..3 {
                let light: f32 = lamps
                    .iter()
                    .map(|(at, color)| {
                        let to = unit(std::array::from_fn(|a| at[a] - vertex.position[a]));
                        color[channel] * (0..3).map(|a| to[a] * normal[a]).sum::<f32>().max(0.0)
                    })
                    .sum();
                vertex.color[channel] = (f32::from(vertex.color[channel]) * (ambient + light).min(1.0)) as u8;
            }
        }
    });
}

/// Lit un modèle du jeu.
pub(crate) fn load(vfs: &VirtualFileSystem, path: &str) -> Option<Machine> {
    let mut machine = Machine::load(vfs, path, None).inspect_err(|e| eprintln!("[Casino] {e}")).ok()?;
    // Le tri de ce que voit la caméra part de l'œil, où se pose le modèle : une carte ou une pile, plus
    // petites que ce qui le sépare de l'écran, n'y seraient pas.
    machine.bounds.1 = machine.bounds.1.max(REACH);
    Some(machine)
}

/// Hauteur de l'image de la salle : floue, elle n'a pas besoin de plus.
const ROOM_SIZE: u32 = 270;

/// Le flou de la salle, en pixels de cette image.
const ROOM_BLUR: f32 = 5.0;

/// Le panneau qui porte la salle, plus loin que tout ce qu'une table montre.
const ROOM_AT: f32 = 2.0 * REACH;

/// La salle où l'on jouait, floue, derrière la table : comme dans le jeu, on ne quitte pas le casino.
struct Room {
    picture: Arc<wgpu::BindGroup>,
    /// L'emplacement du panneau, et la scène où il est réservé.
    slot: Option<(usize, u64)>,
    /// Le champ et la forme de l'écran que le panneau remplit.
    framed: [f32; 2],
}

impl Room {
    fn take(renderer: &mut Renderer) -> Option<Self> {
        renderer.set_interface(&crate::render::ui::DrawList::default());
        let aspect = renderer.size.width as f32 / renderer.size.height.max(1) as f32;
        let (width, height) = (((ROOM_SIZE as f32 * aspect) as u32).max(1), ROOM_SIZE);
        let sharp = renderer
            .render_to_image(width, height)
            .inspect_err(|e| eprintln!("[Casino] Salle indisponible derrière la table : {e}"))
            .ok()?;
        let soft = image::imageops::blur(&image::RgbaImage::from_raw(width, height, sharp)?, ROOM_BLUR);
        let picture = renderer.picture("Salle derrière la table", width, height, &soft);
        Some(Self { picture, slot: None, framed: [0.0; 2] })
    }

    /// Remplit l'écran derrière la table, pour un regard posé en `eye` vers −Y.
    fn show(&mut self, renderer: &mut Renderer, eye: Vec3, field: f32) {
        let framed = [field, renderer.size.width as f32 / renderer.size.height.max(1) as f32];
        let epoch = renderer.scene_epoch();
        let slot = match self.slot {
            Some((slot, installed)) if installed == epoch => {
                if self.framed == framed {
                    return;
                }
                slot
            }
            _ => renderer.add_cast_slots(1),
        };
        self.slot = Some((slot, renderer.scene_epoch()));
        self.framed = framed;
        let instance = shaders::create_instance_raw(eye, [0.0; 3], 1.0, 0.0, shaders::MATERIAL_UNLIT);
        renderer.fill_cast_slot(
            slot,
            Some(CastPart {
                vertices: &panel(framed),
                indices: &[0, 1, 2, 0, 2, 3],
                texture: self.picture.clone(),
                two_sided: true,
                instance,
                sphere: (eye, 2.0 * ROOM_AT),
                visible_to: f32::INFINITY,
                fade_band: 1.0,
            }),
        );
    }

    fn hide(&self, renderer: &mut Renderer) {
        if let Some((slot, installed)) = self.slot
            && installed == renderer.scene_epoch()
        {
            renderer.fill_cast_slot(slot, None);
        }
    }
}

/// Les coins du panneau autour de l'œil, qui regarde vers −Y : sa droite est −X. Un bord déborde de
/// l'écran, que le lissage du mouvement ne découvre pas le vide.
fn panel([field, aspect]: [f32; 2]) -> [ModelVertex; 4] {
    const MARGIN: f32 = 1.02;
    let tall = (field / 2.0).to_radians().tan() * ROOM_AT * MARGIN;
    [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]].map(|[right, up]: [f32; 2]| ModelVertex {
        position: [-right * tall * aspect, -ROOM_AT, up * tall],
        normal: [0.0, 1.0, 0.0],
        uv: [0.5 + right * 0.5, 0.5 - up * 0.5],
        // L'image est déjà passée par le rendu : elle y repasse, et la table doit rester devant.
        color: [190, 190, 190, 255],
    })
}

pub(crate) struct Stage {
    eye: Vec3,
    room: Option<Room>,
    root: NifTransform,
    /// Le regard d'avant : position, lacet, tangage, champ.
    saved: (Vec3, f32, f32, f32),
}

impl Stage {
    pub fn new(renderer: &mut Renderer, feet: Vec3) -> Self {
        let room = Room::take(renderer);
        let camera = renderer.camera();
        Self {
            room,
            eye: [feet[0], feet[1], feet[2] - DEPTH],
            root: NifTransform::identity(),
            saved: (camera.position, camera.yaw.to_degrees(), camera.pitch.to_degrees(), camera.fovy.to_degrees()),
        }
    }

    /// Regarde la table comme le voulait `lens`.
    pub fn look(&mut self, renderer: &mut Renderer, lens: &Lens) {
        renderer.set_field_of_view(lens.field(renderer.size.width as f32 / renderer.size.height.max(1) as f32));
        renderer.set_camera_pose(self.eye, -90.0, 0.0);
        if let Some(room) = &mut self.room {
            room.show(renderer, self.eye, lens.field(renderer.size.width as f32 / renderer.size.height.max(1) as f32));
        }
        let camera = renderer.camera();
        let forward = camera.forward();
        let (right, up) = camera.screen_axes();
        let ours = [right, forward, up];
        let theirs = [lens.right, lens.forward, lens.up];
        self.root.rotation = std::array::from_fn(|i| std::array::from_fn(|j| (0..3).map(|k| ours[k][i] * theirs[k][j]).sum()));
        self.root.translation = std::array::from_fn(|i| -(0..3).map(|j| self.root.rotation[i][j] * lens.at[j]).sum::<f32>());
    }

    /// Montre un modèle dans cette pose, à sa place sur la table.
    pub fn show(
        &self,
        machine: &mut Machine,
        renderer: &mut Renderer,
        vfs: &VirtualFileSystem,
        mut pose: Vec<NifTransform>,
        hide: &dyn Fn(&str) -> bool,
    ) {
        if let Some(root) = pose.first_mut() {
            *root = self.root;
        }
        let shown = machine.shown(hide);
        machine.show(renderer, vfs, &pose, &shown, self.eye, 0.0);
    }

    /// La direction, dans le repère de la table, que vise ce point de l'écran.
    pub fn ray(&self, renderer: &Renderer, lens: &Lens, cursor: [f32; 2]) -> Vec3 {
        let (width, height) = (renderer.size.width.max(1) as f32, renderer.size.height.max(1) as f32);
        let tall = (lens.field(width / height).to_radians() / 2.0).tan();
        let across = (cursor[0] / width * 2.0 - 1.0) * tall * width / height;
        let above = (1.0 - cursor[1] / height * 2.0) * tall;
        std::array::from_fn(|i| lens.forward[i] + lens.right[i] * across + lens.up[i] * above)
    }

    pub fn leave(&self, renderer: &mut Renderer) {
        if let Some(room) = &self.room {
            room.hide(renderer);
        }
        let (position, yaw, pitch, field) = self.saved;
        renderer.set_field_of_view(field);
        renderer.set_camera_pose(position, yaw, pitch);
    }
}

/// Tourne un nœud sur son propre axe vertical.
pub(crate) fn turn(node: &mut NifTransform, angle: f32) {
    let (sin, cos) = angle.sin_cos();
    for row in &mut node.rotation {
        (row[0], row[1]) = (row[0] * cos + row[1] * sin, row[1] * cos - row[0] * sin);
    }
}

/// La pose d'un modèle au milieu d'une de ses séquences, ou à la fin si `time` la dépasse.
pub(crate) fn posed(machine: &Machine, sequence: &str, time: f32) -> Vec<NifTransform> {
    let mut pose = machine.rest();
    match machine.sequence(sequence) {
        Some(rank) => {
            let Some(found) = machine.sequences.get(rank) else { return pose };
            machine.play(&mut pose, rank, (found.start + time).min(found.stop));
        }
        None => eprintln!("[Casino] Séquence absente : {sequence}."),
    }
    pose
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_room_fills_the_screen_and_stays_upright() {
        let [low_left, _, high_right, _] = panel([60.0, 16.0 / 9.0]);
        let edge = 30f32.to_radians().tan() * ROOM_AT;
        assert!(high_right.position[2] > edge && high_right.position[0] < -edge * 16.0 / 9.0);
        assert_eq!((low_left.uv, high_right.uv), ([0.0, 1.0], [1.0, 0.0]));
        assert!(low_left.position[1] < -REACH, "rien de la table ne passe derrière");
    }
}
