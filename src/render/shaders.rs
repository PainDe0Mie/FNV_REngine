//! Formats de sommets envoyés au GPU et sources WGSL des shaders.

use std::mem;

// ==========================================================================================
// 1. Triangle de debug (affiché tant qu'aucun modèle n'est chargé)
// ==========================================================================================

#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct DebugVertex {
    pub position: [f32; 3],
    pub color: [f32; 3],
}

impl DebugVertex {
    const ATTRIBS: [wgpu::VertexAttribute; 2] = wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3];

    pub fn desc() -> wgpu::VertexBufferLayout<'static> {
        wgpu::VertexBufferLayout {
            array_stride: mem::size_of::<DebugVertex>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &Self::ATTRIBS,
        }
    }
}

pub const TRIANGLE_VERTICES: &[DebugVertex] = &[
    DebugVertex { position: [0.0, 0.5, 0.0], color: [0.1, 0.9, 0.2] },
    DebugVertex { position: [-0.5, -0.5, 0.0], color: [0.1, 0.9, 0.2] },
    DebugVertex { position: [0.5, -0.5, 0.0], color: [0.1, 0.9, 0.2] },
];

pub const DEBUG_SHADER: &str = r#"
struct VertexInput {
    @location(0) position: vec3<f32>,
    @location(1) color: vec3<f32>,
};

struct VertexOutput {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) color: vec3<f32>,
};

@vertex
fn vs_main(model: VertexInput) -> VertexOutput {
    var out: VertexOutput;
    out.color = model.color;
    out.clip_position = vec4<f32>(model.position, 1.0);
    return out;
}

// Deux cibles, comme tout ce qui se dessine dans la passe de scène : la couleur, et la surface
// que l'occlusion ambiante interrogera. Le triangle de secours n'a pas de surface à décrire.
struct SceneOutput {
    @location(0) color: vec4<f32>,
    @location(1) surface: vec4<f32>,
};

@fragment
fn fs_main(in: VertexOutput) -> SceneOutput {
    return SceneOutput(vec4<f32>(in.color, 1.0), vec4<f32>(0.0));
}
"#;

// ==========================================================================================
// 1 bis. Interface 2D
// ==========================================================================================

#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct UiVertex {
    /// Position déjà en coordonnées d'écran normalisées : l'interface tient en quelques milliers
    /// de sommets par image, les convertir côté processeur évite un uniforme et un bind group.
    pub position: [f32; 2],
    pub uv: [f32; 2],
    /// Couleur linéaire. Les couleurs de l'interface sont déclarées en sRGB dans les fichiers du
    /// jeu ; la conversion se fait à la construction des sommets, une fois pour toutes.
    pub color: [f32; 4],
    /// 0 pour une image, 1 pour un glyphe. Les atlas de polices ne portent pas une couleur mais
    /// une couverture : leur RGB vaut à peu près leur alpha, et les multiplier une seconde fois
    /// donnerait du texte terne.
    pub glyph: f32,
    /// Intensité, rayon, fréquence par pixel et mode du HUD (0 hors jeu).
    pub fx: [f32; 4],
}

impl UiVertex {
    const ATTRIBS: [wgpu::VertexAttribute; 5] =
        wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x2, 2 => Float32x4, 3 => Float32, 4 => Float32x4];

    pub fn desc() -> wgpu::VertexBufferLayout<'static> {
        wgpu::VertexBufferLayout {
            array_stride: mem::size_of::<UiVertex>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &Self::ATTRIBS,
        }
    }
}

pub const UI_SHADER: &str = r#"
struct VertexInput {
    @location(0) position: vec2<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) color: vec4<f32>,
    @location(3) glyph: f32,
    @location(4) fx: vec4<f32>,
};

struct VertexOutput {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
    @location(2) glyph: f32,
    @location(3) fx: vec4<f32>,
};

@group(0) @binding(0) var t_diffuse: texture_2d<f32>;
@group(0) @binding(1) var s_diffuse: sampler;

@vertex
fn vs_main(in: VertexInput) -> VertexOutput {
    var out: VertexOutput;
    out.clip_position = vec4<f32>(in.position, 0.0, 1.0);
    out.uv = in.uv;
    out.color = in.color;
    out.glyph = in.glyph;
    out.fx = in.fx;
    return out;
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let texel = textureSample(t_diffuse, s_diffuse, in.uv);
    // Un glyphe ne fournit qu'une couverture : la teinte vient entièrement du sommet.
    let glyph = vec4<f32>(in.color.rgb, texel.a * in.color.a);
    var result = select(texel * in.color, glyph, in.glyph > 0.5);
    let mode = in.fx.w;
    if (mode < 0.5) { return result; }
    if (mode > 10.5) {
        // Ces petits DDS n'ont pas de mipmaps. Intégrer le pixel pour que
        // les chiffres restent lisibles en rotation, même à faible résolution.
        var sum = vec4(0.0);
        for (var y = -1; y <= 1; y++) {
            for (var x = -1; x <= 1; x++) {
                let uv = in.uv + vec2(f32(x), f32(y)) * in.fx.xy / 3.0;
                let sample = textureSampleLevel(t_diffuse, s_diffuse, clamp(uv, vec2(0.0), vec2(1.0)), 0.0);
                // L'encre sombre du motif a été composée en espace perceptuel.
                let a = 1.0 - (1.0 - sample.a) * (1.0 - sample.a);
                sum += vec4(sample.rgb * a, a);
            }
        }
        let ink = sum.rgb / max(sum.a, 0.001);
        return vec4(ink * ink * in.color.rgb * 0.92, sum.a * in.color.a / 9.0);
    }
    if (mode > 9.5) {
        // La flèche de glow_cursor est pleine. Garder son contour lumineux
        // et atténuer l'intérieur sans déplacer la pointe.
        let step = 1.15 / vec2<f32>(textureDimensions(t_diffuse));
        let dx = vec2(step.x, 0.0);
        let dy = vec2(0.0, step.y);
        let lr = min(textureSampleLevel(t_diffuse, s_diffuse, in.uv - dx, 0.0).r,
                     textureSampleLevel(t_diffuse, s_diffuse, in.uv + dx, 0.0).r);
        let tb = min(textureSampleLevel(t_diffuse, s_diffuse, in.uv - dy, 0.0).r,
                     textureSampleLevel(t_diffuse, s_diffuse, in.uv + dy, 0.0).r);
        let fill = smoothstep(0.2, 0.95, min(lr, tb));
        return vec4(in.color.rgb * texel.rgb * mix(0.9, 0.09, fill), texel.a * (1.0 - 0.2 * fill));
    }
    // Verre de pause, vignette et reflet. Les DDS sont opaques.
    if (mode > 8.5) {
        let x = mix(0.5 * in.uv.x, 1.0 - 0.5 * in.uv.x, in.fx.x);
        let p = vec2(x, in.uv.y) - vec2(0.32, 0.20);
        let halo = exp(-12.0 * p.x * p.x - 56.0 * p.y * p.y);
        let light = texel.g * (9.0 + 13.0 * halo) + halo * 0.26;
        return vec4(1.0, 1.04, 0.61, min(1.0, light * in.color.a));
    }
    if (mode > 7.5) {
        let mask = mix(texel.r, sqrt(texel.r), 0.25);
        return vec4(0.0, 0.0, 0.0, (1.0 - mask) * min(0.994, in.color.a * 1.35));
    }
    if (mode > 6.5) {
        return vec4(texel.rgb * vec3(1.64, 1.67, 1.58), min(1.0, in.color.a * 1.14));
    }
    if (mode > 5.5) {
        // En lumière linéaire les graduations semi-transparentes sont
        // autrement presque aussi claires que le crochet.
        result.a *= 0.47 * texel.a;
    } else if (mode > 4.5) {
        result.a *= smoothstep(0.35, 0.98, texel.a);
        result = vec4(result.rgb * texel.rgb, result.a);
    } else if (mode > 3.5) {
        // Dérouler HitGradientLeft sur un arc. La pointe désigne le tireur.
        let p = (in.uv - vec2(0.5)) * 168.0;
        let edge = abs(length(p) - 68.0);
        let fade = smoothstep(25.0, 61.0, p.x);
        let ramp = textureSampleLevel(t_diffuse, s_diffuse, vec2(min(0.99, edge * 0.46), 0.5), 0.0).a;
        let arrow = (1.0 - smoothstep(9.0, 10.5, p.x - 68.0 + abs(p.y) * 1.65))
                    * smoothstep(66.0, 68.0, p.x);
        result = vec4(in.color.rgb, in.color.a * max(fade * ramp, arrow));
    } else if (mode > 1.5) {
        result.a *= smoothstep(0.0, 0.14, 0.5 - abs(mode - 2.5));
    } else if (in.glyph > 0.5) {
        // La police 7 (Baked-in Monofonto) contient le cœur blanc du
        // glyphe ET sa lueur grise, parfois noirs à alpha non nul.
        // Garder cette ombre au lieu de la colorer comme le glyphe.
        let core = texel.rgb * in.color.rgb;
        let falloff = 1.0 - smoothstep(0.1, 0.85, texel.r);
        // Le rayon agit sur la largeur de la pénombre déjà enregistrée.
        let width = smoothstep(0.0, 0.95, texel.a + (in.fx.y - 2.0) * 0.16);
        let glow = in.fx.x * min(1.0, in.fx.y) * width;
        result = vec4(core * mix(1.0, glow, falloff), texel.a * in.color.a);
    } else {
        // Le bord transparent des DDS glow_* est déjà flouté.
        result.a *= mix(texel.a, 1.0, 0.24);
    }
    if (in.fx.z > 0.0) {
        result.a *= 0.92 + 0.08 * cos(in.clip_position.y * in.fx.z * 6.2831853);
    }
    return result;
}
"#;

// ==========================================================================================
// 2. Modèles Fallout NV
// ==========================================================================================

#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct ModelVertex {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
    /// Couleur par sommet, RGBA sur 8 bits. Deux usages : les couleurs que portent les
    /// `NiTriShapeData` (occlusion et teinte pré-calculées par les artistes, très présentes sur
    /// les rochers et l'architecture), et l'**alpha des couches de terrain** — c'est lui qui
    /// fait fondre le bitume d'une route dans la terre environnante au lieu d'un bord net.
    ///
    /// 4 octets plutôt que 4 flottants : la différence se paie sur chaque sommet de la scène.
    pub color: [u8; 4],
}

impl ModelVertex {
    const ATTRIBS: [wgpu::VertexAttribute; 4] =
        wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Float32x2, 3 => Unorm8x4];

    pub fn desc() -> wgpu::VertexBufferLayout<'static> {
        wgpu::VertexBufferLayout {
            array_stride: mem::size_of::<ModelVertex>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &Self::ATTRIBS,
        }
    }
}

/// Couleur neutre : ni teinte ni transparence supplémentaire.
pub const OPAQUE_WHITE: [u8; 4] = [255, 255, 255, 255];

/// Le matériau ne réagit pas à la lumière : sa texture est renvoyée telle quelle.
/// Correspond à `BSShaderNoLightingProperty` — les halos, panneaux lumineux, flammes et la
/// plupart des maillages d'effets. Les éclairer les rend gris et ternes.
pub const MATERIAL_UNLIT: u32 = 0x1;
/// Le matériau est mélangé en additif. Le brouillard doit alors *atténuer* la couleur au lieu
/// de la teinter : ajouter du gris de brouillard à un halo additif l'éclaircirait au loin.
pub const MATERIAL_ADDITIVE: u32 = 0x2;
/// Sol : la texture est échantillonnée en cassant sa répétition (voir `sample_ground` dans le
/// shader). Réservé au terrain, où la même image se répète des centaines de fois de suite.
pub const MATERIAL_GROUND: u32 = 0x4;
/// Bande de transition entre les bases BTXT, avant les couches peintes.
pub const MATERIAL_BORDER: u32 = 0x10;
/// Carreau de sol redécoupé près de l'œil, dont les coins tiennent la place de la matrice. Voir [`super::soil`].
/// C'est le bit de [`MATERIAL_PAINTED`], qu'aucun sol ne porte : ceux d'au-dessus disent la matière.
pub const MATERIAL_FINE: u32 = 0x2000;
/// La surface émet de la lumière, rangée dans `InstanceRaw::emissive`. Voir `materials::emittance`.
pub const MATERIAL_GLOW: u32 = 0x8;
/// Surface qui ploie sous le vent : herbe et feuillage.
///
/// L'alpha des couleurs par sommet y change de sens — il ne dit plus l'opacité mais la prise au
/// vent, nulle au pied de la plante et entière à sa pointe. Voir `world::Sway`.
pub const MATERIAL_SWAY: u32 = 0x20;

/// La couleur par sommet porte une teinte de personnage, à la moitié de sa valeur : le shader la
/// double. Voir `NifMaterial::tint`.
pub const MATERIAL_TINTED: u32 = 0x40;

/// Une particule : un quad face caméra, sans normale propre. Éclairée, elle est traitée comme un
/// petit volume plutôt qu'une surface (voir le shader).
///
/// Ce bit était le 7, celui de la peau : tous les visages étaient éclairés comme une fumée, sans
/// normale, donc plats. Sur la peau, ce bit-ci appartient à l'état de santé : le shader ne le lit
/// que sans elle.
pub const MATERIAL_PARTICLE: u32 = 0x4000;

/// Morceau du bâtiment dont on regarde par les fenêtres : effacé un peu au-delà de la vitre.
/// Voir [`super::windows`]. Les bits 7 à 10 sont pris par la peau, les yeux et les roches.
pub const MATERIAL_SHELL: u32 = 0x800;
/// Vitre d'une façade qui montre en ce moment la pièce derrière elle.
pub const MATERIAL_PANE: u32 = 0x1000;
/// Vitre dont le verre est peint, sans transparence : c'est sa couleur qui le distingue du cadre.
pub const MATERIAL_PAINTED: u32 = 0x2000;

/// Une instance à dessiner : sa transformation monde, plus les réglages de son matériau.
///
/// Faire voyager ces réglages avec l'instance plutôt que dans un uniform par matériau évite un
/// troisième bind group (ou des offsets dynamiques) : les bind groups de texture restent
/// partagés par chemin de fichier, ce qui est la clé du cache de `render::texture`.
#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct InstanceRaw {
    pub model_matrix: [[f32; 4]; 4],
    /// Les fragments dont l'alpha est sous ce seuil sont rejetés. 0 = pas de test alpha.
    pub alpha_threshold: f32,
    /// Combinaison de `MATERIAL_*`.
    pub flags: u32,
    /// Teinte et opacité propres à l'instance. Neutre (`OPAQUE_WHITE`) pour la géométrie
    /// statique ; c'est ce qui permet aux particules d'un même système, qui partagent leur
    /// maillage et leur texture, d'avoir chacune sa couleur et son fondu.
    pub tint: [u8; 4],
    /// Partie linéaire de la transformation des coordonnées de texture, en colonnes
    /// (`NiTextureTransformController` : rotation et mise à l'échelle). Identité = `[1, 0, 0, 1]`.
    pub uv_matrix: [f32; 4],
    /// Translation des coordonnées de texture. C'est elle qui fait défiler la fumée, la brume et
    /// la poussière : leur géométrie ne bouge pas, seule leur texture glisse dessus.
    pub uv_offset: [f32; 2],
    /// Lumière émise (`materials::emittance`), diamètre de pupille ou variation minérale des rochers.
    pub emissive: f32,
    /// Fondu de niveau de détail, appliqué par tramage dans le fragment shader.
    ///
    /// `1` = dessiné entièrement. Entre `0` et `1` : version lointaine en cours d'apparition,
    /// dont la fraction de pixels conservés vaut cette valeur. Négatif : version fine en cours de
    /// disparition, dont la fraction *rejetée* vaut la valeur absolue. Les deux motifs sont
    /// complémentaires, donc chaque pixel de la bande de transition est couvert exactement une
    /// fois. Voir `DrawGroup::lod_fade`.
    pub lod_fade: f32,
}

/// Transformation d'UV neutre.
pub const IDENTITY_UV_MATRIX: [f32; 4] = [1.0, 0.0, 0.0, 1.0];

impl Default for InstanceRaw {
    fn default() -> Self {
        Self {
            model_matrix: [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ],
            alpha_threshold: 0.0,
            flags: 0,
            tint: OPAQUE_WHITE,
            uv_matrix: IDENTITY_UV_MATRIX,
            uv_offset: [0.0, 0.0],
            emissive: 0.0,
            lod_fade: 1.0,
        }
    }
}

impl InstanceRaw {
    const ATTRIBS: [wgpu::VertexAttribute; 11] = wgpu::vertex_attr_array![
        4 => Float32x4,
        5 => Float32x4,
        6 => Float32x4,
        7 => Float32x4,
        8 => Float32,
        9 => Uint32,
        10 => Unorm8x4,
        11 => Float32x4,
        12 => Float32x2,
        13 => Float32,
        14 => Float32
    ];

    pub fn desc() -> wgpu::VertexBufferLayout<'static> {
        wgpu::VertexBufferLayout {
            array_stride: mem::size_of::<InstanceRaw>() as wgpu::BufferAddress,
            // On avance d'une entrée par instance, pas par sommet : c'est tout l'intérêt de
            // l'instanciation (un même rocher dessiné 400 fois ne coûte qu'un appel de dessin).
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &Self::ATTRIBS,
        }
    }
}

/// Construit la matrice de transformation d'une référence du monde.
///
/// `rot` vient du sous-record `DATA` d'un `REFR` : trois angles d'Euler en radians. `scale`
/// vient de `XSCL` — sans lui, tout objet redimensionné dans l'éditeur (très courant sur les
/// rochers et les débris) apparaît à sa taille de base.
///
/// # Convention de rotation
///
/// Deux pièges se cumulent ici, et il faut les deux pour obtenir le bon résultat.
///
/// **1. Les angles sont négatifs.** Gamebryo les stocke à l'envers de la convention
/// mathématique usuelle : le sinus de chaque angle change de signe.
///
/// **2. L'ordre de composition est Z, puis Y, puis X.** L'éditeur travaille en vecteurs-lignes
/// (`v' = v.Rz.Ry.Rx`) là où WGSL multiplie des vecteurs-colonnes. En transposant, la matrice à
/// construire est
///
/// ```text
/// M = Rx(-rx) . Ry(-ry) . Rz(-rz)
/// ```
///
/// c'est-à-dire la transposée de `Rz(rz).Ry(ry).Rx(rx)`.
///
/// Ces deux erreurs sont indépendantes et se manifestent sur des objets différents, ce qui rend
/// leur diagnostic trompeur :
///
/// - Ignorer la négation donne une rotation *miroir* autour de la verticale. Ça désaligne
///   absolument tout ce qui doit s'emboîter : voie ferrée, routes, clôtures, murs modulaires.
/// - Inverser l'ordre ne change **rien** pour une référence qui n'a qu'un lacet, donc pour la
///   très grande majorité du décor. L'écart n'apparaît que sur les objets combinant lacet et
///   inclinaison — convoyeurs de mine, poteaux électriques renversés, débris jetés au sol — qui
///   se retrouvent alors couchés ou suspendus dans le vide.
///
/// Convention TRS classique par ailleurs : mise à l'échelle, puis rotation, puis translation.
pub fn create_instance_raw(
    pos: [f32; 3],
    rot: [f32; 3],
    scale: f32,
    alpha_threshold: f32,
    flags: u32,
) -> InstanceRaw {
    let r = placement_rotation(rot);
    InstanceRaw {
        // Les lignes deviennent des colonnes : WGSL lit la matrice colonne par colonne.
        model_matrix: [
            [r[0][0] * scale, r[1][0] * scale, r[2][0] * scale, 0.0],
            [r[0][1] * scale, r[1][1] * scale, r[2][1] * scale, 0.0],
            [r[0][2] * scale, r[1][2] * scale, r[2][2] * scale, 0.0],
            [pos[0], pos[1], pos[2], 1.0],
        ],
        alpha_threshold,
        flags,
        ..Default::default()
    }
}

/// La rotation seule d'une référence, en lignes : `monde = R . local`.
///
/// Même convention que [`create_instance_raw`], dont c'est le cœur — et c'est bien pour ça
/// qu'elle vit ici plutôt que d'être réécrite ailleurs. Le décor solide en a besoin sans la
/// translation ni l'échelle (voir `game::collision`), et une seconde copie de ces neuf lignes
/// finirait immanquablement par dériver de celle-ci : les murs et leur image cesseraient de
/// coïncider, avec des collisions invisibles à côté du mur qu'on voit.
pub fn placement_rotation(rot: [f32; 3]) -> [[f32; 3]; 3] {
    // `(-a).sin_cos()` = `(-sin a, cos a)` : seul le sinus change de signe.
    let (sx, cx) = (-rot[0]).sin_cos();
    let (sy, cy) = (-rot[1]).sin_cos();
    let (sz, cz) = (-rot[2]).sin_cos();

    // Produit Rx * Ry * Rz.
    [
        [cy * cz, -cy * sz, sy],
        [cx * sz + sx * sy * cz, cx * cz - sx * sy * sz, -sx * cy],
        [sx * sz - cx * sy * cz, sx * cz + cx * sy * sz, cx * cy],
    ]
}

/// Matrice d'une géométrie déjà exprimée en coordonnées monde (terrain, particules) : identité
/// plus les réglages de matériau.
pub fn identity_instance(alpha_threshold: f32, flags: u32) -> InstanceRaw {
    create_instance_raw([0.0; 3], [0.0; 3], 1.0, alpha_threshold, flags)
}

// ==========================================================================================
// 3. Ciel
// ==========================================================================================

/// Bloc d'uniformes partagé par le shader de ciel et celui des modèles.
///
/// Écrit une seule fois et collé au début des deux sources : les deux lisent le même buffer, et
/// une divergence entre les deux déclarations serait un bug silencieux — le GPU ne vérifie que la
/// taille, pas la signification des champs.
/// La taille du tableau de lumières vient de Rust : les deux déclarations doivent coïncider au
/// bit près, et la dupliquer à la main dans le WGSL serait un décalage d'uniforme en attente.
pub(super) fn frame_uniform() -> String {
    format!(
        "const MAX_LIGHTS: u32 = {}u;\nconst CASCADES: i32 = {};\n{FRAME_UNIFORM}",
        super::camera::MAX_LIGHTS,
        super::shadow::CASCADES,
    )
}

