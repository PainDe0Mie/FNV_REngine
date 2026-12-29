//! De quoi une surface est faite, et comment elle rend la lumière.
//!
//! Le jeu ne nomme pas ses matériaux, mais il en dit plus qu'il n'y paraît. Recensé sur les
//! 62 155 sous-maillages éclairés des 20 242 modèles lisibles, extensions comprises :
//!
//! - le bit 0 de `BSShaderFlags` allume le reflet : **30 %** des surfaces ne l'ont pas, dont les
//!   trois quarts de celles dont la carte de normales est en DXT1. L'ignorer donnait à toutes
//!   celles-là la brillance maximale, puisqu'un DXT1 sans alpha se lit à 1 ;
//! - la **brillance** (`Glossiness`) vaut 10 sur la moitié des surfaces, c'est-à-dire rien : la
//!   valeur par défaut de l'exporteur. Les falaises, elles, sont à 67. Elle classe deux surfaces
//!   d'une même matière, jamais deux matières ;
//! - la couleur spéculaire est noire 92 fois sur cent : le jeu ne la lit pas, nous non plus ;
//! - l'**alpha des normales** est un vrai masque : médiane 0,14, et sur les métaux le quart le
//!   plus brillant (0,32) est trois fois et demie plus clair que le quart le plus mat (0,04), et
//!   moins coloré. C'est la tôle nue contre la rouille ;
//! - la **matière Havok** des coques est juste quand elle n'est pas nulle, mais « pierre » est la
//!   valeur par défaut : la moitié des planches la portent. Et un fichier peut en mêler plusieurs ;
//! - le **nom** de la texture tranche. « metal » tombe sur une coque de métal 94 fois sur cent,
//!   « pipe » 98, « bark » 100. « conc », lui, tombe sur du métal 83 fois sur cent — du béton
//!   peint sur des modules de métal : là, c'est la coque qui se trompe d'objet.
use crate::formats::nif::{BlendMode, Glow, NifMaterial};

/// Les seize bits hauts des drapeaux d'instance : libres partout, sauf sur la peau.
///
/// L'instance garde sa taille : à sept cent mille exemplaires, un champ de plus coûterait trois
/// mébioctets et autant de lecture de sommets.
pub(super) const PACKED: u32 = 0xFFFF_0000;

/// Au-delà, une surface ne paraît plus éclairée mais trouée dans l'image.
pub(super) const BRIGHTEST: f32 = 3.5;

/// La lumière qu'émet une surface, rangée dans un seul nombre d'instance : cinq bits par couleur, huit
/// pour la force, un pour les réverbères. Zéro : elle n'émet rien.
///
/// C'est la **couleur émissive** qui décide, pas la carte de lueur : sur 62 000 surfaces éclairées,
/// 55 000 l'ont noire, et les modèles « éteints » (`posterlb01off`) gardent leur carte. À l'inverse les
/// ampoules de la guirlande du saloon brillent sans carte.
///
/// Le jeu multiplie des couleurs d'écran, le moteur de la lumière : la force passe donc par la même
/// courbe que les textures.
pub(super) fn emittance(material: &NifMaterial) -> f32 {
    // Une flamme ou un halo sont déjà leur propre lumière : seul un surcroît les change.
    if material.unlit && (material.emissive <= 1.01 || material.blend == BlendMode::Additive) {
        return 0.0;
    }
    packed(material.emissive_color, material.emissive, material.follows_outside())
}

/// La lumière qu'une animation donne à une surface, `elapsed` secondes après son départ.
///
/// Rien n'y est écarté : les ampoules du Strip sont déjà leur propre lumière, et ne battent que par là.
pub(super) fn animated(glow: &Glow, elapsed: f32) -> f32 {
    let (color, force) = glow.at(elapsed);
    packed(color, force, glow.outside)
}

/// Celle qu'elle a tant que rien ne l'anime.
pub(super) fn resting(glow: &Glow) -> f32 {
    packed(glow.still.0, glow.still.1, glow.outside)
}

