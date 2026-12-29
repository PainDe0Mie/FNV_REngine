//! Caméra libre, matrices, et extraction du frustum pour le culling.
//!
//! Les matrices sont écrites à la main plutôt que via `glam`/`cgmath` : c'est peu de code, et
//! le format mémoire (`[f32; 16]`, colonne par colonne) est exactement celui qu'attend
//! `mat4x4<f32>` en WGSL, donc l'envoi au GPU se fait sans conversion.

use crate::formats::esm;

/// Angle par unité de déplacement brut quand aucun réglage ne vient de l'INI.
pub const MOUSE_SENSITIVITY: f32 = 0.0025;

/// Matrice 4x4 stockée en colonnes (compatible WGSL).
pub type Mat4 = [f32; 16];

fn vec3_sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

pub fn vec3_dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

pub fn vec3_cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

pub fn vec3_normalize(a: [f32; 3]) -> [f32; 3] {
    let len = vec3_dot(a, a).sqrt();
    if len < 1e-6 {
        return [0.0, 0.0, 1.0];
    }
    [a[0] / len, a[1] / len, a[2] / len]
}

pub fn mat4_identity() -> Mat4 {
    [
        1.0, 0.0, 0.0, 0.0, //
        0.0, 1.0, 0.0, 0.0, //
        0.0, 0.0, 1.0, 0.0, //
        0.0, 0.0, 0.0, 1.0,
    ]
}

/// Produit `a * b` (b appliqué en premier).
pub fn mat4_mul(a: &Mat4, b: &Mat4) -> Mat4 {
    let mut out = [0.0f32; 16];
    for col in 0..4 {
        for row in 0..4 {
            let mut sum = 0.0;
            for k in 0..4 {
                sum += a[k * 4 + row] * b[col * 4 + k];
            }
            out[col * 4 + row] = sum;
        }
    }
    out
}

/// Matrice de vue « look-at », repère droit.
pub fn look_at_rh(eye: [f32; 3], target: [f32; 3], up: [f32; 3]) -> Mat4 {
    let forward = vec3_normalize(vec3_sub(target, eye));
    let right = vec3_normalize(vec3_cross(forward, up));
    let cam_up = vec3_cross(right, forward);

    [
        right[0], cam_up[0], -forward[0], 0.0,
        right[1], cam_up[1], -forward[1], 0.0,
        right[2], cam_up[2], -forward[2], 0.0,
        -vec3_dot(right, eye), -vec3_dot(cam_up, eye), vec3_dot(forward, eye), 1.0,
    ]
}

/// Projection perspective, repère droit, profondeur 0..1 (convention Vulkan/DX/WebGPU, pas
/// celle d'OpenGL qui va de -1 à 1).
pub fn perspective_rh(fovy_radians: f32, aspect: f32, znear: f32, zfar: f32) -> Mat4 {
    let f = 1.0 / (fovy_radians * 0.5).tan();
    let a = zfar / (znear - zfar);
    let b = znear * zfar / (znear - zfar);
    [
        f / aspect, 0.0, 0.0, 0.0, //
        0.0, f, 0.0, 0.0, //
        0.0, 0.0, a, -1.0, //
        0.0, 0.0, b, 0.0,
    ]
}

/// Projection orthographique, repère droit, profondeur 0..1.
///
/// C'est celle d'une source à l'infini : le soleil est à cent cinquante millions de kilomètres,
/// ses rayons arrivent parallèles, et une perspective donnerait des ombres qui divergent depuis
/// un point. La boîte est centrée en x et en y — l'appelant place déjà l'œil de la lumière sur
/// l'axe de ce qu'il veut couvrir — et `near`/`far` sont des **distances** devant l'œil, comme
/// pour `perspective_rh`.
pub fn orthographic_rh(half_width: f32, half_height: f32, near: f32, far: f32) -> Mat4 {
    let depth = (far - near).max(1e-6);
    [
        1.0 / half_width.max(1e-6), 0.0, 0.0, 0.0, //
        0.0, 1.0 / half_height.max(1e-6), 0.0, 0.0, //
        0.0, 0.0, -1.0 / depth, 0.0, //
        0.0, 0.0, -near / depth, 1.0,
    ]
}

/// Convertit une composante sRGB en linéaire.
///
/// Les couleurs du plugin sont écrites telles qu'un artiste les a vues à l'écran, donc en sRGB.
/// La cible de rendu, elle, est déclarée sRGB : le GPU ré-encode ce que le shader écrit. Sans
/// cette conversion à l'entrée, chaque couleur du ciel serait encodée deux fois et ressortirait
/// délavée.
pub(super) fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.040_45 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn linear3(c: [f32; 3], w: f32) -> [f32; 4] {
    [srgb_to_linear(c[0]), srgb_to_linear(c[1]), srgb_to_linear(c[2]), w]
}