const FRAME_UNIFORM: &str = r#"
struct Frame {
    view_proj: mat4x4<f32>,
    // xyz = œil, w = temps en secondes
    camera_pos: vec4<f32>,
    // xyz = axe horizontal de l'écran, w = tangente du demi-champ vertical
    camera_right: vec4<f32>,
    // xyz = axe vertical de l'écran, w = rapport d'aspect
    camera_up: vec4<f32>,
    // xyz = vue, w = aperçu de la circulation (-1 = état individuel)
    camera_forward: vec4<f32>,
    // xyz = direction vers le soleil, w = force de ses rayons
    sun_direction: vec4<f32>,
    // rgb = zénith, w = visibilité des étoiles
    sky_upper: vec4<f32>,
    // rgb = ciel bas, w = intensité du halo
    sky_lower: vec4<f32>,
    horizon: vec4<f32>, // w = progression de la nuit extérieure
    sun_disc: vec4<f32>, // w = allumage du soir
    fog_color: vec4<f32>,
    haze: vec4<f32>, // rgb = brume lointaine de jour, w = extérieur
    sunlight: vec4<f32>, // w = éclairement lunaire, phase et visibilité comprises
    // rgb = ambiance, w = pupilles (-1 arrêt, 0 auto, sinon diamètre relatif)
    ambient: vec4<f32>,
    // x = début du brouillard, y = fin, z = intensité, w = hauteur de décroissance
    fog_params: vec4<f32>,
    // x = plan proche, y = plan lointain, z = force de l'occlusion ambiante,
    // w > 0 = montrer l'occlusion seule au lieu de l'image
    view_params: vec4<f32>,
    // x = exposition, y = force du bloom, z = seuil du bloom, w = douceur du seuil
    tonemap: vec4<f32>,
    // xy = direction du vent, z = amplitude en unités du jeu
    wind: vec4<f32>,
    // Monde -> (u, v, profondeur) dans la carte d'ombre, une matrice par cascade
    shadow_matrix: array<mat4x4<f32>, CASCADES>,
    // xyz = direction vers l'astre qui projette les ombres, w = leur force (0 = éteintes)
    shadow_light: vec4<f32>,
    // Portée de chaque cascade. La dernière est celle où les ombres ont fini de s'éteindre
    shadow_splits: vec4<f32>,
    // Côté monde d'un texel de chaque cascade
    shadow_texels: vec4<f32>,
    // Une par couche de nuages : rgb = teinte du moment, w = vitesse de défilement
    cloud_layers: array<vec4<f32>, 4>,
    // xyz = direction vers la lune, w = sa visibilité
    moon: vec4<f32>,
    // x = nombre de lumières, y = normales, z = reflets, w = qualité de peau (0..3)
    light_count: vec4<f32>,
    // xyz = position monde, w = portée
    light_position: array<vec4<f32>, MAX_LIGHTS>,
    // rgb = couleur x intensité, w = exposant d'atténuation
    light_color: array<vec4<f32>, MAX_LIGHTS>,
    // Rang de la carte d'ombre plus un, poids dans la partie fractionnaire ; 0 = sans ombre
    lamp_shadow: array<vec4<f32>, 8>,
    // Le milieu où baigne l'œil, deux fois ; puis la fenêtre des ronds dans l'eau
    water: array<vec4<f32>, 3>,
    // x = rapport d'exposition des fenêtres (-1 = vue à travers elles), y = leur ouverture
    opening: vec4<f32>,
    // Les nuages en volume, voir `clouds_read.wgsl`
    clouds: array<vec4<f32>, 4>,
    // x = force des creux, voir `relief.wgsl` ; yz = carreau au centre du sol fin, w = sa portée
    relief: vec4<f32>,
    // Les effets d'image : flou, vision double, flou radial, actif ; teinte ; voile ;
    // saturation, contraste, luminosité
    grade: array<vec4<f32>, 4>,
    // x = réponse des matières
    materials: vec4<f32>,
    menu: vec4<f32>,
    // Projection et rotation, l'œil à l'origine : cette image, puis la précédente
    around: mat4x4<f32>,
    past: mat4x4<f32>,
    // xy = décalage de l'image, z = heure de la précédente, w = 0 éteint, 1 sans passé, 2 avec
    temporal: vec4<f32>,
    // x = rang de l'image dans la suite des décalages, y = air éclairé, z = fenêtres au soleil,
    // w = portée de l'air
    phase: vec4<f32>,
    // Origine et écart des sondes fines, puis larges ; x = en service
    probes: array<vec4<f32>, 3>,
    // Couleur et direction du soleil d'une pièce, puis centre, côté et normale de chaque fenêtre
    panes: array<vec4<f32>, 26>,
    // rgb = lueur du couchant, w = clarté du ciel rapportée à l'ambiance
    dusk: vec4<f32>,
    // La porte ouverte, relativement à l'œil, voir `render::doorway`
    door: array<vec4<f32>, 4>,
    // La lumière venue d'un autre lieu par une porte ou une vitre, voir `spill.wgsl`
    spill_count: vec4<f32>,
    spill_rects: array<vec4<f32>, 24>,
    spill_beams: array<vec4<f32>, 24>,
    spill_radii: array<vec4<f32>, 3>,
};
@group(0) @binding(0) var<uniform> frame: Frame;

// La nuit, la brume rejoint la teinte déjà assombrie par le climat.
fn distant_air() -> vec3<f32> {
    return mix(frame.haze.rgb, frame.fog_color.rgb, frame.horizon.w);
}
"#;

/// Le ciel, dessiné sans aucune géométrie.
///
/// Trois sommets couvrent l'écran, et chaque pixel reconstruit son rayon de vue à partir des axes
/// de la caméra. Un dôme maillé donnerait le même dégradé au prix d'une tessellation à choisir,
/// de coutures aux pôles, et d'un rayon à garder cohérent avec le plan lointain. Ici il n'y a ni
/// sommets à téléverser ni distance à régler : le ciel est à l'infini par construction.
///
/// Tout ce qui suit — le dégradé, le disque, le halo — est piloté par les couleurs que le plugin
/// donne à la météo. Seule la forme des dégradés est du code.
pub const SKY_SHADER: &str = r#"
// Le sampler des nuages répète, celui de la lune s'arrête au bord : un carrelage d'un côté, une
// vignette unique de l'autre. Puis les quatre couches dans leur ordre de dessin, et la lune.
@group(1) @binding(0) var s_wrap: sampler;
@group(1) @binding(1) var s_clamp: sampler;
@group(1) @binding(2) var t_cloud_upper: texture_2d<f32>;
@group(1) @binding(3) var t_cloud_horizon_near: texture_2d<f32>;
@group(1) @binding(4) var t_cloud_horizon_far: texture_2d<f32>;
@group(1) @binding(5) var t_cloud_lower: texture_2d<f32>;
@group(1) @binding(6) var t_moon: texture_2d<f32>;

struct VertexOutput {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) ndc: vec2<f32>,
};

/// La seconde cible de la passe de scène : xyz = normale monde repliée dans `[0, 1]`,
/// w = part d'ambiance dans la couleur écrite. Le ciel n'est ni une surface ni éclairé — sa
/// part d'ambiance nulle est le « rien à occulter » que la passe d'occlusion attend.
struct SceneOutput {
    @location(0) color: vec4<f32>,
    @location(1) surface: vec4<f32>,
};

/// Un triangle qui déborde de l'écran : moins cher qu'un quad, et sans diagonale au milieu où les
/// dérivées des deux triangles se rejoindraient mal.
@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> VertexOutput {
    let x = f32(i32(index) / 2) * 4.0 - 1.0;
    let y = f32(i32(index) & 1) * 4.0 - 1.0;
    var out: VertexOutput;
    out.ndc = vec2<f32>(x, y);
    // Profondeur 1 : le ciel occupe le fond, et tout ce qui est dessiné ensuite passe devant.
    out.clip_position = vec4<f32>(x, y, 1.0, 1.0);
    return out;
}

fn hash21(p: vec2<f32>) -> f32 {
    return fract(sin(dot(p, vec2<f32>(127.1, 311.7))) * 43758.5453);
}

/// Champ d'étoiles : une par cellule d'une grille fine, placée au hasard dans sa case et de
/// magnitude variable. Assez d'étoiles faibles pour donner du grain, assez de brillantes pour
/// qu'il en reste quand la lune du crépuscule les efface.
fn starfield(direction: vec3<f32>) -> f32 {
    let grid = direction * 180.0;
    let cell = floor(grid);
    var light = 0.0;
    // Les trois cellules voisines de chaque axe : une étoile près d'un bord doit déborder sur la
    // case d'à côté, sinon la grille se devine.
    for (var dx = -1; dx <= 1; dx++) {
        for (var dy = -1; dy <= 1; dy++) {
            for (var dz = -1; dz <= 1; dz++) {
                let neighbour = cell + vec3<f32>(f32(dx), f32(dy), f32(dz));
                let seed = neighbour.xy + neighbour.z * 57.0;
                let magnitude = hash21(seed);
                // Une case sur vingt porte une étoile.
                if (magnitude < 0.95) { continue; }
                let offset = vec3<f32>(hash21(seed + 11.0), hash21(seed + 23.0), hash21(seed + 37.0));
                let distance = length(grid - (neighbour + offset));
                light += pow(1.0 - clamp(distance, 0.0, 1.0), 24.0) * (magnitude - 0.95) * 20.0;
            }
        }
    }
    return clamp(light, 0.0, 1.0);
}

/// Projection des deux plafonds de nuages : le rayon de vue percé sur un plan horizontal.
///
/// Une division franche par la hauteur du rayon donnerait la vraie perspective d'un plan infini,
/// mais elle diverge à l'horizon, et la texture s'y replierait en moiré. La constante ajoutée au
/// dénominateur borne le rapport : entre le zénith et l'horizon, les nuages ne s'écrasent plus
/// que d'un facteur `1 / curve`, ce qui suffit largement à donner la fuite du plan.
fn cloud_plane(direction: vec3<f32>, curve: f32, scale: f32, drift: vec2<f32>) -> vec2<f32> {
    return direction.xy / (max(direction.z, 0.0) + curve) * scale + drift;
}

/// Projection des deux anneaux d'horizon : un bandeau cylindrique posé autour de l'observateur.
///
/// `u` fait le tour de l'horizon, `v` monte du sol au sommet du bandeau. C'est ce que réclament
/// les textures `wastelandcloudhorizon01` et `02`, dont les cumulus sont alignés sur les arêtes
/// horizontales de l'image et ne veulent donc surtout pas d'une projection en plan.
fn cloud_band(direction: vec3<f32>, height_rad: f32, drift: f32) -> vec2<f32> {
    let azimuth = atan2(direction.y, direction.x) / 6.2831853;
    let elevation = asin(clamp(direction.z, -1.0, 1.0));
    return vec2<f32>(azimuth * 2.0 + drift, 1.0 - clamp(elevation / height_rad, 0.0, 1.0));
}

/// Superpose une couche de nuages sur le ciel déjà peint.
///
/// L'opacité vient du canal alpha de la texture, jamais du plugin : les 1320 octets alpha des
/// sous-records `PNAM` du jeu valent tous zéro, et c'est pour cela que toutes les textures de
/// nuages sont livrées en DXT5. `fade` éteint la couche au ras de l'horizon, là où la projection
/// écrase les texels au point de scintiller.
fn cloud_over(base: vec3<f32>, texel: vec4<f32>, tint: vec3<f32>, fade: f32) -> vec3<f32> {
    return mix(base, texel.rgb * tint, texel.a * fade);
}

// Conserver la hauteur signée pour étaler la transition de part et
// d'autre de l'horizon. Un pic à z = 0 dessinerait un trait horizontal
// dès qu'une vallée ou la limite des cellules chargées découvre le ciel.
fn lower_sky(height: f32, lower: vec3<f32>) -> vec3<f32> {
    // La couleur WTHR de l'horizon ne fournit qu'une part de la lumière.
    // Les rayons plongeants découvrent surtout la couleur du brouillard.
    let air = mix(frame.fog_color.rgb, frame.horizon.rgb, 0.14);
    return mix(air, lower, smoothstep(-0.38, 0.42, height));
}

@fragment
fn fs_main(in: VertexOutput) -> SceneOutput {
    let tan_half = frame.camera_right.w;
    let aspect = frame.camera_up.w;
    let direction = normalize(
        frame.camera_forward.xyz
        + frame.camera_right.xyz * in.ndc.x * tan_half * aspect
        + frame.camera_up.xyz * in.ndc.y * tan_half
    );

    // Les deux modes de ciel partagent le raccord sous l'horizon.
    let height = direction.z;
    let low = lower_sky(height, frame.sky_lower.rgb);
    var color = mix(low, frame.sky_upper.rgb, 1.0 - exp(-max(height, 0.0) * 3.4));

    // --- Étoiles ---
    // Elles s'ajoutent sous le ciel plutôt que par-dessus : une étoile ne se voit que là où le
    // ciel est sombre, ce qui les fait disparaître d'elles-mêmes au lever du jour.
    let stars = frame.sky_upper.w;
    if (stars > 0.01) {
        let twinkle = starfield(direction) * stars * smoothstep(-0.05, 0.25, height);
        color += vec3<f32>(twinkle) * 0.9;
    }

    // --- Lune ---
    // Un panneau plat toujours face à l'observateur, dont la texture est celle de la phase du
    // jour. Les huit images du jeu dessinent chacune leur croissant à sa place dans un carré de
    // même cadrage : il suffit donc de projeter le rayon de vue sur les deux axes du panneau et
    // d'échantillonner, sans rien avoir à découper. La texture porte son propre halo, d'où
    // l'addition plutôt qu'un mélange — un halo se pose sur le ciel, il ne le remplace pas.
    let moon_visibility = frame.moon.w;
    if (moon_visibility > 0.01) {
        let toward_moon = dot(direction, frame.moon.xyz);
        if (toward_moon > 0.0) {
            // Deux axes perpendiculaires à la direction de la lune ; le premier reste horizontal
            // pour que le croissant garde son inclinaison au fil de la nuit.
            let right = normalize(cross(vec3<f32>(0.0, 0.0, 1.0), frame.moon.xyz));
            let up = cross(frame.moon.xyz, right);
            // MOON_HALF_ANGLE : demi-ouverture du panneau. Le disque n'occupe qu'un tiers de la
            // largeur de l'image, le reste étant son halo, si bien qu'il fait quatre degrés de
            // diamètre — la lune ostensiblement grosse des jeux, pas le demi-degré du ciel réel.
            let uv = vec2<f32>(dot(direction, right), -dot(direction, up)) / (0.12 * toward_moon)
                   * 0.5 + vec2<f32>(0.5);
            if (all(uv > vec2<f32>(0.0)) && all(uv < vec2<f32>(1.0))) {
                let texel = textureSample(t_moon, s_clamp, uv);
                color += texel.rgb * texel.a * moon_visibility;
            }
        }
    }

    // --- Soleil ---
    let toward_sun = dot(direction, frame.sun_direction.xyz);
    // Le halo, en deux étages : une auréole serrée autour du disque, et une lueur large qui
    // éclaircit tout ce quartier du ciel. Un seul exposant donne soit une tache dure, soit un
    // voile sans centre. Éteint dès que le soleil passe sous l'horizon.
    let above = smoothstep(-0.15, 0.05, frame.sun_direction.z);
    let intensity = frame.sky_lower.w * above;
    color += frame.sun_disc.rgb * pow(max(toward_sun, 0.0), 700.0) * intensity * 3.5;
    color += frame.sun_disc.rgb * pow(max(toward_sun, 0.0), 12.0) * intensity * 0.16;
    // Puis le disque lui-même. Le soleil fait un demi-degré de large ; on l'élargit un peu, sans
    // quoi il ne couvrirait qu'un pixel ou deux et scintillerait au moindre mouvement.
    //
    // Il vaut quarante fois le blanc de l'écran, et ce nombre n'a rien d'arbitraire : c'est le
    // seul endroit de la scène qui *soit* une source, et le seul dont on attende qu'il éblouisse.
    // La courbe de développement le ramènera au blanc comme tout le reste — mais le bloom, lui,
    // aura lu le dépassement, et c'est de lui que viendra l'éblouissement.
    let disc = smoothstep(0.99988, 0.99994, toward_sun) * above;
    color += frame.sun_disc.rgb * disc * 40.0;

    // --- Nuages ---
    // Les quatre couches de la météo, dessinées dans l'ordre du record : le plafond haut au fond,
    // les deux anneaux d'horizon, puis le plafond bas par-dessus tout. C'est l'ordre qu'impose le
    // maillage `meshes\sky\clouds.nif` du jeu, dont les sous-maillages se suivent ainsi.
    //
    // Elles passent après le soleil et la lune, et les masquent donc : c'est le sens même d'un
    // nuage. Elles s'éteignent au ras de l'horizon, où la projection écrase tant les texels que
    // la couche s'y mettrait à scintiller, et où le jeu lui-même cache la jonction sous sa bande
    // d'horizon.
    let time = frame.camera_pos.w;
    let ceiling_fade = smoothstep(0.0, 0.10, height);
    let band_fade = smoothstep(-0.01, 0.03, height);

    let upper = frame.cloud_layers[0];
    color = cloud_over(
        color,
        textureSample(t_cloud_upper, s_wrap, cloud_plane(direction, 0.55, 1.1, vec2<f32>(time * upper.w * 0.006, 0.0))),
        upper.rgb, ceiling_fade);

    let near = frame.cloud_layers[1];
    color = cloud_over(
        color,
        textureSample(t_cloud_horizon_near, s_wrap, cloud_band(direction, 0.52, time * near.w * 0.004)),
        near.rgb, band_fade);

    let far = frame.cloud_layers[2];
    color = cloud_over(
        color,
        textureSample(t_cloud_horizon_far, s_wrap, cloud_band(direction, 0.40, time * far.w * 0.004)),
        far.rgb, band_fade);

    let lower = frame.cloud_layers[3];
    color = cloud_over(
        color,
        textureSample(t_cloud_lower, s_wrap, cloud_plane(direction, 0.30, 0.85, vec2<f32>(time * lower.w * 0.010, 0.0))),
        lower.rgb, ceiling_fade);

    return SceneOutput(vec4<f32>(color, 1.0), vec4<f32>(0.0));
}
"#;

/// De quoi faire ployer une plante. Collé dans le shader de scène **et** dans celui de la carte
/// d'ombre : les deux doivent déplacer le sommet exactement de la même façon, sinon l'ombre d'un
/// buisson se décollerait du buisson.
///
/// Le déplacement ne dépend que de la position monde du sommet, du temps et du vent — jamais de
/// la caméra ni d'un état accumulé. C'est ce qui permet aux deux passes de tomber d'accord sans
/// rien se transmettre, et ce qui rend une capture d'écran reproductible à heure fixe.
pub const WIND_SWAY: &str = r#"
const WIND_REST: vec3<f32> = vec3<f32>(0.0, 0.0, 80.0);

/// Déplacement d'un sommet exposé au vent.
///
/// `hold` est sa prise, de 0 au pied de la plante à 1 à sa pointe. `wind` porte la direction
/// horizontale en `xy` et l'amplitude d'une pointe d'herbe en `z`, en unités du jeu — la même
/// graduation que `fGrassWindMagnitude` dans le `.ini` du moteur d'origine.
fn wind_sway(world_position: vec3<f32>, hold: f32, wind: vec4<f32>, time: f32) -> vec3<f32> {
    if (wind.z <= 0.0 || hold <= 0.0) {
        return vec3<f32>(0.0);
    }
    let direction = wind.xy;

    // Le front traverse le champ à 575 unités par seconde. Une rafale n'a pas la même
    // avance sur toute sa largeur : deux brins voisins ploient ensemble, deux talus non.
    let side = vec2<f32>(-direction.y, direction.x);
    let phase = time * 2.3 - dot(world_position.xy, direction) * 0.004;
    let lane = dot(world_position.xy, side) * 0.0048;
    let eddy = sin(lane - phase * 0.39);
    let gust = 0.5 + 0.5 * sin(phase * 0.47 + 1.16 * eddy + lane * 0.24);

    // La pointe frémit au passage du front puis la tige revient, avec un peu de jeu de côté.
    let wave = sin(phase + eddy);
    let tip = sin(phase * 2.7 + lane * 1.4 + world_position.z * 0.017);
    let along = 0.035 + gust * (0.47 + 0.23 * wave) + 0.09 * wave + 0.07 * tip;
    let across = (0.08 + 0.11 * gust) * eddy + 0.025 * tip;
    let push = wind.z * (direction * along + side * across);

    // La prise fixe le rayon du mouvement. Même en forçant le vent, la pointe suit
    // un arc et ne peut pas partir à des centaines d'unités de sa racine.
    let bend = (normalize(WIND_REST + vec3<f32>(push, 0.0)) * WIND_REST.z - WIND_REST) * hold;
    return bend + leaf_stir(world_position, hold, wind.z, gust, time - dot(world_position.xy, direction) / 575.0, direction, side);
}

