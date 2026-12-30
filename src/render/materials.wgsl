// Réponse des matières à la lumière. Les bits hauts des drapeaux viennent de
// materials.rs : matière, rugosité, part de métal, reflet d'environnement.
const KIND_MATTE: u32 = 0u;
const KIND_GLASS: u32 = 5u;
const KIND_CLOTH: u32 = 6u;
const KIND_HAIR: u32 = 8u;

struct Matter {
    // Ce que la surface diffuse, une fois retiré ce qu'elle reflète ou absorbe en métal.
    albedo: vec3<f32>,
    // Réflectance de face, teintée pour un métal, neutre sinon.
    f0: vec3<f32>,
    // Carré de la rugosité perçue.
    a: f32,
    rough: f32,
    kind: u32,
    metal: f32,
    // Axe des mèches, pour les cheveux seulement.
    strand: vec3<f32>,
};

fn no_matter(albedo: vec3<f32>) -> Matter {
    return Matter(albedo, vec3<f32>(0.0), 1.0, 1.0, KIND_MATTE, 0.0, vec3<f32>(0.0));
}

fn matter_kind(flags: u32) -> u32 {
    // Peau, œil et réglage éteint gardent leur propre voie.
    if (frame.materials.x == 0.0 || (flags & 128u) != 0u) { return KIND_MATTE; }
    return (flags >> 16u) & 15u;
}

// `mask` est l'alpha de la carte de normales, dont la médiane vaut 0,14 : elle
// donne ici 3 % de réflectance, celle d'un bois ou d'une pierre patinés. Les
// diffus du jeu sont sombres (médiane 0,08) : à 4 %, le bois brun virait au gris.
// `spread` est la dispersion des normales dans le pixel : ce que le relief trop
// fin pour être vu ajoute à la rugosité, au lieu de scintiller.
fn surface_matter(flags: u32, albedo: vec3<f32>, mask: f32, spread: f32) -> Matter {
    let kind = matter_kind(flags);
    if (kind == KIND_MATTE) { return no_matter(albedo); }
    // Le masque d'une chevelure vaut 0,37 en moyenne, le triple des autres : à la même échelle il
    // plafonnait partout, et le reflet se figeait en plaques.
    let level = clamp(mask * select(3.57, 1.15, kind == KIND_HAIR), 0.0, 1.0);
    let rough = clamp(f32((flags >> 20u) & 63u) / 63.0 + 0.14 * (0.5 - level), 0.08, 1.0);
    // La rouille et la peinture ont un masque sombre, la tôle nue un masque clair.
    let bare = smoothstep(0.05, 0.34, mask);
    let metal = f32((flags >> 26u) & 3u) * 0.28 * bare;
    var m: Matter;
    m.kind = kind;
    m.rough = rough;
    m.a = sqrt(min(rough * rough * rough * rough + spread, 1.0));
    // Les textures du jeu peignent un métal poli à peine plus clair que sa rouille
    // (0,11 contre 0,03) et comptaient sur le reflet pour le reste.
    let tint = min(albedo * (1.0 + 1.3 * level), vec3<f32>(0.95));
    // Un texel presque noir au masque ordinaire est de la crasse ou un creux : il n'a
    // pas de vernis. Un cuir ou un plastique noirs, eux, ont un masque clair.
    let lum = luminance(albedo);
    let clean = mix(0.35, 1.0, max(smoothstep(0.0, 0.10, lum), smoothstep(0.14, 0.45, mask)));
    let shine = select(0.06 * clean, 0.052, kind == KIND_HAIR) * level;
    m.f0 = mix(vec3<f32>(shine), tint, metal);
    // Les textures sont peintes avec leur reflet mat dedans : le rendre à part sans l'en
    // retirer éclaircissait la Mojave de 10 à 14 %. Il se déplace, il ne s'ajoute pas.
    m.albedo = albedo * ((1.0 - metal) * (1.0 - min(0.8 * shine / max(lum, 1e-3), 0.30)));
    m.metal = metal;
    m.strand = vec3<f32>(0.0);
    return m;
}

// Deux directions exactement opposées s'annulent, et `normalize` rendrait alors un
// pixel non défini que le bloom étalerait.
fn unit_or(v: vec3<f32>, fallback: vec3<f32>) -> vec3<f32> {
    let square = dot(v, v);
    return select(fallback, v * inverseSqrt(max(square, 1e-12)), square > 1e-10);
}

