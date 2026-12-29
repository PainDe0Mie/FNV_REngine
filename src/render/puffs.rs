//! Les fumées et les flammes en volume.
//!
//! Le jeu peint les siennes sur des carrés qui font face à l'œil : une photo de volute par particule,
//! la même éclairée d'où qu'on la regarde. La simulation reste la sienne ([`super::particles`]) —
//! débit, vitesse, durée, dégradé —, seul le carré change de contenu : son shader suit le regard dans
//! une boule de fumée, déchirée par le même bruit que la poussière ([`super::dust`]), ombrée du côté
//! opposé au soleil, et arrêtée net par le décor. Voir `puffs.wgsl`.
//!
//! Un feu est l'inverse : onze photos de flammes superposées, qui grossissent et s'éteignent en une
//! demi-seconde. Des boules séparées y feraient une pâte. Il devient une seule langue, large comme le
//! foyer et haute comme le chemin de ses particules, donc une seule couche au lieu de onze.
//!
//! La fumée d'un baril ou d'une cheminée suit la même voie : trop peu de bouffées pour se toucher, elle
//! montait en boules de coton. Son panache est une colonne, dont chaque tranche a l'âge qu'aurait là une
//! particule du fichier : même vitesse, même vent, même débit. Ne restent en bouffées que les nuages.

use super::shaders::{InstanceRaw, MATERIAL_ADDITIVE, MATERIAL_PARTICLE, MATERIAL_UNLIT};
use crate::formats::nif::{EmitterShape, NifParticleSystem, ParticleColorCurve};

/// Le bit que les seize drapeaux bas laissaient libre : ce quad montre un volume.
pub(super) const VOLUME: u32 = 1 << 15;

/// Ce qu'un système montre, quand un volume le rend mieux que ses photos.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Volume {
    /// Couleur linéaire de la texture, et ce qu'elle arrête de lumière en son milieu.
    /// `glow` : elle luit au lieu d'attendre la lumière.
    Smoke { color: [f32; 3], opacity: f32, glow: bool },
    /// Largeur et hauteur du foyer, à l'échelle du fichier.
    Flame { wide: f32, tall: f32 },
    /// Une fumée qui monte de son foyer.
    Plume(Plume),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Plume {
    /// Départ et accélération d'une tranche, et le temps qu'elle vit.
    pub velocity: [f32; 3],
    pub gravity: [f32; 3],
    pub life: f32,
    /// De l'émetteur au foyer.
    pub foot: [f32; 3],
    /// Rayon au foyer et au sommet.
    pub narrow: f32,
    pub wide: f32,
    /// Ce que la colonne arrête de lumière, traversée à mi-hauteur.
    pub depth: f32,
    /// Couleur au foyer, et de combien elle s'éclaircit en montant.
    pub color: [f32; 3],
    pub pale: f32,
    /// Fin de l'apparition et début de la disparition, en parts de vie.
    pub fades: [f32; 2],
}

/// Éclat du cœur d'un feu, en parts de ce que l'œil prend pour du blanc à cette heure.
pub(super) const FLAME_GAIN: f32 = 1.1;
/// Ce qu'un rayon de foyer arrête de lumière.
pub(super) const FLAME_DEPTH: f32 = 2.2;

/// En dessous, une particule est une étincelle ou un filet : le carré suffit.
const SMALLEST: f32 = 20.0;

/// Le nuage de la Sierra Madre tue : le jeu le dessine sans l'éclairer pour qu'on le voie au fond
/// d'une ruelle sombre. Éclairé comme une fumée, il y disparaissait.
const TOXIC: &str = "nvdlc01toxiclcloud01";

/// Les fumées du jeu : moyennes linéaires de leurs textures, pesées par leur opacité, puis opacité
/// au milieu d'une vignette. Le reste — gouttes, débris, étincelles, sang — garde son image.
const SMOKES: [(&str, [f32; 3], f32); 11] = [
    ("fxdustsmoke01", [0.37, 0.37, 0.37], 0.75),
    ("fxsmokesub", [0.30, 0.30, 0.30], 0.75),
    ("fxsmokesmall", [0.33, 0.33, 0.33], 0.30),
    ("fxdustsub", [0.60, 0.59, 0.57], 0.30),
    ("fxwisps02", [0.57, 0.56, 0.53], 0.22),
    ("fxsmokewisps01", [0.53, 0.54, 0.53], 0.50),
    ("dustcloud01", [0.35, 0.34, 0.30], 0.25),
    ("explosiondust01", [0.41, 0.40, 0.35], 0.20),
    ("explosionsmoke01", [0.07, 0.07, 0.07], 0.60),
    (TOXIC, [0.07, 0.01, 0.01], 0.45),
    ("fogwallcloud", [0.49, 0.49, 0.49], 0.25),
];