/// Ce que la rafale secoue en passant : les branches, chacune à son heure, puis les feuilles.
///
/// Tout dépend de la place dans le monde et de rien d'autre. Une feuille et le bois qui la porte sont au
/// même endroit : ils bougent donc ensemble sans qu'il faille dire au shader lequel est lequel, et
/// l'anticrénelage refait le calcul à partir du seul pixel. `since` avance avec le front, comme la rafale.
fn leaf_stir(p: vec3<f32>, hold: f32, force: f32, gust: f32, since: f32, along: vec2<f32>, side: vec2<f32>) -> vec3<f32> {
    // Le frémissement monte vite avec le vent puis plafonne : une tempête couche, elle ne fait pas vibrer plus large.
    let strength = force / (force + 14.0) * hold * (1.5 - 0.5 * hold);
    let across = dot(p.xy, side);
    // Une branche fait deux ou trois mètres, et balance deux fois moins vite qu'une feuille ne tremble.
    let a = sin(since * 3.3 + across * 0.023 + p.z * 0.011);
    let b = sin(since * 4.1 - across * 0.031 + p.z * 0.017 + 1.7);
    let branch = vec3<f32>(side * (4.6 * a) + along * (2.6 * b), 2.2 * a * b);
    // Les feuilles : une quarantaine de centimètres entre deux qui tremblent en sens contraire.
    let c = sin(since * 10.7 + across * 0.11 + p.z * 0.083);
    let d = sin(since * 13.9 - across * 0.087 + p.z * 0.127 + 0.6);
    let leaf = vec3<f32>(side * (2.1 * c) + along * (1.1 * d), 1.5 * d);
    return strength * (branch * (0.45 + 0.75 * gust) + leaf * (0.35 + 1.1 * gust * gust));
}

// Le reflet de la feuille suit son inclinaison. Rotation la plus courte depuis
// la verticale, sans choisir d'axe arbitraire quand le vent tombe.
fn wind_normal(n: vec3<f32>, bend: vec3<f32>) -> vec3<f32> {
    let up = normalize(WIND_REST + bend);
    let axis = vec3<f32>(-up.y, up.x, 0.0);
    let turn = cross(axis, n);
    return n + turn + cross(axis, turn) / (1.0 + up.z);
}
"#;

// ==========================================================================================
// 4. Modèles Fallout NV — éclairage, brouillard atmosphérique
// ==========================================================================================

/// Ce que les surfaces et les lampes émettent, tel que les rayons doivent aussi le lire.
const GLOW_AND_LAMPS: &str = r#"
// Tout extérieur de New Vegas porte l'image `NVDefaultExterior`, qui multiplie la lumière émise par 1,5.
// Le jeu multiplie des couleurs d'écran : en lumière, 1,5 à la puissance 2,2.
const OUTSIDE_GLOW: f32 = 2.44;

// La lumière émise, dépliée du nombre qu'a rangé `materials::emittance`.
fn emitted(packed: f32) -> vec3<f32> {
    let bits = u32(packed);
    let force = f32((bits >> 15u) & 255u) / 255.0;
    let color = vec3<f32>(vec3<u32>(bits, bits >> 5u, bits >> 10u) & vec3<u32>(31u)) / 31.0;
    // Les réverbères et les fenêtres habitées s'allument au soir.
    let dusk = select(1.0, frame.sun_disc.w, (bits >> 23u) != 0u && frame.haze.w > 0.5);
    let gain = select(1.0, OUTSIDE_GLOW, frame.haze.w > 0.5);
    return color * (min(force * force * BRIGHTEST * gain, BRIGHTEST) * dusk);
}

// Les artistes empilent des lampes sans ombre : une table du saloon en reçoit pour 1,4, soit quatre
// fois le blanc de l'écran une fois l'exposition de la pièce appliquée. Le jeu les écrêtait. On
// plie plutôt la somme : rien ne change jusqu'au genou, et le plafond laisse au bois sa couleur.
fn tempered(light: vec3<f32>) -> vec3<f32> {
    let knee = 0.6;
    let ceiling = 1.15;
    if (frame.haze.w > 0.5) { return light; }
    let level = max(light.r, max(light.g, light.b)) * frame.tonemap.x;
    if (level <= knee) { return light; }
    let room = ceiling - knee;
    return light * ((knee + room * (1.0 - exp((knee - level) / room))) / level);
}
"#;

pub const MODEL_SHADER_BODY: &str = r#"
@group(1) @binding(0) var t_diffuse: texture_2d<f32>;
@group(1) @binding(1) var s_diffuse: sampler;
@group(1) @binding(2) var t_normal: texture_2d<f32>;
@group(1) @binding(3) var s_normal: sampler;
@group(1) @binding(4) var t_environment: texture_cube<f32>;
@group(1) @binding(5) var t_mask: texture_2d<f32>;
@group(1) @binding(6) var t_glow: texture_2d<f32>;

// Doivent rester alignés sur les constantes MATERIAL_* de ce fichier.
const FLAG_UNLIT: u32 = 1u;
const FLAG_ADDITIVE: u32 = 2u;
const FLAG_GROUND: u32 = 4u;
const FLAG_BORDER: u32 = 16u;
// Ce qui n'a pas de creux à montrer : lumières, fumées, feuillages, peaux.
const FLAG_SMOOTH: u32 = 1u | 2u | 32u | 128u;
const FLAG_GLOW: u32 = 8u;
const FLAG_SWAY: u32 = 32u;
const FLAG_TINTED: u32 = 64u;
const FLAG_SKIN: u32 = 128u;
const FLAG_PARTICLE: u32 = 16384u;
const FLAG_SHELL: u32 = 2048u;
const FLAG_PAINTED: u32 = 8192u;

// Bruit commun au brouillard et au terrain (ground.wgsl).
fn hash21(p: vec2<f32>) -> f32 {
    return fract(sin(dot(p, vec2<f32>(127.1, 311.7))) * 43758.5453);
}

/// Bruit de valeur bilinéaire, lissé par une courbe en S.
fn value_noise(p: vec2<f32>) -> f32 {
    let cell = floor(p);
    let f = fract(p);
    let w = f * f * (3.0 - 2.0 * f);
    let a = hash21(cell);
    let b = hash21(cell + vec2<f32>(1.0, 0.0));
    let c = hash21(cell + vec2<f32>(0.0, 1.0));
    let d = hash21(cell + vec2<f32>(1.0, 1.0));
    return mix(mix(a, b, w.x), mix(c, d, w.x), w.y);
}

struct VertexInput {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) color: vec4<f32>,
};

struct InstanceInput {
    @location(4) model_matrix_0: vec4<f32>,
    @location(5) model_matrix_1: vec4<f32>,
    @location(6) model_matrix_2: vec4<f32>,
    @location(7) model_matrix_3: vec4<f32>,
    @location(8) alpha_threshold: f32,
    @location(9) flags: u32,
    @location(10) tint: vec4<f32>,
    @location(11) uv_matrix: vec4<f32>,
    @location(12) uv_offset: vec2<f32>,
    @location(13) emissive: f32,
    @location(14) lod_fade: f32,
};

struct VertexOutput {
    // Deux passes posent les mêmes sommets et comparent leurs profondeurs au bit près.
    @invariant @builtin(position) clip_position: vec4<f32>,
    @location(0) world_normal: vec3<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) world_position: vec3<f32>,
    @location(3) @interpolate(flat) alpha_threshold: f32,
    @location(4) color: vec4<f32>,
    @location(5) @interpolate(flat) flags: u32,
    @location(6) @interpolate(flat) lod_fade: f32,
    @location(7) @interpolate(flat) emissive: f32,
};

/// Ce que la passe de scène écrit, et qui n'est pas la couleur.
///
/// L'occlusion ambiante a besoin de deux choses que seul le shader d'éclairage connaît : la
/// **normale** de la surface — la reconstruire depuis la profondeur donnerait n'importe quoi sur
/// un grillage ou un buisson découpé à l'alpha, dont la silhouette n'est pas celle de la
/// géométrie — et **la part d'ambiance** dans la couleur finale.
///
/// Cette seconde valeur est le cœur du procédé. Une occlusion ambiante ne doit assombrir que la
/// lumière qui vient de partout ; le soleil, lui, projette des ombres et ne se laisse pas éteindre
/// par un recoin. Appliquer l'occlusion sur l'image finie — ce que fait tout filtre posé après
/// coup — noircirait la lumière directe avec le reste, et c'est ce qui donne aux occlusions
/// ambiantes mal branchées leur cerne gris caractéristique autour de chaque objet en plein soleil.
/// En transportant la fraction ambiante, la composition sait exactement combien elle a le droit
/// de retirer.
struct SceneOutput {
    @location(0) color: vec4<f32>,
    /// xyz = normale monde, w = part d'ambiance dans `color`.
    @location(1) surface: vec4<f32>,
};

/// Luminance perçue. La part d'ambiance est un scalaire et non une couleur : la retirer
/// canal par canal demanderait une seconde cible, pour une différence de teinte que le fondu
/// très doux de l'occlusion ne laisse pas voir.
fn luminance(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
}

// ---------------------------------------------------------------------------------------------
// Fondu de niveau de détail
// ---------------------------------------------------------------------------------------------
//
// Basculer d'un coup de la géométrie fine à sa version lointaine se voit, même très loin : tout
// un pan de paysage change de silhouette sur une seule image. Un fondu classique demanderait de
// mélanger deux géométries opaques, donc de les trier — impossible à faire proprement.
//
// La parade est le tramage : sur la bande de transition, chaque pixel est tiré au sort et revient
// soit à la version fine, soit à la version lointaine, l'autre étant rejetée par `discard`. Les
// deux tirages utilisent le *même* motif avec des seuils complémentaires, donc chaque pixel est
// couvert exactement une fois — ni trou sur le ciel, ni double écriture. À mesure qu'on s'éloigne,
// la proportion glisse de l'une vers l'autre, et le tampon de profondeur fait le reste.

/// `render::LOD_FADE_BAND`.
const LOD_FADE_BAND: f32 = 4096.0;

/// Bruit à gradient entrelacé (Jimenez) : un motif fin, sans structure visible, et stable d'une
/// image à l'autre puisqu'il ne dépend que de la position du pixel à l'écran.
///
/// L'anticrénelage temporel, lui, veut l'inverse : un motif qui glisse à chaque image, et dont la
/// moyenne est un vrai fondu.
fn dither_threshold(place: vec2<f32>) -> f32 {
    let pixel = place + frame.phase.x * 5.588238;
    return fract(52.9829189 * fract(dot(pixel, vec2<f32>(0.06711056, 0.00583715))));
}

// ---------------------------------------------------------------------------------------------
// Lumières locales
// ---------------------------------------------------------------------------------------------
//
// Le jeu pose des sources ponctuelles partout où il faut de la lumière sans soleil : un bidon en
// flammes, une ampoule sous un auvent, un néon de casino. Elles n'ont ni direction ni ombre —
// mesuré sur les 305 lumières de la Mojave, aucune n'est un projecteur — donc une sphère de
// couleur et de portée suffit à les décrire toutes.
//
// L'atténuation s'annule *à* la portée et non asymptotiquement : sans ça, il faudrait éclairer
// toute la carte avec chaque lampe. La fenêtre quadratique `1 - (d/r)²` a l'avantage d'arriver à
// zéro avec une pente nulle, donc sans le cercle net qu'un `1 - d/r` laisserait au sol. Le plugin
// donne un exposant par lumière ; il vaut 1 pour 288 des 305, et le reste se partage entre un
// halo plus large (0,5) et plus resserré (2).
struct Lighting {
    diffuse: vec3<f32>,
    specular: vec3<f32>,
}

// Demi-vecteur de Blinn-Phong. À contre-jour les deux directions peuvent
// s'annuler. L'atténuation rasante évite un reflet sur la face non éclairée.
fn highlight(n: vec3<f32>, eye: vec3<f32>, light: vec3<f32>) -> f32 {
    let h = eye + light;
    let cosine = clamp(dot(n, h) * inverseSqrt(max(dot(h, h), 1e-10)), 0.0, 1.0);
    return pow(cosine, 32.0) * max(dot(n, light), 0.0);
}

// `geometric` cherche l'ombre ; nulle, elle dit qu'il n'y en a pas à chercher (une fumée).
fn local_lights(world_position: vec3<f32>, geometric: vec3<f32>, n: vec3<f32>, eye: vec3<f32>, gloss: f32, skin: Skin, matter: Matter) -> Lighting {
    var specular = vec3<f32>(0.0);
    var total = vec3<f32>(0.0);
    let nv = max(dot(n, eye), 1e-3);
    let count = u32(frame.light_count.x);
    let shaded = any(geometric != vec3<f32>(0.0));
    for (var i = 0u; i < count; i = i + 1u) {
        let light = frame.light_position[i];
        let to_light = light.xyz - world_position;
        let distance = length(to_light);
        if (distance >= light.w) {
            continue;
        }

        let falloff = 1.0 - (distance / light.w) * (distance / light.w);
        // Une ampoule n'est pas un point : elle a une taille, et sa lumière déborde un peu
        // derrière l'arête qu'elle éclaire. Sans ce débord, les faces rasantes basculent d'un
        // coup dans le noir et le décor se découpe en facettes.
        let direction = to_light / max(distance, 0.001);
        let lambert = clamp((dot(n, direction) + 0.2) / 1.2, 0.0, 1.0);
        var radiance = frame.light_color[i].rgb * pow(falloff, frame.light_color[i].w);
        var shadow = vec2<f32>(1.0, 0.0);
        // Sous un millième, l'ombre ne se verrait pas : c'est le bord de la portée d'une lampe.
        // Une mèche brille encore quand la lampe est derrière elle : son ombre se demande toujours.
        if (shaded && (lambert > 0.0 || skin.quality > 0.0 || matter.kind == KIND_HAIR) && max(radiance.r, max(radiance.g, radiance.b)) > 0.001) {
            shadow = lamp_shadow(i, world_position, geometric);
            if (shadow.x <= 0.0) { continue; }
        }
        if (skin.quality > 0.0) {
            total += radiance * skin_penumbra(skin, shadow.x)
                   * skin_diffuse(skin, dot(n, direction), lambert, max(-dot(eye, direction), 0.0));
            radiance *= shadow.x;
            specular += radiance * skin_highlight(skin, n, eye, direction);
        } else {
            radiance *= shadow.x;
            total += radiance * lambert;
            if (matter.kind == KIND_HAIR) {
                specular += radiance * hair_glint(matter, n, eye, direction);
            } else if (matter.kind != KIND_MATTE) {
                let nl = dot(n, direction);
                if (nl > 0.0) {
                    let size = clamp(0.1 * light.w / max(distance, 1.0), 0.32, 0.7);
                    let a2 = min(matter.a * matter.a + size * size, 1.0);
                    specular += radiance * lamp_glint(a2, nl, nv, dot(eye, direction), shadow.y);
                }
            } else if (gloss > 0.0) {
                specular += radiance * highlight(n, eye, direction);
            }
        }
    }
    if (frame.spill_count.x > 0.0) { total += spilled(world_position, n); }
    if (matter.kind != KIND_MATTE) {
        if (matter.kind != KIND_HAIR) { specular *= matter.f0; }
        // Dix lampes sans ombre s'additionnent là où une pièce n'en montrerait que deux ou trois :
        // le reflet plafonne au niveau d'une surface blanche.
        return Lighting(total, specular / (1.0 + 1.6 * luminance(specular)));
    }
    return Lighting(total, select(specular * gloss, specular, skin.quality > 0.0));
}

// Repère cotangent de Christian Schüler. Garder la même échelle pour les deux
// dérivées préserve les UV étirés. Le signe du déterminant de la projection
// tient compte de l'axe vertical de l'écran sans annuler les UV en miroir.
fn mapped_surface(n: vec3<f32>, px: vec3<f32>, py: vec3<f32>,
                  ux: vec2<f32>, uy: vec2<f32>, texel: vec4<f32>) -> vec4<f32> {
    let a = cross(py, n);
    let b = cross(n, px);
    let t = a * ux.x + b * uy.x;
    let v = a * ux.y + b * uy.y;
    let scale2 = max(dot(t, t), dot(v, v));
    let det = dot(px, a);
    if (scale2 <= 1e-20 || det == 0.0 || ux.x * uy.y == ux.y * uy.x) {
        return vec4<f32>(n, 0.0);
    }
    let m = texel.xyz * 2.0 - 1.0;
    // Les DDS du jeu suivent le V croissant du NIF. Vérifié sur la tôle de
    // Goodsprings et les plis de la veste de Doc, sans inversion du vert.
    let slope = (t * m.x + v * m.y) * (sign(det) * inverseSqrt(scale2));
    let perturbed = n * m.z + slope;
    if (dot(perturbed, perturbed) < 1e-8) {
        return vec4<f32>(n, 0.0);
    }
    return vec4<f32>(normalize(perturbed), texel.a);
}

// ---------------------------------------------------------------------------------------------
// Ombres portées
// ---------------------------------------------------------------------------------------------
//
// La carte d'ombre a été remplie depuis l'astre : chaque texel y retient la distance du premier
// obstacle rencontré dans cette direction. Un point est éclairé si sa propre distance à l'astre
// est celle qui y est inscrite, à l'ombre si elle est plus grande — quelque chose est passé
// devant. Le découpage en cascades et le cadrage des cartes sont dans `render::shadow`.

@group(2) @binding(0) var t_shadow: texture_depth_2d_array;
// Échantillonneur de **comparaison** : le GPU compare lui-même la profondeur demandée à celle
// qu'il lit, et rend la moyenne bilinéaire des quatre comparaisons. Un seul accès donne donc
// déjà un filtrage 2 x 2, gratuitement.
@group(2) @binding(1) var s_shadow: sampler_comparison;
// La profondeur des panneaux de fenêtre, pour la vue du dehors depuis une pièce.
@group(2) @binding(2) var t_opening: texture_depth_2d;

/// Interroge une cascade. Rend la part de lumière qui parvient au point, de 0 à 1.
fn shadow_in_cascade(slice: i32, layer: i32, world_position: vec3<f32>, n: vec3<f32>) -> f32 {
    // Décalage le long de la **normale**, et non de la profondeur.
    //
    // Le défaut classique d'une carte d'ombre est l'auto-ombrage. Un texel couvre plusieurs
    // pixels et n'en retient qu'une seule profondeur ; sur une surface inclinée, la moitié des
    // pixels du texel se retrouvent donc plus loin que ce qui est inscrit, et se déclarent à
    // l'ombre d'eux-mêmes. Il en sort des rayures — l'« acné » des cartes d'ombre.
    //
    // Reculer la profondeur comparée les efface, mais décolle du même coup les ombres du sol :
    // l'objet paraît flotter au-dessus de la sienne, ce qu'on appelle l'effet Peter Pan. Décaler
    // le **point interrogé** le long de la normale, lui, glisse le long de la surface : le
    // contact reste net et l'auto-ombrage disparaît. Le décalage vaut un texel, agrandi quand la
    // lumière rase la surface — c'est là qu'un texel couvre le plus de profondeur.
    let texel = frame.shadow_texels[slice];
    let grazing = 1.0 - abs(dot(n, frame.shadow_light.xyz));
    let probe = world_position + n * texel * (1.0 + grazing * 2.0);

    let projected = frame.shadow_matrix[slice] * vec4<f32>(probe, 1.0);
    // La projection est orthographique : pas de division par w à faire, et la matrice a déjà
    // replié le résultat en coordonnées de texture.
    let uv = projected.xy;
    if (any(uv < vec2<f32>(0.0)) || any(uv > vec2<f32>(1.0)) || projected.z > 1.0) {
        return 1.0;
    }

    // Neuf prélèvements en carré. Chacun valant déjà une moyenne de quatre texels, le filtre
    // couvre six texels de côté pour neuf accès mémoire — de quoi adoucir le bord d'ombre sans
    // le rendre flou.
    let step = 1.0 / f32(textureDimensions(t_shadow).x);
    var lit = 0.0;
    for (var y = -1; y <= 1; y++) {
        for (var x = -1; x <= 1; x++) {
            let at = uv + vec2<f32>(f32(x), f32(y)) * step;
            lit = lit + textureSampleCompareLevel(t_shadow, s_shadow, at, slice + layer, projected.z);
        }
    }
    return lit / 9.0;
}

/// Part de lumière directionnelle qui atteint réellement ce point.
fn sun_shadow(world_position: vec3<f32>, n: vec3<f32>) -> f32 {
    let cloudy = cloud_shade(world_position);
    return cloudy * cast_shadow(world_position, n);
}

fn cast_shadow(world_position: vec3<f32>, n: vec3<f32>) -> f32 {
    if (!RAYS || frame.materials.z < 1.0) {
        let wide = mapped_shadow(world_position, n, 0);
        if (wide <= 1.0 - frame.shadow_light.w + 0.001) { return wide; }
        cut_by_body = person_sun(world_position, n);
        return min(wide, 1.0 - frame.shadow_light.w * (1.0 - cut_by_body));
    }
    let strength = frame.shadow_light.w;
    if (strength <= 0.0) { return 1.0; }
    // Les feuillages ploient au vent : leur ombre reste celle des cartes, dans leurs propres tranches.
    let leaves = mapped_shadow(world_position, n, CASCADES);
    if (leaves <= 1.0 - strength + 0.001) { return leaves; }
    return min(leaves, 1.0 - strength * (1.0 - sun_ray(world_position, n)));
}

fn mapped_shadow(world_position: vec3<f32>, n: vec3<f32>, layer: i32) -> f32 {
    let strength = frame.shadow_light.w;
    if (strength <= 0.0) {
        return 1.0;
    }

    // La profondeur **le long de l'axe de vue**, celle sur laquelle les tranches ont été
    // découpées. Prendre la distance à l'œil ferait désigner la cascade suivante dans les coins
    // de l'image, où elle est plus grande de moitié.
    let depth = dot(world_position - frame.camera_pos.xyz, frame.camera_forward.xyz);

    // Extinction au loin : sans elle, la dernière cascade s'arrêterait sur une frontière nette
    // en travers du paysage, et la frontière avancerait avec le joueur.
    // La carte du lointain est centrée sur le joueur : sa portée se compte de l'œil, pas le long du
    // regard, qui irait chercher les coins de l'image hors de la carte.
    let fade_to = frame.shadow_splits[CASCADES - 1];
    let away = distance(world_position, frame.camera_pos.xyz);
    let fade = clamp((fade_to - away) / (fade_to * 0.2), 0.0, 1.0);
    if (fade <= 0.0) {
        return 1.0;
    }

    var slice = -1;
    var slice_from = 0.0;
    for (var i = 0; i < CASCADES; i++) {
        if (depth < frame.shadow_splits[i]) {
            slice = i;
            break;
        }
        slice_from = frame.shadow_splits[i];
    }
    if (slice < 0) {
        return 1.0;
    }

    var lit = shadow_in_cascade(slice, layer, world_position, n);
    // Les deux cascades voisines n'ont ni la même résolution ni le même ancrage : passer de
    // l'une à l'autre d'un pixel au suivant laisserait une couture visible en travers du sol.
    // On les mélange sur le dernier dixième de la tranche.
    let split = frame.shadow_splits[slice];
    let blend_from = mix(split, slice_from, 0.1);
    if (slice + 1 < CASCADES && depth > blend_from) {
        let t = (depth - blend_from) / max(split - blend_from, 1.0);
        lit = mix(lit, shadow_in_cascade(slice + 1, layer, world_position, n), clamp(t, 0.0, 1.0));
    }

    return 1.0 - (1.0 - lit) * strength * fade;
}