fn fresnel(f0: vec3<f32>, cosine: f32) -> vec3<f32> {
    let x = 1.0 - clamp(cosine, 0.0, 1.0);
    let x2 = x * x;
    return f0 + (vec3<f32>(1.0) - f0) * (x2 * x2 * x);
}

// Part de la lumière ambiante renvoyée par reflet, toutes directions réunies :
// l'approximation de Karis de l'intégrale du lobe sur l'hémisphère.
fn reflected_share(m: Matter, nv: f32) -> vec3<f32> {
    let r = m.rough * vec4<f32>(-1.0, -0.0275, -0.572, 0.022) + vec4<f32>(1.0, 0.0425, 1.04, -0.04);
    let a004 = min(r.x * r.x, exp2(-9.28 * nv)) * r.x + r.y;
    let ab = vec2<f32>(-1.04, 1.04) * a004 + r.zw;
    // Un masque noir éteint aussi le reflet rasant : un creux n'en a pas. Une tôle du
    // jeu est piquée ou écaillée : entière, sa frange doublait la clarté d'une caravane à l'ombre.
    return m.f0 * ab.x + ab.y * min(m.f0.g * 25.0, 1.0) * mix(0.7, 0.3, m.metal);
}

// Lobe de microfacettes GGX. Le moteur compte la lumière diffuse sans la
// diviser par π : le reflet suit la même convention.
fn glint(m: Matter, n: vec3<f32>, eye: vec3<f32>, light: vec3<f32>) -> vec3<f32> {
    if (m.kind == KIND_HAIR) { return hair_glint(m, n, eye, light); }
    let nl = dot(n, light);
    if (nl <= 0.0) { return vec3<f32>(0.0); }
    let facing = dot(n, eye);
    let nv = max(facing, 1e-3);
    // |œil + astre|² = 2 + 2 œil·astre : ni racine ni demi-vecteur à construire.
    let half = max(0.5 + 0.5 * dot(eye, light), 1e-4);
    let sum = max(nl + facing, 0.0);
    let nh2 = min(sum * sum / (4.0 * half), 1.0);
    let a = m.a;
    let a2 = max(a * a, 1e-4);
    let d = nh2 * (a2 - 1.0) + 1.0;
    // Les facettes d'une surface mate se masquent au ras : borne levée quand elle se polit.
    let visibility = 0.5 / max(mix(2.0 * nl * nv, nl + nv, a), max(a, 1e-3));
    // Une lampe a une taille : au-delà, le bloom ne montrerait qu'un point blanc.
    let lobe = min(a2 / (d * d) * visibility * nl, 6.0);
    return fresnel(m.f0, sqrt(half)) * lobe;
}

// Une lampe du jeu n'est ni un point ni un objet visible : c'est la lueur d'un
// lustre, d'un néon, d'une fenêtre, posée sans ombre. Son reflet s'étale donc
// comme celui d'une source large du dixième de sa portée, et se passe du reflet
// rasant, qui dessinerait sur un plafond la lampe de la pièce voisine. Un point
// posait un disque blanc sur chaque porte de l'abri de Hidden Valley.
// Rend l'intensité seule : la couleur du reflet est la même pour toutes.
fn lamp_glint(a2: f32, nl: f32, nv: f32, el: f32, shadowed: f32) -> f32 {
    // |œil + lampe|² = 2 + 2 œil·lampe : le demi-vecteur n'a pas à être construit.
    let sum = nl + nv;
    let nh2 = min(sum * sum / max(2.0 + 2.0 * el, 1e-4), 1.0);
    let d = nh2 * (a2 - 1.0) + 1.0;
    // Une lampe sans ombre traverse les murs : sans borne ni extinction au ras, celle de
    // la salle posait un liseré jaune d'un pixel sur chaque arête de la réserve du saloon.
    // Une lampe qui porte son ombre s'arrête aux murs : ces deux garde-fous se desserrent.
    let facing = nl * mix(smoothstep(0.0, 0.35, nl), 1.0, shadowed);
    return min(a2 * facing * 0.5 / (d * d * max(mix(2.0 * nl * nv, sum, a2), 0.25)), mix(1.2, 1.8, shadowed));
}