/// Constantes valables pour toute une image : la caméra, et l'état du ciel.
///
/// Les deux voyagent ensemble parce qu'ils sont liés — le brouillard se fond dans l'horizon, la
/// lumière vient du soleil dont le ciel montre le disque — et parce que le shader de ciel et
/// celui des modèles ont ainsi le même unique bind group.
///
/// L'alignement std140 impose des `vec4` : chaque quatrième composante loge donc un scalaire qui
/// aurait sinon coûté seize octets à lui seul.
#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct FrameUniform {
    pub view_proj: Mat4,
    /// xyz = position de l'œil, w = temps écoulé en secondes (anime la poussière).
    pub camera_pos: [f32; 4],
    /// Axes de l'écran en coordonnées monde, d'où le shader de ciel tire son rayon de vue.
    /// w = tangente du demi-champ vertical, et rapport d'aspect.
    pub camera_right: [f32; 4],
    pub camera_up: [f32; 4],
    /// xyz = direction de vue, w = aperçu de la circulation (-1 = état individuel).
    pub camera_forward: [f32; 4],
    /// xyz = direction **vers** le soleil, w = force de ses rayons (0 la nuit, 1 en plein jour).
    pub sun_direction: [f32; 4],
    /// Couleur du zénith, w = visibilité des étoiles.
    pub sky_upper: [f32; 4],
    /// Couleur à mi-hauteur, w = intensité du halo solaire.
    pub sky_lower: [f32; 4],
    /// Couleur de la bande d'horizon, w = progression de la nuit extérieure.
    pub horizon: [f32; 4],
    /// Couleur du disque solaire, w = fraction de jour, qui allume les réverbères.
    pub sun_disc: [f32; 4],
    /// Teinte du brouillard, w = exposant qui courbe sa montée (`WTHR.FNAM`).
    pub fog_color: [f32; 4],
    /// Lumière diffusée au loin en plein jour, w = extérieur.
    pub haze: [f32; 4],
    /// Couleur de la directionnelle, w = contribution de la lune à l'éclairage.
    pub sunlight: [f32; 4],
    /// Couleur d'ambiance, w = pupilles (−1 arrêt, 0 auto, sinon diamètre relatif).
    pub ambient: [f32; 4],
    /// x = début du brouillard, y = fin, z = intensité (0 = désactivé),
    /// w = hauteur caractéristique de décroissance de la densité.
    pub fog_params: [f32; 4],
    /// x = plan proche, y = plan lointain — de quoi relinéariser le tampon de profondeur, que
    /// les passes d'après-rendu lisent comme une texture. z = force de l'occlusion ambiante
    /// (0 = éteinte), w > 0 = afficher l'occlusion seule.
    pub view_params: [f32; 4],
    /// x = exposition appliquée avant la courbe filmique, y = force du bloom, z = seuil
    /// au-dessus duquel une couleur déborde, w = largeur du coude sous ce seuil.
    pub tonemap: [f32; 4],
    /// xy = direction horizontale du vent, z = amplitude en unités du jeu, w inutilisé.
    pub wind: [f32; 4],
    /// Monde -> carte d'ombre, une matrice par cascade. Le résultat est directement
    /// `(u, v, profondeur)`, prêt pour la comparaison : le repli de `[-1, 1]` vers `[0, 1]` est
    /// déjà dans la matrice, ce qui épargne au shader d'éclairage trois opérations par pixel.
    pub shadow_matrix: [Mat4; super::shadow::CASCADES],
    /// xyz = direction **vers** l'astre qui projette les ombres, w = leur force (0 = éteintes).
    pub shadow_light: [f32; 4],
    /// Distance de vue jusqu'où chaque cascade règne, dans l'ordre. À la dernière, les ombres ont
    /// fini de s'éteindre.
    pub shadow_splits: [f32; super::shadow::CASCADES],
    /// Côté monde d'un texel de chaque cascade — ce qui dimensionne le décalage de normale.
    pub shadow_texels: [f32; super::shadow::CASCADES],
    /// Une entrée par couche de nuages : rgb = teinte, w = vitesse de défilement.
    pub cloud_layers: [[f32; 4]; esm::cloud_layer::COUNT],
    /// xyz = direction **vers** la lune, w = sa visibilité (0 le jour).
    pub moon: [f32; 4],
    /// x = nombre de lumières locales, y = normales, z = reflets, w = qualité de peau.
    pub light_count: [f32; 4],
    /// xyz = position monde de la lumière, w = sa portée en unités.
    pub light_position: [[f32; 4]; MAX_LIGHTS],
    /// rgb = couleur déjà multipliée par son intensité, w = exposant d'atténuation.
    pub light_color: [[f32; 4]; MAX_LIGHTS],
    /// Une valeur par lumière, quatre par vecteur : 0 = sans ombre, sinon le rang de sa carte plus
    /// un, et le poids de l'ombre dans la partie fractionnaire. Voir `render::lamps`.
    pub lamp_shadow: [[f32; 4]; MAX_LIGHTS / 4],
    /// Teinte de la colonne d'eau, puis cote, début et coefficient de brume.
    pub water: [[f32; 4]; 3],
    /// La vue par les fenêtres. x = rapport des deux expositions, ou −1 dans la vue elle-même ;
    /// y = ouverture des vitres des façades, de 0 à 1. Dans la vue elle-même, yzw = la couleur
    /// du jour derrière les fenêtres du fond. Voir `render::windows`.
    pub opening: [f32; 4],
    /// Direction vers l'astre et force de l'ombre des nuages ; décalage de celle-ci, fondu des deux
    /// cartes, 1 s'il y en a ; ce dont chacune a bougé ; leurs rangs. Voir `render::clouds`.
    pub clouds: [[f32; 4]; 4],
    /// x = force des creux des surfaces, voir `render::relief`.
    pub relief: [f32; 4],
    /// Les effets d'image des scripts : `[flou, vision double, flou radial, 1 s'il y en a]`, la
    /// teinte, le voile, puis `[saturation, contraste, luminosité, pivot du contraste]`. Voir [`Self::set_grade`].
    pub grade: [[f32; 4]; 4],
    /// x = réponse des matières (0 = celle d'avant : diffus seul et reflet uniforme), y > 0 s'il y a
    /// de la poussière en volume à composer.
    pub materials: [f32; 4],
    /// x = intensité du flou derrière le verre de pause ; y = finesse de lecture des textures sous
    /// l'anticrénelage temporel, z = 1 si l'image est déjà accentuée. Voir `render::temporal`.
    pub menu: [f32; 4],
    /// Projection et rotation de cette image, l'œil à l'origine et sans décalage.
    pub around: Mat4,
    /// Celles de l'image d'avant, pour un point donné relativement à l'œil d'aujourd'hui.
    pub past: Mat4,
    /// xy = décalage de l'image en coordonnées normalisées, z = l'heure de l'image d'avant,
    /// w = 0 sans anticrénelage temporel, 1 sans passé utilisable, 2 avec. Voir `render::temporal`.
    pub temporal: [f32; 4],
    /// x = rang de l'image dans la suite des décalages, y = force de l'air éclairé, z = fenêtres au
    /// soleil, w = portée de l'air éclairé.
    pub phase: [f32; 4],
    /// Première sonde de la grille fine et leur écart, puis de la grille large ; x = sondes en
    /// service. Voir `render::bounce`.
    pub probes: [[f32; 4]; 3],
    /// Couleur et direction du soleil qui entre dans la pièce, puis trois lignes par fenêtre.
    pub panes: [[f32; 4]; 2 + 3 * super::bounce::PANES],
    /// Lueur du couchant, nulle en plein jour, la nuit et sous un toit ; w = clarté du ciel visible
    /// rapportée à l'ambiance, 1 le jour. Voir `render::night`.
    pub dusk: [f32; 4],
    /// La porte ouverte sur un autre lieu, relativement à l'œil : sa normale et de combien on est devant ;
    /// son grand axe et de combien on est à côté ; sa demi-largeur, son seuil, son linteau, et l'épaisseur
    /// du mur à effacer. Nulle sans elle. Voir `render::doorway`.
    pub door: [[f32; 4]; 4],
    /// x = ouvertures qui éclairent d'un autre lieu, y = lampes vues par elles. Voir `render::spill`.
    pub spill_count: [f32; 4],
    /// Trois lignes par ouverture : son milieu et sa portée ; sa normale et sa demi-largeur ; sa lueur et sa
    /// demi-hauteur.
    pub spill_rects: [[f32; 4]; 3 * super::spill::RECTS],
    /// Deux lignes par lampe : sa place et jusqu'où elle va derrière l'ouverture ; sa couleur, puis le rang de
    /// l'ouverture et son atténuation. Et la portée de chacune.
    pub spill_beams: [[f32; 4]; 2 * super::spill::BEAMS],
    pub spill_radii: [[f32; 4]; super::spill::BEAMS.div_ceil(4)],
}

