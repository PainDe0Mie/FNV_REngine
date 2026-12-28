//! FSR 3.1 : agrandir en se servant des images précédentes.
//!
//! FSR 1 n'a que l'image du moment et ne peut qu'en durcir les contours. FSR 3 accumule les
//! échantillons décalés de plusieurs images dans une grille à la taille de l'écran : il retrouve un
//! câble ou un grillage que l'image réduite ne contient pas. Il remplace donc l'anticrénelage
//! temporel, dont il reprend le décalage de caméra et la carte des mouvements.
//!
//! Le filtre est celui d'AMD, porté en WGSL par `sp-fidelity`. Ce module lui prépare ses entrées :
//! la couleur composée sans plafond, la profondeur, le mouvement de **chaque** pixel et un masque de
//! ce dont le mouvement est inconnu (fumées, étincelles, vitres, eau).
//!
//! # Un contexte qui ne change pas de fil
//!
//! Le portage garde son contexte derrière des `Rc`, alors que le moteur confie le rendu à un autre
//! fil pendant un chargement. Le contexte reste donc sur le fil qui dessine, dans [`ENGINES`], et
//! les cibles n'en détiennent qu'un jeton : quand elles disparaissent, le contexte part avec elles
//! au dessin suivant.

use super::SCENE_FORMAT;
use sp_fidelity::{fsr3upscaler::*, types::*};
use sp_fidelity_wgpu::{self as ffx, FfxWgpuBackend};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

pub(super) const MASK_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R8Unorm;

/// Force de l'accentuation finale, de 0 à 1.
const SHARPNESS: f32 = 0.25;
/// Un mètre en unités du jeu.
const METRE: f32 = 69.99;

/// Le filtre a refusé de tourner sur cette carte : on ne le lui redemande pas à chaque image.
static REFUSED: AtomicBool = AtomicBool::new(false);

thread_local! {
    static ENGINES: RefCell<Vec<(Weak<()>, Engine)>> = const { RefCell::new(Vec::new()) };
}

/// Ce que le filtre demande au périphérique, s'il peut l'obtenir de cette carte.
pub(super) fn features(adapter: &wgpu::Adapter) -> wgpu::Features {
    let enough = roomy(&adapter.limits());
    let wanted = ffx::features_for(adapter.features()).filter(|_| enough);
    wanted.map_or(wgpu::Features::empty(), |features| features | (ffx::optional_features() & adapter.features()))
}

fn roomy(limits: &wgpu::Limits) -> bool {
    ffx::storage_textures_per_stage(FfxEffect::Fsr3Upscaler).is_some_and(|n| limits.max_storage_textures_per_shader_stage >= n)
}

pub(super) fn available(device: &wgpu::Device) -> bool {
    !REFUSED.load(Ordering::Relaxed) && ffx::features_for(device.features()).is_some() && roomy(&device.limits())
}

/// Nombre de décalages nécessaires pour couvrir un pixel réduit : il croît avec l'agrandissement.
pub(super) fn phases(render: u32, output: u32) -> u32 {
    ffx_fsr3_upscaler_get_jitter_phase_count(render as i32, output as i32).max(1) as u32
}

/// L'image en cours, telle que le filtre veut la connaître.
pub(super) struct Shot {
    /// Décalage de la caméra, en pixels de l'image réduite, y vers le bas.
    pub jitter: [f32; 2],
    pub reset: bool,
    /// Durée de l'image, en millisecondes.
    pub elapsed: f32,
    pub near: f32,
    pub far: f32,
    pub fovy: f32,
}

/// Les cibles d'une résolution.
pub(super) struct Upscaled {
    pub travel: wgpu::TextureView,
    /// Rouge : part d'image que le passé ne connaît pas.
    pub mask: wgpu::TextureView,
    pub output: wgpu::TextureView,
    token: Arc<()>,
    untouched: Cell<bool>,
}

