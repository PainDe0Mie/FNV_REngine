//! Les effets de surface (`EFSH`) : ce qui luit sur un corps sans en changer la matière.
//!
//! Les hologrammes de la Sierra Madre et du Grand Trou, la décharge d'un robot mis hors service, le
//! camouflage des Nocturnes qui s'allume. Une image glisse sur tout le corps et ajoute sa lumière.
//! Les particules que certains de ces records ajoutent (flammes, fumée) ne sont pas lues : 19 des
//! appels de scripts n'ont que cela à montrer.

use super::{f32_at, string_subrecord, subrecord};

/// Le corps n'a pas de voile : le record ne sert qu'à ses particules.
const NO_MEMBRANE: u8 = 1;

/// Le voile d'un effet de surface.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Aura {
    /// L'image qui glisse sur le corps, chemin complet.
    pub texture: String,
    pub color: [u8; 3],
    /// Le temps d'apparaître, de rester entier, puis de retomber à ce qui reste, en secondes.
    fade_in: f32,
    full: f32,
    fade_out: f32,
    /// Ce qui reste ensuite. 0 : l'effet n'était qu'un éclair.
    remains: f32,
    /// De combien et combien de fois par seconde il vacille.
    pulse: [f32; 2],
    /// L'image défile de tant par seconde.
    pub slide: [f32; 2],
    peak: f32,
}

impl Aura {
    /// `None` si le record n'a pas de voile.
    pub(super) fn parse(body: &[u8]) -> Option<Self> {
        let data = subrecord(body, b"DATA").filter(|d| d.len() >= 88)?;
        let picture = string_subrecord(body, b"ICON").filter(|path| !path.is_empty())?;
        if data[0] & NO_MEMBRANE != 0 {
            return None;
        }
        let picture = picture.to_ascii_lowercase();
        let at = |offset: usize| Some(f32_at(data, offset)).filter(|v| v.is_finite()).unwrap_or(0.0);
        Some(Self {
            texture: if picture.starts_with("textures\\") { picture } else { format!("textures\\{picture}") },
            color: [data[16], data[17], data[18]],
            fade_in: at(20),
            full: at(24),
            fade_out: at(28),
            remains: at(32),
            pulse: [at(36), at(40)],
            slide: [at(44), at(48)],
            peak: at(84),
        })
    }

    /// Sa force au bout de `t` secondes, ou `None` une fois éteint.
    pub fn strength(&self, t: f32) -> Option<f32> {
        let settled = self.fade_in + self.full + self.fade_out;
        if t < self.fade_in {
            return Some(self.peak * t / self.fade_in);
        }
        if t < self.fade_in + self.full {
            return Some(self.peak);
        }
        if t < settled {
            let part = (settled - t) / self.fade_out;
            return Some(self.remains + (self.peak - self.remains) * part);
        }
        let [depth, pace] = self.pulse;
        let wave = (t * pace * std::f32::consts::TAU).sin() * depth;
        (self.remains > 0.0).then_some((self.remains + wave).clamp(0.0, 1.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(flags: u8, picture: &str, remains: f32) -> Vec<u8> {
        let mut data = vec![0u8; 308];
        data[0] = flags;
        data[16..19].copy_from_slice(&[119, 218, 255]);
        for (offset, value) in [(20, 0.2f32), (24, 0.1), (28, 1.0), (32, remains), (44, -0.5), (84, 1.0)] {
            data[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        let picture = [picture.as_bytes(), &[0]].concat();
        [b"ICON", &(picture.len() as u16).to_le_bytes()[..], &picture, b"DATA", &308u16.to_le_bytes()[..], &data].concat()
    }

    #[test]
    fn a_hologram_stays_and_a_discharge_fades() {
        let hologram = Aura::parse(&record(0x18, r"NVDLC01\effects\Pan.dds", 0.9)).unwrap();
        assert_eq!((hologram.texture.as_str(), hologram.color), (r"textures\nvdlc01\effects\pan.dds", [119, 218, 255]));
        assert_eq!((hologram.strength(0.1), hologram.strength(0.25)), (Some(0.5), Some(1.0)));
        assert_eq!(hologram.strength(60.0), Some(0.9));
        let discharge = Aura::parse(&record(0, "a.dds", 0.0)).unwrap();
        assert!(discharge.strength(0.8).is_some_and(|v| (v - 0.5).abs() < 0.01));
        assert_eq!(discharge.strength(1.5), None);
        // Celui qui n'a que des particules n'a rien à poser sur le corps.
        assert!(Aura::parse(&record(1, "a.dds", 0.9)).is_none() && Aura::parse(&record(0, "", 0.9)).is_none());
    }
}
