//! Les endroits irradiés.
//!
//! Le plugin pose des repères invisibles (`radiationmarker`, `0x33`) qui portent deux nombres : jusqu'où
//! ils rayonnent (`XRDS`) et ce qu'on y prend par seconde (`XRAD`). `FalloutNV.esm` en compte 119, du
//! cratère de Camp Searchlight aux fûts d'une grotte ; quelques-uns naissent éteints et un script les
//! allume.

use super::{f32_subrecord, Reference};

/// Une source de radiations posée dans le monde.
#[derive(Debug, Clone, PartialEq)]
pub struct Marker {
    pub form: u32,
    /// Le monde extérieur où elle se trouve, ou 0 dans une pièce close.
    pub world: u32,
    pub cell: u32,
    pub position: [f32; 3],
    pub radius: f32,
    /// Ce qu'on prend par seconde en son centre.
    pub rads: f32,
}

impl Marker {
    pub(super) fn read(body: &[u8], at: &Reference) -> Option<Self> {
        let rads = f32_subrecord(body, b"XRAD").filter(|r| r.is_finite() && *r > 0.0)?;
        let radius = at.radius_delta.filter(|r| r.is_finite() && *r > 0.0)?;
        Some(Self { form: at.form_id, world: at.worldspace, cell: at.cell_form, position: at.position, radius, rads })
    }

    /// Ce qu'on y prend par seconde à cette distance : tout au centre, rien au bord.
    pub fn at(&self, distance: f32) -> f32 {
        self.rads * (1.0 - distance / self.radius).clamp(0.0, 1.0)
    }
}