/// Nombre de lumières locales que le shader évalue par fragment.
///
/// Mesuré sur le plugin : le worldspace de la Mojave n'en compte que 305 en tout, et jamais plus
/// de quatorze à moins de 4 096 unités d'un même point — le pire cas étant le camping de Novac.
/// Trente-deux laisse donc de la marge pour les mods sans jamais rien tronquer du jeu d'origine,
/// pour mille quarante octets d'uniforme et une boucle qui s'arrête au compte réel.
pub const MAX_LIGHTS: usize = 32;

/// Une lumière locale prête à être envoyée au shader.
#[derive(Debug, Clone, Copy)]
pub struct SceneLight {
    pub position: [f32; 3],
    /// Portée, `LIGH.radius` corrigé du `XRDS` de la référence.
    pub radius: f32,
    /// Couleur linéaire, intensité (`FNAM`) comprise.
    pub color: [f32; 3],
    pub falloff: f32,
    /// Amplitude du vacillement, et sa vitesse en cycles par seconde. `0` pour une lumière fixe.
    pub flicker: f32,
    pub flicker_speed: f32,
    /// Décalage de phase, tiré de la position : deux feux de camp voisins ne doivent pas
    /// vaciller à l'unisson.
    pub phase: f32,
    /// La référence qui la pose, qu'un script peut éteindre.
    pub form: u32,
}

impl SceneLight {
    /// Intensité relative à l'instant `time`, vacillement compris.
    ///
    /// Le vacillement d'un feu n'est pas une sinusoïde : deux ondes de périodes incommensurables
    /// suffisent à en casser la régularité, et c'est ce qu'il faut pour qu'un bidon en flammes ne
    /// clignote pas comme un stroboscope.
    fn intensity(&self, time: f32) -> f32 {
        if self.flicker <= 0.0 {
            return 1.0;
        }
        let t = time * self.flicker_speed + self.phase;
        let wave = (t * std::f32::consts::TAU).sin() * 0.6 + (t * 2.7 * std::f32::consts::TAU).sin() * 0.4;
        (1.0 + wave * self.flicker).max(0.0)
    }
}

