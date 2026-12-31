//! Éclairage extérieur évalué une fois par image à partir du climat.
//! La visibilité du disque lunaire et la lumière qu'il apporte sont distinctes.
use super::{camera::{FrameUniform, srgb_to_linear}, shaders::SUN_GAIN};
use crate::game::sky::Atmosphere;

#[derive(Clone, Copy, Debug)]
pub(super) struct Lighting {
    night: f32,
    ambient: f32,
    pub moon: f32,
    /// Force du soleil sur ce qu'il éclaire.
    pub sun: f32,
    /// Ce que le ciel garde de la lueur du soleil couché, sur la même courbe que `fs_atmosphere`.
    dusk: f32,
}

/// Plancher de la clarté du ciel : la fumée du couchant ne devient jamais plus sombre que la nuit.
const DIMMEST: f32 = 0.45;

/// Radiance de la lueur du couchant au ras de l'horizon, en luminances de l'ambiance. À 4, un mur
/// tourné vers l'ouest en reçoit trois dixièmes de plus, orangés, et un mur à l'est rien.
pub(super) const GLOW: f32 = 4.0;

/// Part du chemin vers la couleur linéaire que le soleil parcourt. Entier, l'orange (1,00 0,68 0,33)
/// du plugin deviendrait un rouge de four (1,00 0,42 0,09).
const SUN_DEPTH: f32 = 0.5;
/// La même part pour l'ambiance. Entière, un toit de tôle grise virait au mauve.
const SKY_DEPTH: f32 = 0.75;