// Une mèche est un faisceau de cylindres : elle reflète un cône autour de son
// axe, blanc en surface, puis teinté et décalé pour la lumière qui l'a traversée.
fn hair_glint(m: Matter, n: vec3<f32>, eye: vec3<f32>, light: vec3<f32>) -> vec3<f32> {
    let h = unit_or(eye + light, n);
    let first = dot(normalize(m.strand + n * 0.10), h);
    let second = dot(normalize(m.strand - n * 0.14), h);
    let sharp = pow(max(1.0 - first * first, 0.0), 40.0);
    let broad = pow(max(1.0 - second * second, 0.0), 9.0);
    let facing = clamp(dot(n, light) * 0.8 + 0.2, 0.0, 1.0);
    let bounced = (m.f0 * (1.6 * sharp) + m.albedo * (0.35 * broad * min(m.f0.g * 25.0, 1.0))) * facing;
    // À contre-jour, les mèches du bord s'allument : la lumière les traverse, et en ressort teintée.
    let behind = max(-dot(eye, light), 0.0);
    let b2 = behind * behind;
    let edge = 1.0 - abs(dot(n, eye));
    return bounced + m.albedo * (1.5 * b2 * b2 * b2 * edge * edge);
}

// La lisière d'une chevelure : la texture y peint des cheveux de plus en plus rares, qu'un seuil unique
// tranchait net, comme le bord d'une perruque. Un seuil propre à chaque pixel, qui change d'une image à
// l'autre, les laisse à moitié présents ; l'anticrénelage temporel en fait la moyenne.
fn hold_at(flags: u32, threshold: f32, vertex: f32, place: vec2<f32>, distance: f32, uv: vec2<f32>) -> f32 {
    if (frame.temporal.w == 0.0 || threshold <= 0.0 || matter_kind(flags) != KIND_HAIR) { return threshold; }
    let near = 1.0 - smoothstep(70.0, 220.0, distance);
    if (near <= 0.0) { return threshold; }
    if (vertex >= 0.9985) { return mix(threshold, mix(0.12, 0.66, dither_threshold(place)), near); }
    // Les cheveux s'en vont mèche par mèche, pas grain par grain.
    let strand = textureSampleLevel(t_grains, s_grains, uv * 3.0, 8, 0.0).w;
    return mix(threshold, mix(0.12, 0.66, mix(dither_threshold(place), strand, 0.3)), near);
}

// La hauteur que code l'opacité d'un sommet : la même que dans `hairline.rs`.
const HAIR_REACH: f32 = 3.0;

// L'opacité d'un pixel. Celle d'une chevelure porte dans ses sommets leur hauteur au-dessus du crâne. Là où elle
// le touche, une lecture plus large de la texture dit combien le bord est proche, et les mèches s'y raréfient sur
// un centimètre. Une coiffure est dépliée sur trente unités environ : c'est ce que vaut la largeur choisie.
fn hair_alpha(flags: u32, painted: f32, vertex: f32, uv: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>, distance: f32) -> f32 {
    // Un sommet à pleine opacité n'a pas de crâne : un sourcil, une barbe, et tout ce qui n'est pas cheveu.
    if ((flags & (128u | 16384u)) != 0u || ((flags >> 16u) & 15u) != KIND_HAIR || vertex >= 0.9985) { return painted * vertex; }
    let close = (1.0 - smoothstep(0.5, 1.4, vertex * HAIR_REACH)) * (1.0 - smoothstep(110.0, 220.0, distance));
    if (frame.temporal.w == 0.0 || close <= 0.0 || painted <= 0.0) { return painted; }
    let wide = textureSampleGrad(t_diffuse, s_diffuse, uv, max(abs(dx), vec2<f32>(0.09, 0.0)), max(abs(dy), vec2<f32>(0.0, 0.09))).a;
    // La moitié des mèches va jusqu'au bord, pour que le front ne recule pas. Une patte ou une mèche isolée,
    // que cette lecture large ne voit presque plus, reste entière.
    // À la tempe, la chevelure finit en pointe, plus étroite que cette lecture : tout y paraissait bord, et la
    // pointe entière devenait un voile de gaze. Une lecture plus serrée rend plein ce qui a des cheveux autour.
    let tight = textureSampleGrad(t_diffuse, s_diffuse, uv, max(abs(dx), vec2<f32>(0.035, 0.0)), max(abs(dy), vec2<f32>(0.0, 0.035))).a;
    let sparse = 0.45 + 0.55 * max(clamp((wide - 0.40) * 1.75, 0.0, 1.0), smoothstep(0.55, 0.92, tight));
    return painted * mix(1.0, sparse, close * smoothstep(0.12, 0.32, wide));
}