impl FrameUniform {
    pub fn new() -> Self {
        Self {
            view_proj: mat4_identity(),
            camera_pos: [0.0; 4],
            camera_right: [1.0, 0.0, 0.0, 1.0],
            camera_up: [0.0, 0.0, 1.0, 1.0],
            camera_forward: [1.0, 0.0, 0.0, 0.0],
            sun_direction: [0.0, 0.0, 1.0, 1.0],
            sky_upper: [0.0; 4],
            sky_lower: [0.0; 4],
            horizon: [0.0; 4],
            sun_disc: [0.0; 4],
            fog_color: [0.0; 4],
            haze: [0.0; 4],
            sunlight: [1.0, 1.0, 1.0, 0.0],
            ambient: [0.3, 0.3, 0.3, 0.0],
            fog_params: [0.0; 4],
            view_params: [1.0, 1000.0, 1.0, 0.0],
            tonemap: [1.0, 0.0, 1.0, 0.5],
            wind: [1.0, 0.0, 0.0, 0.0],
            shadow_matrix: [mat4_identity(); super::shadow::CASCADES],
            shadow_light: [0.0, 0.0, 1.0, 0.0],
            shadow_splits: [0.0; 4],
            shadow_texels: [1.0; 4],
            cloud_layers: [[0.0; 4]; esm::cloud_layer::COUNT],
            moon: [0.0, 0.0, -1.0, 0.0],
            light_count: [0.0; 4],
            light_position: [[0.0; 4]; MAX_LIGHTS],
            light_color: [[0.0; 4]; MAX_LIGHTS],
            lamp_shadow: [[0.0; 4]; MAX_LIGHTS / 4],
            water: [[0.0; 4]; 3],
            opening: [0.0; 4],
            clouds: [[0.0; 4]; 4],
            relief: [0.0; 4],
            grade: [[0.0; 4]; 4],
            materials: [1.0, 0.0, 0.0, 0.0],
            menu: [0.0; 4],
            around: mat4_identity(),
            past: mat4_identity(),
            temporal: [0.0; 4],
            phase: [0.0; 4],
            probes: [[0.0; 4]; 3],
            panes: [[0.0; 4]; 2 + 3 * super::bounce::PANES],
            dusk: [0.0, 0.0, 0.0, 1.0],
            door: [[0.0; 4]; 4],
            spill_count: [0.0; 4],
            spill_rects: [[0.0; 4]; 3 * super::spill::RECTS],
            spill_beams: [[0.0; 4]; 2 * super::spill::BEAMS],
            spill_radii: [[0.0; 4]; super::spill::BEAMS.div_ceil(4)],
        }
    }

    /// Reporte un effet d'image. L'exposition et le halo se règlent en amont, dans l'uniforme de
    /// développement ; le reste se fait sur l'image développée.
    ///
    /// Le flou du jeu va de 0 à 5. Un rayon de 5 couvre ici 2,5 % de la hauteur, soit 27 pixels en
    /// 1080p : on devine une silhouette au pied du lit, on ne lit pas un visage.
    ///
    /// L'éclat est modéré. Le jeu bornait la luminance avant de l'écrire dans une image à 8 bits ;
    /// ici rien ne la borne, et l'effort pour se redresser — luminosité × 2,7, contraste × 2,
    /// luminance × 2, halo × 3, tout ensemble — blanchissait l'écran pendant quatre secondes.
    ///
    /// L'étalonnage de la pièce passe tel quel : il tient déjà entre 0,8 et 1,2, et l'effet d'un
    /// script se pose par-dessus.
    pub fn set_grade(&mut self, grade: &esm::image::Grade, look: Option<&esm::image::Look>) {
        if grade.is_plain() && look.is_none() {
            return;
        }
        let look = look.copied().unwrap_or(esm::image::Look {
            saturation: 1.0, middle: 0.3, contrast: 1.0, brightness: 1.0, tint: [1.0, 1.0, 1.0, 0.0],
        });
        let ease = |value: f32, part: f32| if value > 1.0 { 1.0 + (value - 1.0) * part } else { value.max(0.0) };
        self.tonemap[0] *= ease(grade.exposure, 0.3);
        self.tonemap[1] *= ease(grade.glow, 0.5);
        self.grade = [
            [grade.blur.max(0.0) * 0.005, grade.double, grade.radial.max(0.0), 1.0],
            esm::image::over(look.tint, grade.tint),
            grade.fade,
            [
                grade.saturation * look.saturation,
                ease(grade.contrast, 0.25) * look.contrast,
                ease(grade.brightness, 0.35) * look.brightness,
                look.middle,
            ],
        ];
    }

    /// Retient les lumières qui comptent pour cette image et les range dans l'uniforme.
    ///
    /// Le critère n'est pas « la caméra est-elle dans la sphère » — une lampe qu'on regarde de
    /// loin éclaire toujours le mur sous elle — mais **de combien on est en dehors de sa
    /// portée**. Les lumières dans lesquelles on se tient viennent donc en premier, ex æquo à
    /// zéro, puis les autres par distance croissante à leur bord.
    ///
    /// Au-delà d'une portée de vue, une flaque de lumière de deux cents unités ne couvre plus un
    /// pixel : la garder ne ferait que voler une place à une lumière proche.
    pub fn update_lights(&mut self, lights: &[SceneLight], eye: [f32; 3], time: f32) {
        /// Distance au-delà de laquelle une lumière locale ne vaut plus une place, en unités.
        /// Douze cellules : bien plus loin que la portée de la plus grande lumière du jeu.
        const VIEW_REACH: f32 = 12.0 * crate::formats::esm::CELL_SIZE;

        let mut nearby: Vec<(f32, &SceneLight)> = lights
            .iter()
            .filter_map(|light| {
                let d2: f32 = (0..3).map(|a| (light.position[a] - eye[a]).powi(2)).sum();
                let outside = (d2.sqrt() - light.radius).max(0.0);
                (outside < VIEW_REACH).then_some((outside, light))
            })
            .collect();
        nearby.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        nearby.truncate(MAX_LIGHTS);

        for (slot, (_, light)) in nearby.iter().enumerate() {
            let intensity = light.intensity(time);
            self.light_position[slot] =
                [light.position[0], light.position[1], light.position[2], light.radius];
            self.light_color[slot] = [
                light.color[0] * intensity,
                light.color[1] * intensity,
                light.color[2] * intensity,
                light.falloff,
            ];
        }
        self.light_count[0] = nearby.len() as f32;
    }

