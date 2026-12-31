//! Le joueur en buste, pour le Reflectron.
//!
//! Le jeu dessine la tête du joueur derrière le `RaceSexMenu`. Ici, elle est assemblée comme celle
//! de n'importe quel habitant — même règle d'habillage ([`world::dress_actor`]), mêmes visages
//! ([`face`]) — sur le record du joueur refait à l'apparence choisie, puis figée dans la première
//! image de l'animation de repos et posée devant la caméra, comme le testeur de VIGUEUR, dans
//! des emplacements du casting.
//!
//! Chaque changement d'apparence donne un nouveau visage (voir [`face::register_player`]) : le
//! buste est alors refait en entier, ce qui coûte la lecture d'une dizaine de maillages et la
//! composition d'une peau de 512 texels de côté, quelques dizaines de millisecondes.

use std::collections::HashSet;
use std::sync::Arc;

use super::shaders::ModelVertex;
use super::world::{self, Rig, HEAD_BONE};
use super::{face, CastPart, Renderer};
use crate::formats::esm::{Actor, EsmContents};
use crate::formats::nif;
use crate::game::animation;
use crate::vfs::VirtualFileSystem;

/// Une forme du buste, déjà en pose.
struct Piece {
    vertices: Vec<ModelVertex>,
    indices: Vec<u32>,
    texture: Option<String>,
    two_sided: bool,
    alpha_threshold: f32,
    flags: u32,
    /// Elle ne tourne pas avec la tête : le noir du miroir, et la pièce derrière l'appareil.
    still: bool,
}

/// Le buste du joueur. Voir le module.
pub struct Bust {
    pieces: Vec<Piece>,
    /// L'image de la pièce où l'on était, derrière l'appareil. Voir [`Bust::set_room`].
    room: Option<Arc<wgpu::BindGroup>>,
    /// Le lacet de la dernière image.
    yaw: f32,
    /// Le milieu de la tête, dans le repère du modèle : ce que la caméra regarde.
    pub head: [f32; 3],
    /// Premier emplacement réservé, combien, et pour quelle scène.
    slots: Option<(usize, usize, u64)>,
    /// Les pièces ont changé depuis le dernier envoi.
    stale: bool,
}

/// Combien d'emplacements réserver : un buste en compte une dizaine (torse, mains, crâne, deux
/// yeux, sourcils, barbe, coiffure en deux formes), une barbe mixte deux de plus ; et les deux fonds.
const SLOTS: usize = 18;

/// La texture du panneau de fond : elle n'est pas un fichier.
const ROOM: &str = "reflectron\\pièce";

/// Où est le fond, derrière la tête.
const BACKDROP: f32 = -150.0;

impl Bust {
    pub fn new() -> Self {
        Self { pieces: Vec::new(), room: None, yaw: 0.0, head: [0.0, 0.0, 120.0], slots: None, stale: true }
    }

    /// Refait le buste pour `actor`, dont le visage est rangé sous `owner`.
    pub fn rebuild(&mut self, vfs: &VirtualFileSystem, contents: &EsmContents, rig: &Rig, actor: &Actor, owner: u32) {
        let mut on_head = HashSet::new();
        // Sans rien de ce qu'il porte : l'inventaire du joueur commence par le Pip-Boy, dont les
        // trente morceaux du bras gauche n'ont rien à faire dans un miroir. Reste la peau de sa
        // race — le torse, les mains — et tout ce qui fait son visage.
        let mut bare = actor.clone();
        bare.inventory.clear();
        let dressed = world::dress_actor(contents, &bare, owner, &mut on_head);
        let time = rig.idle.start;
        let mut pieces = Vec::new();
        // Le corps et les mains du miroir partagent la teinte du visage, comme ceux des PNJ.
        let tints = face::SkinTints::new(dressed.models.iter().map(String::as_str));
        for key in &dressed.models {
            let mut model = match face::read_model(vfs, contents, key, &tints) {
                Ok(model) => model,
                Err(e) => {
                    eprintln!("[Reflectron] Pièce illisible ({e}) : {key}");
                    continue;
                }
            };
            match on_head.contains(key) {
                true => rig.attach(&mut model, HEAD_BONE, time),
                false => rig.pose(&mut model, time, true),
            };
            for sub in &model.submeshes {
                if sub.dismember_cap || sub.indices.is_empty() {
                    continue;
                }
                pieces.push(Piece {
                    vertices: world::build_vertices_swaying(sub, world::Sway::None),
                    indices: sub.indices.clone(),
                    texture: sub.material.diffuse.clone(),
                    two_sided: sub.material.two_sided,
                    // Rien ne trie ces pièces : un seuil découpe mèches et cils.
                    alpha_threshold: super::world::arsenal::threshold(&sub.material),
                    flags: world::material_flags(&sub.material),
                    still: false,
                });
            }
        }
        pieces.truncate(SLOTS - 2);
        pieces.push(backdrop());
        let world = rig.skeleton.to_world(&animation::local_pose(&rig.skeleton, &rig.idle, time));
        if let Some(head) = rig.skeleton.find(HEAD_BONE).and_then(|bone| world.get(bone)) {
            self.head = head.translation;
        }
        pieces.extend(self.pieces.pop_if(|piece| piece.texture.as_deref() == Some(ROOM)));
        self.pieces = pieces;
        self.stale = true;
    }