pub(super) fn volume(system: &NifParticleSystem) -> Option<Volume> {
    let path = system.texture.as_ref()?.to_ascii_lowercase();
    let name = path.rsplit(['\\', '/']).next()?.trim_end_matches(".dds");
    if system.additive {
        // La seconde planche sert aux flammèches qui s'échappent, plus rapides ; seules les
        // appliques murales, à 21 unités par seconde, en font tout leur feu.
        let hearth = name == "fxflamesmallsub01" || name == "fxflamesmallsub02" && system.speed < 40.0;
        return hearth.then(|| flame(system));
    }
    let &(_, color, opacity) = SMOKES.iter().find(|(known, ..)| *known == name)?;
    if system.radius < SMALLEST {
        return None;
    }
    Some(plume(system, name, color, opacity).map_or(Volume::Smoke { color, opacity, glow: name == TOXIC }, Volume::Plume))
}

/// Ce que la vapeur de Helios One descend dans sa cheminée, à l'échelle de son modèle.
const CONDUIT: f32 = 160.0;

/// `None` pour un nuage qui flotte, un tourbillon, ou une fumée dont le jeu règle l'extinction.
fn plume(system: &NifParticleSystem, name: &str, color: [f32; 3], opacity: f32) -> Option<Plume> {
    let rate = system.birth_rate.filter(|_| system.motion.is_empty() && system.alpha.is_empty())?;
    let extent = match system.emitter {
        EmitterShape::Point => 0.0,
        EmitterShape::Box { width, height, .. } => 0.5 * width.max(height),
        EmitterShape::Sphere { radius } | EmitterShape::Cylinder { radius, .. } => radius,
    };
    let (sin, cos) = system.declination.sin_cos();
    let heading = [sin * system.planar_angle.cos(), sin * system.planar_angle.sin(), cos];
    let velocity: [f32; 3] =
        std::array::from_fn(|row| (0..3).map(|axis| system.rotation[row][axis] * heading[axis]).sum::<f32>() * system.speed);
    let life = system.life_span + 0.5 * system.life_span_variation.abs();
    let end: [f32; 3] = std::array::from_fn(|k| velocity[k] * life + 0.5 * system.gravity[k] * life * life);
    // L'inverse de la vitesse donne l'âge d'une tranche : elle ne doit ni s'arrêter ni redescendre.
    let still = velocity[2].min(velocity[2] + system.gravity[2] * life) < 1.0;
    if still || end[2] < 2.0 * (extent + system.radius) || end[2] < 0.8 * end[0].hypot(end[1]) {
        return None;
    }
    let curve = system.color_curve.map(linear);
    let (colors, fades) = match &curve {
        Some(curve) => (curve.colors, [curve.fade_in, curve.fade_out]),
        None => ([[1.0; 4]; 3], [0.0, 0.3]),
    };
    let light = |c: [f32; 4]| (0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]).max(0.01);
    let wide = extent + 0.85 * system.radius + 0.4 * system.speed * life * system.declination_variation.abs().min(1.0).sin();
    // Autant de bouffées que le regard en croisait dans le jeu, chacune à son opacité.
    let layers = rate * 1.4 * system.radius * life / end[2];
    let peak = colors.iter().map(|color| color[3]).fold(0.0, f32::max) * system.color[3] * opacity;
    let below = match system.emitter {
        EmitterShape::Box { depth, .. } => 0.5 * depth,
        EmitterShape::Cylinder { height, .. } => 0.5 * height,
        _ => 0.0,
    };
    let mut plume = Plume {
        velocity,
        gravity: system.gravity,
        life,
        foot: [0.0, 0.0, -below],
        narrow: 0.5 * extent + 0.08 * system.radius,
        wide,
        depth: (-layers * (1.0 - peak.min(0.95)).ln()).clamp(0.35, 3.5),
        color: std::array::from_fn(|k| color[k] * colors[0][k] * system.color[k]),
        pale: (light(colors[2]) / light(colors[0])).clamp(0.4, 12.0),
        fades,
    };
    // Les quatre vapeurs de Helios One naissent de 195 à 360 unités au-dessus de leur cheminée et à 45
    // de son axe, ce que de grosses images floues cachaient. L'origine du modèle, elle, est sur l'axe :
    // la colonne y revient, et part de l'intérieur du conduit, plus étroite que sa bouche.
    if matches!(system.emitter, EmitterShape::Cylinder { .. }) && name == "fxsmokesub" {
        plume.foot = [-system.origin[0], -system.origin[1], -below - CONDUIT];
        plume.life += CONDUIT / system.speed;
        plume.narrow = 0.28 * extent;
    }
    Some(plume)
}

