//! Réglages de présentation. La synchronisation concerne la surface de la fenêtre,
//! la cadence limite les images qu'on lui demande, même si la souris bouge.

use crate::formats::ini::Ini;
use crate::game::poise::Tuning;
use crate::preferences::Settings;
use std::time::Duration;

mod graphics;
pub use graphics::{Effect, Effects, Preset};

const RATES: &[u32] = &[0, 30, 40, 45, 50, 60, 72, 75, 90, 100, 120, 144, 165, 180, 240, 360];
const SCALES: &[u32] = &[50, 59, 67, 77, 85, 100];

// Les flèches s'arrêtent aux extrémités, Entrée fait le tour. Une valeur saisie
// à la main reste en place jusqu'au premier mouvement (58 est entre 50 et 60).
fn step(values: &[u32], current: u32, direction: Option<i32>) -> u32 {
    if direction.is_some_and(|n| n < 0) {
        values.iter().rev().copied().find(|&n| n < current).unwrap_or(current)
    } else {
        let end = if direction.is_none() { values[0] } else { current };
        values.iter().copied().find(|&n| n > current).unwrap_or(end)
    }
}

/// Ce qui ramène la scène réduite à la taille de l'écran.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Upscaler {
    /// Le filtrage bilinéaire, ou rien à 100 %.
    #[default]
    Plain,
    /// Un filtre de contours, sans mémoire. Voir `fsr.wgsl`.
    Fsr1,
    /// Une accumulation sur plusieurs images, utile même à 100 %. Voir `render::fsr3`.
    Fsr3,
}

impl Upscaler {
    const ALL: [Self; 3] = [Self::Plain, Self::Fsr1, Self::Fsr3];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scale {
    percent: u32,
    upscaler: Upscaler,
}

impl Default for Scale {
    fn default() -> Self {
        Self { percent: 100, upscaler: Upscaler::Plain }
    }
}

impl Scale {
    pub fn percent(self) -> u32 {
        self.percent
    }

    /// Arrondir au pixel le plus proche. Même en réduisant une fenêtre de 1 × 1,
    /// chaque cible doit avoir au moins un pixel pour wgpu.
    pub fn size(self, width: u32, height: u32) -> (u32, u32) {
        let axis = |n| ((u64::from(n) * u64::from(self.percent) + 50) / 100).max(1) as u32;
        (axis(width), axis(height))
    }

    pub fn adjust(&mut self, direction: Option<i32>) {
        self.percent = step(SCALES, self.percent, direction);
        self.settle();
    }

    /// Une échelle précise, sans sortir de la plage du réglage.
    pub fn set_percent(&mut self, percent: u32) {
        self.percent = percent.clamp(50, 100);
        self.settle();
    }

    /// FSR 1 n'a rien à agrandir à 100 %. FSR 3 y devient un anticrénelage.
    fn settle(&mut self) {
        if self.percent == 100 && self.upscaler == Upscaler::Fsr1 {
            self.upscaler = Upscaler::Plain;
        }
    }

    pub fn upscaler(self) -> Upscaler {
        self.upscaler
    }

    /// En activant FSR depuis la définition native, proposer le rapport de
    /// qualité usuel (1,5×). Garder l'échelle choisie si elle est déjà réduite.
    pub fn set_upscaler(&mut self, upscaler: Upscaler) {
        if self.upscaler == Upscaler::Plain && upscaler != Upscaler::Plain && self.percent == 100 {
            self.percent = 67;
        }
        self.upscaler = upscaler;
        self.settle();
    }

    /// Les flèches s'arrêtent aux extrémités, Entrée fait le tour.
    pub fn adjust_upscaler(&mut self, direction: Option<i32>) {
        let (at, last) = (self.upscaler as usize, Upscaler::ALL.len() - 1);
        let next = match direction {
            None => (at + 1) % (last + 1),
            Some(n) if n < 0 => at.saturating_sub(1),
            Some(_) => (at + 1).min(last),
        };
        self.set_upscaler(Upscaler::ALL[next]);
    }