fn luma(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

fn smoothstep(low: f32, high: f32, x: f32) -> f32 {
    let t = ((x - low) / (high - low)).clamp(0., 1.);
    t * t * (3. - 2. * t)
}

/// Une couleur du plugin telle qu'on la voyait à l'écran, sans changer sa luminance.
///
/// Le ciel passe au linéaire, pas l'éclairage : ses nombres ont été réglés tels quels. Le jour, rien
/// n'y paraît. Au couchant, un ciel violet (0,02 0,02 0,05) surplombait un monde éclairé en gris
/// (0,70 0,69 0,90), le bleu dépassant le rouge d'un quart au lieu des trois quarts.
fn deepened(c: [f32; 3], share: f32) -> [f32; 3] {
    let linear = c.map(srgb_to_linear);
    let gain = luma(c) / luma(linear).max(1e-4);
    std::array::from_fn(|i| c[i] + (linear[i] * gain - c[i]) * share)
}

/// La lueur du couchant telle que les sondes la reçoivent.
pub(super) fn glow(frame: &FrameUniform) -> [f32; 3] {
    let level = GLOW * luma([frame.ambient[0], frame.ambient[1], frame.ambient[2]]);
    [0, 1, 2].map(|k| frame.dusk[k] * level)
}

impl Lighting {
    pub fn new(sky: &Atmosphere) -> Self {
        if sky.key.is_some() {
            return Self {
                night: 0.,
                ambient: 1.,
                moon: 0.,
                sun: sky.daylight(),
                dusk: 0.,
            };
        }
        // Une seule courbe pour l'aube et le crépuscule. La hauteur du soleil
        // suit les fenêtres du climat, sans heure fixe dans le renderer.
        let t = ((0.17 - sky.sun_direction[2]) / 0.48).clamp(0., 1.);
        let night = t * t * (3. - 2. * t);
        let phase = sky.moon_fraction.clamp(0., 1.);
        let moon = sky.moon_visibility * (0.012 + 0.21 * phase);
        // Le WTHR clair donne 0,68 d'ambiance à minuit contre 0,46 à midi.
        // On conserve sa palette et un fond diffus même à la nouvelle lune.
        // Au-dessus d'une ville, l'air renvoie ses lumières : le Strip garde ses murs mauves à minuit.
        let ambient = 1. - night * (0.69 - 0.035 * phase * sky.moon_visibility) * (1. - 1.6 * sky.city * sky.city);
        let height = sky.sun_direction[2];
        Self {
            night,
            ambient,
            moon,
            // La fraction de jour vaut encore un demi quand le soleil touche l'horizon : posée sur
            // la directionnelle, elle éclairait les murs plus fort que l'ambiance à 20 h passées.
            sun: smoothstep(-0.03, 0.15, height),
            dusk: smoothstep(-0.20, -0.01, height) * (1. - smoothstep(0.04, 0.38, height)),
        }
    }

    /// De 0 le jour à 1 la nuit. Toujours 0 sous un toit.
    pub fn darkness(self) -> f32 {
        self.night
    }

    /// La lumière moyenne que reçoit le lieu : celle de ses lampes sous un toit, celle du ciel dehors.
    pub fn received(self, sky: &Atmosphere) -> f32 {
        sky.key.unwrap_or_else(|| {
            let direct = luma(sky.sunlight) * (sky.daylight() + self.moon) * SUN_GAIN;
            luma(sky.ambient) * self.ambient + direct * 0.4
        })
    }

    pub fn exposure(self, sky: &Atmosphere) -> f32 {
        const KEY: f32 = 1.5;
        const ADAPTATION: f32 = 0.8;
        let received = self.received(sky);
        // Une adaptation intégrale annulerait la baisse d'éclairement.
        // La nuit, stabiliser le gain autour de 1,2 pour garder les
        // lampes lisibles et les différences entre phases lunaires.
        let light = if sky.key.is_some() { received } else { received + (1.32 - received) * self.night };
        KEY / light.max(1e-3).powf(ADAPTATION)
    }

    /// Ce que vaut à l'écran la surface la plus claire que le soleil éclaire, `exposure` étant le
    /// gain de l'image. En deçà, rien ne déborde : ni halo, ni traîne.
    ///
    /// Un seuil fixe de 1 prenait un mur blanc pour une lampe. À Zion à 14 h, le soleil et le ciel
    /// donnent ensemble 3,2 à un blanc parfait et 1,9 au sable : la courbe filmique les rendait
    /// à 94 et 87 % d'écran, puis leur propre halo les poussait au blanc pur sur dix mètres.
    /// La nuit, aucun soleil ne porte de surface au-delà de 1 : le seuil y reste.
    pub fn glow_threshold(self, sky: &Atmosphere, exposure: f32) -> f32 {
        /// Le blanc le plus clair des textures éclairées, une peinture fraîche.
        const WHITEST: f32 = 0.9;
        // Sous un toit, un panneau blanc que rien n'éclaire sort à la valeur du gain : une vitre du
        // saloon valait 2,9, et son halo couvrait la moitié du mur. C'est du blanc, pas une lampe.
        if sky.key.is_some() {
            return (exposure * 0.8).max(1.0);
        }
        let peak = |c: [f32; 3]| c[0].max(c[1]).max(c[2]);
        let received = peak(sky.ambient) * self.ambient + peak(sky.sunlight) * sky.daylight() * SUN_GAIN;
        (exposure * received * WHITEST).max(1.0)
    }

    pub fn apply(self, frame: &mut FrameUniform, sky: &Atmosphere) {
        frame.sunlight[3] = self.moon;
        frame.horizon[3] = self.night;
        frame.sun_direction[3] = self.sun;
        if self.dusk > 0. {
            self.set_dusk(frame, sky);
        }
        if self.night == 0. {
            return;
        }
        // Un peu de ciel diffusé dans la brume sépare les plans même
        // lorsque la météo donne un brouillard entièrement noir.
        for (k, air) in [0.010, 0.015, 0.025].into_iter().enumerate() {
            frame.ambient[k] *= self.ambient;
            frame.fog_color[k] += self.night * (air - 0.7 * frame.fog_color[k]);
        }
    }

    /// Donne au monde les couleurs du ciel qui le surplombe, le temps du couchant ou de l'aube.
    fn set_dusk(self, frame: &mut FrameUniform, sky: &Atmosphere) {
        let ambient = deepened(sky.ambient, self.dusk * SKY_DEPTH);
        let beam = deepened(sky.sunbeam, self.dusk * SUN_DEPTH);
        // Le soleil éteint, la directionnelle redevient celle de la lune.
        let ours = smoothstep(-0.06, 0., sky.sun_direction[2]);
        // La clarté de l'horizon, rapportée à la moitié de l'ambiance : 1,5 à 19 h, 0,4 à 19 h 40.
        let clarity = luma(sky.horizon.map(srgb_to_linear)) / (0.5 * luma(sky.ambient) * self.ambient).max(1e-3);
        let clarity = clarity.clamp(DIMMEST, 1.);
        for k in 0..3 {
            frame.ambient[k] = ambient[k];
            frame.sunlight[k] = sky.sunlight[k] + (beam[k] - sky.sunlight[k]) * ours;
            frame.dusk[k] = [1.0, 0.286, 0.068][k] * self.dusk;
        }
        frame.dusk[3] = 1. + (clarity - 1.) * self.dusk;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn daylight_and_interiors_keep_their_palette_and_exposure() {
        for key in [None, Some(0.35)] {
            let sky = Atmosphere {
                key,
                sun_direction: [0., 0., if key.is_some() { -1. } else { 1. }],
                sunlight: [1.; 3],
                ambient: [0.5; 3],
                ..Default::default()
            };
            let mut frame = FrameUniform::new();
            frame.update_sky(&sky);
            let before = frame;
            let light = Lighting::new(&sky);
            light.apply(&mut frame, &sky);
            assert_eq!(bytemuck::bytes_of(&frame), bytemuck::bytes_of(&before));
            let original = key.unwrap_or(0.5 + 0.4 * SUN_GAIN);
            assert!((light.exposure(&sky) - 1.5 / original.powf(0.8)).abs() < 1e-5);
        }
    }

    /// Une surface blanche en plein soleil n'est pas une source ; une pièce et la nuit gardent
    /// leur seuil, et le crépuscule passe de l'un à l'autre sans saut.
    #[test]
    fn a_sunlit_white_wall_does_not_glow() {
        let mut sky = Atmosphere { ambient: [0.45, 0.5, 0.63], sunlight: [0.95, 0.95, 0.62], ..Default::default() };
        let threshold = |sky: &Atmosphere| {
            let light = Lighting::new(sky);
            let gain = light.exposure(sky);
            (light.glow_threshold(sky, gain), gain)
        };
        sky.sun_direction = [0., 0., 1.];
        let (noon, gain) = threshold(&sky);
        let sand = 0.6 * gain * (0.63 + 0.95 * SUN_GAIN);
        assert!(noon > sand + 0.25, "sable {sand}, seuil {noon}");
        assert!(noon < 4.5, "le disque du soleil et les éclats débordent encore : {noon}");
        sky.sun_direction = [0., 0., -1.];
        assert_eq!(threshold(&sky).0, 1.0);
        let mut previous = 1.0;
        for i in -400..=400 {
            sky.sun_direction[2] = i as f32 * 0.001;
            let (now, _) = threshold(&sky);
            assert!((now - previous).abs() < 0.05, "saut de {previous} à {now}");
            previous = now;
        }
        // Dans une pièce, une vitre blanche sort à la valeur du gain : à peine au-dessus du seuil,
        // elle garde un liseré et perd sa nappe.
        sky.key = Some(0.35);
        let (indoors, gain) = threshold(&sky);
        assert_eq!(indoors, gain * 0.8);
        assert!(gain > 3.0);
        sky.key = Some(3.0);
        assert_eq!(threshold(&sky).0, 1.0, "un hall inondé de lumière garde le seuil du dehors");
    }

    #[test]
    fn moonlight_needs_visibility_and_does_not_change_the_disk_or_lamps() {
        let mut sky = Atmosphere {
            sun_direction: [0., 0., -1.],
            moon_visibility: 1.,
            ..Default::default()
        };
        let new = Lighting::new(&sky);
        sky.moon_fraction = 1.;
        let full = Lighting::new(&sky);
        assert!(new.ambient > 0. && new.ambient < full.ambient);
        assert!(new.moon < full.moon);
        assert_eq!(new.exposure(&sky), full.exposure(&sky));
        let mut frame = FrameUniform::new();
        frame.update_sky(&sky);
        frame.light_color[0] = [1., 0.5, 0.25, 1.];
        let before = frame;
        full.apply(&mut frame, &sky);
        assert_eq!(frame.moon, before.moon);
        assert_eq!(frame.light_color, before.light_color);
        assert_eq!(frame.fog_color[3], before.fog_color[3]);
        assert_eq!(frame.sunlight[3], full.moon);
        sky.moon_visibility = 0.;
        let hidden = Lighting::new(&sky);
        assert_eq!(hidden.moon, 0.);
        assert_eq!(hidden.ambient, new.ambient);
    }

    /// Le ciel clair de la Mojave autour du coucher, tel que le plugin le donne : 19 h, puis 20 h.
    /// La courbe en S est celle de `Sky::blend_with`, la hauteur celle de l'arc du soleil.
    fn evening(hour: f32) -> Atmosphere {
        let t = (hour - 19.0).clamp(0., 1.);
        let t = t * t * (3. - 2. * t);
        let between = |a: [f32; 3], b: [f32; 3]| std::array::from_fn(|k| a[k] + (b[k] - a[k]) * t);
        let height = (std::f32::consts::PI * (20.0 - hour) / 14.0).sin() * 0.93;
        let flat = (1. - height * height).sqrt();
        Atmosphere {
            ambient: between([0.72, 0.72, 0.95], [0.67, 0.67, 0.84]),
            sunlight: between([1.00, 0.68, 0.33], [0.65, 0.75, 0.82]),
            sunbeam: [1.00, 0.68, 0.33],
            horizon: between([0.86, 0.75, 0.68], [0.27, 0.27, 0.34]),
            sun_direction: [-flat, 0., height],
            moon_direction: [flat, 0., -height],
            moon_visibility: (1. - smoothstep(-0.25, 0.02, height)) * smoothstep(-0.05, 0.06, -height),
            moon_fraction: 0.5,
            ..Default::default()
        }
    }

    fn lit(sky: &Atmosphere) -> FrameUniform {
        let mut frame = FrameUniform::new();
        frame.update_sky(sky);
        Lighting::new(sky).apply(&mut frame, sky);
        frame
    }

    /// Tout ce qu'une surface reçoit, en un seul relevé.
    fn received(frame: &FrameUniform) -> Vec<f32> {
        let (sun, moon) = (frame.sun_direction[3], frame.sunlight[3]);
        let mut all: Vec<f32> = frame.ambient[..3].to_vec();
        all.extend(frame.sunlight[..3].iter().flat_map(|c| [c * sun, c * moon]));
        all.extend(glow(frame).map(|c| c * 0.07));
        all.push(frame.dusk[3]);
        all.extend(&frame.fog_color[..3]);
        all
    }

    /// À 19 h 40, le monde était éclairé en gris sous un ciel violet et orange.
    #[test]
    fn the_evening_lights_the_world_with_the_colours_of_its_sky() {
        let frame = lit(&evening(19.67));
        let [r, g, b, _] = frame.ambient;
        assert!(b > 1.4 * r && r >= 0.95 * g, "ambiance grise : {r} {g} {b}");
        let [r, g, b, _] = frame.sunlight;
        assert!(r > 1.4 * g && g > 1.4 * b, "soleil blanchi : {r} {g} {b}");
        // La teinte change, pas la quantité.
        let raw = evening(19.67);
        let level = luma(raw.ambient) * Lighting::new(&raw).ambient;
        assert!((luma([frame.ambient[0], frame.ambient[1], frame.ambient[2]]) / level - 1.).abs() < 0.01);
    }

    /// Un soleil éteint n'éclaire plus rien, et une fumée suit la clarté du ciel.
    #[test]
    fn the_setting_sun_lets_go_before_the_horizon() {
        assert_eq!(Lighting::new(&evening(18.0)).sun, 1.);
        assert!(Lighting::new(&evening(19.67)).sun < 0.65);
        assert!(Lighting::new(&evening(20.0)).sun < 0.1);
        assert_eq!(Lighting::new(&evening(20.3)).sun, 0.);
        // Clarté d'une fumée blanche : elle décroît de l'après-midi à la nuit, sans creux.
        let smoke = |hour: f32| {
            let frame = lit(&evening(hour));
            luma([frame.ambient[0], frame.ambient[1], frame.ambient[2]]) * frame.dusk[3]
        };
        assert!(smoke(19.67) < 0.55 * smoke(19.0), "{} contre {}", smoke(19.67), smoke(19.0));
        for i in 0..200 {
            let hour = 19.0 + i as f32 * 0.01;
            assert!(smoke(hour) > 0.95 * smoke(21.2), "plus sombre que la nuit à {hour}");
        }
    }

    #[test]
    fn dusk_moves_without_a_jump_and_leaves_day_and_night_alone() {
        let mut previous = received(&lit(&evening(18.0)));
        // Une image dure au plus une seconde de jeu ; on avance ici de trente-six.
        for i in 1..=350 {
            let hour = 18.0 + i as f32 * 0.01;
            let now = received(&lit(&evening(hour)));
            for (k, (a, b)) in previous.iter().zip(&now).enumerate() {
                assert!((a - b).abs() < 0.04, "saut de {a} à {b} à {hour} h, valeur {k}");
            }
            previous = now;
        }
        for hour in [17.0, 17.9, 21.1, 23.0] {
            let sky = evening(hour);
            let frame = lit(&sky);
            assert_eq!(frame.dusk, [0., 0., 0., 1.]);
            assert_eq!(frame.sunlight[..3], sky.sunlight);
            assert_eq!(frame.sun_direction[3], sky.daylight());
            let level = Lighting::new(&sky).ambient;
            assert_eq!(frame.ambient[..3], sky.ambient.map(|c| c * level));
        }
    }

    /// La même chose sur les couleurs du jeu, minute par minute, le soir et le matin.
    #[test]
    #[ignore = "lit l'installation du jeu"]
    fn installed_twilights_are_continuous() {
        let path = crate::vfs::installed_data().join(crate::DEFAULT_ESM);
        let esm = crate::formats::esm::load_groups(&path, Some(&[b"WRLD", b"CLMT", b"WTHR", b"GLOB"])).unwrap();
        let world = esm.worldspaces.iter().find(|w| w.editor_id == "WastelandNV").unwrap().form_id;
        let mut sky = crate::game::sky::Sky::new(&esm, world, (0., 1.));
        let mut at = |minute: usize| {
            sky.set_hour(minute as f32 / 60.);
            sky.atmosphere()
        };
        let mut previous = received(&lit(&at(0)));
        for minute in 1..=1440 {
            let raw = at(minute % 1440);
            let frame = lit(&raw);
            let now = received(&frame);
            for (k, (a, b)) in previous.iter().zip(&now).enumerate() {
                assert!((a - b).abs() < 0.05, "saut de {a} à {b} à la minute {minute}, valeur {k}");
            }
            previous = now;
            // De 8 h à 18 h et de 21 h à 5 h, rien n'a bougé.
            if (481..=1079).contains(&minute) || !(300..=1260).contains(&minute) {
                assert_eq!(frame.dusk, [0., 0., 0., 1.], "minute {minute}");
                assert_eq!(frame.sunlight[..3], raw.sunlight);
                assert_eq!(raw.sunbeam == raw.sunlight, (481..=1079).contains(&minute));
            }
        }
    }

    #[test]
    fn twilight_is_continuous_across_the_horizon() {
        let mut sky = Atmosphere {
            ambient: [0.65; 3],
            sunlight: [0.8; 3],
            ..Default::default()
        };
        let mut previous: Option<(f32, f32)> = None;
        for i in -400..=240 {
            sky.sun_direction[2] = i as f32 * 0.001;
            let light = Lighting::new(&sky);
            let gain = light.exposure(&sky);
            if let Some((night, prev_gain)) = previous {
                assert!((0.0..0.004).contains(&(night - light.night)));
                assert!((gain - prev_gain).abs() < 0.03);
            }
            previous = Some((light.night, gain));
        }
    }
}