@vertex
fn vs_main(model: VertexInput, instance: InstanceInput) -> VertexOutput {
    return place_model(model, instance);
}

// La visée reprend le calcul exact de profondeur du corps. L'attribut
// supplémentaire n'est lié que pour les morceaux portant le membre choisi.
@vertex
fn vs_limb(model: VertexInput, instance: InstanceInput, @location(15) mask: vec4<f32>) -> VertexOutput {
    var out = place_model(model, instance);
    out.color = mask;
    return out;
}

@fragment
fn fs_limb(in: VertexOutput) -> @location(0) vec4<f32> {
    let normal = in.world_normal / max(length(in.world_normal), 0.001);
    let view = normalize(frame.camera_pos.xyz - in.world_position);
    // Des lignes de balayage franches, et un liseré plein sur le contour, comme dans le jeu.
    let edge = smoothstep(0.42, 0.8, 1.0 - abs(dot(normal, view)));
    let line = select(0.42, 1.0, fract(in.clip_position.y / 5.0) > 0.4);
    let mask = smoothstep(0.04, 0.9, in.color.a);
    // Les couleurs du HUD sont déjà à la luminosité de l'écran. Compenser
    // l'exposition de la pièce pour ne pas noyer le repère sous le halo.
    let light = (0.5 * line + 0.55 * edge) / max(frame.tonemap.x, 0.01);
    return vec4<f32>(in.color.rgb * in.color.rgb * light, mask * mix(0.72, 0.96, edge));
}

fn place_model(model: VertexInput, instance: InstanceInput) -> VertexOutput {
    if ((instance.flags & (FLAG_FINE | FLAG_GROUND | FLAG_SKIN)) == (FLAG_FINE | FLAG_GROUND)) { return fine_ground(model.position.xy, instance); }
    let model_matrix = mat4x4<f32>(
        instance.model_matrix_0,
        instance.model_matrix_1,
        instance.model_matrix_2,
        instance.model_matrix_3,
    );

    var out: VertexOutput;
    var world_position = model_matrix * vec4<f32>(model.position, 1.0);
    // L'échelle des instances étant uniforme, la partie 3x3 de la matrice suffit pour les
    // normales : pas besoin de son inverse transposée.
    let normal_matrix = mat3x3<f32>(
        model_matrix[0].xyz,
        model_matrix[1].xyz,
        model_matrix[2].xyz,
    );
    out.world_normal = normal_matrix * model.normal;
    // L'herbe et le feuillage ploient. La prise au vent voyage dans l'alpha des couleurs par
    // sommet, qui perd du même coup son sens d'opacité (rendu à 1 dans l'étage de fragments).
    if ((instance.flags & FLAG_SWAY) != 0u) {
        let bend = wind_sway(world_position.xyz, model.color.a, frame.wind, frame.camera_pos.w);
        world_position = vec4<f32>(world_position.xyz + bend, 1.0);
        out.world_normal = wind_normal(out.world_normal, bend);
    }
    out.world_position = world_position.xyz;
    out.clip_position = frame.view_proj * world_position;

    // Transformation des coordonnées de texture : partie linéaire (rotation, échelle) puis
    // translation. L'identité laisse les UV du fichier intactes, ce qui est le cas général.
    let uv_matrix = mat2x2<f32>(instance.uv_matrix.xy, instance.uv_matrix.zw);
    out.uv = uv_matrix * model.uv + instance.uv_offset;
    out.alpha_threshold = instance.alpha_threshold;
    out.color = model.color * instance.tint;
    out.flags = instance.flags;
    out.lod_fade = instance.lod_fade;
    out.emissive = instance.emissive;
    return out;
}

@fragment
fn fs_main(in: VertexOutput) -> SceneOutput {
    return shade_model(in);
}

/// Distance sur laquelle une particule s'efface en approchant du décor derrière elle, en
/// unités : un peu moins d'un mètre et demi.
const SOFT_RANGE: f32 = 96.0;

// Particules douces. Un quad de fumée qui traverse le sol ou un mur s'y coupait net, en une
// ligne droite qui trahit la carte postale ; la poussière posée au ras du désert en dessinait
// une à chaque particule. On compare donc la profondeur du fragment à celle du décor déjà
// dessiné derrière lui — la passe de l'eau la tient en lecture seule — et la particule
// s'efface à mesure que l'écart se referme.
@fragment
fn fs_particle(in: VertexOutput) -> SceneOutput {
    var out = shade_model(in);
    let nf = frame.view_params.xy;
    let here = nf.x * nf.y / (nf.y - in.clip_position.z * (nf.y - nf.x));
    let gap = water_z(vec2<i32>(in.clip_position.xy)) - here;
    var soft = clamp(gap / SOFT_RANGE, 0.0, 1.0);
    if (is_veil(in.flags)) {
        // Celle qui émet garde sa lumière là où les autres rangent leur distance.
        let range = select(in.emissive, 24.0, (in.flags & FLAG_GLOW) != 0u || in.emissive <= 0.0);
        soft = veil_contact(gap, here, range);
    }
    if ((in.flags & FLAG_ADDITIVE) != 0u) {
        out.color = vec4<f32>(out.color.rgb * soft, out.color.a);
    } else {
        out.color.a *= soft;
    }
    return out;
}

// Le dehors vu par une fenêtre : rejeter ce qui se trouve entre l'œil et la vitre, et tout ce qui
// n'est derrière aucune vitre, où la profondeur est restée à 1.
fn beyond_opening(clip: vec4<f32>, flags: u32) {
    if (frame.opening.x >= 0.0) { return; }
    let opening = textureLoad(t_opening, vec2<i32>(clip.xy), 0);
    if (clip.z <= opening) { discard; }
    // La façade d'où l'on sort par une porte tombe juste : seul son mur est de trop, voir `walled_up`.
    if ((flags & (FLAG_SHELL | FLAG_SKIN)) == FLAG_SHELL && frame.door[2].x <= 0.0) {
        let nf = frame.view_params.xy;
        let pane = nf.x * nf.y / (nf.y - opening * (nf.y - nf.x));
        let here = nf.x * nf.y / (nf.y - clip.z * (nf.y - nf.x));
        if (here < pane + SHELL_MARGIN) { discard; }
    }
}

// Le mur où s'ouvre la porte d'en face, vu par la nôtre : elles n'ont pas la même taille, et il en
// boucherait les bords. Les personnages, eux, restent entiers.
fn walled_up(world: vec3<f32>, normal: vec3<f32>, flags: u32) -> bool {
    if (frame.opening.x >= 0.0 || frame.door[2].x <= 0.0 || (flags & FLAG_SKIN) != 0u) { return false; }
    let past = -(frame.door[0].w + dot(world.xy - frame.camera_pos.xy, frame.door[0].xy));
    return past < frame.door[2].w && abs(dot(normal.xy, frame.door[0].xy)) > 0.7 * length(normal);
}