fn packed(color: [f32; 3], strength: f32, outside: bool) -> f32 {
    let light = color.map(|c| (c * strength).powf(2.2));
    let peak = light.iter().fold(0.0f32, |a, &b| a.max(b));
    let force = ((peak.min(BRIGHTEST) / BRIGHTEST).sqrt() * 255.0).round() as u32;
    if force == 0 {
        return 0.0;
    }
    let [r, g, b] = light.map(|c| (c / peak * 31.0).round() as u32);
    // Vingt-quatre bits : un flottant les garde tous.
    (r | g << 5 | b << 10 | force << 15 | u32::from(outside) << 23) as f32
}

/// Ce qu'est la surface. Zéro : rien à refléter, le shader ne calcule que le diffus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub(super) enum Kind {
    Matte = 0,
    Plain = 1,
    Mineral = 2,
    Metal = 3,
    Wood = 4,
    Glass = 5,
    Cloth = 6,
    Organic = 7,
    Hair = 8,
}

impl Kind {
    /// Rugosité perçue pour une brillance de 10, puis de 80. Les deux bouts d'une même matière :
    /// une falaise à 67 reste de la pierre, une carrosserie à 10 reste du métal.
    fn roughness(self) -> [f32; 2] {
        match self {
            Kind::Matte => [1.0, 1.0],
            Kind::Plain => [0.76, 0.50],
            Kind::Mineral => [0.90, 0.74],
            Kind::Metal => [0.56, 0.34],
            Kind::Wood => [0.78, 0.55],
            Kind::Glass => [0.20, 0.10],
            Kind::Cloth => [0.88, 0.64],
            Kind::Organic => [0.52, 0.34],
            Kind::Hair => [0.55, 0.40],
        }
    }
}

/// Matières Havok, en masques de bits. Les numéros 20 et plus nomment des objets : véhicule, fût,
/// bouteille, canette, pistolet, fusil, chariot. Vérifiés sur les modèles qui les portent seuls :
/// 27 bouteilles et verres au 24, 132 pistolets et grenades au 26, 155 fusils au 27.
const METAL: u32 = 1 << 5 | 1 << 11 | 1 << 13 | 1 << 14 | 1 << 16 | 1 << 17 | 1 << 20 | 1 << 21
    | 1 << 22 | 1 << 23 | 1 << 25 | 1 << 26 | 1 << 27 | 1 << 28 | 1 << 29;
const WOOD: u32 = 1 << 9 | 1 << 12;
const MINERAL: u32 = 1 | 1 << 2 | 1 << 10 | 1 << 18 | 1 << 19;
const GLASS: u32 = 1 << 3 | 1 << 24;
const CLOTH: u32 = 1 << 1 | 1 << 31;
const ORGANIC: u32 = 1 << 6 | 1 << 7;

/// `BSShaderFlags` : le reflet, et les trois façons de demander un environnement (tout objet, œil,
/// vitre). 13 % des matériaux qui citent un cube n'en lèvent aucune : le jeu ne le montre pas.
const SPECULAR: u32 = 1;
const ENVIRONMENT: u32 = 1 << 7 | 1 << 17 | 1 << 21;

/// Le nom d'abord, la coque ensuite. Un faux métal se voit plus qu'un métal manqué : tout nom qui
/// dit autre chose oppose son veto à la coque.
fn kind(material: &NifMaterial) -> Kind {
    let path = material.diffuse.as_deref().unwrap_or("").to_ascii_lowercase().replace('/', "\\");
    let path = path.split('|').next().unwrap_or("");
    let name = path.rsplit('\\').next().unwrap_or("");
    let has = |keys: &[&str]| keys.iter().any(|key| name.contains(key));
    // Zéro ne dit rien : il ne pèse que si rien d'autre ne parle.
    let only = |family: u32| material.matters & !1 != 0 && material.matters & !1 & !family == 0;

    if material.hair {
        return Kind::Hair;
    }
    if (has(&["glass", "bottle"]) && material.blend == BlendMode::Alpha)
        || only(1 << 24)
        || (only(GLASS) && material.blend == BlendMode::Alpha)
    {
        return Kind::Glass;
    }
    if has(&["metal", "steel", "chrome", "pipe", "grate", "corrug", "rust"])
        || path.contains("powerarmor")
        || path.contains("\\metalarmor")
    {
        return Kind::Metal;
    }
    if has(&["conc", "stone", "brick", "rock", "cliff", "stucco", "asphalt", "road", "sidewalk", "rubble", "plaster", "dirt", "sand", "gravel", "edgetrim"]) {
        return Kind::Mineral;
    }
    if has(&["wood", "bark", "plank", "plywood"]) {
        return Kind::Wood;
    }
    if has(&["cloth", "leather", "curtain", "carpet", "couch", "rubber", "tires", "paper", "book"]) || path.contains("\\armor\\") {
        return Kind::Cloth;
    }
    match () {
        _ if only(METAL) => Kind::Metal,
        _ if only(WOOD) => Kind::Wood,
        _ if only(MINERAL) => Kind::Mineral,
        _ if only(CLOTH) => Kind::Cloth,
        _ if only(ORGANIC) => Kind::Organic,
        _ => Kind::Plain,
    }
}