    /// Le même cadre pour une image isolée ou une carte incapable de FSR 3 : on se rabat sur ce qui
    /// ne demande pas de passé.
    pub fn without_memory(mut self) -> Self {
        if self.upscaler == Upscaler::Fsr3 {
            self.upscaler = Upscaler::Fsr1;
            self.settle();
        }
        self
    }
}

/// Pour les prochains coups seulement. La partie garde la trace des membres
/// déjà perdus, tandis que la préférence reste celle du joueur.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Dismemberment {
    Off,
    #[default]
    ByWeapon,
    AllWeapons,
}

impl Dismemberment {
    const MODES: [Self; 3] = [Self::Off, Self::ByWeapon, Self::AllWeapons];

    pub fn adjust(&mut self, direction: Option<i32>) {
        *self = Self::MODES[step(&[0, 1, 2], *self as u32, direction) as usize];
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Display {
    pub vsync: bool,
    pub limit: u32,
    pub scale: Scale,
    texture_level: u32,
    pub models: u8,
    /// Charger les intérieurs : on voit à travers les vitres, le dehors depuis une pièce et une pièce depuis
    /// la rue, et l'on entre dans les maisons par leur porte ouverte. Voir `street` et `passage`. Éteint
    /// par défaut : le jeu d'origine ne le fait pas, et un intérieur ne tombe jamais juste.
    pub interiors: bool,
    /// L'anticrénelage temporel. Voir `render::temporal`.
    pub smooth: bool,
    /// L'étalonnage du jeu, dehors comme dans les pièces : l'ambre de la Mojave et de ses maisons.
    /// Éteint par défaut, pour garder les couleurs des matières.
    pub tint: bool,
    /// L'exposition suit ce qu'on regarde : voir `render::adaptation`. Allumée par défaut.
    pub adaptive: bool,
    /// Les animations améliorées : voir [`crate::game::poise`]. Allumées par défaut.
    pub lively: bool,
    /// Ce qu'elles y mettent, de rien à ample : l'arme en vue subjective, l'élan des corps, les coups
    /// reçus. Et si les pieds cherchent le sol. Voir [`crate::game::poise::Tuning`].
    pub weapon_motion: u8,
    pub body_motion: u8,
    pub hit_motion: u8,
    pub feet: bool,
    pub dismemberment: Dismemberment,
    /// L'herbe : celle du jeu, fournie ou dense, qui est le choix par défaut. Voir `render::world::grass`.
    pub grass: u8,
    /// Le lancer de rayons : rien, les ombres, puis les reflets, puis la lumière indirecte. Éteint par
    /// défaut : il demande une carte récente. Voir `render::trace`.
    pub rays: u8,
    /// Les nuages en volume et leur ombre. Voir `render::clouds`.
    pub clouds: bool,
    /// Les creux des surfaces. Voir `render::relief`.
    pub relief: bool,
    pub effects: Effects,
    /// Ce que les textures peuvent occuper sur la carte, en mébioctets. Zéro : la moitié de sa mémoire.
    pub texture_memory: u32,
}

/// Les choix de textures : le plus grand côté gardé près du joueur. Voir `render::texture::stream`.
pub const TEXTURE_SIZES: [&str; 4] = ["512", "1K", "2K", "4K"];

impl Default for Display {
    fn default() -> Self {
        Self { vsync: true, limit: 0, scale: Scale::default(), texture_level: 1, texture_memory: 0, models: 0, interiors: false, smooth: true, tint: false, adaptive: true, lively: true, weapon_motion: 2, body_motion: 2, hit_motion: 2, feet: true, dismemberment: Dismemberment::default(), grass: 2, rays: 0, clouds: true, relief: true, effects: Effects::default() }
    }
}

impl Display {
    /// Zéro laisse la boucle tourner au rythme du pilote.
    pub fn interval(self) -> Option<Duration> {
        (self.limit != 0).then(|| Duration::from_secs_f64(1.0 / self.limit as f64))
    }

    pub fn adjust_limit(&mut self, direction: Option<i32>) {
        self.limit = step(RATES, self.limit, direction);
    }

    pub fn at_max(self) -> bool {
        self.limit == RATES[RATES.len() - 1]
    }

    /// Le plus grand côté qu'une texture garde en mémoire vidéo.
    pub fn texture_side(self) -> u32 {
        512 << self.texture_level
    }

    /// Le rang du choix dans [`TEXTURE_SIZES`].
    pub fn texture_level(self) -> u32 {
        self.texture_level
    }

    pub fn adjust_textures(&mut self, direction: Option<i32>) {
        self.set_textures(step(&[0, 1, 2, 3], self.texture_level(), direction));
    }

    pub fn set_textures(&mut self, level: u32) {
        self.texture_level = level.min(3);
    }

    pub fn adjust_grass(&mut self, direction: Option<i32>) {
        self.grass = step(&[0, 1, 2], u32::from(self.grass), direction) as u8;
    }

    /// Reprend d'un autre jeu de réglages ceux de la page « Environnement ».
    pub fn take_distance(&mut self, from: Self) {
        (self.grass, self.clouds, self.interiors) = (from.grass, from.clouds, from.interiors);
        (self.effects.sky, self.effects.wind) = (from.effects.sky, from.effects.wind);
    }

    /// Reprend d'un autre jeu de réglages ceux de la page « Jouabilité ».
    pub fn take_gameplay(&mut self, from: Self) {
        self.dismemberment = from.dismemberment;
        (self.lively, self.weapon_motion, self.body_motion, self.hit_motion, self.feet) =
            (from.lively, from.weapon_motion, from.body_motion, from.hit_motion, from.feet);
    }

    /// Les réglages des corps ; ceux du jeu seul quand l'option est éteinte.
    pub fn tuning(self) -> Tuning {
        let level = |n: u8| Tuning::LEVELS[usize::from(n).min(3)];
        match self.lively {
            true => Tuning { lean: level(self.body_motion), blows: level(self.hit_motion), feet: self.feet },
            false => Tuning::PLAIN,
        }
    }

    /// Ce que l'arme en vue subjective sent du porteur.
    pub fn carry(self) -> f32 {
        if self.lively { Tuning::LEVELS[usize::from(self.weapon_motion).min(3)] } else { 0.0 }
    }

    pub fn adjust_motion(level: &mut u8, direction: Option<i32>) {
        *level = step(&[0, 1, 2, 3], u32::from(*level), direction) as u8;
    }

    pub fn adjust_rays(&mut self, direction: Option<i32>) {
        self.rays = step(&[0, 1, 2, 3], u32::from(self.rays), direction) as u8;
    }

    pub fn adjust_models(&mut self, direction: Option<i32>) {
        self.models = step(&[0, 1, 2, 3], u32::from(self.models), direction) as u8;
    }
}

impl Settings for Display {
    const SECTION: &'static str = "Display";

    fn read(ini: &Ini, mut value: Self) -> Self {
        match ini.get(Self::SECTION, "iPresentInterval") {
            Some("1") => value.vsync = true,
            Some("0") => value.vsync = false,
            _ => {}
        }
        if let Some(n @ (0 | 15..=360)) = ini.get(Self::SECTION, "iFPSLimit").and_then(|s| s.parse().ok()) {
            value.limit = n;
        }
        if let Some(n @ 50..=100) = ini.get(Self::SECTION, "iRenderScale").and_then(|s| s.parse().ok()) {
            value.scale.percent = n;
        }
        if let Some(n @ 0..=2) = ini.get(Self::SECTION, "iTexMipMapSkip").and_then(|s| s.parse::<u32>().ok()) {
            // Le réglage du jeu saute des niveaux. Ses textures font 1024 au plus, à 35 près.
            value.texture_level = [1, 0, 0][n as usize];
        }
        if let Some(n) = ini.get(Self::SECTION, "iTextureSize").and_then(|s| s.parse::<u32>().ok()) {
            value.texture_level = [512, 1024, 2048, 4096].iter().position(|&size| size == n).map_or(value.texture_level, |i| i as u32);
        }
        if let Some(n @ (0 | 256..=65_536)) = ini.get(Self::SECTION, "iTextureMemoryMiB").and_then(|s| s.parse().ok()) {
            value.texture_memory = n;
        }
        if let Some(n @ 0..=3) = ini.get(Self::SECTION, "iModelDetail").and_then(|s| s.parse().ok()) {
            value.models = n;
        }
        if let Some(n @ 0..=2) = ini.get(Self::SECTION, "iGrassDetail").and_then(|s| s.parse().ok()) {
            value.grass = n;
        }
        if let Some(n @ 0..=3) = ini.get(Self::SECTION, "iRayTracing").and_then(|s| s.parse().ok()) {
            value.rays = n;
        }
        // L'option ne réglait d'abord que les vitres : qui les avait garde son choix.
        match ini.get(Self::SECTION, "bLoadInteriors").or_else(|| ini.get(Self::SECTION, "bSeeThroughWindows")) {
            Some("1") => value.interiors = true,
            Some("0") => value.interiors = false,
            _ => {}
        }
        match ini.get(Self::SECTION, "bTemporalAA") {
            Some("1") => value.smooth = true,
            Some("0") => value.smooth = false,
            _ => {}
        }
        match ini.get(Self::SECTION, "bOriginalTint") {
            Some("1") => value.tint = true,
            Some("0") => value.tint = false,
            _ => {}
        }
        match ini.get(Self::SECTION, "bEyeAdaptation") {
            Some("1") => value.adaptive = true,
            Some("0") => value.adaptive = false,
            _ => {}
        }
        match ini.get(Self::SECTION, "bSmartAnimations") {
            Some("1") => value.lively = true,
            Some("0") => value.lively = false,
            _ => {}
        }
        for (key, field) in [
            ("iWeaponMotion", &mut value.weapon_motion),
            ("iBodyMotion", &mut value.body_motion),
            ("iHitReaction", &mut value.hit_motion),
        ] {
            if let Some(n @ 0..=3) = ini.get(Self::SECTION, key).and_then(|s| s.parse().ok()) {
                *field = n;
            }
        }
        for (key, field) in [("bFootPlacement", &mut value.feet), ("bVolumetricClouds", &mut value.clouds), ("bSurfaceRelief", &mut value.relief)] {
            match ini.get(Self::SECTION, key) {
                Some("1") => *field = true,
                Some("0") => *field = false,
                _ => {}
            }
        }
        match ini.get(Self::SECTION, "bFSR1") {
            Some("1") => value.scale.upscaler = Upscaler::Fsr1,
            Some("0") if value.scale.upscaler == Upscaler::Fsr1 => value.scale.upscaler = Upscaler::Plain,
            _ => {}
        }
        if let Some(n) = ini.get(Self::SECTION, "iDismemberment").and_then(|s| s.parse::<usize>().ok())
            && let Some(&mode) = Dismemberment::MODES.get(n)
        {
            value.dismemberment = mode;
        }
        // Si les deux sont demandés, FSR 3 l'emporte.
        match ini.get(Self::SECTION, "bFSR3") {
            Some("1") => value.scale.upscaler = Upscaler::Fsr3,
            Some("0") if value.scale.upscaler == Upscaler::Fsr3 => value.scale.upscaler = Upscaler::Plain,
            _ => {}
        }
        // Un profil édité à la main peut demander les deux. 100 % garde
        // toujours le chemin natif, sans intermédiaire ni filtre de netteté.
        value.scale.settle();
        value.effects.read(ini);
        value
    }

    fn fields(self) -> Vec<(&'static str, String)> {
        let mut fields = vec![
            ("iPresentInterval", u8::from(self.vsync).to_string()),
            ("iFPSLimit", self.limit.to_string()),
            ("iRenderScale", self.scale.percent.to_string()),
            ("bFSR1", u8::from(self.scale.upscaler == Upscaler::Fsr1).to_string()),
            ("bFSR3", u8::from(self.scale.upscaler == Upscaler::Fsr3).to_string()),
            ("iTextureSize", self.texture_side().to_string()),
            ("iTextureMemoryMiB", self.texture_memory.to_string()),
            ("iModelDetail", self.models.to_string()),
            ("bLoadInteriors", u8::from(self.interiors).to_string()),
            ("bTemporalAA", u8::from(self.smooth).to_string()),
            ("bOriginalTint", u8::from(self.tint).to_string()),
            ("bEyeAdaptation", u8::from(self.adaptive).to_string()),
            ("bSmartAnimations", u8::from(self.lively).to_string()),
            ("iWeaponMotion", self.weapon_motion.to_string()),
            ("iBodyMotion", self.body_motion.to_string()),
            ("iHitReaction", self.hit_motion.to_string()),
            ("bFootPlacement", u8::from(self.feet).to_string()),
            ("iDismemberment", (self.dismemberment as u8).to_string()),
            ("iGrassDetail", self.grass.to_string()),
            ("iRayTracing", self.rays.to_string()),
            ("bVolumetricClouds", u8::from(self.clouds).to_string()),
            ("bSurfaceRelief", u8::from(self.relief).to_string()),
        ];
        fields.extend(self.effects.fields());
        fields
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preferences::{personal, updated};

    #[test]
    fn animation_settings_survive_a_restart_and_the_main_switch_wins() {
        let base = Display::default();
        assert_eq!((base.tuning(), base.carry()), (Tuning::default(), 1.0));
        let set = Display { weapon_motion: 3, body_motion: 0, hit_motion: 1, feet: false, ..base };
        assert_eq!(personal(&updated("", set), base), set);
        assert_eq!(set.tuning(), Tuning { lean: 0.0, blows: 0.5, feet: false });
        let off = Display { lively: false, ..set };
        assert_eq!((off.tuning(), off.carry()), (Tuning::PLAIN, 0.0));
        assert_eq!(personal("[Display]\niWeaponMotion=4\nbFootPlacement=x", base), base);
    }

    #[test]
    fn clouds_and_relief_are_on_and_survive_a_restart_separately() {
        let base = Display::default();
        assert!(base.clouds && base.relief);
        for (clouds, relief) in [(false, true), (true, false), (false, false)] {
            let d = Display { clouds, relief, ..base };
            assert_eq!(personal(&updated("", d), base), d);
        }
        assert_eq!(personal("[Display]\nbVolumetricClouds=2", base), base);
    }

    #[test]
    fn dismemberment_is_a_preference_and_old_profiles_keep_weapon_rules() {
        let base = Display::default();
        assert_eq!(base.dismemberment, Dismemberment::ByWeapon);
        for mode in Dismemberment::MODES {
            let display = Display { dismemberment: mode, ..base };
            assert_eq!(personal(&updated("", display), base), display);
            for invalid in ["", "-1", "3", "x"] {
                assert_eq!(personal(&format!("[Display]\niDismemberment={invalid}"), display), display);
            }
        }
    }

    #[test]
    fn rays_are_off_until_asked_for_and_survive_a_restart() {
        let base = Display::default();
        assert_eq!(base.rays, 0);
        for rays in 1..=3 {
            let d = Display { rays, ..base };
            assert_eq!(personal(&updated("", d), base), d);
        }
        assert_eq!(personal("[Display]\niRayTracing=4", base), base);
        let mut d = base;
        let seen: Vec<u8> = (0..4).map(|_| { d.adjust_rays(None); d.rays }).collect();
        assert_eq!(seen, [1, 2, 3, 0], "Entrée fait le tour");
    }

    #[test]
    fn texture_sizes_go_round_and_survive_a_restart() {
        let mut d = Display::default();
        assert_eq!((d.texture_side(), d.texture_memory), (1024, 0));
        for (level, side) in [(2, 2048), (3, 4096), (0, 512), (1, 1024)] {
            d.adjust_textures(None);
            assert_eq!((d.texture_level(), d.texture_side()), (level, side));
            assert_eq!(personal(&updated("", d), Display::default()), d);
        }
        for (text, memory) in [("4096", 4096), ("0", 0), ("99999", 0), ("12", 0), ("x", 0)] {
            assert_eq!(personal(&format!("[Display]\niTextureMemoryMiB={text}"), d).texture_memory, memory, "{text}");
        }
    }

    #[test]
    fn the_games_own_setting_is_read_and_the_former_doubling_ignored() {
        let d = Display::default();
        let old = "[Display]\nbTextureUpscale=1\nbTextureUpscaleLarge=1\niTextureCacheMiB=512";
        assert_eq!(personal(old, d), d);
        let normal = personal("[display]\nitexmipmapskip=1\niRenderScale=67\nbFSR1=1", d);
        assert_eq!(normal.texture_side(), 512);
        assert_eq!(personal("[Display]\niTexMipMapSkip=2\niTextureSize=2048", d).texture_side(), 2048);
        assert_eq!(personal(old, normal), normal);
        for bad in ["3", "-1", "1.5", ""] {
            assert_eq!(personal(&format!("[Display]\niTexMipMapSkip={bad}\niTextureSize={bad}"), normal), normal);
        }
    }

    #[test]
    fn each_limit_has_its_own_period_and_survives_reloading() {
        let mut display = Display::default();
        assert!(display.vsync && display.interval().is_none());
        display.adjust_limit(Some(-1));
        for &rate in &RATES[1..] {
            display.adjust_limit(Some(1));
            assert_eq!(display.limit, rate);
            assert!((display.interval().unwrap().as_secs_f64() * rate as f64 - 1.0).abs() < 1e-6);
            assert_eq!(personal(&updated("", display), Display::default()), display);
        }
        display.adjust_limit(Some(1));
        assert!(display.at_max());
        for &rate in RATES.iter().rev().skip(1) {
            display.adjust_limit(Some(-1));
            assert_eq!(display.limit, rate);
        }
    }

    #[test]
    fn custom_limit_keeps_its_value_until_the_user_steps() {
        let mut display = personal("[Display]\niFPSLimit=58\niPresentInterval=0", Display::default());
        assert!(!display.vsync);
        assert_eq!(display.limit, 58);
        for bad in ["1", "-1", "361", "144.5", "NaN"] {
            let ini = format!("[display]\nifpslimit={bad}\niPresentInterval=non");
            assert_eq!(personal(&ini, display), display);
        }
        let mut other = display;
        display.adjust_limit(Some(-1));
        other.adjust_limit(Some(1));
        assert_eq!((display.limit, other.limit), (50, 60));
    }

    #[test]
    fn fsr_never_runs_at_native_size_or_overrides_a_reduced_resolution() {
        let mut d = Display::default();
        d.scale.set_upscaler(Upscaler::Fsr1);
        assert_eq!(d.scale.size(1920, 1080), (1286, 724));
        d.scale.adjust(Some(-1));
        d.scale.set_upscaler(Upscaler::Plain);
        assert_eq!(d.scale.percent(), 59);
        d.scale.set_upscaler(Upscaler::Fsr1);
        assert_eq!(d.scale.percent(), 59);
        assert_eq!(personal(&updated("", d), Display::default()), d);
        assert_eq!(personal("[Display]\niRenderScale=100\nbFSR1=1", d), Display::default());
        for _ in SCALES {
            d.scale.adjust(Some(1));
        }
        assert_eq!(d.scale, Scale::default());
    }

    #[test]
    fn fsr3_stays_at_native_size_and_survives_reloading() {
        let mut d = Display::default();
        d.scale.set_upscaler(Upscaler::Fsr3);
        assert_eq!((d.scale.percent(), d.scale.upscaler()), (67, Upscaler::Fsr3));
        for _ in SCALES {
            assert_eq!(personal(&updated("", d), Display::default()), d);
            d.scale.adjust(Some(1));
        }
        assert_eq!((d.scale.percent(), d.scale.upscaler()), (100, Upscaler::Fsr3));
        assert_eq!(d.scale.without_memory(), Scale::default());
        let both = personal("[Display]\niRenderScale=77\nbFSR1=1\nbFSR3=1", Display::default());
        assert_eq!(both.scale.upscaler(), Upscaler::Fsr3);
        assert_eq!(both.scale.without_memory().upscaler(), Upscaler::Fsr1);
        // Un ancien profil ne connaît pas la clé de FSR 3.
        assert_eq!(personal("[Display]\niRenderScale=77\nbFSR1=1", Display::default()).scale.upscaler(), Upscaler::Fsr1);
    }

    #[test]
    fn the_upscaler_row_stops_with_arrows_and_loops_with_enter() {
        let mut scale = Scale::default();
        for (step, expected) in [(Some(-1), Upscaler::Plain), (Some(1), Upscaler::Fsr1), (Some(1), Upscaler::Fsr3), (Some(1), Upscaler::Fsr3), (None, Upscaler::Plain)] {
            scale.adjust_upscaler(step);
            assert_eq!(scale.upscaler(), expected);
        }
    }

    #[test]
    fn model_detail_round_trips_and_ignores_invalid_levels() {
        let mut display = Display::default();
        for level in 0..=3 {
            display.models = level;
            assert_eq!(personal(&updated("", display), Display::default()), display);
        }
        for bad in ["-1", "4", "2.5", "haut"] {
            assert_eq!(personal(&format!("[Display]\niModelDetail={bad}"), display), display);
        }
    }

    #[test]
    fn windows_stay_as_the_game_painted_them_until_asked() {
        let mut display = Display::default();
        assert!(!display.interiors);
        assert!(!personal("[Display]\nbLoadInteriors=oui", display).interiors);
        display.interiors = true;
        assert_eq!(personal(&updated("", display), Display::default()), display);
        assert!(!personal("[Display]\nbLoadInteriors=0", display).interiors);
        // L'ancien nom vaut tant que le nouveau n'est pas écrit.
        assert!(personal("[Display]\nbSeeThroughWindows=1", Display::default()).interiors);
        assert!(!personal("[Display]\nbSeeThroughWindows=1\nbLoadInteriors=0", Display::default()).interiors);
    }

    #[test]
    fn the_original_tint_waits_to_be_asked_for() {
        let mut display = Display::default();
        assert!(!display.tint);
        assert!(!personal("[Display]\nbOriginalTint=oui", display).tint);
        display.tint = true;
        assert_eq!(personal(&updated("", display), Display::default()), display);
        assert!(!personal("[Display]\nbOriginalTint=0", display).tint);
    }

    #[test]
    fn the_adaptive_exposure_can_be_switched_off_for_good() {
        let mut display = Display::default();
        assert!(display.adaptive);
        assert!(personal("[Display]\nbEyeAdaptation=non", display).adaptive);
        display.adaptive = false;
        assert_eq!(personal(&updated("", display), Display::default()), display);
        assert!(personal("[Display]\nbEyeAdaptation=1", display).adaptive);
    }

    #[test]
    fn native_and_odd_scenes_keep_their_size_after_a_round_trip() {
        let mut d = Display::default();
        assert_eq!(d.scale.size(859, 481), (859, 481));
        d.scale.adjust(None);
        assert_eq!(d.scale.size(859, 481), (430, 241));
        assert_eq!(d.scale.size(1, 1), (1, 1));
        for &percent in SCALES {
            assert_eq!(d.scale.percent(), percent);
            assert_eq!(personal(&updated("", d), Display::default()), d);
            d.scale.adjust(Some(1));
        }
        assert_eq!(d.scale, Scale::default());
        let custom = personal("[Display]\niRenderScale=73", d);
        assert_eq!(custom.scale.size(1920, 1080), (1402, 788));
        for bad in ["49", "101", "-5", "0", "68%"] {
            assert_eq!(personal(&format!("[Display]\niRenderScale={bad}"), custom), custom);
        }
    }
}