    /// Recopie la caméra : matrices, position, et les axes dont le ciel a besoin.
    pub fn update_camera(&mut self, camera: &Camera, time: f32) {
        let (right, up) = camera.screen_axes();
        let forward = camera.forward();

        self.view_proj = camera.build_view_projection_matrix();
        self.camera_pos = [camera.position[0], camera.position[1], camera.position[2], time];
        self.camera_right = [right[0], right[1], right[2], (camera.fovy * 0.5).tan()];
        self.camera_up = [up[0], up[1], up[2], camera.aspect.max(0.01)];
        self.camera_forward = [forward[0], forward[1], forward[2], 0.0];
        self.fog_params = [camera.fog_start, camera.fog_end, camera.fog_density, camera.fog_height];
        // La force de l'occlusion, elle, n'appartient pas à la caméra : `Renderer` l'écrit
        // par-dessus. On ne touche donc qu'aux deux plans.
        self.view_params[0] = camera.znear;
        self.view_params[1] = camera.zfar;
    }

    /// Recopie l'état du ciel.
    ///
    /// Les couleurs qui finissent **à l'écran** — ciel, horizon, brouillard, disque solaire —
    /// passent en linéaire, sans quoi la cible sRGB les encoderait une seconde fois. Celles qui
    /// servent de **facteur d'éclairage** — la directionnelle et l'ambiante — restent telles
    /// quelles : les artistes du jeu les ont réglées en regardant un moteur qui multiplie en
    /// espace gamma, et les linéariser saturerait chaque ombre de violet et chaque midi d'orange.
    pub fn update_sky(&mut self, sky: &crate::game::sky::Atmosphere) {
        self.sun_direction = [
            sky.sun_direction[0],
            sky.sun_direction[1],
            sky.sun_direction[2],
            sky.daylight(),
        ];
        self.sky_upper = linear3(sky.sky_upper, sky.stars);
        self.sky_lower = linear3(sky.sky_lower, sky.glare);
        self.horizon = linear3(sky.horizon, 0.0);
        self.sun_disc = linear3(sky.sun_disc, sky.lamps);
        self.fog_color = linear3(sky.fog, sky.fog_power);
        // Le WTHR clair donne un horizon presque blanc (221, 233, 236)
        // et un brouillard bleu. En plein désert, la poussière renvoie aussi
        // la lumière chaude du sol. Les brumes courtes gardent leur teinte.
        let clear = ((sky.fog_range.1 - 40_000.0) / 120_000.0).clamp(0.0, 1.0);
        self.haze[3] = f32::from(sky.key.is_none());
        let dust = self.haze[3] * clear * clear * (3.0 - 2.0 * clear);
        for (i, albedo) in [0.255, 0.18, 0.125].into_iter().enumerate() {
            let fog = self.fog_color[i];
            let sand = self.horizon[i] * sky.sunlight[i] * albedo + fog * 0.23;
            self.haze[i] = fog + dust * (sand - fog);
        }
        self.sunlight = [sky.sunlight[0], sky.sunlight[1], sky.sunlight[2], 0.0];
        self.ambient = [sky.ambient[0], sky.ambient[1], sky.ambient[2], 0.0];
        self.cloud_layers =
            std::array::from_fn(|i| linear3(sky.clouds[i].color, sky.clouds[i].speed));
        self.moon = [
            sky.moon_direction[0],
            sky.moon_direction[1],
            sky.moon_direction[2],
            sky.moon_visibility,
        ];
    }
}

impl Default for FrameUniform {
    fn default() -> Self {
        Self::new()
    }
}

/// Les lots d'un bloc de terrain partagent leur distance de bascule, mais chaque
/// maillage a sa propre boîte en coordonnées monde. Garder ce qui peut toucher
/// l'écran, y compris si aucun des huit coins ne se trouve dans l'image.
pub(super) fn ground_in_view(m: &Mat4, [lo, hi]: [[f32; 3]; 2], margin: f32) -> bool {
    // Pour chaque plan, le coin le plus favorable se lit aux signes des coefficients.
    // Ne jamais diviser par w : la boîte peut enjamber le plan de l'œil.
    let reaches = |row: usize, side: f32| {
        let width = if row == 3 { 0.0 } else { 1.0 + margin };
        let (mut high, mut scale) = (0.0, 1.0);
        for i in 0..4 {
            let (x, y) = if i == 3 { (1.0, 1.0) } else { (lo[i], hi[i]) };
            let (a, b) = (side * m[4 * i + row], width * m[4 * i + 3]);
            high += (a + b) * if a + b < 0.0 { x } else { y };
            // Marge d'arrondi avant les éventuelles compensations, loin de l'origine.
            scale += (a.abs() + b.abs()) * x.abs().max(y.abs());
        }
        !(high < -32.0 * f32::EPSILON * scale)
    };
    reaches(3, 1.0) && (0..2).all(|row| reaches(row, 1.0) && reaches(row, -1.0))
}

/// Les six plans du frustum, en coordonnées monde. Sert au culling par instance.
#[derive(Debug, Clone, Copy)]
pub struct Frustum {
    /// Chaque plan est `(a, b, c, d)` normalisé ; un point est du bon côté si
    /// `a*x + b*y + c*z + d >= 0`.
    planes: [[f32; 4]; 6],
}