fn shade_model(in: VertexOutput) -> SceneOutput {
    seed_rays(in.clip_position.xy);
    // Calculées hors de tout branchement : les dérivées comparent des pixels voisins, et n'ont
    // de sens que si les quatre du bloc les évaluent.
    //
    // L'anticrénelage temporel moyenne seize échantillons par pixel : la texture peut donc se
    // lire plus fin sans scintiller. Voir `Temporal::finer`.
    let finer = select(1.0, frame.menu.y, frame.temporal.w > 0.0);
    let rawx = dpdx(in.uv);
    let rawy = dpdy(in.uv);
    let ddx = rawx * finer;
    let ddy = rawy * finer;
    let px = dpdx(in.world_position);
    let py = dpdy(in.world_position);
    let nx = dpdx(in.world_normal);
    let ny = dpdy(in.world_normal);

    beyond_opening(in.clip_position, in.flags);
    if (walled_up(in.world_position, in.world_normal, in.flags)) { discard; }

    var lod_fade = in.lod_fade;
    if (lod_fade > 1.0) {
        // Un bloc lointain : chaque pixel apparaît à sa propre distance.
        lod_fade = saturate((distance(in.world_position, frame.camera_pos.xyz) - lod_fade + 1.0) / LOD_FADE_BAND);
    }
    if (lod_fade < 1.0) {
        let threshold = dither_threshold(in.clip_position.xy);
        if (lod_fade >= 0.0) {
            // Version lointaine, qui apparaît : on ne garde que la fraction déjà acquise.
            if (threshold >= lod_fade) {
                discard;
            }
        } else if (threshold < -lod_fade) {
            // Version fine, qui s'efface : exactement le complément du test ci-dessus.
            discard;
        }
    }

    var tex_color: vec4<f32>;
    var hollow = Relief(in.uv, 1.0, 1.0);
    var soil = vec4<f32>(0.0, 0.0, -1.0e6, 0.0);
    var ground_slope = vec3<f32>(0.0, 0.0, 1.0);
    var cover = 0.0;
    var patches = vec4<f32>(0.0);
    var vertex_color = in.color;
    let has_normal = frame.light_count.y > 0.0 && any(textureDimensions(t_normal, 0) > vec2<u32>(1u));
    let is_ground = (in.flags & FLAG_GROUND) != 0u;
    let relief = 1.0 - smoothstep(1100.0, 3700.0, length(frame.camera_pos.xyz - in.world_position));
    if (is_ground) {
        if ((in.flags & FLAG_FINE) == 0u && refined(in.world_position.xy)) { discard; }
        soil = soil_at(in.world_position.xy);
        let border = (in.flags & FLAG_BORDER) != 0u;
        if (border) {
            let weight = ground_weight(in.world_position.xy, in.color.rg);
            vertex_color = vec4<f32>(1.0, 1.0, 1.0, weight);
        }
        if (vertex_color.a <= 0.0) { discard; }
        if (has_normal) { hollow = relief_at(in.uv, rawx, rawy, in.world_position, px, py, normalize(in.world_normal), true); }
        let ground = sample_ground(hollow.uv, ddx, ddy, has_normal && relief > 0.0);
        tex_color = ground.color;
        if (border) { tex_color.a = 1.0; }
        ground_slope = ground.slope;
        if (soil.x + soil.y > 0.004) { patches = soil_patches(in.world_position.xy); }
        cover = fine_sand(in.world_position.xy, soil.x, soil.z - in.world_position.z, patches);
        if (cover > 0.0) {
            // Un quart d'image par pixel : le niveau où il n'en reste que la teinte.
            let mean = textureSampleGrad(t_diffuse, s_diffuse, in.uv, vec2<f32>(0.25, 0.0), vec2<f32>(0.0, 0.25)).rgb;
            tex_color = vec4<f32>(sanded(tex_color.rgb, mean, cover), tex_color.a);
            ground_slope = mix(ground_slope, vec3<f32>(0.0, 0.0, 1.0), 0.8 * cover);
            hollow.open = mix(hollow.open, 1.0, 0.8 * cover);
        }
    } else {
        // Après le rejet de certains fragments, réutiliser les dérivées
        // du bloc complet. Sinon le bloom étale des taches noires sous llvmpipe.
        let solid = in.alpha_threshold <= 0.0 && (in.flags & FLAG_SMOOTH) == 0u && (in.flags & 0xFFFFu) != 1024u;
        if (has_normal && solid) {
            hollow = relief_at(in.uv, rawx, rawy, in.world_position, px, py, normalize(in.world_normal), false);
        }
        tex_color = textureSampleGrad(t_diffuse, s_diffuse, hollow.uv, ddx, ddy);
    }
    // La couleur par sommet module la diffuse : occlusion pré-calculée sur les modèles, et
    // opacité des couches de terrain (routes fondues dans la terre).
    //
    // Sauf sur une plante, où son alpha a été réquisitionné pour dire la prise au vent. Le
    // laisser passer effacerait le pied de chaque touffe d'herbe, puis la touffe entière une
    // fois le test alpha appliqué — c'est très exactement le défaut que `FLAG_SWAY` hérite de
    // `TallGrassShaderProperty`, sauf qu'il vaut désormais aussi pour le feuillage.
    if ((in.flags & FLAG_SWAY) != 0u) {
        vertex_color.a = 1.0;
    }
    if ((in.flags & FLAG_TINTED) != 0u) {
        vertex_color = vec4<f32>(vertex_color.rgb * 2.0, vertex_color.a);
    }
    var base = tex_color * vertex_color;

    // Test alpha : feuillages, grillages, panneaux ajourés. Le rejet doit venir avant tout
    // calcul d'éclairage pour ne pas payer inutilement.
    let away_from_eye = distance(in.world_position, frame.camera_pos.xyz);
    let least = hold_at(in.flags, in.alpha_threshold, vertex_color.a, in.clip_position.xy, away_from_eye, in.uv);
    base.a = hair_alpha(in.flags, tex_color.a, vertex_color.a, in.uv, ddx, ddy, away_from_eye);
    if (in.alpha_threshold > 0.0 && base.a < least) {
        discard;
    }

    var lit: vec3<f32>;
    var opacity = base.a;
    // Ce que l'ambiance seule apporte, et la normale : les deux voyagent vers la passe
    // d'occlusion. Nuls par défaut, ce qui met d'office hors de sa portée tout ce qui ne
    // reçoit pas de lumière — flammes, halos, panneaux lumineux.
    var ambient_term = vec3<f32>(0.0);
    var surface_normal = vec3<f32>(0.0);
    if ((in.flags & FLAG_UNLIT) != 0u) {
        // Matériau auto-illuminé : la texture *est* le résultat. L'éclairer reviendrait à
        // assombrir une flamme ou un halo censé être sa propre source de lumière.
        lit = base.rgb;
        if ((in.flags & FLAG_GLOW) != 0u) { lit *= max(emitted(in.emissive), vec3<f32>(0.02)); }
    } else if ((in.flags & (FLAG_PARTICLE | FLAG_SKIN)) == FLAG_PARTICLE) {
        // Fumée, vapeur, poussière : un quad sans normale, qui figure un petit volume. Toute sa
        // surface voit le ciel, et la moitié environ voit l'astre — d'où une directionnelle à
        // demi, plus la diffusion avant qui allume une volute vue à contre-jour. Sans cela la
        // fumée gardait la couleur de sa texture à toute heure : blanche en pleine nuit.
        let toward = normalize(in.world_position - frame.camera_pos.xyz);
        // Elle demande de voir le disque à travers la volute : au ras de l'horizon le relief le
        // cache, et elle s'éteint avec la force de ses rayons.
        let glow = pow(max(dot(toward, frame.sun_direction.xyz), 0.0), 6.0) * frame.sun_direction.w;
        // Faute de normale, rien n'éteint l'astre quand il passe sous l'horizon : c'est sa hauteur
        // qui s'en charge, à demi au ras du sol et nulle six degrés plus bas. Sans elle le
        // soleil couché éclairait encore la vapeur de Helios One en pleine nuit.
        let sun_seen = clamp(frame.sun_direction.z * 5.0 + 0.5, 0.0, 1.0);
        let moon_seen = clamp(frame.moon.z * 5.0 + 0.5, 0.0, 1.0);
        let direct = (0.5 + glow) * frame.sun_direction.w * sun_seen + 0.5 * frame.sunlight.w * moon_seen;
        let lamps = local_lights(in.world_position, vec3<f32>(0.0), -toward, -toward, 0.0, Skin(base.rgb, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0), no_matter(base.rgb));
        // Une fumée se voit devant le ciel et ne peut pas l'éclipser. À 19 h 40 l'ambiance du
        // jeu vaut encore 0,9 fois celle de 19 h, quand son horizon a perdu les trois quarts de
        // sa clarté : les volutes de Primm y brillaient comme des néons.
        ambient_term = base.rgb * frame.ambient.rgb * frame.dusk.w;
        lit = ambient_term + base.rgb * (frame.sunlight.rgb * (direct * SUN_GAIN * frame.dusk.w) + lamps.diffuse);
        if (is_veil(in.flags) && frame.haze.w <= 0.5) {
            // Sous un toit, la brume garde la clarté que le jeu lui a peinte.
            ambient_term = vec3<f32>(0.0);
            lit = base.rgb;
        }
    } else {
        let geometric = normalize(in.world_normal);
        var n = geometric;
        var gloss = 0.0;
        var normal_alpha = 0.0;
        let units = (length(px) + length(py)) / max(length(rawx) + length(rawy), 1e-8);
        let grain = skin_grain(in.flags, in.uv, ddx, ddy, distance(frame.camera_pos.xyz, in.world_position), units);
        // Longueur de la normale filtrée : elle raccourcit quand le relief se disperse.
        var evenness = 1.0;
        var strands = vec3<f32>(0.0);
        var n_texel = vec4<f32>(0.5, 0.5, 1.0, 0.0);
        // La normale de repli 1×1 reprend exactement le rendu sans carte.
        if (has_normal && is_ground && relief > 0.0) {
            let sample = vec4<f32>(ground_slope * 0.5 + 0.5, 0.0);
            let surface = mapped_surface(geometric, px, py, ddx, ddy, sample);
            n = normalize(mix(geometric, surface.xyz, 0.55 * relief));
        } else if (has_normal && !is_ground) {
            let texel = textureSampleGrad(t_normal, s_normal, hollow.uv, ddx, ddy);
            let folds = expression_folds(in.flags, in.uv, in.emissive, distance(frame.camera_pos.xyz, in.world_position));
            let pores = vec4<f32>(-0.5 * (grain.slope + folds.xy), 0.0, 0.0);
            let away = distance(frame.camera_pos.xyz, in.world_position);
            let worn = cloth_grain(in.flags, in.uv, ddx, ddy, away, units, texel.a);
            strands = hair_strands(in.flags, in.uv, ddx, ddy, away, units);
            // Au fond d'un pli, la lumière revient plus rare et plus rouge.
            base = vec4<f32>(base.rgb * (vec3<f32>(1.0) - folds.z * vec3<f32>(0.18, 0.28, 0.30)), base.a);
            base = vec4<f32>(base.rgb * worn.shade * (1.0 + 0.7 * strands.z), base.a);
            let threads = vec4<f32>(-0.5 * (0.8 * worn.slope + 0.7 * strands.xy), 0.0, 0.0);
            let surface = mapped_surface(geometric, px, py, ddx, ddy, texel + pores + threads);
            n = surface.xyz;
            n_texel = texel;
            normal_alpha = texel.a;
            evenness = clamp(length(texel.xyz * 2.0 - 1.0), 0.5, 1.0);
            // Les lampes de la maison de Doc se cumulent. À 0,25 les plis
            // du tissu viraient au blanc malgré le masque de brillance.
            gloss = surface.w * 0.035;
        }
        var rock_ao = hollow.open;
        let dist = distance(frame.camera_pos.xyz, in.world_position);
        if ((in.flags & 0xFFFFu) == 1024u) {
            let stone = stone_surface(in.world_position, geometric, n, base.rgb,
                                      px, py, in.emissive, has_normal, dist);
            base = vec4<f32>(stone.color, base.a);
            n = stone.normal;
            rock_ao = stone.ambient;
        } else if ((in.flags & (FLAG_RUBBLE | FLAG_SKIN)) == FLAG_RUBBLE) {
            let grit = rubble_grit(in.uv, ddx, ddy, has_normal);
            base = vec4<f32>(base.rgb * grit.shade, base.a);
            if (has_normal) {
                n = mapped_surface(geometric, px, py, ddx, ddy, vec4<f32>(grit.slope + n_texel.xyz, n_texel.w)).xyz;
            }
        }
        var tide = Shore(0.0, 0.0, 0.0);
        let depth = soil.z - in.world_position.z;
        if (is_ground) {
            let look = soil_look(in.world_position.xy, soil.xy, cover, patches, px.xy, py.xy, dist);
            base = vec4<f32>(base.rgb * look.shade, base.a);
            let push = vec3<f32>(look.slope, 0.0);
            n = normalize(n - (push - n * dot(n, push)));
            rock_ao *= look.open;
            hollow.sun *= look.sun;
            if (depth > -14.0 && dist < 3400.0) {
                tide = shore(in.world_position.xy, depth, soil.w, frame.camera_pos.w);
                let seen = 1.0 - smoothstep(2300.0, 3400.0, dist);
                tide = Shore(tide.film * seen, tide.wet * seen, tide.foam * seen * (1.0 - smoothstep(-0.05, 0.3, depth)));
                // Entre les grains, l'eau garde la lumière : le sable mouillé fonce et se colore.
                let damp = tide.wet * (1.0 - 0.6 * smoothstep(4.0, 60.0, depth));
                base = vec4<f32>(base.rgb * mix(vec3<f32>(1.0), vec3<f32>(0.60, 0.57, 0.53), damp), base.a);
            }
        }
        if (is_ground && dist < 700.0) {
            let contact = textureSampleLevel(t_rock_contact, s_diffuse, rock_patch(in.world_position.xy) / 2048.0, 0.0).r;
            rock_ao *= 1.0 - 0.86 * contact * (1.0 - smoothstep(430.0, 700.0, dist));
        }
        var cornea: Cornea;
        if (eye_enabled(in.flags)) {
            let view = normalize(frame.camera_pos.xyz - in.world_position);
            cornea = human_eye(in.uv, ddx, ddy, geometric, view, tex_color.rgb, in.emissive);
            base = vec4<f32>(cornea.color * vertex_color.rgb, base.a);
            gloss = 0.0;
        }
        surface_normal = n;

        // Le soleil et l'ambiance viennent de la météo du plugin, qui les donne heure par heure :
        // orange rasant à l'aube, crème à midi, lavande la nuit. Le terme d'ambiance est
        // hémisphérique — plus de ciel au-dessus, plus de rebond du sol en dessous — pour que les
        // faces à l'ombre gardent du relief au lieu d'un aplat uniforme.
        // La directionnelle suit **l'astre qui est dans le ciel**, pas le soleil quoi qu'il
        // arrive. Le plugin ne donne qu'une couleur de « soleil » par moment du jour, mais celle
        // qu'il donne à la nuit est un bleu pâle de clair de lune — (166, 191, 210) pour la météo
        // claire de la Mojave. Envoyée le long du soleil, qui est alors sous terre, elle
        // n'éclairait que les *dessous* des rochers et le désert restait plat. La lune est par
        // construction au-dessus de l'horizon dès que le soleil n'y est plus : les deux termes ne
        // se recouvrent jamais, et le relais se fait tout seul au crépuscule.
        let sun = max(dot(n, frame.sun_direction.xyz), 0.0) * frame.sun_direction.w;
        let moon = max(dot(n, frame.moon.xyz), 0.0) * frame.sunlight.w;
        // Le ciel d'un côté, le sable ou le mur d'en face de l'autre : voir `bounce.wgsl`.
        let around_here = around_at(in.world_position, geometric);
        let bounce = received(around_here, n);
        // L'ombre portée ne mord que sur la directionnelle. L'ambiance vient du ciel entier et
        // continue d'éclairer ce que le soleil ne touche plus — c'est elle qui donne sa couleur
        // à l'ombre au lieu du noir, et c'est l'occlusion ambiante, pas l'ombre portée, qui a
        // le droit de la retirer. Les lampes, elles, ont leur propre position et le recoin
        // qu'elles éclairent est éclairé.
        // La pente de la géométrie seule règle le décalage de la carte d'ombre.
        // Une feuille éclairée par derrière se cherche du côté de l'astre.
        // Le bois ploie aussi, mais lui seul n'est pas découpé : la lumière ne le traverse pas.
        let leaf = (in.flags & FLAG_SWAY) != 0u && in.alpha_threshold > 0.0 && frame.materials.x > 0.0;
        // Le pied d'une touffe voit moins de ciel que sa pointe.
        if (leaf) { rock_ao *= mix(0.70, 1.0, smoothstep(0.0, 0.16, in.color.a)); }
        let lee = select(1.0, sign(dot(geometric, frame.shadow_light.xyz)), leaf);
        let seen_from = soil_open(in.world_position, soil.xy, in.flags);
        let shade = sun_shadow(seen_from, geometric * lee) * hollow.sun;
        let eye = normalize(frame.camera_pos.xyz - in.world_position);
        let curve = sqrt((dot(nx,nx) + dot(ny,ny)) / max(dot(px,px) + dot(py,py), 1e-8));
        let skin = skin_material(in.flags, in.uv, base.rgb, distance(frame.camera_pos.xyz, in.world_position), curve, gloss, grain);
        var spec_mask = normal_alpha;
        if (all(textureDimensions(t_mask, 0) == vec2<u32>(1u)) && textureLoad(t_mask, vec2<i32>(0), 0).a > 0.5) {
            // Carte sans masque : la réflectance ordinaire, partout la même.
            spec_mask = 0.14;
        }
        let bend = (dot(nx, nx) + dot(ny, ny)) / max(dot(in.world_normal, in.world_normal), 1e-8);
        let spread = min(0.25 * bend + 1.5 * (1.0 - evenness), 0.25);
        var matter = surface_matter(in.flags, skin.albedo, spec_mask, spread);
        if (matter.kind == KIND_HAIR) {
            // Les cartes de cheveux suivent la mèche dans leur axe vertical.
            let along = cross(py, n) * ddx.y + cross(n, px) * ddy.y;
            // Chaque mèche peinte penche un peu à sa façon : le reflet se brise au lieu de faire un bandeau.
            let lean = 0.45 * (clamp(luminance(tex_color.rgb) * 2.2, 0.0, 1.0) - 0.45);
            matter.strand = along * inverseSqrt(max(dot(along, along), 1e-20)) + n * (lean + 0.55 * strands.z);
        }
        // Sans reflet demandé, aucun : l'ancien lobe commun ne sert plus qu'à la peau.
        if (frame.materials.x > 0.0 && (in.flags & 128u) == 0u) { gloss = 0.0; }
        var lamps = local_lights(seen_from, geometric, n, eye, gloss, skin, matter);
        if (frame.phase.z > 0.0) {
            // Le soleil qui entre par la fenêtre, avec la tache qu'il pose.
            let facing = dot(n, frame.panes[1].xyz);
            if (facing > 0.0) {
                lamps.diffuse += frame.panes[0].rgb * (facing * window_sun(in.world_position + geometric * 2.0));
            }
        }
        lamps.diffuse = tempered(lamps.diffuse);
        ambient_term = matter.albedo * bounce * rock_ao;
        var direct = vec3<f32>(sun + moon);
        if (frame.materials.x > 0.0 && skin.quality == 0.0) {
            // Le sol n'a pas de matière propre : c'est de la terre, la plus rugueuse de toutes.
            let rough = select(matter.rough, 0.95, is_ground);
            if (leaf) {
                // Une feuille laisse passer à peu près autant qu'elle renvoie, en plus jaune.
                let d = max(-dot(n, frame.sun_direction.xyz), 0.0) * frame.sun_direction.w;
                let m = max(-dot(n, frame.moon.xyz), 0.0) * frame.sunlight.w;
                // Au pied d'une touffe, les brins s'empilent et se la prennent entre eux. Sans carte
                // d'ombre, rien ne dit si la colline d'en face cache l'astre : n'en croire qu'une part.
                let crossing = mix(0.35, 0.7, smoothstep(0.0, 0.16, in.color.a))
                    * mix(0.35, 1.0, clamp(frame.shadow_light.w, 0.0, 1.0));
                direct += (d + m) * crossing * vec3<f32>(0.36, 0.38, 0.20);
                // À contre-jour, elle s'allume : la lumière qui la traverse continue surtout tout droit.
                let through = max(-dot(eye, frame.sun_direction.xyz), 0.0);
                let by_moon = max(-dot(eye, frame.moon.xyz), 0.0);
                direct += (pow(through, 5.0) * frame.sun_direction.w * smoothstep(-0.02, 0.08, frame.sun_direction.z)
                    + pow(by_moon, 5.0) * frame.sunlight.w) * crossing * vec3<f32>(0.40, 0.38, 0.20);
            } else {
                if (matter.kind == KIND_HAIR) {
                    direct = vec3<f32>(hair_diffuse(dot(n, frame.sun_direction.xyz)) * frame.sun_direction.w
                        + hair_diffuse(dot(n, frame.moon.xyz)) * frame.sunlight.w);
                } else {
                    direct = vec3<f32>(sun * rough_diffuse(rough, n, eye, frame.sun_direction.xyz) + moon);
                }
            }
        }
        if (skin.quality > 0.0) {
            let d = frame.sun_direction.xyz;
            let m = frame.moon.xyz;
            direct = skin_diffuse(skin, dot(n, d), max(dot(n, d), 0.0), max(-dot(eye, d), 0.0)) * frame.sun_direction.w
                   + skin_diffuse(skin, dot(n, m), max(dot(n, m), 0.0), max(-dot(eye, m), 0.0)) * frame.sunlight.w;
        }
        var reaching = vec3<f32>(shade);
        if (skin.quality > 0.0) {
            // Au bord de l'ombre d'un nez ou d'un chapeau, le rouge a voyagé sous la peau.
            reaching += (skin_penumbra(skin, cut_by_body) - cut_by_body) * min(shade / max(cut_by_body, 0.05), 1.0);
        }
        lit = ambient_term + matter.albedo * (frame.sunlight.rgb * (direct * reaching) * SUN_GAIN + lamps.diffuse);
        if (matter.kind != KIND_MATTE) {
            // L'astre le plus haut mène ; à l'instant du relais les deux s'annulent.
            let by_day = frame.sun_direction.w >= frame.sunlight.w;
            let star = select(frame.moon.xyz, frame.sun_direction.xyz, by_day);
            let power = abs(frame.sun_direction.w - frame.sunlight.w) * shade * SUN_GAIN;
            var reflected = lamps.specular;
            if (power > 0.0) { reflected += frame.sunlight.rgb * glint(matter, n, eye, star) * power; }

            let nv = clamp(dot(n, eye), 0.0, 1.0);
            let share = reflected_share(matter, nv);
            let ray = unit_or(mix(reflect(-eye, n), n, matter.a * matter.a), n);
            // La pièce que ses lampes éclairent se reflète elle aussi.
            var around = surroundings(matter, ray, around_here, mix(0.4, 1.0, shade), lamps.diffuse);
            var painted = 1.0;
            if (RAYS && frame.materials.z >= 2.0 && frame.light_count.z > 0.0
                && matter.kind != KIND_HAIR && matter.kind != KIND_CLOTH && any(share > vec3<f32>(0.004))) {
                around = polished(in.world_position, geometric, reflect(-eye, n), matter.rough, around);
                // Le cube du jeu imitait ce que le rayon vient de voir.
                painted = smoothstep(0.34, 0.6, matter.rough);
            }
            // Ce que la surface reflète, elle ne le diffuse plus.
            let kept = vec3<f32>(1.0) - share;
            ambient_term = ambient_term * kept + share * around * rock_ao;
            lit = matter.albedo * kept * (frame.sunlight.rgb * (direct * shade) * SUN_GAIN + lamps.diffuse) + ambient_term;
            if (matter.kind == KIND_CLOTH) {
                // Le duvet des fibres accroche la lumière sur la silhouette.
                let rim = (1.0 - nv) * (1.0 - nv);
                lit += lit * (0.35 * rim * rim);
            }
            var mirror_mask = spec_mask;
            if (any(textureDimensions(t_mask, 0) > vec2<u32>(1u))) {
                mirror_mask = luminance(textureSampleGrad(t_mask, s_diffuse, hollow.uv, ddx, ddy).rgb);
            }
            let received = luminance(bounce + 0.5 * lamps.diffuse);
            reflected += painted * painted_mirror(matter, in.flags, ray, nv, mirror_mask, received);
            lit += reflected;
            if (matter.kind == KIND_GLASS) {
                // Le reflet d'une vitre ne s'efface pas avec elle : il la rend opaque.
                let veil = clamp(luminance(reflected + share * around) , 0.0, 1.0);
                let whole = 1.0 - (1.0 - opacity) * (1.0 - veil);
                lit = (lit - reflected) * (opacity / max(whole, 1e-3)) + reflected / max(whole, 1e-3);
                opacity = whole;
            }
        } else if (skin.quality > 0.0) {
            let spec = skin_highlight(skin, n, eye, frame.sun_direction.xyz) * frame.sun_direction.w;
            let nv = clamp(dot(n, eye), 0.0, 1.0);
            // Le duvet accroche la lumière sur le contour d'une joue.
            let rim = 1.0 - nv;
            lit *= 1.0 + 0.14 * rim * rim * rim * skin.scatter;
            ambient_term *= 1.0 + 0.14 * rim * rim * rim * skin.scatter;
            let veil = select(vec3<f32>(0.0), received(around_here, reflect(-eye, n)) * (skin_veil(skin, nv) * rock_ao), skin.quality >= 2.0);
            ambient_term += veil;
            let highlight_rgb = veil + lamps.specular + frame.sunlight.rgb * (spec * shade * SUN_GAIN);
            // Seule la peau opaque remplace l'alpha HDR par un marqueur négatif.
            // La composition l'efface. Protéger les reflets des prises voisines.
            if (skin.quality > 2.0) {
                let fraction = luminance(lit) / max(luminance(lit + highlight_rgb), 1e-4);
                opacity = -skin.scatter * fraction;
            }
            lit += highlight_rgb;
        } else if (gloss > 0.0) {
            let reflection = highlight(n, eye, frame.sun_direction.xyz) * frame.sun_direction.w;
            lit += lamps.specular + frame.sunlight.rgb * (reflection * shade * SUN_GAIN * gloss);
        }
        if (cornea.wet > 0.0) {
            let pixel = max(length(ddx), length(ddy)) / IRIS_RADIUS;
            lit += tear_film(cornea, in.world_position, geometric, eye, shade, pixel);
        }
        // Un cube noir de 1×1 distingue les matériaux sans environnement.
        if (matter.kind == KIND_MATTE && (frame.materials.x == 0.0 || eye_enabled(in.flags))
            && frame.light_count.z > 0.0 && textureDimensions(t_environment, 0).x > 1u) {
            var mask = normal_alpha;
            if (any(textureDimensions(t_mask, 0) > vec2<u32>(1u))) {
                mask = luminance(textureSampleGrad(t_mask, s_diffuse, hollow.uv, ddx, ddy).rgb);
            } else if (frame.light_count.y == 0.0) {
                mask = textureSampleGrad(t_normal, s_normal, hollow.uv, ddx, ddy).a;
            }
            // Z vertical en Mojave, Y vertical dans le cube DirectX.
            // Le premier mip adoucit les hautes lumières des cubes 32×32.
            let direction = reflect(-eye, n).xzy;
            let environment = textureSampleLevel(t_environment, s_diffuse, direction, 1.0).rgb;
            lit += environment * (0.18 * mask * (1.0 - 0.80 * frame.horizon.w) * frame.dusk.w);
        }
        if (tide.wet > 0.0) {
            lit = wet_light(lit, tide, depth, n, eye, shade);
            let froth = vec3<f32>(0.80, 0.83, 0.82) * (frame.ambient.rgb + frame.sunlight.rgb * (max(frame.sun_direction.z, 0.0) * frame.sun_direction.w * SUN_GAIN * shade * 0.32));
            lit = mix(lit, froth, 0.85 * tide.foam);
        }
        if ((in.flags & FLAG_GLOW) != 0u) {
            lit += base.rgb * textureSampleGrad(t_glow, s_diffuse, hollow.uv, ddx, ddy).rgb * emitted(in.emissive);
        }
    }

    if (is_veil(in.flags)) {
        let eye = normalize(frame.camera_pos.xyz - in.world_position);
        let normal = in.world_normal * inverseSqrt(max(dot(in.world_normal, in.world_normal), 1e-12));
        opacity *= veil_share(in.flags, abs(dot(eye, normal)));
    }

    // --- Atmosphère -------------------------------------------------------------------------
    //
    // Trois effets se cumulent, et c'est leur superposition qui donne de l'épaisseur à l'air au
    // lieu d'un simple voile gris :
    //
    // 1. la densité **décroît avec l'altitude**, donc les vallées se remplissent pendant que les
    //    crêtes émergent — c'est ce qui fait lire le brouillard comme un volume et non comme un
    //    rideau posé à distance fixe ;
    // 2. une **modulation par du bruit qui dérive** avec le vent : des bancs de poussière plus
    //    ou moins denses passent lentement devant le paysage ;
    // 3. la **diffusion avant** : en regardant vers le soleil, l'air prend sa couleur, ce qui
    //    creuse le contre-jour du matin et du soir.
    var fog_density = 0.0;
    if (frame.fog_params.z > 0.0) {
        let to_eye = in.world_position - frame.camera_pos.xyz;
        let distance = length(to_eye);
        let travelled = clamp(
            (distance - frame.fog_params.x) / max(frame.fog_params.y - frame.fog_params.x, 1.0),
            0.0, 1.0
        );
        // L'exposant vient du plugin (`WTHR.FNAM`), et il vaut moins de 1 : le brouillard monte
        // vite sur les premières dizaines de milliers d'unités puis se tasse. C'est ce qui donne
        // la perspective aérienne — un relief déjà voilé bien avant d'avoir disparu. Une rampe
        // linéaire sur les deux cent mille unités que la météo claire annonce ne voilerait
        // strictement rien à distance de jeu.
        var density = pow(travelled, frame.fog_color.w) * frame.fog_params.z;

        // Altitude : on prend celle du milieu du segment œil-fragment, la seule qui décrive la
        // colonne d'air réellement traversée. Sur une vue plongeante depuis une crête, prendre
        // celle du fragment noierait la vallée d'un coup au lieu de l'estomper.
        let mid_height = (in.world_position.z + frame.camera_pos.z) * 0.5;
        // La référence est le niveau des vallées de la Mojave, pas l'origine du monde.
        density *= clamp(exp(-max(mid_height - 4000.0, 0.0) / max(frame.fog_params.w, 1.0)), 0.15, 1.0);

        // Poussière en suspension : deux nappes de bruit à des échelles et des vitesses
        // différentes, pour qu'aucune période ne se devine.
        let wind = frame.camera_pos.w * 0.012;
        let drift = in.world_position.xy * 0.00035;
        let dust = value_noise(drift + vec2<f32>(wind, wind * 0.35))
                 * 0.65
                 + value_noise(drift * 2.7 - vec2<f32>(wind * 0.6, wind * 0.2)) * 0.35;
        density = clamp(density * mix(0.72, 1.32, dust), 0.0, 1.0);
        // Même les crêtes au-dessus de la poussière perdent leur contraste.
        // Garder les lampes de proximité hors de cette brume supplémentaire.
        let veil = frame.horizon.w * smoothstep(2100.0, 27000.0, distance) * 0.68;
        density += (1.0 - density) * veil;
        fog_density = density;

        if ((in.flags & FLAG_ADDITIVE) != 0u) {
            // En additif, la couleur s'ajoute au fond : le brouillard doit la faire disparaître
            // en la ramenant vers zéro, pas y ajouter du gris (ce qui éclaircirait au loin).
            lit = lit * (1.0 - density);
        } else {
            // Diffusion avant : l'air éclairé de face renvoie la couleur du soleil.
            let toward_sun = max(dot(normalize(to_eye), frame.sun_direction.xyz), 0.0);
            let scatter = pow(toward_sun, 6.0) * frame.sun_direction.w;
            // La distance réelle est commune aux deux versions d'un bloc.
            // La correction reste nulle dans la cellule proche et sous un toit.
            let far = frame.haze.w * smoothstep(4096.0, 16384.0, distance);
            let dust_air = mix(frame.fog_color.rgb, distant_air(), far);
            var air = mix(dust_air, frame.sun_disc.rgb, scatter * mix(0.6, 0.25, far));
            // La même lueur que `fs_atmosphere` met derrière les montagnes.
            let facing = max(toward_sun, 0.0);
            let blaze = (0.05 + frame.sky_lower.w) * (0.07 + 0.93 * facing * facing * sqrt(facing));
            let rise = max(to_eye.z, 0.0) / max(distance, 1.0);
            air += frame.dusk.rgb * ((0.19 + 1.15 * blaze) * exp(-7.8 * rise) * far);
            lit = mix(lit, air, density);
        }
    }

    // Le brouillard remplace la couleur éclairée par celle de l'air : ce qu'il en reste, et
    // lui seul, garde une part d'ambiance qu'un recoin peut assombrir. Un rocher noyé dans la
    // poussière lointaine ne doit plus rien recevoir de l'occlusion, sans quoi on verrait des
    // creux sombres flotter dans le voile.
    var out: SceneOutput;
    out.color = vec4<f32>(lit, opacity);
    out.surface = vec4<f32>(
        fold_normal(surface_normal),
        // La prise au vent, pour que l'anticrénelage sache d'où vient ce brin d'herbe.
        select(0.0, in.color.a, (in.flags & FLAG_SWAY) != 0u),
        clamp(luminance(ambient_term * (1.0 - fog_density)) / max(luminance(lit), 1e-4), 0.0, 1.0),
    );
    return out;
}
"#;

/// De combien le soleil et les lampes l'emportent sur l'ambiance, une fois rendu à la lumière
/// directe l'avance que l'ancien pipeline lui interdisait.
///
/// Le plugin donne ses couleurs de soleil et d'ambiance en octets, donc bornées à 1, et le moteur
/// d'origine les additionnait telles quelles dans une image bornée à 1 elle aussi. Il fallait donc
/// que leur *somme* tienne sous 1 : un soleil deux fois et demie plus fort que l'ambiance, pas
/// davantage, sans quoi tout ce qu'il touchait s'écrasait en blanc.
///
/// C'est là qu'est le délavé, et non dans les textures : dehors, en plein jour, le soleil vaut
/// plutôt dix fois le ciel. Un rapport de deux et demie donne des ombres à peine plus sombres que
/// le reste, et une image dont tout le contenu tient dans le tiers du milieu de l'échelle —
/// mesuré avant ce facteur : luminance médiane 0,16 et maximum 0,81, jamais un blanc.
///
/// La scène étant maintenant en virgule flottante et développée par une courbe, elle n'a plus de
/// plafond à respecter. Ce facteur porte la directionnelle et laisse l'ambiance où elle est,
/// puisque c'est leur rapport qui fait le relief. Il vit en Rust parce que l'exposition doit le
/// connaître : c'est lui qui dit combien de lumière tombe réellement sur la scène.
///
/// **Les lampes ne le prennent pas.** Le raisonnement ci-dessus ne vaut que pour le soleil : sa
/// couleur est un octet, et rien d'autre ne pouvait la pousser au-delà de 1. Une lampe, si — son
/// `FNAM` multiplie sa couleur jusqu'à 4,0, et les artistes s'en sont servis : dans le Prospector
/// Saloon, les lumières de fenêtre valent déjà 1,3 et 2,2 contre une ambiance de 0,16, huit à
/// treize fois plus. Leur rapport à l'ambiance est donc intact, et le gain le portait à trente.
/// Mesuré là, sous `000695C5` qui pend à 35 unités d'un plateau de table : le plateau partait au
/// blanc pur et son bloom noyait la pièce, comme la chevelure du PNJ passant sous la lampe du
/// billard. Sans le gain, le grain du métal reparaît et la flaque de lumière reste une flaque.
/// L'exposition d'une pièce (`interior::room_light`) compte d'ailleurs ses lampes sans ce
/// facteur ; le shader le leur donnait quand même, et la pièce était surexposée d'autant.
pub const SUN_GAIN: f32 = 2.6;