    /// Met derrière l'appareil l'image de la pièce où l'on était.
    ///
    /// `eye` est la caméra dans le repère du buste, `depth` la distance du panneau, `half` ce que
    /// la caméra y voit, en demi-côtés, et `hole` le trou qu'on y laisse pour voir la tête : un
    /// rectangle donné par ses côtés gauche, droit, bas et haut depuis l'axe du regard. Sans ce
    /// trou, le panneau, qui doit cacher les épaules dépassant de l'appareil, cacherait tout.
    pub fn set_room(&mut self, image: Arc<wgpu::BindGroup>, eye: [f32; 3], depth: f32, half: [f32; 2], hole: [f32; 4]) {
        // La caméra regarde vers −Y : sa droite est −X.
        let corner = |right: f32, up: f32| ModelVertex {
            position: [eye[0] - right, eye[1] - depth, eye[2] + up],
            normal: [0.0, 1.0, 0.0],
            uv: [0.5 + right / (2.0 * half[0]), 0.5 - up / (2.0 * half[1])],
            // La lumière du jeu baisse derrière l'appareil, et l'image est passée deux fois par le
            // rendu : on la rend plus sombre que la pièce.
            color: [190, 190, 190, 255],
        };
        let [left, right, bottom, top] = hole;
        let bands = [[-half[0], left, -half[1], half[1]], [right, half[0], -half[1], half[1]], [left, right, -half[1], bottom], [left, right, top, half[1]]];
        let mut vertices = Vec::new();
        let mut indices = Vec::new();
        for [l, r, b, t] in bands {
            let first = vertices.len() as u32;
            vertices.extend([corner(l, b), corner(r, b), corner(r, t), corner(l, t)]);
            indices.extend([0, 1, 2, 0, 2, 3].map(|i| first + i));
        }
        // Derrière la tête, un ovale vert-de-gris qui s'éteint vers les bords et vers le bas. Les
        // teintes ont été relevées sur une capture du jeu, du milieu au bord.
        const RINGS: [(f32, [f32; 3]); 6] =
            [(0.0, [53.0, 69.0, 61.0]), (0.5, [52.0, 66.0, 59.0]), (0.7, [44.0, 55.0, 48.0]), (0.85, [31.0, 40.0, 34.0]), (0.97, [14.0, 18.0, 15.0]), (1.3, [0.0; 3])];
        const SPOKES: usize = 48;
        if let Some(back) = self.pieces.iter_mut().find(|piece| piece.still && piece.texture.is_none()) {
            let far = eye[1] - BACKDROP;
            let grow = far / depth;
            let (middle, reach) = ([(left + right) / 2.0, (bottom + top) / 2.0], [(right - left) / 2.0, (top - bottom) / 2.0]);
            back.vertices.clear();
            back.indices.clear();
            for (ring, (radius, color)) in RINGS.into_iter().enumerate() {
                for spoke in 0..=SPOKES {
                    let (sin, cos) = (spoke as f32 / SPOKES as f32 * std::f32::consts::TAU).sin_cos();
                    let light = 1.0 - 0.75 * (-sin * radius).clamp(0.0, 1.0);
                    let [x, z] = [(middle[0] + cos * radius * reach[0]) * grow, (middle[1] + sin * radius * reach[1]) * grow];
                    let [r, g, b] = color.map(|channel| (channel * light * 0.165) as u8);
                    back.vertices.push(ModelVertex {
                        position: [eye[0] - x, BACKDROP, eye[2] + z],
                        normal: [0.0, 1.0, 0.0],
                        uv: [0.5 + cos * radius * 0.3, 0.5 + sin * radius * 0.3],
                        color: [r, g, b, 255],
                    });
                    if ring > 0 && spoke > 0 {
                        let here = (ring * (SPOKES + 1) + spoke) as u32;
                        let under = here - (SPOKES + 1) as u32;
                        back.indices.extend([here, here - 1, under, under, here - 1, under - 1]);
                    }
                }
            }
        }
        self.pieces.pop_if(|piece| piece.texture.as_deref() == Some(ROOM));
        self.pieces.push(Piece {
            vertices, indices, texture: Some(ROOM.to_string()), two_sided: true, alpha_threshold: 0.0,
            flags: super::shaders::MATERIAL_UNLIT, still: true,
        });
        self.room = Some(image);
        self.stale = true;
    }