impl Plume {
    /// Le même panache, posé dans le monde.
    pub(super) fn placed(self, turn: impl Fn([f32; 3]) -> [f32; 3], scale: f32) -> Self {
        Self {
            velocity: turn(self.velocity),
            gravity: turn(self.gravity),
            foot: turn(self.foot),
            narrow: self.narrow * scale,
            wide: self.wide * scale,
            ..self
        }
    }

    /// La sphère qui le contient, son foyer étant à l'origine.
    pub(super) fn sphere(&self) -> ([f32; 3], f32) {
        let end: [f32; 3] = std::array::from_fn(|k| self.velocity[k] * self.life + 0.5 * self.gravity[k] * self.life * self.life);
        let half = end.map(|v| 0.5 * v);
        (std::array::from_fn(|k| self.foot[k] + half[k]), half.iter().map(|v| v * v).sum::<f32>().sqrt() + 1.5 * self.wide)
    }

    pub(super) fn instance(&self, origin: [f32; 3], seed: f32, flags: u32) -> InstanceRaw {
        let (middle, half) = self.sphere();
        let [ax, ay, az] = self.gravity;
        let [vx, vy, vz] = self.velocity;
        let [x, y, z]: [f32; 3] = std::array::from_fn(|k| origin[k] + self.foot[k]);
        InstanceRaw {
            model_matrix: [
                [half, ax, ay, az],
                [vx, vy, vz, self.life],
                [x, y, z, self.pale],
                [origin[0] + middle[0], origin[1] + middle[1], origin[2] + middle[2], 1.0],
            ],
            alpha_threshold: self.depth,
            flags,
            tint: self.color.map(|v| (v.clamp(0.0, 1.0).sqrt() * 255.0).round() as u8).into_iter().chain([255]).collect::<Vec<_>>().try_into().unwrap(),
            uv_matrix: [self.narrow, self.wide, self.fades[0], self.fades[1]],
            uv_offset: [seed, 0.0],
            ..Default::default()
        }
    }
}

fn flame(system: &NifParticleSystem) -> Volume {
    let base = match system.emitter {
        EmitterShape::Point => 0.0,
        EmitterShape::Box { width, depth, .. } => 0.25 * (width + depth),
        EmitterShape::Sphere { radius } | EmitterShape::Cylinder { radius, .. } => radius,
    };
    let life = system.life_span + system.life_span_variation.abs();
    let climb = system.speed * life + 0.5 * system.gravity[2].max(0.0) * life * life;
    Volume::Flame { wide: 0.7 * base + 0.55 * system.radius, tall: climb + 1.7 * system.radius }
}

/// Le même dégradé, sa couleur en linéaire.
pub(super) fn linear(mut curve: ParticleColorCurve) -> ParticleColorCurve {
    for channel in curve.colors.iter_mut().flat_map(|color| &mut color[..3]) {
        *channel = super::camera::srgb_to_linear(*channel);
    }
    curve
}

impl Volume {
    pub(super) fn flags(self) -> u32 {
        VOLUME | MATERIAL_PARTICLE | match self {
            Self::Flame { .. } => MATERIAL_UNLIT | MATERIAL_ADDITIVE,
            Self::Smoke { glow: true, .. } => MATERIAL_UNLIT,
            _ => 0,
        }
    }
}