/// Ce matériau replié est-il celui d'une chevelure ?
pub(super) fn is_hair(packed: u32) -> bool {
    packed >> 16 & 15 == Kind::Hair as u32
}

/// Le grain qu'on lui voit de près, dans `fabric.wgsl` : 1 une toile, 2 un cuir, 3 une tenue, dont la même
/// image mêle les deux. Zéro pour tout le reste, un livre et un pneu compris.
fn stuff(material: &NifMaterial, kind: Kind) -> u32 {
    if kind != Kind::Cloth {
        return 0;
    }
    let path = material.diffuse.as_deref().unwrap_or("").to_ascii_lowercase().replace('/', "\\");
    let path = path.split('|').next().unwrap_or("");
    let name = path.rsplit('\\').next().unwrap_or("");
    let has = |keys: &[&str]| keys.iter().any(|key| name.contains(key));
    match () {
        // Une plaque de blindage ou un casque ne sont ni tissés ni tannés.
        _ if ["power", "combatarmor", "metalarmor", "spacesuit", "tesla", "mechanist"].iter().any(|hard| path.contains(hard)) => 0,
        _ if path.contains("leather") || path.contains("cowboyhat") => 2,
        _ if path.contains("\\headgear\\") => 0,
        _ if path.contains("\\armor\\") || name.contains("couch") => 3,
        _ if has(&["cloth", "curtain", "carpet"]) => 1,
        _ => 0,
    }
}

