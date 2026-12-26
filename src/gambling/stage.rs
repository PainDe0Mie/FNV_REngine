//! La table sous l'œil : où elle se pose, d'où on la regarde, et ce qui l'éclaire.
//!
//! Les modèles des mini-jeux portent leur caméra et leurs lampes. La nôtre ne sait pas se pencher sur le
//! côté : elle reste droite, et c'est la table qui se tourne devant elle, d'autant que la caméra du
//! fichier était tournée au-dessus de la table. Tout se passe loin sous la cellule, comme le Reflectron.

use crate::formats::nif::NifTransform;
use crate::render::Renderer;
use crate::render::machine::Machine;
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

pub(crate) struct Stage {
    eye: Vec3,
    root: NifTransform,
    /// Le regard d'avant : position, lacet, tangage, champ.
    saved: (Vec3, f32, f32, f32),
}

impl Stage {
    pub fn new(renderer: &Renderer, feet: Vec3) -> Self {
        let camera = renderer.camera();
        Self {
            eye: [feet[0], feet[1], feet[2] - DEPTH],
            root: NifTransform::identity(),
            saved: (camera.position, camera.yaw.to_degrees(), camera.pitch.to_degrees(), camera.fovy.to_degrees()),
        }
    }

    /// Regarde la table comme le voulait `lens`.
    pub fn look(&mut self, renderer: &mut Renderer, lens: &Lens) {
        renderer.set_field_of_view(lens.field(renderer.size.width as f32 / renderer.size.height.max(1) as f32));
        renderer.set_camera_pose(self.eye, -90.0, 0.0);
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
