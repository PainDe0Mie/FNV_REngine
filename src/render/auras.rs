//! Ce qui luit sur les corps : les voiles des effets de surface ([`Aura`]).
//!
//! Un voile est le corps lui-même, redessiné par-dessus avec une autre image et en ajoutant sa lumière,
//! comme le fait déjà le reflet de l'écran d'un Securitron. Il occupe les emplacements que les habitants
//! en scène laissent libres : s'il en manque, on perd un voile et jamais un personnage.

use super::*;
use crate::formats::esm::auras::Aura;
use crate::render::bust;

/// Le voile d'un habitant.
#[derive(Clone)]
pub(super) struct Veil {
    shader: u32,
    look: Aura,
    texture: Arc<wgpu::BindGroup>,
    age: f32,
}

impl Veil {
    fn color(&self) -> [u8; 4] {
        let strength = self.look.strength(self.age).unwrap_or(0.0).clamp(0.0, 1.0);
        let [r, g, b] = self.look.color.map(|c| (f32::from(c) * strength).round() as u8);
        [r, g, b, 255]
    }

    /// Teint les sommets du corps et fait glisser l'image.
    pub(super) fn drape(&self, vertices: &mut [ModelVertex]) {
        let (color, [u, v]) = (self.color(), self.look.slide.map(|pace| (pace * self.age).fract()));
        for vertex in vertices {
            vertex.color = color;
            vertex.uv = [vertex.uv[0] + u, vertex.uv[1] + v];
        }
    }
}

impl Cast {
    /// Donne à `reference` les voiles de ces effets, chacun avec son âge en secondes. Ceux qu'il porte déjà
    /// gardent le leur.
    pub fn set_auras(
        &mut self, renderer: &mut Renderer, vfs: &VirtualFileSystem, contents: &esm::EsmContents, reference: u32, shaders: &[(u32, f32)],
    ) {
        let Some(person) = self.resident(reference) else { return };
        let mut worn = self.auras.remove(&person).unwrap_or_default();
        let before: Vec<u32> = worn.iter().map(|veil| veil.shader).collect();
        worn.retain(|veil| shaders.iter().any(|&(shader, _)| shader == veil.shader));
        for &(shader, age) in shaders {
            let Some(look) = contents.magic.auras.get(&shader) else { continue };
            if look.strength(age).is_none() || worn.iter().any(|veil| veil.shader == shader) {
                continue;
            }
            let texture = bust::texture(renderer, vfs, contents, Some(&look.texture));
            worn.push(Veil { shader, look: look.clone(), texture, age });
        }
        self.dirty |= !worn.iter().map(|veil| veil.shader).eq(before);
        if !worn.is_empty() {
            self.auras.insert(person, worn);
        }
    }

    /// Fait vieillir les voiles, et retire ceux qui se sont éteints.
    pub(super) fn age_auras(&mut self, dt: f32) {
        let mut out = false;
        self.auras.retain(|_, worn| {
            let before = worn.len();
            worn.iter_mut().for_each(|veil| veil.age += dt);
            worn.retain(|veil| veil.look.strength(veil.age).is_some());
            out |= worn.len() != before;
            !worn.is_empty()
        });
        self.dirty |= out;
    }

    /// Couvre ceux qui sont en scène de leurs voiles, à partir de l'emplacement `slot`. Rend le premier
    /// resté libre.
    pub(super) fn drape(&mut self, renderer: &mut Renderer, mut slot: usize) -> usize {
        self.veiled.clear();
        self.veiled.resize(self.filled.len(), None);
        if self.auras.is_empty() {
            return slot;
        }
        let stage: Vec<usize> = self.crowd.on_stage().to_vec();
        for (rank, person) in stage.into_iter().enumerate() {
            let Some(worn) = self.auras.get(&person) else { continue };
            let pieces: Vec<(usize, usize)> = (0..slot)
                .filter_map(|from| self.filled[from].filter(|&(who, _)| who == rank && self.veiled[from].is_none()).map(|(_, part)| (from, part)))
                .collect();
            if slot + worn.len() * pieces.len() > self.filled.len() {
                continue;
            }
            let who = &self.crowd.people()[person];
            let flags = shaders::MATERIAL_UNLIT | shaders::MATERIAL_ADDITIVE;
            let mut instance = shaders::create_instance_raw(who.position, [0.0, 0.0, who.yaw], who.scale, 0.0, flags);
            instance.model_matrix = self.statue(person).0;
            instance.tint[3] = 255;
            let outfit = &self.outfits[who.body];
            for (which, veil) in worn.iter().enumerate() {
                for &(from, part) in &pieces {
                    // Ce qui luit déjà n'a pas de surface à couvrir.
                    if self.parts[part].flags & shaders::MATERIAL_ADDITIVE != 0 {
                        continue;
                    }
                    let mut vertices = self.skinned[from].clone();
                    veil.drape(&mut vertices);
                    renderer.fill_cast_slot(
                        self.slot_base + slot,
                        Some(crate::render::CastPart {
                            vertices: &vertices,
                            indices: &self.parts[part].indices,
                            texture: veil.texture.clone(),
                            two_sided: self.parts[part].two_sided,
                            instance,
                            sphere: self.spheres[rank],
                            visible_to: outfit.fade_to,
                            fade_band: outfit.fade_band,
                        }),
                    );
                    self.skinned[slot] = vertices;
                    self.filled[slot] = Some((rank, part));
                    self.veiled[slot] = Some((person, which));
                    slot += 1;
                }
            }
        }
        slot
    }
}