impl Upscaled {
    pub fn new(device: &wgpu::Device, render: wgpu::Extent3d, output: (u32, u32), motion: wgpu::TextureFormat) -> Self {
        let make = |label, size, format, more| {
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | more,
                view_formats: &[],
            });
            texture.create_view(&Default::default())
        };
        let drawn = wgpu::TextureUsages::RENDER_ATTACHMENT;
        let written = wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST;
        let large = wgpu::Extent3d { width: output.0, height: output.1, depth_or_array_layers: 1 };
        Self {
            travel: make("Mouvements complets", render, motion, drawn),
            mask: make("Masque des transparences", render, MASK_FORMAT, drawn),
            output: make("Image FSR 3", large, SCENE_FORMAT, written),
            token: Arc::new(()),
            untouched: Cell::new(true),
        }
    }

    /// Enregistre le filtre dans l'encodeur de l'image. Le portage veut le posséder : on le lui
    /// prête et on le reprend, même s'il échoue.
    pub fn encode(&self, device: &wgpu::Device, encoder: &mut wgpu::CommandEncoder, color: &wgpu::TextureView, depth: &wgpu::TextureView, shot: Shot) {
        let result = ENGINES.with_borrow_mut(|engines| {
            engines.retain(|(token, _)| token.strong_count() > 0);
            let known = engines.iter().position(|(token, _)| std::ptr::eq(token.as_ptr(), Arc::as_ptr(&self.token)));
            let index = match known {
                Some(index) => index,
                None => {
                    engines.push((Arc::downgrade(&self.token), Engine::new(device, extent(&self.travel), extent(&self.output))?));
                    engines.len() - 1
                }
            };
            // Un contexte neuf n'a pas de passé, même si la caméra en a un.
            let fresh = known.is_none() | self.untouched.replace(false);
            engines[index].1.run(device, encoder, self, color, depth, Shot { reset: shot.reset || fresh, ..shot })
        });
        if let Err(reason) = result {
            eprintln!("[Affichage] FSR 3 abandonné sur cette carte : {reason}");
            REFUSED.store(true, Ordering::Relaxed);
        }
    }
}

/// Libère tous les contextes de ce fil, avant de quitter.
///
/// Chacun retient la carte graphique. Laissés là, ils ne partent qu'avec le programme, une fois les
/// fils du pilote arrêtés : fermer la carte à ce moment-là plante chez NVIDIA.
pub(super) fn close() {
    ENGINES.with_borrow_mut(Vec::clear);
}

/// Libère les contextes dont les cibles ont disparu.
pub(super) fn sweep() {
    ENGINES.with_borrow_mut(|engines| engines.retain(|(token, _)| token.strong_count() > 0));
}

fn extent(view: &wgpu::TextureView) -> FfxDimensions2D {
    let size = view.texture().size();
    FfxDimensions2D { width: size.width, height: size.height }
}

struct Engine {
    bridge: Rc<RefCell<FfxWgpuBackend>>,
    context: FfxFsr3UpscalerContext,
    shared: FfxFsr3UpscalerSharedResourceDescriptions,
    /// Profondeur dilatée, mouvements dilatés, profondeur précédente reconstruite.
    kept: [wgpu::Texture; 3],
}

impl Engine {
    fn new(device: &wgpu::Device, render: FfxDimensions2D, output: FfxDimensions2D) -> Result<Self, String> {
        let start = std::time::Instant::now();
        let said = |e| format!("{e:?}");
        let (bridge, backend_interface) = ffx::ffx_get_interface_wgpu(device);
        let mut context = FfxFsr3UpscalerContext::default();
        let description = FfxFsr3UpscalerContextDescription {
            // Le filtre crée ses niveaux à demi-taille par division entière.
            // Garder leur allocation non vide même sur une fenêtre d'un pixel.
            max_render_size: FfxDimensions2D { width: render.width.max(2), height: render.height.max(2) },
            max_upscale_size: output,
            flags: FFX_FSR3UPSCALER_ENABLE_HIGH_DYNAMIC_RANGE | FFX_FSR3UPSCALER_ENABLE_AUTO_EXPOSURE,
            fp_message: None,
            backend_interface,
        };
        ffx_fsr3_upscaler_context_create(&mut context, &description).map_err(said)?;
        let shared = ffx_fsr3_upscaler_get_shared_resource_descriptions(&context).map_err(said)?;
        let make = |of: &FfxCreateResourceDescription| bridge.borrow().ffx_create_texture_wgpu(FfxEffect::Fsr3Upscaler, of).map_err(said);
        let kept = [make(&shared.dilated_depth)?, make(&shared.dilated_motion_vectors)?, make(&shared.reconstructed_prev_nearest_depth)?];
        println!("[Affichage] FSR 3.1.4 prêt en {:.0?} ({:?}).", start.elapsed(), ffx::resource_set(device.features()));
        Ok(Self { bridge, context, shared, kept })
    }

