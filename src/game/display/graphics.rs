//! Le profil décrit les valeurs courantes. Seul un choix explicite les change.

use super::{Display, Ini, Scale, Settings, Upscaler, step};
use crate::game::sky::SkyMode;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Effects {
    /// Côté d'une carte d'ombres du soleil. Zéro les éteint.
    pub shadows: u32,
    /// Multiplicateurs en pourcentage. 100 garde l'effet du moteur tel quel.
    pub ao: u16,
    pub bloom: u16,
    pub exposure: u16,
    pub wind: u16,
    pub sky: SkyMode,
    pub skin: u8,
    pub lamps: bool,
    pub air: bool,
    pub bounce: bool,
    pub reflections: bool,
    pub normals: bool,
    pub materials: bool,
}

impl Default for Effects {
    fn default() -> Self {
        Self {
            shadows: 2048, ao: 100, bloom: 100, exposure: 100, wind: 100, sky: SkyMode::Atmosphere,
            skin: 2, lamps: true, air: true, bounce: true, reflections: true, normals: true, materials: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preset {
    Original,
    Low,
    Medium,
    High,
    Ultra,
}

impl Preset {
    pub const ALL: [Self; 5] = [Self::Original, Self::Low, Self::Medium, Self::High, Self::Ultra];

    pub fn label(self) -> &'static str {
        match self {
            Self::Original => "Original",
            Self::Low => "Low",
            Self::Medium => "Medium",
            Self::High => "High",
            Self::Ultra => "Ultra",
        }
    }
}

impl Display {
    /// Le profil ne fixe ni la cadence ni le budget mémoire de la carte. Le lancer de
    /// rayons et FSR 3 dépendent du matériel et restent des choix manuels.
    pub fn apply_preset(&mut self, preset: Preset) {
        use Preset::*;
        let (percent, textures, models, grass, shadows) = match preset {
            Original => (100, 1, 0, 0, 0),
            Low => (67, 0, 0, 0, 512),
            Medium => (85, 1, 1, 1, 1024),
            High => (100, 2, 2, 1, 2048),
            Ultra => (100, 3, 3, 2, 4096),
        };
        let medium = matches!(preset, Medium | High | Ultra);
        let high = matches!(preset, High | Ultra);
        self.scale = Scale { percent, upscaler: if percent < 100 { Upscaler::Fsr1 } else { Upscaler::Plain } };
        self.set_textures(textures);
        self.models = models;
        self.grass = grass;
        self.interiors = preset == Ultra;
        self.smooth = medium;
        self.tint = preset == Original;
        self.adaptive = medium;
        self.rays = 0;
        self.clouds = high;
        self.relief = high;
        self.effects = Effects {
            shadows,
            ao: if medium { 100 } else { 0 },
            bloom: if medium { 100 } else { 0 },
            exposure: self.effects.exposure,
            wind: if preset == Low { 0 } else { 100 },
            sky: if medium { SkyMode::Atmosphere } else { SkyMode::Original },
            skin: models,
            lamps: medium,
            air: high,
            bounce: high,
            reflections: high,
            normals: preset != Low,
            materials: medium,
        };
    }

    /// Comparer uniquement ce qu'un choix changerait, sans enregistrer de nom dans le fichier.
    pub fn preset(self) -> Option<Preset> {
        Preset::ALL.into_iter().find(|&preset| {
            let mut candidate = self;
            candidate.apply_preset(preset);
            candidate == self
        })
    }

    pub fn adjust_preset(&mut self, direction: Option<i32>) {
        let next = match self.preset() {
            Some(current) => Preset::ALL[step(&[0, 1, 2, 3, 4], current as u32, direction) as usize],
            None if direction.is_some_and(|n| n < 0) => Preset::Ultra,
            None => Preset::Original,
        };
        self.apply_preset(next);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    Shadows, Ao, Bloom, Exposure, Wind, Sky, Skin, Lamps, Air, Bounce, Reflections, Normals, Materials,
}

use Effect::*;

impl Effect {
    const ALL: [Self; 13] = [Shadows, Ao, Bloom, Exposure, Wind, Sky, Skin, Lamps, Air, Bounce, Reflections, Normals, Materials];

    fn names(self) -> (&'static str, &'static str) {
        match self {
            Shadows => ("Ombres du soleil", "iSunShadowSize"),
            Ao => ("Occlusion", "iOcclusionPercent"),
            Bloom => ("Halo lumineux", "iBloomPercent"),
            Exposure => ("Exposition", "iExposurePercent"),
            Wind => ("Vent", "iWindPercent"),
            Sky => ("Ciel", "bAtmosphericSky"),
            Skin => ("Peau", "iSkinDetail"),
            Lamps => ("Ombres des lampes", "bLampShadows"),
            Air => ("Rais de lumière", "bLightShafts"),
            Bounce => ("Éclairage indirect", "bIndirectLight"),
            Reflections => ("Reflets", "bSceneReflections"),
            Normals => ("Normales", "bSurfaceNormals"),
            Materials => ("Matières", "bPhysicalMaterials"),
        }
    }

    pub fn label(self) -> &'static str {
        self.names().0
    }

    fn steps(self) -> &'static [u32] {
        match self {
            Shadows => &[0, 512, 1024, 2048, 4096],
            Ao | Bloom | Wind => &[0, 50, 100, 150, 200],
            Exposure => &[50, 75, 100, 125, 150, 175, 200],
            Skin => &[0, 1, 2, 3],
            _ => &[0, 1],
        }
    }

    fn number(self, e: Effects) -> u32 {
        match self {
            Shadows => e.shadows,
            Ao => u32::from(e.ao),
            Bloom => u32::from(e.bloom),
            Exposure => u32::from(e.exposure),
            Wind => u32::from(e.wind),
            Sky => u32::from(e.sky == SkyMode::Atmosphere),
            Skin => u32::from(e.skin),
            Lamps => u32::from(e.lamps),
            Air => u32::from(e.air),
            Bounce => u32::from(e.bounce),
            Reflections => u32::from(e.reflections),
            Normals => u32::from(e.normals),
            Materials => u32::from(e.materials),
        }
    }

    fn set(self, e: &mut Effects, n: u32) {
        let steps = self.steps();
        // Un pourcentage saisi à la main peut tomber entre deux crans du menu.
        if n < steps[0] || n > steps[steps.len() - 1] || (self == Shadows && !steps.contains(&n)) {
            return;
        }
        match self {
            Shadows => e.shadows = n,
            Ao => e.ao = n as u16,
            Bloom => e.bloom = n as u16,
            Exposure => e.exposure = n as u16,
            Wind => e.wind = n as u16,
            Sky => e.sky = if n == 0 { SkyMode::Original } else { SkyMode::Atmosphere },
            Skin => e.skin = n as u8,
            Lamps => e.lamps = n == 1,
            Air => e.air = n == 1,
            Bounce => e.bounce = n == 1,
            Reflections => e.reflections = n == 1,
            Normals => e.normals = n == 1,
            Materials => e.materials = n == 1,
        }
    }

    pub fn adjust(self, effects: &mut Effects, direction: Option<i32>) {
        let steps = self.steps();
        let mut n = step(steps, self.number(*effects), direction);
        // Valider au maximum reprend au premier cran. Pour les ombres, ce serait les éteindre d'une
        // simple validation, sans que rien ne prévienne : seule la flèche de gauche le fait.
        if self == Shadows && direction.is_none() && n == 0 {
            n = steps[1];
        }
        self.set(effects, n);
    }

    pub fn value(self, effects: Effects) -> (String, u8) {
        let n = self.number(effects);
        let text = match self {
            Shadows if n == 0 => "Éteintes".into(),
            Shadows => n.to_string(),
            Ao | Bloom | Exposure | Wind => format!("{n} %"),
            Sky => (if n == 0 { "Original" } else { "Atmosphère" }).into(),
            Skin => ["Éteinte", "Faible", "Élevée", "Ultra"][n.min(3) as usize].into(),
            _ => (if n == 0 { "Non" } else { "Oui" }).into(),
        };
        let steps = self.steps();
        let arrows = if n == steps[0] { 2 } else if n == steps[steps.len() - 1] { 0 } else { 1 };
        (text, arrows)
    }
}

impl Effects {
    pub(super) fn read(&mut self, ini: &Ini) {
        for effect in Effect::ALL {
            if let Some(n) = ini.get(Display::SECTION, effect.names().1).and_then(|s| s.parse().ok()) {
                effect.set(self, n);
            }
        }
    }