/// Source complète du shader des modèles : le bloc d'uniformes partagé, puis le corps.
pub fn model_shader() -> String {
    model_shader_with(include_str!("trace_off.wgsl"))
}

const RAY_EXTENSIONS: &str = "enable wgpu_ray_query;\nenable wgpu_binding_array;\n";

/// Le même, dont les ombres et les reflets sont des rayons. Voir `render::trace`.
///
/// La matière et la scène des rayons y échangent leurs places : un groupe changé fait revalider tous
/// ceux qui le suivent, et la matière change à chaque lot. La scène derrière elle, l'envoi d'une image
/// de Goodsprings coûtait 2,7 ms au processeur au lieu de 0,1.
pub fn traced_model_shader() -> String {
    let source = model_shader_with(&super::trace::shader());
    let source = source.replace("@group(1)", "@group(rays)").replace("@group(4)", "@group(1)").replace("@group(rays)", "@group(4)");
    format!("{RAY_EXTENSIONS}{source}")
}

/// La lumière indirecte par rayons. Voir `render::gather`.
pub fn gather_shader() -> String {
    format!(
        "{RAY_EXTENSIONS}{}{}const SUN_GAIN: f32 = {SUN_GAIN};\nconst BRIGHTEST: f32 = {:?};\n{GLOW_AND_LAMPS}{UNFOLD_NORMAL}{POST_PRELUDE}{}\n{}\n{}",
        frame_uniform(),
        super::clouds::reader_shader(),
        super::materials::BRIGHTEST,
        super::bounce::reader_shader(),
        super::trace::shader(),
        super::gather::shader(),
    )
}

fn model_shader_with(rays: &str) -> String {
    let skin = include_str!("skin.wgsl");
    let eyes = include_str!("eyes.wgsl");
    let water = concat!(include_str!("waves.wgsl"), include_str!("water.wgsl"));
    let ground = include_str!("ground.wgsl");
    let rocks = include_str!("rocks.wgsl");
    let materials = include_str!("materials.wgsl");
    let fabric = include_str!("fabric.wgsl");
    let veils = include_str!("veils.wgsl");
    let puffs = include_str!("puffs.wgsl");
    let ahead = include_str!("ahead.wgsl");
    let spill = super::spill::shader();
    let relief = super::relief::shader();
    let soil = super::soil::shader();
    let lamps = super::lamps::reader_shader();
    let bounce = super::bounce::reader_shader();
    format!(
        "{}{}const SUN_GAIN: f32 = {SUN_GAIN};\n\
         const SHELL_MARGIN: f32 = {:?};\n\
         const BRIGHTEST: f32 = {:?};\n\
         const FLAME_GAIN: f32 = {:?};\n\
         const FLAME_DEPTH: f32 = {:?};\n\
         {WIND_SWAY}{FOLD_NORMAL}{UNFOLD_NORMAL}{GLOW_AND_LAMPS}{MODEL_SHADER_BODY}\n{rays}\n{skin}\n{eyes}\n{water}\n{ground}\n{relief}\n{soil}\n{rocks}\n{materials}\n{fabric}\n{veils}\n{puffs}\n{spill}\n{lamps}\n{bounce}\n{ahead}\n{}{}",
        frame_uniform(),
        super::clouds::reader_shader(),
        super::windows::SHELL_MARGIN,
        super::materials::BRIGHTEST,
        super::puffs::FLAME_GAIN,
        super::puffs::FLAME_DEPTH,
        super::windows::PANE_SHADER,
        super::doorway::SHADER,
    )
}

/// Source complète du shader de ciel.
pub fn sky_shader() -> String {
    format!("{}{}{SKY_SHADER}", frame_uniform(), super::clouds::reader_shader())
}

// ==========================================================================================
// 4 bis. Remplissage de la carte d'ombre
// ==========================================================================================

/// La scène vue depuis l'astre, dont on ne garde que la profondeur.
///
/// Rien d'autre n'est calculé : ni éclairage, ni brouillard, ni couleur. Le décor plein n'a même
/// pas d'étage de fragments — le rastériseur écrit la profondeur et s'arrête là, ce qui est le
/// chemin le plus court que propose le matériel.
///
/// La seule exception est la **découpe alpha**. Un buisson, un grillage, une passerelle en
/// caillebotis sont des rectangles dont la texture décide, pixel par pixel, ce qui existe : sans
/// le test, chacun projetterait l'ombre de son rectangle. C'est très visible sur la végétation de
/// la Mojave, qui est faite de quelques quads croisés. Ces lots-là passent donc par un étage de
/// fragments qui ne fait que rejeter, et par leur texture.
///
/// La matrice de la cascade en cours vit dans son propre petit uniforme plutôt que dans celui de
/// l'image : les trois passes s'enchaînent dans le même encodeur, et une écriture de tampon entre
/// deux passes n'aurait pas l'effet attendu — les commandes ne sont pas exécutées au moment où on
/// les enregistre.
pub const SHADOW_SHADER: &str = r#"
const FLAG_SWAY: u32 = 32u;

struct Cascade {
    view_proj: mat4x4<f32>,
    // xy = direction du vent, z = amplitude, w = temps en secondes. Recopiés depuis l'uniforme
    // d'image : la passe d'ombre n'a pas accès à celui-ci, et sans eux l'ombre d'un buisson
    // resterait plantée là pendant que le buisson ploie.
    wind: vec4<f32>,
};
@group(0) @binding(0) var<uniform> cascade: Cascade;

@group(1) @binding(0) var t_diffuse: texture_2d<f32>;
@group(1) @binding(1) var s_diffuse: sampler;

// Les mêmes tampons de sommets et d'instances que la passe de scène, dont on ne déclare que ce
// qui sert ici : la position, les coordonnées de texture et leur transformation, le seuil alpha,
// et — pour la végétation — la prise au vent que porte l'alpha des couleurs par sommet.
struct VertexInput {
    @location(0) position: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) color: vec4<f32>,
};

struct InstanceInput {
    @location(4) model_matrix_0: vec4<f32>,
    @location(5) model_matrix_1: vec4<f32>,
    @location(6) model_matrix_2: vec4<f32>,
    @location(7) model_matrix_3: vec4<f32>,
    @location(8) alpha_threshold: f32,
    @location(9) flags: u32,
    // Dans une copie destinée aux ombres : la prise au vent à partir de laquelle le jour passe.
    @location(14) open_above: f32,
    @location(11) uv_matrix: vec4<f32>,
    @location(12) uv_offset: vec2<f32>,
};

struct VertexOutput {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) @interpolate(flat) alpha_threshold: f32,
    // Prise au vent, comptée depuis la limite où le jour passe entre les brins.
    @location(2) tip: f32,
};

@vertex
fn vs_main(model: VertexInput, instance: InstanceInput) -> VertexOutput {
    let model_matrix = mat4x4<f32>(
        instance.model_matrix_0,
        instance.model_matrix_1,
        instance.model_matrix_2,
        instance.model_matrix_3,
    );

    var world_position = (model_matrix * vec4<f32>(model.position, 1.0)).xyz;
    if ((instance.flags & FLAG_SWAY) != 0u) {
        world_position += wind_sway(world_position, model.color.a, cascade.wind, cascade.wind.w);
    }

    var out: VertexOutput;
    out.clip_position = cascade.view_proj * vec4<f32>(world_position, 1.0);
    let uv_matrix = mat2x2<f32>(instance.uv_matrix.xy, instance.uv_matrix.zw);
    out.uv = uv_matrix * model.uv + instance.uv_offset;
    out.alpha_threshold = instance.alpha_threshold;
    out.tip = model.color.a - instance.open_above;
    return out;
}

// Aucune couleur en sortie : la passe n'a pas d'attachement de couleur, seulement la profondeur.
// Seul le rejet compte.
//
// L'opacité par sommet et la teinte de l'instance sont ignorées, contrairement à la passe de
// scène : la première ne module que les couches peintes du terrain, qui ne projettent rien, et
// la seconde n'appartient qu'aux particules, qui n'en projettent pas davantage.
@fragment
fn fs_cutout(in: VertexOutput) {
    if (textureSample(t_diffuse, s_diffuse, in.uv).a < in.alpha_threshold) {
        discard;
    }
    // Au-dessus du pied, les brins s'écartent et le jour passe entre eux : la texture ne les sépare pas
    // assez, et l'ombre d'une touffe sortait en bloc plein. Un texel sur deux, en damier, s'y laisse
    // traverser. Les neuf prélèvements du filtre le lissent à 0,06 près autour d'une demi-ombre.
    // Mesuré à 8 h 42 derrière un buisson : 27 sur 255 au lieu de 19, pour 70 au soleil.
    let cell = vec2<u32>(in.clip_position.xy);
    if (in.tip > 0.0 && ((cell.x + cell.y) & 1u) == 1u) {
        discard;
    }
}
"#;

// ==========================================================================================
// 5. Après-rendu : occlusion ambiante en espace écran
// ==========================================================================================

/// Le triangle plein écran des passes d'après-rendu, et de quoi relire la scène.
///
/// Tout se fait ici par `textureLoad` et non par échantillonnage : les coordonnées sont des
/// numéros de pixels entiers, il n'y a ni filtrage à choisir ni demi-texel à compenser, et le
/// GPU n'a besoin d'aucun sampler. Une recherche d'horizon veut de toute façon le pixel exact,
/// pas une moyenne de ses voisins.
/// Une normale en deux nombres : la sphère projetée sur un octaèdre, puis dépliée en carré. Deux
/// octets la rendent à un degré près, la moitié de la marge que l'occlusion laisse au plan tangent
/// (`TANGENT_BIAS`) ; le troisième octet de la cible revient à la prise au vent.
const FOLD_NORMAL: &str = r#"
fn fold_normal(n: vec3<f32>) -> vec2<f32> {
    let p = n.xy / max(abs(n.x) + abs(n.y) + abs(n.z), 1e-6);
    let side = vec2<f32>(select(-1.0, 1.0, p.x >= 0.0), select(-1.0, 1.0, p.y >= 0.0));
    let folded = select(p, (1.0 - abs(p.yx)) * side, n.z < 0.0);
    return folded * 0.5 + 0.5;
}
"#;

/// L'inverse de `fold_normal`.
pub(super) const UNFOLD_NORMAL: &str = r#"
fn unfold_normal(packed: vec2<f32>) -> vec3<f32> {
    let p = packed * 2.0 - 1.0;
    let z = 1.0 - abs(p.x) - abs(p.y);
    let back = max(-z, 0.0);
    let side = vec2<f32>(select(-1.0, 1.0, p.x >= 0.0), select(-1.0, 1.0, p.y >= 0.0));
    return normalize(vec3<f32>(p - side * back, z));
}
"#;

const POST_PRELUDE: &str = r#"
struct VertexOutput {
    @builtin(position) clip_position: vec4<f32>,
    /// Coordonnée de texture du même point, pour les rares passes qui échantillonnent au lieu
    /// de lire : le bloom change de résolution à chaque étage, si bien qu'un numéro de pixel de
    /// la destination ne désigne rien dans la source.
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> VertexOutput {
    let x = f32(i32(index) / 2) * 4.0 - 1.0;
    let y = f32(i32(index) & 1) * 4.0 - 1.0;
    var out: VertexOutput;
    out.clip_position = vec4<f32>(x, y, 0.0, 1.0);
    out.uv = vec2<f32>(x, -y) * 0.5 + vec2<f32>(0.5);
    return out;
}

const PI: f32 = 3.14159265359;

/// Distance à l'œil, le long de l'axe de vue, d'un pixel du tampon de profondeur.
///
/// La profondeur écrite par le GPU n'est pas linéaire : elle serre la précision près de la
/// caméra, ce qui est exactement ce qu'il faut pour trancher entre deux surfaces mais inutilisable
/// pour mesurer un écart. On revient donc à la distance vraie, en unités du jeu.
fn linear_depth(raw: f32) -> f32 {
    let near = frame.view_params.x;
    let far = frame.view_params.y;
    return near * far / (far - raw * (far - near));
}

/// Le rayon de vue d'un pixel, en coordonnées monde, **non normalisé** : sa composante le long de
/// l'axe de la caméra vaut exactement 1. Le multiplier par la distance linéaire redonne donc
/// directement la position du fragment, mesurée depuis l'œil. C'est le même calcul que celui du
/// ciel, et pour la même raison : reconstruire une position sans jamais inverser de matrice.
fn view_ray(uv: vec2<f32>) -> vec3<f32> {
    let ndc = vec2<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0);
    let tan_half = frame.camera_right.w;
    return frame.camera_forward.xyz
         + frame.camera_right.xyz * ndc.x * tan_half * frame.camera_up.w
         + frame.camera_up.xyz * ndc.y * tan_half;
}
"#;

/// L'occlusion ambiante proprement dite, façon GTAO (*ground-truth ambient occlusion*).
///
/// # Ce que le procédé calcule
///
/// L'ambiance du moteur suppose que la lumière du ciel arrive de partout à la fois. C'est vrai au
/// milieu du désert, et faux partout ailleurs : sous un porche, dans l'angle de deux murs, entre
/// deux caisses, la moitié du ciel est bouchée par le décor lui-même. Sans correction, tout le
/// jeu baigne dans la même clarté plate — c'est ce qui donne aux moteurs de cette génération leur
/// aspect « décor posé sur le sol » plutôt qu'enfoncé dedans.
///
/// # Pourquoi GTAO plutôt qu'un ramassis de points
///
/// L'occlusion ambiante d'origine (Crytek, 2007) tire des points au hasard dans une sphère et
/// compte ceux qui tombent derrière une surface. C'est une estimation, avec le grain qui va avec,
/// et elle assombrit trop : elle ne sait pas qu'un occultant proche cache plus de ciel qu'un
/// occultant lointain de même taille apparente.
///
/// GTAO fait autre chose. Il découpe l'hémisphère en quelques **tranches** passant par l'œil,
/// cherche dans chacune l'angle d'**horizon** de part et d'autre — jusqu'où le décor monte avant
/// de masquer le ciel — puis **intègre analytiquement** la portion de ciel restante, pondérée par
/// le cosinus comme le veut l'éclairage. Le résultat n'est pas une estimation mais la valeur
/// exacte de ce que les horizons trouvés impliquent, ce qui lui vaut son nom.
///
/// La différence se voit surtout là où l'ancienne méthode échoue : une surface plate en plein
/// ciel ressort à exactement 1, sans le voile gris que laisse un tirage de points.
pub const AO_SHADER: &str = r#"
@group(1) @binding(0) var t_depth: texture_depth_2d;
@group(1) @binding(1) var t_surface: texture_2d<f32>;

/// Portée de la recherche, en unités du jeu. Deux mètres : à cette distance un mur assombrit
/// nettement le sol à son pied, et un caillou n'assombrit plus rien. Chercher plus loin ferait
/// de l'occlusion ambiante une ombre portée — ce qu'elle n'est pas, et ce que le soleil fait
/// déjà.
const RADIUS: f32 = 140.0;
/// Bornes de la recherche en pixels. Le plancher évite de fouiller un disque plus petit que le
/// pixel lui-même ; le plafond garde le coût constant quand on colle le nez contre un mur, où le
/// rayon couvrirait sinon la moitié de l'écran.
const MIN_PIXELS: f32 = 2.0;
const MAX_PIXELS: f32 = 96.0;
/// Tranches de l'hémisphère, et pas de recherche le long de chacune.
const SLICES: i32 = 3;
const STEPS: i32 = 4;

/// Sinus de l'angle minimal au-dessus du plan tangent pour qu'un échantillon compte.
///
/// **C'est la correction sans laquelle le procédé s'effondre sur les sols vus en enfilade.**
/// L'intégrale de GTAO suppose que chaque horizon trouvé est un vrai obstacle ; or le premier
/// obstacle qu'un pixel rencontre est *la surface elle-même*, qui s'étend de part et d'autre
/// dans son propre plan tangent. Tant que le regard est de face, ces échantillons tombent
/// exactement sur le bord de l'hémisphère et la formule les neutralise. Vu de biais, ils
/// arrivent du côté du regard, la formule les prend pour un mur droit devant, et referme
/// l'hémisphère sur lui-même.
///
/// Mesuré sur un plan infini simulé hors GPU : sans ce rejet, un sol parfaitement plat à
/// vingt degrés sous l'horizon rend 0,84 au lieu de 1 — un voile gris sur tout le désert. Avec,
/// il rend 0,99, à la non-uniformité près des trois tranches. Le seuil est un sinus : quatre
/// centièmes, soit deux degrés au-dessus de la tangente, assez pour absorber la précision du
/// tampon de profondeur sans jamais effacer le contact d'un mur avec son sol, où l'échantillon
/// monte franchement.
const TANGENT_BIAS: f32 = 0.04;

/// Rotation et décalage de départ propres à chaque pixel, sur un pavé de 4 x 4.
///
/// Trois tranches et quatre pas ne suffisent jamais à décrire un hémisphère : pris seuls, ils
/// donnent des bandes. La parade est de faire tourner les tranches d'un pixel à l'autre selon un
/// motif qui parcourt seize orientations différentes sur un pavé de 4 x 4, puis de laisser le
/// débruitage rassembler ce que les seize voisins ont vu — soit quarante-huit tranches pour le
/// prix de trois. Ce sont les deux suites de l'article d'origine.
fn slice_rotation(p: vec2<u32>) -> f32 {
    return 0.0625 * f32(((p.x + p.y) & 3u) * 4u + (p.x & 3u));
}

fn step_offset(p: vec2<u32>) -> f32 {
    return 0.25 * f32((p.y - p.x) & 3u);
}

/// Position d'un pixel voisin, relative à l'œil. Rend `false` hors de l'écran : `textureLoad`
/// y renverrait zéro, c'est-à-dire un occultant collé au plan proche, et tout le pourtour de
/// l'image se retrouverait cerné de noir.
fn sample_position(coord: vec2<i32>, size: vec2<i32>, out_position: ptr<function, vec3<f32>>) -> bool {
    if (any(coord < vec2<i32>(0)) || any(coord >= size)) {
        return false;
    }
    let raw = textureLoad(t_depth, coord, 0);
    if (raw >= 1.0) {
        return false; // le ciel n'occulte rien
    }
    let uv = (vec2<f32>(coord) + 0.5) / vec2<f32>(size);
    *out_position = view_ray(uv) * linear_depth(raw);
    return true;
}

/// L'intégrale de la portion de ciel visible entre l'horizon `h` et la normale, pondérée par le
/// cosinus. C'est la formule fermée de l'article : le seul endroit du procédé où il n'y a rien à
/// approximer.
fn arc(h: f32, n: f32) -> f32 {
    return 0.25 * (-cos(2.0 * h - n) + cos(n) + 2.0 * h * sin(n));
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) f32 {
    let strength = frame.view_params.z;
    if (strength <= 0.0) {
        return 1.0;
    }

    let size = vec2<i32>(textureDimensions(t_depth));
    let coord = vec2<i32>(in.clip_position.xy);
    let raw = textureLoad(t_depth, coord, 0);
    let surface = textureLoad(t_surface, coord, 0);

    // Ciel, ou surface que l'ambiance n'éclaire pas : rien à occulter.
    if (raw >= 1.0 || surface.w <= 0.001) {
        return 1.0;
    }

    let eye_distance = linear_depth(raw);
    let uv = (vec2<f32>(coord) + 0.5) / vec2<f32>(size);
    let position = view_ray(uv) * eye_distance;
    // Vers l'œil. Toute la recherche se fait dans ce repère centré sur la caméra : les angles
    // et les distances y sont ceux du monde, sans avoir à passer par l'espace de vue.
    let eye = normalize(-position);
    let normal = unfold_normal(surface.xy);

    // Combien de pixels couvre le rayon de recherche à cette distance. Un objet de taille R vu
    // à la distance d occupe R / (d . tan(fov/2)) de la demi-hauteur de l'écran.
    let span = RADIUS / (eye_distance * frame.camera_right.w) * f32(size.y) * 0.5;
    if (span < MIN_PIXELS) {
        return 1.0; // trop loin pour que le voisinage dise quoi que ce soit
    }
    let reach = min(span, MAX_PIXELS);
    // De tout près, le plafond coupe la recherche à quelques unités, et quatre pas égaux enjambent le coin
    // d'une bouche ou le pli d'un col : les premiers se resserrent alors autour du pixel.
    let close = smoothstep(200.0, 500.0, span);

    let pixel = vec2<u32>(coord);
    let rotation = slice_rotation(pixel);
    let offset = step_offset(pixel);

    var visibility = 0.0;
    for (var slice = 0; slice < SLICES; slice++) {
        // Les tranches se partagent un demi-tour : au-delà, on retrouverait les mêmes plans.
        let phi = (f32(slice) / f32(SLICES) + rotation) * PI;
        let screen_dir = vec2<f32>(cos(phi), sin(phi));
        let world_dir = frame.camera_right.xyz * screen_dir.x + frame.camera_up.xyz * screen_dir.y;

        // Le plan de la tranche contient l'œil et cette direction d'écran ; sa normale les
        // exclut tous deux.
        let plane = normalize(cross(world_dir, eye));
        // Dans ce plan, deux axes : le regard, et l'écran vers `screen_dir`.
        let tangent = cross(eye, plane);

        // La normale de la surface, rabattue dans le plan de la tranche. Sa longueur dit quelle
        // part de l'hémisphère cette tranche représente : une tranche vue par la tranche compte
        // moins qu'une tranche vue de face.
        let projected = normal - plane * dot(normal, plane);
        let weight = length(projected);
        if (weight < 1e-4) {
            continue;
        }
        let axis = projected / weight;
        // Angle de la normale au regard, signé du côté de `tangent`.
        let n = sign(dot(axis, tangent)) * acos(clamp(dot(axis, eye), -1.0, 1.0));

        // Cosinus de l'horizon de chaque côté. -1 = rien en vue, l'hémisphère est ouvert
        // jusqu'à l'arrière.
        var horizon = vec2<f32>(-1.0, -1.0);
        for (var s = 0; s < STEPS; s++) {
            let along = (f32(s) + offset + 0.5) / f32(STEPS);
            let march = mix(along, along * along, close) * reach;
            let delta = vec2<i32>(round(screen_dir * march));

            for (var side = 0; side < 2; side++) {
                let neighbour = select(coord - delta, coord + delta, side == 1);
                var found = vec3<f32>(0.0);
                if (!sample_position(neighbour, size, &found)) {
                    continue;
                }
                let to_sample = found - position;
                let length_sq = dot(to_sample, to_sample);
                if (length_sq < 1e-4) {
                    continue;
                }
                let span_to_sample = sqrt(length_sq);
                // Ce qui est derrière le plan tangent ne peut rien cacher du ciel : la surface
                // elle-même, ses voisins coplanaires, et le sol qui fuit vers l'horizon.
                if (dot(to_sample, normal) <= span_to_sample * TANGENT_BIAS) {
                    continue;
                }
                // Au-delà du rayon, l'occultant s'efface progressivement. Sans cette
                // extinction, un mur lointain découperait un bord franc dans l'occlusion, et
                // le bord se déplacerait avec la caméra.
                let fade = clamp(2.0 - 2.0 * span_to_sample / RADIUS, 0.0, 1.0);
                let cosine = mix(-1.0, dot(to_sample, eye) / span_to_sample, fade);
                horizon[side] = max(horizon[side], cosine);
            }
        }

        // Les deux horizons, ramenés dans l'hémisphère de la normale : le décor situé derrière
        // la surface ne peut rien lui cacher.
        let back = acos(clamp(horizon[0], -1.0, 1.0));
        let front = acos(clamp(horizon[1], -1.0, 1.0));
        let h1 = n + max(-back - n, -PI * 0.5);
        let h2 = n + min(front - n, PI * 0.5);
        visibility += weight * (arc(h1, n) + arc(h2, n));
    }

    let ao = clamp(visibility / f32(SLICES), 0.0, 1.0);
    // La force joue en exposant : 1 laisse le résultat physique, au-delà on creuse, à 0 la
    // passe s'est déjà arrêtée plus haut.
    return pow(ao, strength);
}
"#;