    fn run(
        &mut self, device: &wgpu::Device, encoder: &mut wgpu::CommandEncoder, targets: &Upscaled,
        color: &wgpu::TextureView, depth: &wgpu::TextureView, shot: Shot,
    ) -> Result<(), String> {
        let render = extent(&targets.travel);
        let lent = std::mem::replace(encoder, device.create_command_encoder(&Default::default()));
        let (read, write) = (FFX_RESOURCE_STATE_COMPUTE_READ, FFX_RESOURCE_STATE_UNORDERED_ACCESS);
        let args = {
            let mut bridge = self.bridge.borrow_mut();
            let command_list = bridge.ffx_get_command_list_wgpu(lent);
            let mut given = |view: &wgpu::TextureView, name| bridge.ffx_get_resource_wgpu(view.texture(), name, read);
            let color = given(color, "couleur");
            let depth = given(depth, "profondeur");
            let motion_vectors = given(&targets.travel, "mouvements");
            let reactive = given(&targets.mask, "transparences");
            let output = bridge.ffx_get_resource_wgpu(targets.output.texture(), "sortie", write);
            let mut own = |texture: &wgpu::Texture, of: &FfxCreateResourceDescription| {
                bridge.ffx_get_described_resource_wgpu(texture, of.resource_description, of.name, write)
            };
            FfxFsr3UpscalerDispatchDescription {
                command_list,
                color,
                depth,
                motion_vectors,
                transparency_and_composition: reactive.clone(),
                reactive,
                dilated_depth: own(&self.kept[0], &self.shared.dilated_depth),
                dilated_motion_vectors: own(&self.kept[1], &self.shared.dilated_motion_vectors),
                reconstructed_prev_nearest_depth: own(&self.kept[2], &self.shared.reconstructed_prev_nearest_depth),
                output,
                jitter_offset: FfxFloatCoords2D { x: shot.jitter[0], y: shot.jitter[1] },
                // Nos mouvements vont du passé vers le présent, en fraction d'image.
                motion_vector_scale: FfxFloatCoords2D { x: -(render.width as f32), y: -(render.height as f32) },
                render_size: render,
                upscale_size: extent(&targets.output),
                enable_sharpening: true,
                sharpness: SHARPNESS,
                frame_time_delta: shot.elapsed,
                pre_exposure: 1.0,
                reset: shot.reset,
                camera_near: shot.near,
                camera_far: shot.far,
                camera_fov_angle_vertical: shot.fovy,
                view_space_to_meters_factor: 1.0 / METRE,
                ..Default::default()
            }
        };
        let done = ffx_fsr3_upscaler_context_dispatch(&mut self.context, &args);
        let mut bridge = self.bridge.borrow_mut();
        *encoder = bridge.ffx_take_command_list_wgpu(args.command_list).ok_or("encodeur perdu")?;
        if let Some(error) = bridge.take_job_error() {
            return Err(format!("{error:?}"));
        }
        done.map_err(|e| format!("{e:?}"))
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = ffx_fsr3_upscaler_context_destroy(&mut self.context);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stronger_upscale_asks_for_more_offsets() {
        assert_eq!([1920, 1280, 960].map(|width| phases(width, 1920)), [8, 18, 32]);
    }

    #[test]
    fn one_pixel_still_allows_the_half_resolution_levels() {
        let Some(gpu) = crate::render::Gpu::with(features) else { return };
        if !available(&gpu.device) {
            return;
        }
        let strip = FfxDimensions2D { width: 65, height: 1 };
        let _context = Engine::new(&gpu.device, strip, strip).unwrap();
    }

    #[test]
    fn leaving_the_game_lets_go_of_the_filter_even_while_its_targets_live() {
        let Some(gpu) = crate::render::Gpu::with(features) else { return };
        if !available(&gpu.device) {
            return;
        }
        let small = wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 };
        let targets = Upscaled::new(&gpu.device, small, (128, 128), wgpu::TextureFormat::Rg16Float);
        let engine = Engine::new(&gpu.device, extent(&targets.travel), extent(&targets.output)).unwrap();
        ENGINES.with_borrow_mut(|engines| engines.push((Arc::downgrade(&targets.token), engine)));
        sweep();
        assert_eq!(ENGINES.with_borrow(Vec::len), 1);
        close();
        assert!(ENGINES.with_borrow(Vec::is_empty));
    }
}