    /// Montre le buste posé en `position`, tourné de `yaw` degrés.
    pub fn show(
        &mut self,
        renderer: &mut Renderer,
        vfs: &VirtualFileSystem,
        contents: &EsmContents,
        position: [f32; 3],
        yaw: f32,
    ) {
        self.stale |= self.yaw != yaw;
        self.yaw = yaw;
        let epoch = renderer.scene_epoch();
        let base = match self.slots {
            Some((base, _, installed)) if installed == epoch => base,
            _ => {
                let base = renderer.add_cast_slots(SLOTS);
                self.slots = Some((base, SLOTS, renderer.scene_epoch()));
                self.stale = true;
                base
            }
        };
        if !self.stale {
            for number in 0..self.pieces.len().min(SLOTS) {
                renderer.cast_skin(base + number, renderer.player_skin, 0.0);
            }
            return;
        }
        let sphere = (position, 200.0);
        // La tête tourne sur elle-même : le squelette la porte cinq unités devant son origine, et
        // la tourner autour de celle-ci la ferait sortir du miroir.
        let (sin, cos) = yaw.to_radians().sin_cos();
        let [x, y, _] = self.head;
        let turned = [position[0] + x - (x * cos - y * sin), position[1] + y - (x * sin + y * cos), position[2]];
        for number in 0..SLOTS {
            let Some(piece) = self.pieces.get(number) else {
                renderer.fill_cast_slot(base + number, None);
                continue;
            };
            let texture = match (piece.texture.as_deref(), &self.room) {
                (Some(ROOM), Some(room)) => room.clone(),
                (path, _) => texture(renderer, vfs, contents, path),
            };
            let mut instance = super::shaders::create_instance_raw(
                if piece.still { position } else { turned },
                [0.0, 0.0, if piece.still { 0.0 } else { yaw.to_radians() }],
                1.0,
                piece.alpha_threshold,
                piece.flags,
            );
            if !piece.still {
                renderer.player_skin.apply(&mut instance);
            }
            renderer.fill_cast_slot(
                base + number,
                Some(CastPart {
                    vertices: &piece.vertices,
                    indices: &piece.indices,
                    texture,
                    two_sided: piece.two_sided,
                    instance,
                    sphere,
                    visible_to: f32::INFINITY,
                    fade_band: 1.0,
                }),
            );
        }
        self.stale = false;
    }

    /// Range le buste : ses emplacements ne dessinent plus rien.
    pub fn hide(&mut self, renderer: &mut Renderer) {
        let Some((base, count, installed)) = self.slots else { return };
        if installed == renderer.scene_epoch() {
            for number in 0..count {
                renderer.fill_cast_slot(base + number, None);
            }
        }
        self.stale = true;
    }
}

impl Default for Bust {
    fn default() -> Self {
        Self::new()
    }
}

/// Le fond derrière la tête : le jeu la dessine sur du noir, à part du monde. Un panneau noir,
/// sans éclairage, à 150 unités derrière elle, assez grand pour remplir le champ de la caméra
/// du Reflectron, cache le ciel qu'on verrait sinon sous le sol de la cellule.
fn backdrop() -> Piece {
    const SIDE: f32 = 300.0;
    let corner = |x: f32, z: f32| ModelVertex {
        position: [x, BACKDROP, z],
        normal: [0.0, 1.0, 0.0],
        // Même la texture blanche est filtrée. Avec des UV constants, le filtrage anisotrope
        // peut noircir le portrait entier sous Vulkan (lavapipe).
        uv: [(x + SIDE) / (2.0 * SIDE), (z + SIDE) / (3.0 * SIDE)],
        color: [0, 0, 0, 255],
    };
    Piece {
        vertices: vec![corner(-SIDE, -SIDE), corner(SIDE, -SIDE), corner(SIDE, 2.0 * SIDE), corner(-SIDE, 2.0 * SIDE)],
        indices: vec![0, 1, 2, 0, 2, 3],
        texture: None,
        two_sided: true,
        alpha_threshold: 0.0,
        flags: super::shaders::MATERIAL_UNLIT,
        still: true,
    }
}

#[test]
fn backdrop_has_non_degenerate_texture_coordinates() {
    let panel = backdrop();
    for triangle in panel.indices.as_chunks::<3>().0 {
        let [a, b, c] = triangle.map(|i| panel.vertices[i as usize].uv);
        let area = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        assert!(area.abs() > f32::EPSILON);
    }
}

/// La texture d'une pièce : un fichier, ou la peau composée du visage.
pub(super) fn texture(renderer: &mut Renderer, vfs: &VirtualFileSystem, contents: &EsmContents, path: Option<&str>) -> Arc<wgpu::BindGroup> {
    let Some(path) = path else { return renderer.textures.default_bind_group() };
    if let Some(cached) = renderer.textures.get_whole(path) {
        return cached;
    }
    let supports_bc = renderer.textures.supports_bc();
    match face::read_texture(vfs, contents, path, supports_bc) {
        Some(prepared) => renderer.textures.insert_whole(&renderer.device, &renderer.queue, path, prepared),
        None => renderer.textures.default_bind_group(),
    }
}