    pub(super) fn fields(self) -> impl Iterator<Item = (&'static str, String)> {
        Effect::ALL.into_iter().map(move |effect| (effect.names().1, effect.number(self).to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preferences::{personal, updated};

    #[test]
    fn each_preset_sets_the_rendering_and_preserves_personal_choices_after_restart() {
        let ini = "[Display]\niFPSLimit=58\niPresentInterval=0\niTextureMemoryMiB=3072\niExposurePercent=91\n\
                   bSmartAnimations=0\niWeaponMotion=1\niBodyMotion=0\niHitReaction=3\nbFootPlacement=0\n\
                   bFSR3=1\niRayTracing=3";
        let mut d = personal(ini, Display::default());
        for (preset, size, side, models, grass, shadows) in [
            (Preset::Original, (1920, 1080), 1024, 0, 0, 0),
            (Preset::Low, (1286, 724), 512, 0, 0, 512),
            (Preset::Medium, (1632, 918), 1024, 1, 1, 1024),
            (Preset::High, (1920, 1080), 2048, 2, 1, 2048),
            (Preset::Ultra, (1920, 1080), 4096, 3, 2, 4096),
        ] {
            d.apply_preset(preset);
            let e = d.effects;
            assert_eq!(d.scale.size(1920, 1080), size);
            assert_eq!(d.scale.upscaler(), if size.0 < 1920 { Upscaler::Fsr1 } else { Upscaler::Plain });
            assert_eq!((d.texture_side(), d.models, d.grass, e.shadows), (side, models, grass, shadows));
            assert_eq!((d.rays, d.tint, d.interiors), (0, preset == Preset::Original, preset == Preset::Ultra));
            assert_eq!((e.skin, e.normals, e.wind), (models, preset != Preset::Low, if preset == Preset::Low { 0 } else { 100 }));
            assert_eq!([d.smooth, d.adaptive, e.lamps, e.materials, e.sky == SkyMode::Atmosphere], [models > 0; 5]);
            assert_eq!([d.clouds, d.relief, e.air, e.bounce, e.reflections], [models >= 2; 5]);
            assert_eq!([e.ao, e.bloom], [if models > 0 { 100 } else { 0 }; 2]);
            assert_eq!((d.vsync, d.limit, d.texture_memory, e.exposure), (false, 58, 3072, 91));
            assert_eq!((d.lively, d.weapon_motion, d.body_motion, d.hit_motion, d.feet), (false, 1, 0, 3, false));
            let restored = personal(&updated(ini, d), Display::default());
            assert_eq!(restored, d);
            assert_eq!(restored.preset(), Some(preset));
        }
    }

    #[test]
    fn the_custom_label_follows_the_values_and_arrows_stop_at_the_ends() {
        let mut d = Display::default();
        assert_eq!(d.preset(), None);
        d.adjust_preset(Some(-1));
        assert_eq!(d.preset(), Some(Preset::Ultra));
        d.adjust_preset(Some(1));
        assert_eq!(d.preset(), Some(Preset::Ultra));
        for preset in Preset::ALL {
            d.adjust_preset(None);
            assert_eq!(d.preset(), Some(preset));
            Reflections.adjust(&mut d.effects, None);
            assert_eq!(personal(&updated("", d), Display::default()).preset(), None);
            Reflections.adjust(&mut d.effects, None);
            Exposure.adjust(&mut d.effects, None);
            assert_eq!(d.preset(), Some(preset));
        }
        d.adjust_preset(None);
        d.adjust_preset(Some(-1));
        assert_eq!(d.preset(), Some(Preset::Original));
        for direction in [None, Some(1)] {
            d.effects.bloom = 17;
            d.adjust_preset(direction);
            assert_eq!(d.preset(), Some(Preset::Original));
        }
    }

    #[test]
    fn every_effect_steps_and_round_trips_individually() {
        for effect in Effect::ALL {
            let mut d = Display::default();
            let steps = effect.steps();
            for _ in steps {
                effect.adjust(&mut d.effects, Some(-1));
            }
            for &n in steps {
                let e = d.effects;
                assert_eq!(effect.number(e), n, "{effect:?}");
                let (name, arrows) = effect.value(e);
                assert!(!effect.label().is_empty() && !name.is_empty());
                assert_eq!(arrows, if n == steps[0] { 2 } else if n == steps[steps.len() - 1] { 0 } else { 1 });
                let before = d;
                let mut next = d;
                effect.adjust(&mut next.effects, None);
                assert_ne!(next, d);
                assert_eq!(personal(&updated("", d), next), d, "{effect:?} = {n}");
                effect.adjust(&mut d.effects, Some(1));
                assert_eq!(d, if arrows == 0 { before } else { next });
            }
            effect.adjust(&mut d.effects, None);
            assert_eq!(effect.number(d.effects), if effect == Shadows { 512 } else { steps[0] });
        }
    }

    #[test]
    fn old_and_invalid_settings_do_not_reset_other_effects() {
        let old = "[Display]\niShadowMapResolution=512\nbDoHighDynamicRange=0\niGrassDetail=1";
        let mut d = personal(old, Display::default());
        assert_eq!(d.effects, Effects::default());
        let invalid = "[Display]\niSunShadowSize=4095\niOcclusionPercent=99999\niBloomPercent=-1\n\
                       iExposurePercent=0\niWindPercent=201\nbAtmosphericSky=2\niSkinDetail=4\nbLampShadows=x";
        assert_eq!(personal(invalid, d), d);
        d = personal("[display]\niocclusionpercent=84\nbAtmosphericSky=0\nbLampShadows=0", d);
        assert_eq!(Ao.value(d.effects), ("84 %".into(), 1));
        assert_eq!(Sky.value(d.effects), ("Original".into(), 2));
        assert_eq!(Lamps.value(d.effects), ("Non".into(), 2));
        Ao.adjust(&mut d.effects, Some(-1));
        assert_eq!(d.effects.ao, 50);
    }
}
