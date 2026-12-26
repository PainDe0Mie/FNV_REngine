//! Les textures calculées à l'écart, que le fil de rendu remplit.
//!
//! Une carte de relief ou le grain du sol naissent vides, déjà à l'écran, et leur contenu arrive plus
//! tard. Le fil qui le calcule ne doit pas l'envoyer lui-même : `write_texture` retient l'état de la
//! texture puis attend les registres de wgpu, `submit` retient les registres puis attend l'état de
//! chaque texture de l'image. Au mauvais instant chacun attend l'autre, et le jeu se fige pour de
//! bon. Vu avec wgpu 30.0.2 : quatre gels sur quatre essais, en changeant la taille des textures dès
//! l'arrivée à Goodsprings.

use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

/// Ce qu'une image envoie au plus, sauf si une seule texture pèse déjà davantage.
const PER_FRAME: usize = 4 << 20;

/// Un niveau d'une couche.
pub(super) struct Level {
    pub level: u32,
    pub layer: u32,
    pub size: [u32; 2],
    /// Octets par ligne.
    pub row: u32,
    pub bytes: Vec<u8>,
}

pub(super) struct Fills {
    send: Sender<(wgpu::Texture, Vec<Level>)>,
    inbox: Receiver<(wgpu::Texture, Vec<Level>)>,
    /// Les calculs lancés dont rien n'est encore revenu.
    owed: usize,
}

impl Default for Fills {
    fn default() -> Self {
        let (send, inbox) = channel();
        Self { send, inbox, owed: 0 }
    }
}

impl Fills {
    /// Calcule le contenu de `texture` à l'écart. Sans niveau, elle reste vide.
    pub(super) fn later(&mut self, texture: wgpu::Texture, make: impl FnOnce() -> Vec<Level> + Send + 'static) {
        let send = self.send.clone();
        self.owed += 1;
        rayon::spawn(move || {
            // Plus personne n'attend quand le rendu s'est fermé entre-temps.
            let _ = send.send((texture, make()));
        });
    }

    /// Remplit ce qui est prêt, dans la limite d'une image. `wait` : tout, une minute au plus.
    pub(super) fn settle(&mut self, queue: &wgpu::Queue, wait: bool) {
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut sent = 0;
        while self.owed > 0 && (wait || sent < PER_FRAME) {
            let next = match wait {
                true => self.inbox.recv_timeout(deadline.saturating_duration_since(Instant::now())).ok(),
                false => self.inbox.try_recv().ok(),
            };
            let Some((texture, levels)) = next else { return };
            self.owed -= 1;
            for Level { level, layer, size: [width, height], row, bytes } in levels {
                queue.write_texture(
                    wgpu::TexelCopyTextureInfo { texture: &texture, mip_level: level, origin: wgpu::Origin3d { x: 0, y: 0, z: layer }, aspect: wgpu::TextureAspect::All },
                    &bytes,
                    wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: None },
                    wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                );
                sent += bytes.len();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Un calcul lent n'arrête pas l'image, une attente les sert tous, même ceux qui ne donnent rien.
    #[test]
    fn a_frame_takes_what_is_ready_and_a_capture_waits_for_everything() {
        let Some(gpu) = crate::render::Gpu::take() else { return };
        let (device, queue) = (&gpu.device, &gpu.queue);
        let blank = || {
            device.create_texture(&wgpu::TextureDescriptor {
                label: None,
                size: wgpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::R8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            })
        };
        let mut fills = Fills::default();
        let (go, gate) = channel::<()>();
        fills.later(blank(), move || {
            let _ = gate.recv();
            vec![Level { level: 0, layer: 0, size: [4, 4], row: 4, bytes: vec![7; 16] }]
        });
        fills.settle(&queue, false);
        assert_eq!(fills.owed, 1, "l'image n'attend pas");
        for _ in 0..20 {
            fills.later(blank(), Vec::new);
        }
        go.send(()).unwrap();
        fills.settle(&queue, true);
        assert_eq!(fills.owed, 0);
    }
}