impl Frustum {
    /// Extraction de Gribb-Hartmann : les plans se lisent directement dans les lignes de la
    /// matrice view-projection, sans jamais l'inverser.
    pub fn from_view_projection(m: &Mat4) -> Self {
        // `m` est en colonnes : l'élément (ligne r, colonne c) est à l'indice c*4 + r.
        let row = |r: usize| [m[r], m[4 + r], m[8 + r], m[12 + r]];
        let (r0, r1, r2, r3) = (row(0), row(1), row(2), row(3));

        let combine = |a: [f32; 4], b: [f32; 4], add: bool| {
            let s = if add { 1.0 } else { -1.0 };
            normalize_plane([
                a[0] * s + b[0],
                a[1] * s + b[1],
                a[2] * s + b[2],
                a[3] * s + b[3],
            ])
        };

        Self {
            planes: [
                combine(r0, r3, true),   // gauche
                combine(r0, r3, false),  // droite
                combine(r1, r3, true),   // bas
                combine(r1, r3, false),  // haut
                normalize_plane(r2),     // proche (profondeur 0..1 : le plan est la ligne 2 seule)
                combine(r2, r3, false),  // lointain
            ],
        }
    }

    /// `true` si la sphère est au moins partiellement visible.
    pub fn intersects_sphere(&self, center: [f32; 3], radius: f32) -> bool {
        self.planes.iter().all(|p| {
            p[0] * center[0] + p[1] * center[1] + p[2] * center[2] + p[3] >= -radius
        })
    }

    /// `true` si la sphère est **entièrement** à l'intérieur du frustum.
    ///
    /// C'est le test qui autorise à traiter une grappe d'instances en bloc : quand sa sphère
    /// englobante ne touche aucun plan, aucune de ses instances ne peut être écartée, et il n'y
    /// a plus rien à décider une par une.
    pub fn contains_sphere(&self, center: [f32; 3], radius: f32) -> bool {
        self.planes.iter().all(|p| {
            p[0] * center[0] + p[1] * center[1] + p[2] * center[2] + p[3] >= radius
        })
    }
}