/// Ce que le shader doit savoir d'un matériau, replié dans [`PACKED`] :
/// matière (16 à 19), rugosité sur 63 (20 à 25), part de métal sur 3 (26-27), force du reflet
/// d'environnement sur 3 (28-29), et de quoi l'étoffe est faite (30-31, voir [`stuff`]).
pub(super) fn pack(material: &NifMaterial) -> u32 {
    if material.unlit || material.skin || material.eye || material.blend == BlendMode::Additive {
        return 0;
    }
    // `Environment Map Scale` vaut 1 sur 94 % des cubes ; les autres se répartissent autour de
    // 0,2 et 0,5, et les rares valeurs au-delà de 1 sont des effets.
    let mirror = match material.environment {
        Some(_) if material.shader_flags & ENVIRONMENT != 0 => match material.environment_scale {
            s if s <= 0.0 => 0,
            s if s < 0.35 => 1,
            s if s < 0.7 => 2,
            _ => 3,
        },
        _ => 0,
    };
    let kind = kind(material);
    let stuff = stuff(material, kind) << 30;
    if material.shader_flags & SPECULAR == 0 && mirror == 0 {
        return stuff;
    }
    // `α² = 2 / (g + 2)` est la rugosité d'un lobe de Blinn-Phong d'exposant `g`.
    let blinn = |g: f32| (2.0 / (g.clamp(1.0, 200.0) + 2.0)).powf(0.25);
    let [dull, bright] = kind.roughness();
    let shine = (blinn(10.0) - blinn(material.gloss)) / (blinn(10.0) - blinn(80.0));
    let rough = (dull + (bright - dull) * shine).clamp(0.08, 1.0);
    // La part de métal est un plafond : le masque dit, au pixel, où la tôle est à nu. Le chrome et
    // le bronze des cubes du jeu habillent les pièces polies, armes et armures.
    let polished = mirror != 0
        && material.environment.as_deref().is_some_and(|cube| {
            let cube = cube.to_ascii_lowercase();
            cube.contains("chrome") || cube.contains("bronze")
        });
    let metal = match kind {
        Kind::Metal if polished => 3,
        Kind::Metal => 2,
        Kind::Plain | Kind::Cloth if polished => 2,
        _ => 0,
    };
    (kind as u32) << 16 | ((rough * 63.0).round() as u32) << 20 | metal << 26 | mirror << 28 | stuff
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::shaders::{MATERIAL_TINTED, SUN_GAIN};
    use crate::render::world::material_flags;

    fn material(name: &str, matters: u32) -> NifMaterial {
        NifMaterial {
            diffuse: Some(format!("textures\\test\\{name}.dds")),
            shader_flags: SPECULAR,
            matters,
            ..Default::default()
        }
    }

    fn rough(packed: u32) -> f32 {
        (packed >> 20 & 63) as f32 / 63.0
    }

    #[test]
    fn a_name_outweighs_the_shell_and_the_default_shell_says_nothing() {
        assert_eq!(kind(&material("metalpanelbase01", 1)), Kind::Metal);
        assert_eq!(kind(&material("concretequad01", 1 << 5)), Kind::Mineral);
        assert_eq!(kind(&material("wooddetails", 1)), Kind::Wood);
        assert_eq!(kind(&material("mz03", 1 << 5 | 1)), Kind::Metal);
        assert_eq!(kind(&material("mz03", 1 << 5 | 1 << 9)), Kind::Plain, "coques mêlées");
        assert_eq!(kind(&material("mz03", 1)), Kind::Plain);
        assert_eq!(kind(&material("mz03", 0)), Kind::Plain);
        let mut glass = material("snowglobe_glass_d", 1 << 3);
        assert_eq!(kind(&glass), Kind::Plain, "un cadre opaque n'est pas une vitre");
        glass.blend = BlendMode::Alpha;
        assert_eq!(kind(&glass), Kind::Glass);
    }

    #[test]
    fn only_surfaces_that_ask_for_a_reflection_get_one() {
        let mut mat = material("metalpanelbase01", 0);
        assert_ne!(pack(&mat), 0);
        assert_eq!(pack(&mat) & !PACKED, 0);
        mat.environment = Some("textures\\effects\\chrome_e.dds".into());
        assert_eq!(pack(&mat) >> 28, 0, "le cube est cité sans être demandé");
        mat.shader_flags |= 1 << 7;
        assert_eq!(pack(&mat) >> 28, 3);
        assert_eq!(pack(&mat) >> 26 & 3, 3);
        mat.environment_scale = 0.2;
        assert_eq!(pack(&mat) >> 28, 1);
        mat.environment = None;
        mat.shader_flags = 0;
        assert_eq!(pack(&mat), 0);
        mat.shader_flags = SPECULAR;
        let changes: [fn(&mut NifMaterial); 4] = [|m| m.unlit = true, |m| m.skin = true, |m| m.eye = true, |m| m.blend = BlendMode::Additive];
        for change in changes {
            let mut other = mat.clone();
            change(&mut other);
            assert_eq!(pack(&other), 0);
        }
    }

    #[test]
    fn glossiness_ranks_surfaces_within_their_own_matter() {
        for name in ["metalpanelbase01", "rockcanyontrim01", "bark", "vide"] {
            let mut mat = material(name, 0);
            // Jamais plus rugueux en montant ; deux brillances voisines peuvent tomber sur le même
            // pas de 1/63 (67 et 80 sur une falaise), les deux bouts jamais.
            mat.gloss = 1.0;
            let first = rough(pack(&mat));
            let mut last = first;
            for gloss in [10.0, 40.0, 67.0, 80.0, 100.0] {
                mat.gloss = gloss;
                let now = rough(pack(&mat));
                assert!(now <= last && now > 0.05, "{name} {gloss} : {now}");
                last = now;
            }
            assert!(first - last > 0.1, "{name} : {first} à {last}");
        }
        let mut cliff = material("rockcanyontrim01", 0);
        cliff.gloss = 75.0;
        assert!(rough(pack(&cliff)) > rough(pack(&material("metalpanelbase01", 0))), "une falaise n'est jamais de la tôle");
    }

    /// Les bits hauts appartiennent à la circulation sanguine quand la surface est de la peau.
    #[test]
    fn skin_keeps_its_own_high_bits() {
        let mut mat = material("metal", 0);
        mat.tint = Some([127; 3]);
        assert_ne!(material_flags(&mat) & PACKED, 0);
        mat.skin = true;
        assert_eq!(material_flags(&mat) & PACKED, 0);
        assert_ne!(material_flags(&mat) & MATERIAL_TINTED, 0);
    }

    /// La même BRDF que `materials.wgsl`, intégrée sur l'hémisphère : une surface ne rend jamais
    /// plus de lumière qu'elle n'en reçoit, à aucune rugosité ni sous aucun angle.
    #[test]
    fn no_surface_gives_back_more_light_than_it_receives() {
        let shader = include_str!("materials.wgsl");
        assert!(shader.contains("let visibility = 0.5 / max(mix(2.0 * nl * nv, nl + nv, a), max(a, 1e-3));"));
        for rough in [0.1f32, 0.34, 0.56, 0.9] {
            for f0 in [0.04f32, 0.3, 0.95] {
                for nv in [0.05f32, 0.4, 1.0] {
                    let a = (rough * rough).max(0.01);
                    let eye = [(1.0 - nv * nv).sqrt(), 0.0, nv];
                    let mut sum = 0.0f64;
                    // Échantillonner la distribution des facettes : le lobe étroit y tient entier.
                    const N: usize = 160;
                    for i in 0..N {
                        for j in 0..N {
                            let u = (i as f32 + 0.5) / N as f32;
                            let phi = std::f32::consts::TAU * (j as f32 + 0.5) / N as f32;
                            let nh = ((1.0 - u) / (1.0 + (a * a - 1.0) * u)).sqrt();
                            let s = (1.0 - nh * nh).max(0.0).sqrt();
                            let h = [s * phi.cos(), s * phi.sin(), nh];
                            let vh = eye[0] * h[0] + eye[2] * h[2];
                            let nl = 2.0 * vh * nh - nv;
                            if vh <= 0.0 || nl <= 0.0 {
                                continue;
                            }
                            let visibility = 0.5 / (2.0 * nl * nv + (nl + nv - 2.0 * nl * nv) * a).max(a);
                            let fresnel = f0 + (1.0 - f0) * (1.0 - vh).powi(5);
                            sum += f64::from(fresnel * visibility * nl * 4.0 * vh / nh);
                        }
                    }
                    let given = sum / (N * N) as f64;
                    assert!(given < 1.03 && given > 0.0, "rugosité {rough}, f0 {f0}, angle {nv} : {given}");
                }
            }
        }
        assert!(SUN_GAIN > 1.0);
    }

    #[test]
    fn a_sign_shines_only_when_its_colour_says_so() {
        let mut sign = NifMaterial { glow: Some("sign_e.dds".into()), emissive: 2.0, ..Default::default() };
        assert_eq!(emittance(&sign), 0.0, "carte de lueur, mais éteinte");
        sign.emissive_color = [1.0, 0.5, 0.0];
        let bits = emittance(&sign) as u32;
        assert_eq!(bits as f32, emittance(&sign), "tout tient dans le flottant");
        assert_eq!((bits & 31, bits >> 10 & 31, bits >> 23), (31, 0, 0));
        let force = ((bits >> 15 & 255) as f32 / 255.0).powi(2) * BRIGHTEST;
        assert!((force - BRIGHTEST).abs() < 0.05);
        sign.shader_flags = 1 << 29;
        assert_eq!(emittance(&sign) as u32 >> 23, 1);
        // Une flamme ordinaire reste telle quelle.
        let flame = NifMaterial { unlit: true, emissive_color: [1.0; 3], ..Default::default() };
        assert_eq!(emittance(&flame), 0.0);
    }

    /// Le shader entier passe la validation de naga, sans carte graphique : types, liaisons, et
    /// disposition du bloc d'uniformes, qui doit mesurer ce que Rust envoie.
    #[test]
    fn the_whole_model_shader_validates_without_a_card() {
        use wgpu::naga::{front::wgsl, valid};
        let source = crate::render::shaders::model_shader();
        let module = wgsl::parse_str(&source).unwrap_or_else(|e| panic!("{}", e.emit_to_string(&source)));
        valid::Validator::new(valid::ValidationFlags::all(), valid::Capabilities::all()).validate(&module).unwrap();
        let frame = module.types.iter().find(|(_, t)| t.name.as_deref() == Some("Frame")).unwrap().1;
        let wgpu::naga::TypeInner::Struct { span, .. } = frame.inner else { panic!("Frame n'est pas une structure") };
        assert_eq!(span as usize, std::mem::size_of::<crate::render::camera::FrameUniform>());
    }

    /// Les nombres sur lesquels repose la déduction, relus dans les fichiers.
    #[test]
    #[ignore = "lit l'installation du jeu"]
    fn installed_materials_say_what_they_are_made_of() {
        let vfs = crate::vfs::VirtualFileSystem::mount(crate::vfs::installed_data()).unwrap();
        let files = vfs.find(".nif");
        let part = files.len() / 8 + 1;
        let tally = std::thread::scope(|scope| {
            let workers: Vec<_> = files.chunks(part).map(|files| {
                let vfs = &vfs;
                scope.spawn(move || {
                    // éclairés, sans reflet, brillance 10, puis coque sûre de métal, dont nom de métal
                    let mut n = [0usize; 9];
                    for model in files.iter().filter_map(|f| crate::formats::nif::parse(&vfs.read(f).ok()?).ok()) {
                        for sub in model.submeshes.iter().map(|s| &s.material).filter(|m| !m.unlit) {
                            let shell = sub.matters & !1;
                            let name = sub.diffuse.as_deref().unwrap_or("").rsplit('\\').next().unwrap_or("").to_ascii_lowercase();
                            n[0] += 1;
                            n[1] += usize::from(sub.shader_flags & SPECULAR == 0);
                            n[2] += usize::from(sub.gloss == 10.0);
                            if shell != 0 && name.contains("metal") {
                                n[3] += 1;
                                n[4] += usize::from(shell & METAL != 0);
                            }
                            n[5] += usize::from(sub.environment.is_some());
                            n[6] += usize::from(sub.environment.is_some() && sub.shader_flags & ENVIRONMENT == 0);
                            n[7] += usize::from(pack(sub) >> 16 & 15 == Kind::Metal as u32);
                            n[8] += usize::from(pack(sub) != 0);
                        }
                    }
                    n
                })
            }).collect();
            workers.into_iter().map(|w| w.join().unwrap()).fold([0; 9], |a, b| std::array::from_fn(|i| a[i] + b[i]))
        });
        println!("{tally:?}");
        let share = |a: usize, b: usize| tally[a] as f32 / tally[b] as f32;
        assert!(tally[0] > 60_000);
        assert!((0.27..0.33).contains(&share(1, 0)), "sans reflet : {}", share(1, 0));
        assert!((0.45..0.56).contains(&share(2, 0)), "brillance par défaut : {}", share(2, 0));
        assert!(share(4, 3) > 0.9, "« metal » sur une coque de métal : {}", share(4, 3));
        assert!((0.10..0.16).contains(&share(6, 5)), "cubes non demandés : {}", share(6, 5));
        assert!((0.10..0.40).contains(&share(7, 8)), "part de métal : {}", share(7, 8));
    }

    #[test]
    #[ignore = "lit l'installation du jeu"]
    fn installed_objects_get_the_matter_one_expects() {
        let vfs = crate::vfs::VirtualFileSystem::mount(crate::vfs::installed_data()).unwrap();
        let kinds = |path: &str| -> Vec<u32> {
            let model = crate::formats::nif::parse(&vfs.read(path).unwrap()).unwrap();
            model.submeshes.iter().map(|s| pack(&s.material) >> 16 & 15).collect()
        };
        for (path, expected) in [
            (r"meshes\weapons\1handpistol\10mmpistol.nif", Kind::Metal),
            (r"meshes\weapons\2handrifle\huntingrifle.nif", Kind::Metal),
            (r"meshes\clutter\junk\tincan01.nif", Kind::Metal),
            (r"meshes\clutter\liquorbottles\whiskeybottle01empty.nif", Kind::Glass),
        ] {
            let found = kinds(path);
            assert!(found.contains(&(expected as u32)), "{path} : {found:?}, attendu {expected:?}");
        }
    }
}