/// Un volume autour de `middle`, que le shader tourne vers l'œil. `anchor` est le centre d'une bouffée
/// ou le pied d'un feu ; `extra`, l'âge ou la hauteur, puis la graine.
pub(super) fn quad(middle: [f32; 3], half: f32, anchor: [f32; 3], radius: f32, extra: [f32; 2], tint: [u8; 4], flags: u32) -> InstanceRaw {
    let point = |p: [f32; 3], w| [p[0], p[1], p[2], w];
    InstanceRaw {
        model_matrix: [[half, 0.0, 0.0, 0.0], [0.0; 4], point(anchor, 0.0), point(middle, 1.0)],
        alpha_threshold: radius,
        flags,
        tint,
        uv_offset: extra,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::super::particles::{ParticleSystem, tests::sample_system};
    use super::*;

    fn chimney() -> NifParticleSystem {
        NifParticleSystem {
            texture: Some("textures\\effects\\FXDustSub.dds".into()),
            additive: false,
            birth_rate: Some(20.0),
            emitter: EmitterShape::Cylinder { radius: 50.0, height: 80.0 },
            radius: 60.0,
            speed: 300.0,
            ..sample_system()
        }
    }

    #[test]
    fn rising_smoke_is_one_column_and_a_cloud_stays_puffs() {
        let Some(Volume::Plume(plume)) = volume(&chimney()) else { panic!("une cheminée fait un panache") };
        assert_eq!(plume.velocity, [0.0, 0.0, 300.0]);
        // La colonne part du bas de l'émetteur, plus étroite qu'à son sommet.
        assert_eq!(plume.foot, [0.0, 0.0, -40.0]);
        assert!(plume.narrow < plume.wide);
        // Trop lente pour monter, elle n'est qu'un nuage.
        let slow = NifParticleSystem { speed: 20.0, ..chimney() };
        assert!(matches!(volume(&slow), Some(Volume::Smoke { .. })));
        // Une texture qui n'est ni feu ni fumée garde ses images.
        let sparks = NifParticleSystem { texture: Some("textures\\effects\\sparks.dds".into()), ..chimney() };
        assert_eq!(volume(&sparks), None);
    }

    /// Une fumée que le vent rabat au sol n'a pas d'âge par hauteur : le shader diviserait par zéro.
    #[test]
    fn a_smoke_that_falls_back_is_never_a_column() {
        for pull in [-150.0, -300.0, -1000.0] {
            let heavy = NifParticleSystem { gravity: [0.0, 0.0, pull], ..chimney() };
            assert!(matches!(volume(&heavy), Some(Volume::Smoke { .. })), "{pull}");
        }
    }

    #[test]
    fn a_column_holds_in_its_sphere_and_takes_one_quad() {
        let turn = super::super::shaders::create_instance_raw([500.0, 0.0, 100.0], [0.0, 0.0, 0.8], 2.0, 0.0, 0).model_matrix;
        let mut system = ParticleSystem::instantiate(&chimney(), &turn);
        assert_eq!(system.capacity(), 1);
        system.settle();
        let Some(Volume::Plume(plume)) = volume(&chimney()) else { panic!() };
        let plume = plume.placed(|v| super::super::particles::transform_direction(&turn, v), 2.0);
        let (middle, radius) = plume.sphere();
        for part in [0.0, 0.25, 0.5, 0.75, 1.0] {
            let t = part * plume.life;
            let at: [f32; 3] = std::array::from_fn(|k| plume.velocity[k] * t + 0.5 * plume.gravity[k] * t * t);
            let away = (0..3).map(|k| (plume.foot[k] + at[k] - middle[k]).powi(2)).sum::<f32>().sqrt();
            assert!(away + plume.wide <= radius + 1.0, "{part} : {away} + {} > {radius}", plume.wide);
        }
        assert!(plume.life > 0.0 && plume.depth.is_finite());
    }

    #[test]
    #[ignore = "lit l'installation du jeu"]
    fn the_fires_and_chimneys_of_the_game_are_volumes() {
        let vfs = crate::vfs::VirtualFileSystem::mount(crate::vfs::installed_data()).unwrap();
        let volumes = |path: &str| {
            let model = crate::formats::nif::parse(&vfs.read(path).unwrap()).unwrap();
            model.particle_systems.iter().filter_map(volume).collect::<Vec<_>>()
        };
        let steam = volumes("meshes\\effects\\fxhelios_steam.nif");
        // Posée comme la plus haute des quatre, elle part sous la bouche de sa cheminée, à 7 805, et
        // assez près de son axe pour ne pas en traverser le bord, à 190 de là.
        let [Volume::Plume(plume)] = steam[..] else { panic!("{steam:?}") };
        let place = super::super::shaders::create_instance_raw([21125.77, -5143.61, 8285.7], [0.0, 0.0, 6.08], 2.4, 0.0, 0);
        let model = crate::formats::nif::parse(&vfs.read("meshes\\effects\\fxhelios_steam.nif").unwrap()).unwrap();
        let born = super::super::world::transform_point(&place.model_matrix, model.particle_systems[0].origin);
        let plume = plume.placed(|v| super::super::particles::transform_direction(&place.model_matrix, v), 2.4);
        assert!((7600.0..7805.0).contains(&(born[2] + plume.foot[2])), "{born:?} {plume:?}");
        let aside = (born[0] + plume.foot[0] - 21122.0).hypot(born[1] + plume.foot[1] + 5137.0);
        assert!(aside + plume.narrow < 190.0, "{aside} {plume:?}");
        let tires = volumes("meshes\\effects\\nv\\fxtiresmoke.nif");
        assert!(tires.iter().any(|v| matches!(v, Volume::Plume(_))), "{tires:?}");
        let fire = volumes("meshes\\mps\\mpsfiresmall01.nif");
        assert!(fire.iter().any(|v| matches!(v, Volume::Flame { .. })), "{fire:?}");
    }
}
