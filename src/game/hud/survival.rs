//! Le compteur de radiations du HUD (`RadiationMeter`).
//!
//! Le fichier pose le crochet, le curseur et deux textes, tous transparents, et laisse au code leur
//! place et leur fondu. L'échelle est celle de l'image : cinq divisions de 200, entre ses deux
//! triangles.

use super::{HudState, Tiles, TileId};
use crate::formats::esm::EsmContents;

/// Le premier et le dernier trait de `glow_messages_radiation_seperator_right.dds`, puis son coin
/// droit, dans le repère du cadre. L'image fait 512 pixels de large pour 567 unités, posée à −135.
const ZERO: f32 = 58.8;
const FULL: f32 = 387.7;
const CORNER: f32 = 415.0;
/// La pointe du curseur, depuis son bord gauche.
const TIP: f32 = 23.4;
/// Ce que prend la jauge d'expérience, quand elle occupe déjà le coin.
const UNDER_XP: f32 = 130.0;

pub(super) struct Meter {
    root: TileId,
    bracket: TileId,
    pointer: TileId,
    value: TileId,
    label: TileId,
}

impl Meter {
    pub(super) fn build(t: &mut Tiles, root: TileId, esm: &EsmContents) -> Option<Self> {
        let root = t.find(root, "RadiationMeter")?;
        let id = |name| t.find(root, name);
        let meter = Self {
            root,
            bracket: id("radiation_bracket")?,
            pointer: id("radiation_pointer")?,
            value: id("radiation_text_value")?,
            label: id("radiation_text")?,
        };
        t.set(meter.label, "string", esm.text("sHUDRads", "RAD"));
        Some(meter)
    }

    pub(super) fn update(&self, t: &mut Tiles, state: &HudState, margin: [f32; 2]) {
        let shown = state.geiger.alpha > 0.0 && !state.staged;
        t.set(self.root, "visible", shown);
        if !shown {
            return;
        }
        let width = t.screen().width;
        t.set(self.root, "x", width - margin[0] - CORNER);
        t.set(self.root, "y", margin[1] + if state.xp.is_some() { UNDER_XP } else { 0.0 });
        let level = (state.geiger.level / 1000.0).clamp(0.0, 1.0);
        t.set(self.pointer, "x", ZERO + (FULL - ZERO) * level - TIP);
        // Une source faible compte quand même pour un.
        t.set(self.value, "string", format!("+{}", state.geiger.rate.round().max(1.0)));
        for tile in [self.bracket, self.pointer, self.value, self.label] {
            t.set(tile, "alpha", state.geiger.alpha * 255.0);
        }
    }
}