/// Débruitage de l'occlusion, en deux passes séparables.
///
/// Le motif de 4 x 4 qui fait tourner les tranches laisse un grain régulier : chaque pixel n'a
/// regardé qu'une orientation sur seize. Moyenner ses voisins reconstitue les autres — mais
/// seulement ceux qui sont sur la **même surface**, faute de quoi l'ombre d'un mur baverait sur
/// le désert qui est cent mètres derrière.
///
/// # Comparer à la surface, pas à la profondeur
///
/// La façon naïve de distinguer les deux cas est de comparer les profondeurs et de rejeter les
/// écarts. Elle échoue exactement là où on a le plus besoin du débruitage : **sur un sol vu en
/// enfilade**. Le désert qui fuit vers l'horizon gagne des mètres de profondeur d'un pixel à
/// l'autre, si bien que le filtre rejette tous les voisins et se réduit au pixel central. Le
/// motif de 4 x 4 ressort alors tel quel, en hachures diagonales sur toute l'étendue plate.
///
/// Ce qu'il faut mesurer n'est pas l'écart de profondeur mais l'écart **au plan de la surface** :
/// la normale du pixel central donne son plan tangent, et un voisin posé dessus vaut zéro quelle
/// que soit l'inclinaison du sol. Un vrai décrochement, lui, s'en écarte tout de suite.
pub const AO_BLUR_SHADER: &str = r#"
@group(1) @binding(0) var t_depth: texture_depth_2d;
@group(1) @binding(1) var t_surface: texture_2d<f32>;
@group(1) @binding(2) var t_ao: texture_2d<f32>;

const BLUR_RADIUS: i32 = 3;

fn blur(coord: vec2<i32>, direction: vec2<i32>) -> f32 {
    let size = vec2<i32>(textureDimensions(t_ao));
    let dimensions = vec2<f32>(size);
    let eye_distance = linear_depth(textureLoad(t_depth, coord, 0));
    let normal = unfold_normal(textureLoad(t_surface, coord, 0).xy);
    let center = view_ray((vec2<f32>(coord) + 0.5) / dimensions) * eye_distance;
    // La normale étant unitaire, ce produit scalaire *est* la distance signée du plan tangent
    // à l'œil : un voisin coplanaire rend exactement la même valeur.
    let plane = dot(center, normal);
    // Un demi-centième de la distance : de quoi absorber la précision du tampon de profondeur
    // sans jamais franchir une arête franche.
    let tolerance = max(eye_distance * 0.005, 2.0);

    var total = 0.0;
    var weights = 0.0;
    for (var i = -BLUR_RADIUS; i <= BLUR_RADIUS; i++) {
        let at = clamp(coord + direction * i, vec2<i32>(0), size - vec2<i32>(1));
        let ray = view_ray((vec2<f32>(at) + 0.5) / dimensions);
        let neighbour = ray * linear_depth(textureLoad(t_depth, at, 0));
        let weight = exp(-abs(dot(neighbour, normal) - plane) / tolerance);
        total += textureLoad(t_ao, at, 0).r * weight;
        weights += weight;
    }
    return total / max(weights, 1e-4);
}

@fragment
fn fs_horizontal(in: VertexOutput) -> @location(0) f32 {
    return blur(vec2<i32>(in.clip_position.xy), vec2<i32>(1, 0));
}

@fragment
fn fs_vertical(in: VertexOutput) -> @location(0) f32 {
    return blur(vec2<i32>(in.clip_position.xy), vec2<i32>(0, 1));
}
"#;

/// La composition : la scène hors écran reçoit son occlusion, en gardant toute sa dynamique.
///
/// C'est ici que la part transportée par la passe de scène est dépensée. `surface.w` vaut la
/// fraction de la couleur qui vient de la lumière diffuse du ciel ; le reste — soleil, lune,
/// lampes, brouillard, matériaux auto-illuminés — traverse la composition sans y perdre un
/// photon.
///
/// Le résultat n'est pas l'image : il reste en virgule flottante, sans plafond, parce que le
/// bloom doit encore lire *combien* le soleil dépasse et non un blanc écrêté.
pub const COMPOSITE_SHADER: &str = r#"
@group(1) @binding(0) var t_scene: texture_2d<f32>;
@group(1) @binding(1) var t_surface: texture_2d<f32>;
@group(1) @binding(2) var t_ao: texture_2d<f32>;
@group(1) @binding(3) var t_skin_depth: texture_depth_2d;
@group(1) @binding(4) var t_air: texture_2d<f32>;
@group(1) @binding(5) var t_dust: texture_2d<f32>;
@group(1) @binding(6) var t_gathered: texture_2d<f32>;
@group(1) @binding(7) var t_gathered_place: texture_2d<f32>;

// Ce que les rayons ont trouvé, rapporté à ce que les sondes annonçaient. À demi-taille : on ne garde
// que les voisins de la même surface.
fn gathered(coord: vec2<i32>, n: vec3<f32>) -> vec3<f32> {
    let size = vec2<f32>(textureDimensions(t_skin_depth));
    let ray = view_ray((vec2<f32>(coord) + 0.5) / size);
    let here = ray * linear_depth(textureLoad(t_skin_depth, coord, 0));
    let last = vec2<i32>(textureDimensions(t_gathered)) - 1;
    let p = (vec2<f32>(coord) - 0.5) * 0.5;
    let base = vec2<i32>(floor(p));
    let f = p - floor(p);
    let far = length(here);
    var sum = vec3<f32>(0.0);
    var weight = 0.0;
    for (var k = 0; k < 4; k++) {
        let step = vec2<i32>(k & 1, k >> 1u);
        let at = clamp(base + step, vec2<i32>(0), last);
        let there = textureLoad(t_gathered_place, at, 0);
        if (there.x <= 0.0) { continue; }
        let point = normalize(view_ray((vec2<f32>(at * 2) + 1.0) / size)) * there.x;
        let off = abs(dot(point - here, n)) / (0.8 + far * 0.008);
        let w2 = mix(1.0 - f, f, vec2<f32>(step)) + 0.05;
        let w = w2.x * w2.y * (exp(-off) + 0.0001) * (0.01 + max(dot(unfold_normal(there.yz), n), 0.0));
        sum += textureLoad(t_gathered, at, 0).rgb * w;
        weight += w;
    }
    if (weight <= 0.0) { return vec3<f32>(1.0); }
    return sum / weight;
}

// L'air est calculé à demi-taille : des neuf voisins, on garde ceux qui sont à la même distance. Neuf
// plutôt que quatre, parce que le bruit des pas s'équilibre sur trois pixels de côté.
fn lit_air(coord: vec2<i32>) -> vec3<f32> {
    let depth = min(linear_depth(textureLoad(t_skin_depth, coord, 0)), 60000.0);
    let p = (vec2<f32>(coord) - 1.0) * 0.5;
    let base = vec2<i32>(round(p));
    let f = p - round(p);
    let last = vec2<i32>(textureDimensions(t_air)) - 1;
    var sum = vec4<f32>(0.0);
    for (var k = 0; k < 9; k++) {
        let step = vec2<i32>(k % 3, k / 3) - 1;
        let texel = textureLoad(t_air, clamp(base + step, vec2<i32>(0), last), 0);
        let w = 1.5 - abs(vec2<f32>(step) - f);
        let weight = w.x * w.y / (0.02 + abs(texel.a - depth) / depth);
        sum += vec4<f32>(texel.rgb, 1.0) * weight;
    }
    return sum.rgb / sum.w;
}

// La poussière en volume, de la même façon. Son alpha est ce qui reste du décor : la distance se relit
// donc dans la profondeur, au pixel d'où est parti chaque regard.
fn volume_dust(coord: vec2<i32>) -> vec4<f32> {
    let depth = min(linear_depth(textureLoad(t_skin_depth, coord, 0)), 60000.0);
    let p = (vec2<f32>(coord) - 1.0) * 0.5;
    let base = vec2<i32>(round(p));
    let f = p - round(p);
    let last = vec2<i32>(textureDimensions(t_dust)) - 1;
    let edge = vec2<i32>(textureDimensions(t_skin_depth)) - 1;
    var sum = vec4<f32>(0.0);
    var total = 0.0;
    for (var k = 0; k < 9; k++) {
        let texel = clamp(base + vec2<i32>(k % 3, k / 3) - 1, vec2<i32>(0), last);
        let there = min(linear_depth(textureLoad(t_skin_depth, min(texel * 2 + 1, edge), 0)), 60000.0);
        let w = 1.5 - abs(vec2<f32>(f32(k % 3), f32(k / 3)) - 1.0 - f);
        let weight = w.x * w.y / (0.02 + abs(there - depth) / depth);
        sum += textureLoad(t_dust, texel, 0) * weight;
        total += weight;
    }
    return sum / total;
}

// Diffusion en espace écran sur les seuls pixels de peau proches. Le rayon
// projeté dépend de la profondeur et du champ, y compris à résolution réduite.
fn diffuse_skin(coord: vec2<i32>, center: vec4<f32>, normal: vec3<f32>) -> vec3<f32> {
    let size = vec2<i32>(textureDimensions(t_scene));
    let z = linear_depth(textureLoad(t_skin_depth, coord, 0));
    let radius = clamp(0.27 * f32(size.y) / (2.0 * frame.camera_right.w * max(z, 0.1)), 0.0, 5.0);
    if (radius < 0.5) { return center.rgb; }
    var sum = center.rgb;
    var weight = vec3<f32>(1.0);
    // Deux couronnes décalées. Un rayon plus large pour la composante rouge.
    var offsets = array<vec2<f32>, 8>(
        vec2<f32>(0.46,0.0), vec2<f32>(-0.46,0.0), vec2<f32>(0.0,0.46), vec2<f32>(0.0,-0.46),
        vec2<f32>(0.71,0.71), vec2<f32>(-0.71,0.71), vec2<f32>(0.71,-0.71), vec2<f32>(-0.71,-0.71));
    for (var i = 0u; i < 8u; i++) {
        let at = coord + vec2<i32>(round(offsets[i] * radius));
        if (any(at < vec2<i32>(0)) || any(at >= size)) { continue; }
        let other = textureLoad(t_scene, at, 0);
        if (other.a >= 0.0) { continue; }
        let dz = abs(linear_depth(textureLoad(t_skin_depth, at, 0)) - z);
        let n = unfold_normal(textureLoad(t_surface, at, 0).xy);
        let edge = (1.0 - smoothstep(0.12, 0.65, dz)) * smoothstep(0.35, 0.9, dot(n, normal));
        let w = select(vec3<f32>(0.46,0.25,0.16), vec3<f32>(0.23,0.054,0.015), i >= 4u) * edge * -other.a;
        sum += w * other.rgb;
        weight += w;
    }
    return mix(center.rgb, sum / weight, -center.a * 0.70);
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let coord = vec2<i32>(in.clip_position.xy);
    let scene = textureLoad(t_scene, coord, 0);
    let surface = textureLoad(t_surface, coord, 0);
    let share = surface.w;
    // Occlusion éteinte : ses passes n'ont pas tourné et le tampon contient l'image d'avant.
    let ao = select(1.0, textureLoad(t_ao, coord, 0).r, frame.view_params.z > 0.0);
    // Vue de contrôle : l'occlusion seule, en niveaux de gris. Une plaine plate doit y être
    // parfaitement blanche — c'est le test qui débusque l'auto-occultation, qui la voilerait
    // uniformément sans que l'image finale le laisse voir.
    if (frame.view_params.w > 0.5) {
        if (frame.materials.z >= 3.0) { return vec4<f32>(0.4 * gathered(coord, unfold_normal(surface.xy)), 1.0); }
        return vec4<f32>(vec3<f32>(ao), 1.0);
    }
    var rgb = scene.rgb;
    if (frame.light_count.w > 2.0 && scene.a < 0.0) {
        rgb = diffuse_skin(coord, scene, unfold_normal(surface.xy));
    }
    if (frame.materials.z >= 3.0 && share > 0.0) {
        // Les rayons savent le recoin, à demi-taille ; l'occlusion garde le contact au pixel près.
        rgb *= vec3<f32>(1.0 - share) + share * sqrt(ao) * gathered(coord, unfold_normal(surface.xy));
    } else {
        rgb *= 1.0 - share * (1.0 - ao);
    }
    if (frame.materials.y > 0.0) {
        let dust = volume_dust(coord);
        rgb = rgb * dust.a + dust.rgb;
    }
    if (frame.phase.y > 0.0) { rgb += lit_air(coord); }
    if (frame.water[0].w > 0.0) {
        let size = vec2<f32>(textureDimensions(t_scene));
        let ray = view_ray(in.clip_position.xy / size);
        let depth = linear_depth(textureLoad(t_skin_depth, coord, 0));
        let medium = frame.water[1];
        // Un rayon sortant ne traverse que la colonne entre l'œil et la surface.
        let exit_z = (medium.x - frame.camera_pos.z) / max(ray.z, 0.00001);
        let path = select(depth, min(depth, exit_z), ray.z > 0.0) * length(ray);
        let absorb = max(0.0, path - medium.y) * medium.z;
        // Le soleil danse au fond. L'ombre n'est pas connue ici.
        let ground = frame.camera_pos.xyz + ray * depth;
        let bright = max(frame.sun_direction.z, 0.0) * frame.sun_direction.w;
        rgb *= caustic_gain(ground, medium.x, min(1.3 * bright, 1.0), depth * frame.camera_right.w * 2.0 / size.y);
        let tint = frame.water[0].rgb * (frame.ambient.rgb + frame.sunlight.rgb * 0.18);
        rgb = mix(tint, rgb, exp(-absorb * vec3<f32>(1.95, 1.0, 0.86)));
    }
    return vec4<f32>(rgb, 1.0);
}
"#;

/// Le bloom : la lumière qui déborde de ce qui brille.
///
/// Un objectif — et un œil — ne concentre pas toute la lumière d'un point en un point. Une source
/// très vive bave sur son voisinage, et c'est à cette bavure qu'on lit qu'elle est *vive* plutôt
/// que simplement blanche : sur un écran, le disque du soleil et une feuille de papier ont la même
/// couleur maximale, et seul le débordement les distingue.
///
/// La chaîne classique en trois temps : on ne garde que ce qui dépasse le seuil, on descend cette
/// image par moitiés successives — chaque étage floute deux fois plus large pour le même coût —
/// puis on remonte en additionnant les étages. Additionner des flous de rayons doublants donne une
/// décroissance douce et sans anneau, là où un seul flou large laisserait voir son rayon.
///
/// La descente prend treize prises en quinconce plutôt que quatre : quatre suffisent à réduire,
/// mais laissent passer les pixels isolés très vifs — une étincelle d'un pixel survit d'étage en
/// étage en clignotant dès que la caméra bouge d'un demi-pixel. Le motif large moyenne son
/// voisinage et l'éteint pour de bon.
pub const BLOOM_SHADER: &str = r#"
@group(1) @binding(0) var t_source: texture_2d<f32>;
@group(1) @binding(1) var s_linear: sampler;

fn tap(uv: vec2<f32>, offset: vec2<f32>) -> vec3<f32> {
    return textureSampleLevel(t_source, s_linear, uv + offset, 0.0).rgb;
}

/// Premier étage : l'image exposée, dont on ne retient que le dépassement.
///
/// Le seuil s'applique **après** l'exposition, donc en unités d'écran : 1 dans une pièce ou la
/// nuit, et ce que vaut un mur blanc en plein soleil le jour. Une surface éclairée n'est pas une
/// source : seuls le disque du soleil, les éclats et les flammes débordent.
///
/// Le coude évite la frontière franche. Sans lui, un dégradé qui traverse le seuil — le ciel
/// autour du soleil, une joue éclairée — se coupe net sur une ligne de niveau, et cette ligne
/// glisse sur l'image dès que la lumière change.
@fragment
fn fs_threshold(in: VertexOutput) -> @location(0) vec4<f32> {
    let texel = 1.0 / vec2<f32>(textureDimensions(t_source));
    // Quatre prises : la destination fait la moitié de la source, chacune tombe donc pile entre
    // quatre texels et le filtre linéaire en moyenne seize d'un coup.
    var color = tap(in.uv, texel * vec2<f32>(-1.0, -1.0))
              + tap(in.uv, texel * vec2<f32>( 1.0, -1.0))
              + tap(in.uv, texel * vec2<f32>(-1.0,  1.0))
              + tap(in.uv, texel * vec2<f32>( 1.0,  1.0));
    color *= 0.25 * frame.tonemap.x;

    let threshold = frame.tonemap.z;
    let knee = max(frame.tonemap.w, 1e-4);
    // La composante la plus vive décide : une lumière saturée — un néon rouge — déborde autant
    // qu'un blanc de même intensité, alors que sa luminance le placerait sous le seuil.
    let peak = max(color.r, max(color.g, color.b));
    let soft = clamp(peak - threshold + knee, 0.0, 2.0 * knee);
    let keep = max(soft * soft / (4.0 * knee), peak - threshold) / max(peak, 1e-4);
    return vec4<f32>(color * keep, 1.0);
}

/// Descente d'un étage : le motif treize prises de Jimenez.
///
/// Les quatre prises centrales pèsent la moitié du résultat à elles seules ; les neuf autres,
/// deux fois plus écartées, élargissent le voisinage sans le rendre flou avant l'heure.
@fragment
fn fs_down(in: VertexOutput) -> @location(0) vec4<f32> {
    let texel = 1.0 / vec2<f32>(textureDimensions(t_source));
    let centre = tap(in.uv, vec2<f32>(0.0));
    let inner = tap(in.uv, texel * vec2<f32>(-1.0, -1.0))
              + tap(in.uv, texel * vec2<f32>( 1.0, -1.0))
              + tap(in.uv, texel * vec2<f32>(-1.0,  1.0))
              + tap(in.uv, texel * vec2<f32>( 1.0,  1.0));
    let side = tap(in.uv, texel * vec2<f32>(-2.0,  0.0))
             + tap(in.uv, texel * vec2<f32>( 2.0,  0.0))
             + tap(in.uv, texel * vec2<f32>( 0.0, -2.0))
             + tap(in.uv, texel * vec2<f32>( 0.0,  2.0));
    let corner = tap(in.uv, texel * vec2<f32>(-2.0, -2.0))
               + tap(in.uv, texel * vec2<f32>( 2.0, -2.0))
               + tap(in.uv, texel * vec2<f32>(-2.0,  2.0))
               + tap(in.uv, texel * vec2<f32>( 2.0,  2.0));
    return vec4<f32>(centre * 0.125 + inner * 0.125 + side * 0.0625 + corner * 0.03125, 1.0);
}

/// Remontée d'un étage : un filtre en tente, dont le résultat s'ajoute à l'étage d'accueil.
///
/// L'addition se fait par le mélange du pipeline, pas ici : l'étage d'accueil contient déjà son
/// propre flou, plus serré, et c'est leur somme qui fait la traîne continue.
@fragment
fn fs_up(in: VertexOutput) -> @location(0) vec4<f32> {
    let texel = 1.0 / vec2<f32>(textureDimensions(t_source));
    let a = tap(in.uv, texel * vec2<f32>(-1.0,  1.0)) + tap(in.uv, texel * vec2<f32>( 1.0,  1.0))
          + tap(in.uv, texel * vec2<f32>(-1.0, -1.0)) + tap(in.uv, texel * vec2<f32>( 1.0, -1.0));
    let b = tap(in.uv, texel * vec2<f32>( 0.0,  1.0)) + tap(in.uv, texel * vec2<f32>( 0.0, -1.0))
          + tap(in.uv, texel * vec2<f32>(-1.0,  0.0)) + tap(in.uv, texel * vec2<f32>( 1.0,  0.0));
    let centre = tap(in.uv, vec2<f32>(0.0));
    return vec4<f32>((a + b * 2.0 + centre * 4.0) / 16.0, 1.0);
}
"#;