// Les mèches enveloppent : la lumière passe de l'une à l'autre au-delà de l'arête.
fn hair_diffuse(cosine: f32) -> f32 {
    let wrapped = max((cosine + 0.3) / 1.3, 0.0);
    return wrapped * (0.5 + 0.5 * wrapped);
}

// Un corps rugueux renvoie la lumière vers sa source : le désert paraît plus
// plat face au soleil et plus clair dans son dos. Le quart du terme de Burley :
// à la moitié, un dallage du Strip vu de loin gagnait 20 %.
fn rough_diffuse(rough: f32, n: vec3<f32>, eye: vec3<f32>, light: vec3<f32>) -> f32 {
    // `rough * (1 + œil·astre)` : le double du carré du cosinus au demi-vecteur.
    let extra = 0.25 * (rough * (1.0 + dot(eye, light)) - 0.5);
    let l = 1.0 - clamp(dot(n, light), 0.0, 1.0);
    let v = 1.0 - clamp(dot(n, eye), 0.0, 1.0);
    let l2 = l * l;
    let v2 = v * v;
    return (1.0 + extra * l2 * l2 * l) * (1.0 + extra * v2 * v2 * v);
}

// Ce que la surface voit dans une direction. Un mur, un sol ou un rocher ne
// rendent que le quart environ de la lumière ambiante : un vernis ne reflète
// donc jamais plus clair que la pièce. Un métal, lui, n'a que ce reflet pour
// rendre la lumière que son diffus a perdue, et garde l'essentiel de l'ambiance.
// Dehors, un poli laisse reconnaître le ciel.
fn surroundings(m: Matter, ray: vec3<f32>, near: Around, open: f32, lamps: vec3<f32>) -> vec3<f32> {
    let light = received(near, ray) + lamps * 0.5;
    let soft = light * mix(mix(0.22, 0.38, frame.haze.w), 0.85, m.metal);
    // Sous un toit ou au fond d'une ruelle, il n'y a pas de ciel à refléter.
    let sharp = frame.haze.w * open * clamp(1.15 - 1.5 * m.rough, 0.0, 1.0) * smoothstep(0.02, 0.3, near.mean.w);
    if (sharp <= 0.0) { return soft; }
    let sky = mix(frame.horizon.rgb, frame.sky_upper.rgb, smoothstep(0.0, 0.6, ray.z));
    // Au ras du sol, collines et maisons cachent l'horizon : le ciel ne se montre qu'au-dessus.
    return mix(soft, sky, sharp * smoothstep(0.0, 0.35, ray.z));
}

// Le cube du jeu est un reflet peint, pas une photo du lieu : il se règle sur la
// lumière que la surface reçoit. À midi, l'ambiance de la Mojave vaut 0,46.
fn painted_mirror(m: Matter, flags: u32, ray: vec3<f32>, nv: f32, mask: f32, received: f32) -> vec3<f32> {
    let force = f32((flags >> 28u) & 3u);
    if (force == 0.0 || frame.light_count.z == 0.0) { return vec3<f32>(0.0); }
    let size = f32(textureDimensions(t_environment, 0).x);
    if (size <= 1.0) { return vec3<f32>(0.0); }
    // Le niveau dont un texel couvre le lobe. Z vertical en Mojave, Y dans le cube.
    let level = clamp(log2(size * m.a), 0.5, 4.0);
    let texel = textureSampleLevel(t_environment, s_diffuse, ray.xzy, level).rgb;
    let x = 1.0 - nv;
    // Seul un poli s'embrase au ras : la tôle écaillée d'une caravane à l'ombre y gagnait
    // 40 % de clarté le jour, 75 % la nuit.
    let polish = clamp(1.2 - 1.5 * m.rough, 0.0, 1.0);
    let edge = mix(0.20, 0.34, polish) + 0.40 * polish * x * x * x * x;
    // Une tôle mate a déjà rendu l'ambiance par `surroundings` : le cube la compterait deux fois.
    let once = mix(1.0 - m.metal, 1.0, polish * polish);
    // L'ambiance du couchant dépasse celle de midi quand le ciel, lui, s'est éteint : une tôle
    // et un bitume reflètent ce ciel-là, sans quoi ils brillaient comme mouillés.
    return texel * (mask * force / 3.0 * edge * once * min(received / 0.46, 2.0) * frame.dusk.w);
}