fn normalize_plane(p: [f32; 4]) -> [f32; 4] {
    let len = (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt();
    if len < 1e-9 {
        return p;
    }
    [p[0] / len, p[1] / len, p[2] / len, p[3] / len]
}

/// Caméra libre façon spectateur : position + yaw/pitch, déplacement clavier, orientation
/// souris. Pas de collision — c'est du vol libre, pas une marche au sol.
#[derive(Clone)]
pub struct Camera {
    pub position: [f32; 3],
    pub yaw: f32,
    pub pitch: f32,
    pub up: [f32; 3],
    pub aspect: f32,
    pub fovy: f32,
    pub znear: f32,
    pub zfar: f32,
    /// Vitesse de déplacement en unités-jeu par seconde, ajustable à la molette.
    pub move_speed: f32,
    pub fog_start: f32,
    pub fog_end: f32,
    /// 0 = pas de brouillard.
    pub fog_density: f32,
    /// Hauteur, en unités du jeu, sur laquelle la densité du brouillard est divisée par `e`.
    ///
    /// C'est ce qui distingue une brume d'un voile uniforme : l'air est chargé au ras du sol et
    /// clair en altitude, donc les vallées se remplissent pendant que les crêtes dépassent.
    pub fog_height: f32,
}

impl Camera {
    /// Fait apparaître la caméra à une position donnée. Les plans near/far et la vitesse sont
    /// dimensionnés d'après la portée de vue voulue : les unités de Fallout NV sont grandes (une
    /// cellule fait 4096 unités), et des valeurs fixes donneraient soit du clipping de près, soit
    /// du z-fighting au loin.
    ///
    /// Le plan lointain s'arrête juste où le brouillard a fini d'effacer le décor. C'est ce qui
    /// rend la carte entière tenable : tout ce qui est au-delà est déjà invisible, et le frustum
    /// l'écarte au lieu de le dessiner pour rien.
    pub fn spawn(position: [f32; 3], aspect: f32, view_distance: f32) -> Self {
        let view = view_distance.max(100.0);
        let far = view * 2.0;
        Self {
            position,
            yaw: 0.0,
            pitch: 0.0,
            up: [0.0, 0.0, 1.0], // Z est l'axe vertical dans les données Gamebryo
            aspect,
            fovy: 70.0f32.to_radians(),
            znear: 8.0,
            zfar: far,
            move_speed: (view / 40.0).max(400.0),
            fog_start: view,
            fog_end: far,
            fog_density: 0.85,
            // Une dizaine de cellules : la Mojave a près de huit mille unités de dénivelé entre
            // le fond des vallées et les crêtes, et une échelle plus courte poserait un couvercle
            // net au-dessus des villes.
            fog_height: 40_000.0,
        }
    }

    /// Point de vue « inspection d'objet » : à distance fixe du centre, avec un angle 3/4.
    /// Utilisé par le mode démo, mais la caméra reste pilotable ensuite.
    pub fn framing(center: [f32; 3], radius: f32, aspect: f32) -> Self {
        let fovy = 45.0f32.to_radians();
        let radius = radius.max(0.01);
        let distance = radius / (fovy * 0.5).sin() * 1.2; // 20 % de marge autour de l'objet

        let (yaw0, pitch0) = (-1.0f32, 0.5f32);
        let eye = [
            center[0] + distance * pitch0.cos() * yaw0.cos(),
            center[1] + distance * pitch0.cos() * yaw0.sin(),
            center[2] + distance * pitch0.sin(),
        ];

        let dir = vec3_normalize(vec3_sub(center, eye));
        let mut cam = Self::spawn(eye, aspect, radius);
        cam.yaw = dir[1].atan2(dir[0]);
        cam.pitch = dir[2].clamp(-1.0, 1.0).asin();
        cam.fovy = fovy;
        cam.znear = (distance * 0.01).max(0.01);
        cam.zfar = distance + radius * 8.0;
        cam.move_speed = (radius * 0.8).max(10.0);
        cam.fog_density = 0.0; // pas de brouillard quand on inspecte un objet isolé
        cam
    }

    /// Règle le brouillard sur celui de la météo, sans dépasser la portée du regard.
    pub fn set_fog(&mut self, air: &crate::game::sky::Atmosphere) {
        self.fog_end = air.fog_range.1.max(1.0).min(self.zfar);
        self.fog_start = air.fog_range.0.clamp(0.0, self.fog_end * 0.75);
    }

    /// Vecteur « avant », dérivé de yaw/pitch.
    pub fn forward(&self) -> [f32; 3] {
        let (sy, cy) = self.yaw.sin_cos();
        let (sp, cp) = self.pitch.sin_cos();
        vec3_normalize([cy * cp, sy * cp, sp])
    }

    /// Vecteur « droite », toujours horizontal même en regardant vers le haut ou le bas.
    fn right(&self) -> [f32; 3] {
        vec3_normalize(vec3_cross(self.forward(), self.up))
    }

    /// Axes horizontal et vertical de l'écran, exprimés en coordonnées monde.
    ///
    /// Sert à orienter les quads des particules : construits sur ces deux vecteurs, ils sont
    /// tous parallèles au plan de l'image, donc jamais vus par la tranche et jamais sécants
    /// entre eux quand ils se recouvrent.
    pub fn screen_axes(&self) -> ([f32; 3], [f32; 3]) {
        let right = self.right();
        // `right` étant horizontal et `forward` unitaire, leur produit vectoriel est déjà
        // unitaire : c'est le « haut » de l'écran, incliné avec le tangage.
        let up = vec3_cross(right, self.forward());
        (right, vec3_normalize(up))
    }

    /// La rotation se calcule l'œil à l'origine, et le déplacement s'y ajoute en double précision.
    ///
    /// Viser un point à une unité devant l'œil, puis lui soustraire l'œil, perdait la direction :
    /// à 70 000 unités de l'origine — Goodsprings —, un `f32` avance par pas de 1/128, soit un
    /// demi-degré sur un vecteur unité. La caméra tournait par à-coups, jusqu'à un pixel d'écart
    /// d'une image à l'autre.
    pub fn build_view_projection_matrix(&self) -> Mat4 {
        let mut out = self.around();
        for row in 0..4 {
            let moved: f64 = (0..3).map(|axis| f64::from(out[axis * 4 + row]) * f64::from(self.position[axis])).sum();
            out[12 + row] = (f64::from(out[12 + row]) - moved) as f32;
        }
        out
    }

    /// La même, l'œil ramené à l'origine : de quoi projeter au millième de pixel un point donné
    /// relativement à l'œil, si loin qu'on soit de l'origine du monde.
    pub fn around(&self) -> Mat4 {
        let view = look_at_rh([0.0; 3], self.forward(), self.up);
        mat4_mul(&perspective_rh(self.fovy, self.aspect.max(0.01), self.znear, self.zfar), &view)
    }

    pub fn frustum(&self) -> Frustum {
        Frustum::from_view_projection(&self.build_view_projection_matrix())
    }

    /// Déplace la caméra. Les quantités sont déjà mises à l'échelle par l'appelant
    /// (typiquement `axe * move_speed * dt`).
    pub fn move_by(&mut self, forward: f32, right: f32, up: f32) {
        let f = self.forward();
        let r = self.right();
        self.position[0] += f[0] * forward + r[0] * right;
        self.position[1] += f[1] * forward + r[1] * right;
        self.position[2] += f[2] * forward + r[2] * right + up;
    }

    /// Tourne la caméra de deltas déjà exprimés en radians.
    pub fn look(&mut self, dyaw: f32, dpitch: f32) {
        self.yaw += dyaw;
        // On évite d'atteindre exactement la verticale : le produit vectoriel avec `up`
        // deviendrait nul et l'orientation basculerait brutalement.
        let limit = std::f32::consts::FRAC_PI_2 - 0.01;
        self.pitch = (self.pitch + dpitch).clamp(-limit, limit);
    }

    /// Oriente la caméra à partir d'un déplacement souris brut, en pixels.
    ///
    /// Les deux axes sont inversés, et pour la même raison : le repère est droit avec Z vers le
    /// haut, donc quand on regarde vers +X la droite de l'écran est -Y et le bas est -Z. Un
    /// `dx` positif (souris vers la droite) doit donc *diminuer* le lacet, et un `dy` positif
    /// (souris vers le bas) diminuer le tangage.
    pub fn look_from_mouse(&mut self, dx: f32, dy: f32) {
        self.look(-dx * MOUSE_SENSITIVITY, -dy * MOUSE_SENSITIVITY);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clear_air_warms_distant_terrain_without_replacing_local_fog() {
        let mut frame = FrameUniform::new();
        let mut sky = crate::game::sky::Atmosphere {
            fog: [150. / 255., 168. / 255., 190. / 255.],
            horizon: [221. / 255., 233. / 255., 236. / 255.],
            sunlight: [1., 0.9, 0.7],
            fog_range: (0., 200_000.),
            ..Default::default()
        };
        frame.update_sky(&sky);
        assert_eq!(frame.fog_color, linear3(sky.fog, sky.fog_power));
        assert_eq!(frame.horizon, linear3(sky.horizon, 0.));
        let [r, g, b, exterior] = frame.haze;
        assert!(r > g && g > b && b > 0.);
        assert_eq!(exterior, 1.);

        // Changer de météo sur la même caméra ne laisse pas de teinte résiduelle.
        sky.fog_range.1 = 10_000.;
        frame.update_sky(&sky);
        assert_eq!(frame.haze[..3], frame.fog_color[..3]);
    }

    #[test]
    fn indoor_haze_is_disabled_even_without_a_fog_limit() {
        let mut frame = FrameUniform::new();
        frame.update_sky(&crate::game::sky::Atmosphere {
            fog_range: (0., f32::INFINITY),
            key: Some(0.35),
            look: None,
            ..Default::default()
        });
        assert_eq!(frame.haze[3], 0.);
        assert_eq!(frame.haze[..3], frame.fog_color[..3]);
    }

    fn test_camera() -> Camera {
        let mut cam = Camera::spawn([0.0, 0.0, 0.0], 16.0 / 9.0, 1000.0);
        cam.znear = 1.0;
        cam.zfar = 1000.0;
        cam.yaw = 0.0; // regarde vers +X
        cam.pitch = 0.0;
        cam
    }

    #[test]
    fn ground_can_be_offscreen_while_its_block_is_visible() {
        let camera = test_camera();
        let m = camera.build_view_projection_matrix();
        assert!(camera.frustum().intersects_sphere([-90.0, 0.0, 0.0], 120.0));
        assert!(!ground_in_view(&m, [[-120.0, -10.0, 0.0], [-60.0, 10.0, 0.0]], 0.0));
        assert!(!ground_in_view(&m, [[20.0, 200.0, 0.0], [100.0, 210.0, 0.0]], 0.0));
        assert!(ground_in_view(&m, [[-50.0, -200.0, 0.0], [100.0, 200.0, 0.0]], 0.0));
        // Une autre phase de la capture peut encore montrer une bande au bord.
        let edge = 100.0 / m[4].abs();
        let strip = [[90.0, edge * 1.0001, 0.0], [100.0, edge + 1.0, 0.0]];
        assert!(!ground_in_view(&m, strip, 0.0));
        assert!(ground_in_view(&m, strip, 2.0 / 1080.0));
    }

    #[test]
    fn frustum_accepts_point_ahead() {
        let f = test_camera().frustum();
        assert!(f.intersects_sphere([100.0, 0.0, 0.0], 1.0), "droit devant doit être visible");
    }

    #[test]
    fn frustum_rejects_point_behind() {
        let f = test_camera().frustum();
        assert!(!f.intersects_sphere([-100.0, 0.0, 0.0], 1.0), "derrière la caméra doit être rejeté");
    }

    /// Contenir est plus exigeant que croiser : une sphère à cheval sur un plan est visible mais
    /// pas contenue.
    #[test]
    fn containment_is_stricter_than_intersection() {
        let f = test_camera().frustum();
        assert!(f.contains_sphere([100.0, 0.0, 0.0], 1.0));
        assert!(f.intersects_sphere([100.0, 0.0, 0.0], 200.0));
        assert!(!f.contains_sphere([100.0, 0.0, 0.0], 200.0));
    }

    #[test]
    fn frustum_rejects_beyond_far_plane() {
        let f = test_camera().frustum();
        assert!(!f.intersects_sphere([5000.0, 0.0, 0.0], 1.0), "au-delà du plan lointain");
    }

    /// Un objet dont le centre est hors champ mais dont le rayon déborde dedans reste visible :
    /// c'est ce qui évite que les gros bâtiments disparaissent quand on longe leur façade.
    #[test]
    fn frustum_keeps_large_sphere_straddling_edge() {
        let f = test_camera().frustum();
        assert!(!f.intersects_sphere([-100.0, 0.0, 0.0], 1.0));
        assert!(f.intersects_sphere([-100.0, 0.0, 0.0], 200.0));
    }

    #[test]
    fn pitch_is_clamped_to_avoid_gimbal_flip() {
        let mut cam = test_camera();
        cam.look(0.0, 10.0);
        assert!(cam.pitch < std::f32::consts::FRAC_PI_2);
        cam.look(0.0, -20.0);
        assert!(cam.pitch > -std::f32::consts::FRAC_PI_2);
    }

    #[test]
    fn moving_forward_follows_view_direction() {
        let mut cam = test_camera();
        cam.move_by(10.0, 0.0, 0.0);
        assert!((cam.position[0] - 10.0).abs() < 1e-4, "yaw=0 regarde vers +X");
        assert!(cam.position[1].abs() < 1e-4);
    }

    /// Le regard doit suivre la souris : vers la droite de l'écran quand `dx` est positif, vers
    /// le bas quand `dy` l'est. Les deux composantes se testent en projetant le nouveau regard
    /// sur les axes de l'écran d'avant le mouvement.
    #[test]
    fn view_follows_the_mouse_on_both_axes() {
        let mut cam = test_camera();
        let (right, up) = cam.screen_axes();

        cam.look_from_mouse(50.0, 0.0);
        assert!(vec3_dot(cam.forward(), right) > 0.0, "souris à droite = regarder à droite");

        let mut cam = test_camera();
        cam.look_from_mouse(0.0, 50.0);
        assert!(vec3_dot(cam.forward(), up) < 0.0, "souris vers le bas = regarder vers le bas");
    }

    #[test]
    fn mat4_mul_identity_is_neutral() {
        let m = perspective_rh(1.0, 1.5, 1.0, 100.0);
        let out = mat4_mul(&m, &mat4_identity());
        for (a, b) in m.iter().zip(out.iter()) {
            assert!((a - b).abs() < 1e-6);
        }
    }
}