/// Le développement : d'une scène sans plafond à une image d'écran.
///
/// La scène est mesurée en lumière, pas en pixels : le sable au soleil y vaut plusieurs fois le
/// même sable à l'ombre, et le disque du soleil des dizaines de fois le sable. Rien de tout cela
/// ne tient dans les 0 à 1 d'un écran, et c'est le rôle de cette passe de choisir *quoi* y faire
/// tenir.
///
/// **L'exposition** décide du milieu : elle place à mi-course ce qui doit être lu comme « la bonne
/// luminosité », et laisse le reste tomber de part et d'autre. Elle vient de l'heure et de la
/// météo (voir `Renderer::exposure`), donc la nuit reste une nuit — plus sombre que le jour, mais
/// pas noire.
///
/// **La courbe** décide des deux bouts. Une simple coupure à 1 donnerait des aplats blancs à bords
/// nets dès qu'une surface dépasse ; une division `x/(1+x)` — Reinhard — ne coupe rien mais tasse
/// tout le milieu vers le gris, et c'est exactement l'image délavée qu'on cherche à quitter. La
/// courbe retenue est l'ajustement de Stephen Hill du rendu ACES : un pied qui écrase les noirs,
/// une épaule qui approche le blanc sans jamais l'atteindre, et entre les deux une pente
/// supérieure à 1 qui *rend* le contraste au lieu de le manger.
///
/// Les deux changements de repère qui l'encadrent ne sont pas décoratifs : la fraction s'applique
/// canal par canal, et l'appliquer directement sur du RVB écran ferait dériver la teinte des
/// couleurs vives — un ciel bleu vif tournerait au cyan en s'éclaircissant. Le repère ACES est
/// choisi pour que cette dérive reste imperceptible.
pub const TONEMAP_SHADER: &str = r#"
@group(1) @binding(0) var t_image: texture_2d<f32>;
@group(1) @binding(1) var t_bloom: texture_2d<f32>;
@group(1) @binding(2) var s_linear: sampler;

// Colonnes, et non lignes : `M * v` en WGSL lit la matrice par colonnes.
const ACES_IN = mat3x3<f32>(
    vec3<f32>(0.59719, 0.07600, 0.02840),
    vec3<f32>(0.35458, 0.90834, 0.13383),
    vec3<f32>(0.04823, 0.01566, 0.83777),
);
const ACES_OUT = mat3x3<f32>(
    vec3<f32>( 1.60475, -0.10208, -0.00327),
    vec3<f32>(-0.53108,  1.10813, -0.07276),
    vec3<f32>(-0.07367, -0.00605,  1.07602),
);

fn aces(color: vec3<f32>) -> vec3<f32> {
    let v = ACES_IN * color;
    let numerator = v * (v + vec3<f32>(0.0245786)) - vec3<f32>(0.000090537);
    let denominator = v * (0.983729 * v + vec3<f32>(0.4329510)) + vec3<f32>(0.238081);
    return clamp(ACES_OUT * (numerator / denominator), vec3<f32>(0.0), vec3<f32>(1.0));
}

// Le flou d'un réveil ou d'un effort : quarante prélèvements en spirale dorée, qui couvrent un
// disque sans motif visible. Le flou radial en agrandit le rayon vers les bords, et la vision
// double écarte deux images de la même quantité de part et d'autre du regard.
fn haze_of(uv: vec2<f32>, sharp: vec3<f32>) -> vec3<f32> {
    let g = frame.grade[0];
    let away = distance(uv, vec2<f32>(0.5)) * 1.414;
    let radius = g.x + g.z * 0.012 * smoothstep(0.15, 1.0, away);
    let shift = vec2<f32>(g.y * 0.25, 0.0);
    if (radius < 0.0002 && abs(shift.x) < 0.0002) {
        return sharp;
    }
    let shape = vec2<f32>(radius / frame.camera_up.w, radius);
    var sum = vec3<f32>(0.0);
    var weight = 0.0;
    for (var i = 0; i < 40; i++) {
        let turn = f32(i) * 2.399963;
        let reach = sqrt((f32(i) + 0.5) / 40.0);
        let side = select(-1.0, 1.0, i % 2 == 0);
        let at = uv + vec2<f32>(cos(turn), sin(turn)) * reach * shape + shift * side;
        let c = textureSampleLevel(t_image, s_linear, clamp(at, vec2<f32>(0.001), vec2<f32>(0.999)), 0.0).rgb;
        // Une ampoule ne doit pas parsemer le flou de points : on pèse par la clarté.
        let w = 1.0 / (1.0 + max(c.r, max(c.g, c.b)) * frame.tonemap.x);
        sum += c * w;
        weight += w;
    }
    return sum / weight;
}

// Les réglages du jeu s'appliquaient à des couleurs d'écran : on y passe, puis on en revient.
fn graded(linear: vec3<f32>) -> vec3<f32> {
    let g = frame.grade[3];
    var c = pow(linear, vec3<f32>(1.0 / 2.2));
    let level = dot(c, vec3<f32>(0.299, 0.587, 0.114));
    c = mix(vec3<f32>(level), c, g.x);
    c = mix(c, frame.grade[1].rgb * level, frame.grade[1].a);
    c = (c * g.z - g.w) * g.y + g.w;
    c = mix(clamp(c, vec3<f32>(0.0), vec3<f32>(1.0)), frame.grade[2].rgb, frame.grade[2].a);
    return pow(c, vec3<f32>(2.2));
}

fn develop(in: VertexOutput, source: vec3<f32>) -> vec4<f32> {
    var color = source;
    if (frame.menu.x > 0.0) {
        // Filtrer la scène HDR avant le développement et avant le dessin du texte.
        // Rayon proportionnel à la hauteur, y compris en résolution réduite.
        let size = vec2<f32>(textureDimensions(t_image));
        let step = (0.008 * size.y * frame.menu.x) / size;
        var sum = vec3(0.0);
        for (var y = -2; y <= 2; y++) {
            for (var x = -2; x <= 2; x++) {
                let p = vec2<f32>(f32(x), f32(y));
                let weight = (3.0 - abs(p.x)) * (3.0 - abs(p.y));
                sum += textureSampleLevel(t_image, s_linear, in.uv + p * step, 0.0).rgb * weight;
            }
        }
        let blurred = sum / 81.0;
        let luminance = dot(blurred, vec3(0.21, 0.72, 0.07));
        color = mix(blurred, vec3(1.0, 0.74, 0.36) * luminance, 0.8);
    }
    // Vue de contrôle : l'occlusion seule, déjà en niveaux de gris d'écran. La développer
    // reviendrait à mesurer une grandeur au travers de la courbe qu'on est en train de régler.
    if (frame.view_params.w > 0.5) {
        return vec4<f32>(color, 1.0);
    }
    if (frame.grade[0].w > 0.0) {
        color = haze_of(in.uv, color);
    }
    color *= frame.tonemap.x;
    // Le bloom arrive déjà exposé : il s'ajoute, il ne remplace pas. Un fondu vers le flou
    // voilerait toute l'image d'un gris uniforme au lieu de ne faire déborder que les sources.
    color += textureSampleLevel(t_bloom, s_linear, in.uv, 0.0).rgb * frame.tonemap.y;
    // La sortie est linéaire : le format d'écran est en sRGB et se charge lui-même de l'encoder.
    // Dans la pénombre, réduire la saturation sans griser les néons
    // et les foyers lumineux. Le HUD est dessiné après cette passe.
    if (frame.horizon.w > 0.0) {
        let level = dot(color, vec3<f32>(0.16, 0.72, 0.12));
        let dim = 1.0 - smoothstep(0.055, 0.32, max(color.r, max(color.g, color.b)));
        let cool = level * vec3<f32>(0.82, 0.99, 1.15);
        // Pas tant que le couchant éclaire : l'œil y voit encore les couleurs.
        let late = 1.0 - frame.dusk.r;
        color = mix(color, cool, frame.horizon.w * dim * late * 0.60);
    }
    if (frame.grade[0].w > 0.0) {
        return vec4<f32>(graded(aces(color)), 1.0);
    }
    return vec4<f32>(aces(color), 1.0);
}

/// Un pixel de l'image, un peu accentué quand l'anticrénelage temporel est allumé.
///
/// Relire l'historique entre ses pixels, image après image, l'adoucit : caméra en mouvement, le
/// contraste entre voisins tombe à 81 % de ce qu'il devrait être. On le remonte sans sortir de la
/// plage des voisins, ce qui interdit les liserés clairs autour des silhouettes.
fn crisp(at: vec2<i32>) -> vec3<f32> {
    let here = textureLoad(t_image, at, 0).rgb;
    // FSR 3 accentue lui-même son image.
    if (frame.temporal.w == 0.0 || frame.menu.z > 0.0) { return here; }
    let last = vec2<i32>(textureDimensions(t_image)) - vec2<i32>(1);
    let c = tame(here);
    let n = tame(textureLoad(t_image, max(at - vec2<i32>(0, 1), vec2<i32>(0)), 0).rgb);
    let w = tame(textureLoad(t_image, max(at - vec2<i32>(1, 0), vec2<i32>(0)), 0).rgb);
    let s = tame(textureLoad(t_image, min(at + vec2<i32>(0, 1), last), 0).rgb);
    let e = tame(textureLoad(t_image, min(at + vec2<i32>(1, 0), last), 0).rgb);
    let low = min(c, min(min(n, s), min(e, w)));
    let high = max(c, max(max(n, s), max(e, w)));
    let sharp = clamp(c + (c - 0.25 * (n + s + e + w)) * 0.4, low, high);
    return sharp / max(1.0 - max(sharp.r, max(sharp.g, sharp.b)), 0.0005) / max(frame.tonemap.x, 0.0001);
}

fn tame(c: vec3<f32>) -> vec3<f32> {
    let x = c * frame.tonemap.x;
    return x / (1.0 + max(x.r, max(x.g, x.b)));
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    return develop(in, crisp(vec2<i32>(in.clip_position.xy)));
}

// En résolution réduite, agrandir au moment de développer l'image évite de
// passer par une seconde cible plein écran. Le calque 2D vient ensuite.
@fragment
fn fs_linear(in: VertexOutput) -> @location(0) vec4<f32> {
    return develop(in, textureSampleLevel(t_image, s_linear, in.uv, 0.0).rgb);
}

// EASU et RCAS traitent des couleurs perceptuelles, déjà développées.
// Un gamma 2 permet de revenir au linéaire par un carré dans la dernière passe.
@fragment
fn fs_perceptual(in: VertexOutput) -> @location(0) vec4<f32> {
    let pixel = textureLoad(t_image, vec2<i32>(in.clip_position.xy), 0);
    return vec4<f32>(sqrt(develop(in, pixel.rgb).rgb), 1.0);
}
"#;

/// Sources complètes des passes d'après-rendu. Toutes lisent le même bloc d'uniformes que la
/// scène : la reconstruction des positions a besoin des axes de la caméra, et la relinéarisation
/// de la profondeur, de ses deux plans.
pub fn ao_shader() -> String {
    format!("{}{UNFOLD_NORMAL}{POST_PRELUDE}{AO_SHADER}", frame_uniform())
}

pub fn ao_blur_shader() -> String {
    format!("{}{UNFOLD_NORMAL}{POST_PRELUDE}{AO_BLUR_SHADER}", frame_uniform())
}

pub fn composite_shader() -> String {
    format!("{}{UNFOLD_NORMAL}{POST_PRELUDE}{}{COMPOSITE_SHADER}", frame_uniform(), include_str!("waves.wgsl"))
}

pub fn temporal_shader() -> String {
    format!("{}{WIND_SWAY}{POST_PRELUDE}{}", frame_uniform(), include_str!("temporal.wgsl"))
}

/// L'air éclairé. Voir `render::air`.
pub fn air_shader() -> String {
    format!(
        "{}{}{POST_PRELUDE}const SUN_GAIN: f32 = {SUN_GAIN};\n{}\n{}",
        frame_uniform(),
        super::clouds::reader_shader(),
        super::bounce::panes_shader(),
        include_str!("air.wgsl")
    )
}

/// La poussière en volume. Voir `render::dust`.
pub fn dust_shader() -> String {
    use super::dust::{CLOUDS, GRIDS, HEIGHT};
    format!(
        "{}{POST_PRELUDE}const SUN_GAIN: f32 = {SUN_GAIN};\nconst CLOUDS: i32 = {CLOUDS};\nconst GRIDS: f32 = {GRIDS}.0;\nconst GRID_HEIGHT: f32 = {HEIGHT}.0;\n{}",
        frame_uniform(),
        include_str!("dust.wgsl")
    )
}

pub fn bloom_shader() -> String {
    format!("{}{POST_PRELUDE}{BLOOM_SHADER}", frame_uniform())
}

pub fn tonemap_shader() -> String {
    format!("{}{POST_PRELUDE}{TONEMAP_SHADER}", frame_uniform())
}

pub fn fsr_shader() -> String {
    format!("{}{POST_PRELUDE}{}", frame_uniform(), include_str!("fsr.wgsl"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tester le même déplacement que l'image et les ombres, sans le réécrire en Rust.
    #[test]
    fn a_gust_crosses_neighboring_rows_without_uprooting_them() {
        let Some(gpu) = crate::render::Gpu::take() else { return };
        let (device, queue) = (&gpu.device, &gpu.queue);
        let progress = crate::render::offscreen::Progress::track(&device);
        let sample = r#"
            @group(0) @binding(0) var<storage, read_write> out: array<vec4<f32>, 96>;
            @compute @workgroup_size(32) fn rows(@builtin(global_invocation_id) id: vec3<u32>) {
                let time = f32(id.x) * 0.25;
                let p = vec3<f32>(300.0, -150.0, 30.0);
                let wind = vec4<f32>(1.0, 0.0, 29.0, 0.0);
                let here = wind_sway(p, 1.0, wind, time);
                let next = wind_sway(p + vec3<f32>(0.0, 4.0, 0.0), 1.0, wind, time);
                let across = wind_sway(p + vec3<f32>(0.0, 500.0, 0.0), 1.0, wind, time);
                let storm = wind_sway(p, 1.0, vec4<f32>(1.0, 0.0, 1000.0, 0.0), time);
                let root = wind_sway(p, 0.0, wind, time);
                let still = wind_sway(p, 1.0, vec4<f32>(0.0), time);
                out[id.x] = vec4<f32>(length(root) + length(still), length(storm), distance(here, next), distance(here, across));
                let n = wind_normal(vec3<f32>(0.0, 0.0, 1.0), here);
                let right = wind_normal(vec3<f32>(1.0, 0.0, 0.0), here);
                let twig = wind_sway(p + vec3<f32>(0.0, 28.0, 0.0), 1.0, wind, time);
                let breeze = wind_sway(p, 1.0, vec4<f32>(1.0, 0.0, 5.0, 0.0), time);
                out[id.x + 64u] = vec4<f32>(distance(here, twig), length(breeze), length(here), 0.0);
                let later = wind_sway(p + vec3<f32>(575.0, 0.0, 0.0), 1.0, wind, time + 1.0);
                out[id.x + 32u] = vec4<f32>(length(n), dot(n, right), distance(n, normalize(WIND_REST + here)), distance(here, later));
            }
        "#;
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: None, source: wgpu::ShaderSource::Wgsl(format!("{WIND_SWAY}{sample}").into()),
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: None, layout: None, module: &module, entry_point: Some("rows"), compilation_options: Default::default(), cache: None,
        });
        let output = device.create_buffer(&wgpu::BufferDescriptor {
            label: None, size: 96 * 16, usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC, mapped_at_creation: false,
        });
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None, layout: &pipeline.get_bind_group_layout(0),
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: output.as_entire_binding() }],
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &group, &[]);
            pass.dispatch_workgroups(1, 1, 1);
        }
        queue.submit([encoder.finish()]);
        let (tx, rx) = std::sync::mpsc::channel();
        wgpu::util::DownloadBuffer::read_buffer(&device, &queue, &output.slice(..), move |r| { let _ = tx.send(r); });
        let bytes = progress.wait(&device, &rx).unwrap().unwrap();
        let (rows, rest) = bytemuck::cast_slice::<u8, [f32; 4]>(&bytes).split_at(32);
        let (waves, twigs) = rest.split_at(32);
        // Deux rameaux d'un même buisson, à quarante centimètres, ne tremblent pas ensemble.
        assert!(twigs.iter().any(|t| t[0] > 1.5), "le buisson bouge d'un bloc");
        // La marge du tri par la carte, voir `hidden` dans `cull.wgsl` : une feuille en sortirait à l'écran.
        assert!(twigs.iter().all(|t| t[1] < 5.0 + 10.0 && t[2] < 29.0 + 10.0));
        for &[fixed, storm, near, _] in rows {
            assert_eq!(fixed, 0.0);
            assert!(storm < 125.0, "la pointe quitte le volume de la plante");
            assert!(near < 2.0, "deux brins voisins se désolidarisent");
        }
        assert!(rows.iter().any(|r| r[3] > 5.0), "deux rangs éloignés oscillent de concert");
        for &[length, dot, tilt, drift] in waves {
            assert!((length - 1.0).abs() < 0.001 && dot.abs() < 0.001 && tilt < 0.001);
            assert!(drift < 0.01, "une seconde après, la rafale doit être 575 unités plus loin");
        }
    }

    /// Applique une matrice colonne-major à un point.
    fn apply(m: &[[f32; 4]; 4], p: [f32; 3]) -> [f32; 3] {
        [
            m[0][0] * p[0] + m[1][0] * p[1] + m[2][0] * p[2] + m[3][0],
            m[0][1] * p[0] + m[1][1] * p[1] + m[2][1] * p[2] + m[3][1],
            m[0][2] * p[0] + m[1][2] * p[1] + m[2][2] * p[2] + m[3][2],
        ]
    }

    fn assert_close(got: [f32; 3], expected: [f32; 3]) {
        for i in 0..3 {
            assert!(
                (got[i] - expected[i]).abs() < 1e-5,
                "axe {i} : obtenu {got:?}, attendu {expected:?}"
            );
        }
    }

    /// Le cœur de la convention : un lacet de +90° dans le plugin fait tourner l'objet dans le
    /// sens *horaire* vu du dessus, parce que les angles sont stockés négatifs.
    /// Avec la convention naïve (angles positifs), +X irait vers +Y — le miroir exact.
    #[test]
    fn yaw_rotates_clockwise_seen_from_above() {
        let m = create_instance_raw([0.0; 3], [0.0, 0.0, std::f32::consts::FRAC_PI_2], 1.0, 0.0, 0).model_matrix;
        assert_close(apply(&m, [1.0, 0.0, 0.0]), [0.0, -1.0, 0.0]);
        assert_close(apply(&m, [0.0, 1.0, 0.0]), [1.0, 0.0, 0.0]);
        assert_close(apply(&m, [0.0, 0.0, 1.0]), [0.0, 0.0, 1.0]);
    }

    /// Le second point de la convention : l'ordre de composition. Avec un roulis et un lacet de
    /// +90°, `Rx.Ry.Rz` envoie +X vers +Z alors que l'ordre inverse l'enverrait vers -Y. C'est
    /// le seul cas de figure qui distingue les deux — les objets n'ayant qu'un lacet donnent
    /// exactement le même résultat dans les deux ordres, d'où la difficulté à repérer l'erreur.
    #[test]
    fn axes_compose_in_z_then_y_then_x_order() {
        let quarter = std::f32::consts::FRAC_PI_2;
        let m = create_instance_raw([0.0; 3], [quarter, 0.0, quarter], 1.0, 0.0, 0).model_matrix;
        assert_close(apply(&m, [1.0, 0.0, 0.0]), [0.0, 0.0, 1.0]);
    }

    /// Deux rotations opposées doivent se composer en l'identité, quel que soit l'axe : c'est
    /// vrai de toute convention cohérente, et ça vérifie qu'on n'a pas mélangé les signes.
    #[test]
    fn opposite_rotations_cancel_on_each_axis() {
        for axis in 0..3 {
            let mut rot = [0.0f32; 3];
            rot[axis] = 0.7;
            let a = create_instance_raw([0.0; 3], rot, 1.0, 0.0, 0).model_matrix;
            rot[axis] = -0.7;
            let b = create_instance_raw([0.0; 3], rot, 1.0, 0.0, 0).model_matrix;

            let p = [0.3, -0.5, 0.8];
            assert_close(apply(&b, apply(&a, p)), p);
        }
    }

    /// La rotation ne doit ni étirer ni retourner la géométrie : la matrice reste orthonormée
    /// et de déterminant positif une fois l'échelle retirée.
    #[test]
    fn rotation_preserves_lengths_and_handedness() {
        let m = create_instance_raw([5.0, 6.0, 7.0], [0.4, -1.1, 2.3], 1.0, 0.0, 0).model_matrix;
        let origin = apply(&m, [0.0; 3]);

        let mut axes = [[0.0f32; 3]; 3];
        for (i, axis) in [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]].into_iter().enumerate() {
            let p = apply(&m, axis);
            axes[i] = [p[0] - origin[0], p[1] - origin[1], p[2] - origin[2]];
            let len = (axes[i][0].powi(2) + axes[i][1].powi(2) + axes[i][2].powi(2)).sqrt();
            assert!((len - 1.0).abs() < 1e-5, "l'axe {i} doit rester unitaire");
        }

        // X ^ Y doit valoir Z : sinon la transformation retourne l'espace.
        let cross = [
            axes[0][1] * axes[1][2] - axes[0][2] * axes[1][1],
            axes[0][2] * axes[1][0] - axes[0][0] * axes[1][2],
            axes[0][0] * axes[1][1] - axes[0][1] * axes[1][0],
        ];
        assert_close(cross, axes[2]);
    }

    #[test]
    fn scale_and_translation_apply() {
        let m = create_instance_raw([10.0, 20.0, 30.0], [0.0; 3], 2.0, 0.0, 0).model_matrix;
        assert_close(apply(&m, [1.0, 0.0, 0.0]), [12.0, 20.0, 30.0]);
    }
}
