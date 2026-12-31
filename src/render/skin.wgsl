// Le drapeau 7 identifie la peau opaque. Le 8 indique les UV de HeadHuman.
// Le reste de l'entier est propre à l'instance, voir skin::Complexion.
@group(0) @binding(1) var skin_profile: texture_2d<f32>;

struct Skin {
    albedo: vec3<f32>,
    // Zéro désactive entièrement la réponse cutanée pour les autres matériaux.
    quality: f32,
    curve: f32,
    moisture: f32,
    transmission: f32,
    scatter: f32,
    // Ce que les pores laissent de brillance.
    sheen: f32,
}

struct Grain {
    slope: vec2<f32>,
    pit: f32,
    tone: f32,
}

// Le grain de la peau, voir `skin::grain`. Une tête couvre 31 unités par image, une main 28 et un
// corps 115, mesurés sur les modèles : à chacun son nombre de répétitions, pour des pores de même taille.
fn skin_grain(flags: u32, uv: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>, distance: f32, units: f32) -> Grain {
    let near = 1.0 - smoothstep(70.0, 190.0, distance);
    if ((flags & 128u) == 0u || frame.light_count.w < 2.0 || near <= 0.0) { return Grain(vec2<f32>(0.0), 0.0, 0.5); }
    var gain = 0.45;
    var repeat = select(6.0, 26.0, units > 56.0);
    if ((flags & 256u) != 0u) {
        repeat = 7.0;
        let q = vec2<f32>(abs(uv.x - 0.5), uv.y);
        let lips = zone(q, vec2<f32>(0.0, 0.57), vec2<f32>(0.075, 0.026));
        let lids = zone(q, vec2<f32>(0.10, 0.40), vec2<f32>(0.060, 0.032));
        // Le nez, les joues et le front ont les pores les plus ouverts.
        let coarse = zone(q, vec2<f32>(0.0, 0.45), vec2<f32>(0.07, 0.07))
                   + 0.6 * zone(q, vec2<f32>(0.11, 0.48), vec2<f32>(0.07, 0.06))
                   + 0.4 * zone(q, vec2<f32>(0.0, 0.28), vec2<f32>(0.17, 0.07));
        // Et le cou, en bas de la même image, presque pas.
        let face = 1.0 - 0.62 * smoothstep(0.62, 0.74, uv.y);
        gain = (0.62 + 0.55 * min(coarse, 1.0)) * (1.0 - 0.85 * max(lips, lids)) * face;
    }
    let g = textureSampleGrad(t_grains, s_grains, uv * repeat, 5, dx * repeat, dy * repeat);
    return Grain(g.yz * (gain * near), clamp(-g.x * 42.0, 0.0, 1.0) * gain * near, mix(0.5, g.w, near));
}

// Un pli : une vallée étroite le long d'une courbe dont `d` est la distance signée et `g` le sens. Rend la pente,
// puis le creux, nul à trois largeurs.
fn furrow(d: f32, g: vec2<f32>, width: f32, amount: f32) -> vec3<f32> {
    let t = d / width;
    let hollow = amount * exp(-t * t);
    return vec3<f32>(g * (1.15 * t * hollow), hollow);
}

// Les plis que l'expression creuse. `folds` range quatre forces de six bits : front levé, sourcils froncés,
// sourire, yeux plissés (voir `motion::Life::creases`). Les courbes sont tracées dans le dépliage commun à
// HeadHuman, HeadFemale et HeadOld, relevé sur le modèle : un centième d'UV y vaut un quart d'unité, trois
// millimètres et demi. Sourcils à v 0,31, œil à (0,11 ; 0,395), aile du nez à (0,074 ; 0,465), commissure à
// (0,10 ; 0,585).
fn expression_folds(flags: u32, uv: vec2<f32>, folds: f32, distance: f32) -> vec3<f32> {
    let near = 1.0 - smoothstep(90.0, 260.0, distance);
    if ((flags & 384u) != 384u || folds < 1.0 || near <= 0.0 || frame.light_count.w < 2.0) { return vec3<f32>(0.0); }
    let bits = u32(folds);
    let force = vec4<f32>(vec4<u32>(bits, bits >> 6u, bits >> 12u, bits >> 18u) & vec4<u32>(63u)) / 63.0;
    let side = select(-1.0, 1.0, uv.x > 0.5);
    let q = vec2<f32>(abs(uv.x - 0.5), uv.y);
    var sum = vec3<f32>(0.0);

    // Le front : trois rides qui suivent les sourcils, jamais tout à fait droites ni entières.
    if (force.x > 0.02 && q.y > 0.17 && q.y < 0.31) {
        let sway = 0.0014 * sin(uv.x * 43.0) + 0.0007 * sin(uv.x * 97.0 + 1.7);
        for (var i = 0; i < 3; i++) {
            let line = 0.206 + 0.030 * f32(i) - 0.10 * q.x * q.x * f32(3 - i) + sway * (1.0 + 0.4 * f32(i));
            let reach = 0.125 - 0.018 * abs(f32(i) - 1.0);
            let along = (1.0 - smoothstep(reach - 0.05, reach + 0.02, q.x)) * (0.78 + 0.22 * sin(uv.x * 47.0 + f32(i) * 2.1));
            sum += furrow(q.y - line, vec2<f32>(0.0, 1.0), 0.0058, 0.62 * force.x * along);
        }
    }
    // Entre les sourcils : deux plis qui montent en s'écartant.
    if (force.y > 0.02 && q.x < 0.05 && q.y > 0.25 && q.y < 0.37) {
        // Le gauche monte un peu plus haut que le droit : deux traits égaux avaient l'air dessinés.
        let along = smoothstep(0.276 + 0.010 * side, 0.318, q.y) * (1.0 - smoothstep(0.322, 0.350, q.y));
        sum += furrow(q.x - (0.0170 + 0.0015 * side - 0.22 * (q.y - 0.31)), vec2<f32>(1.0, 0.22), 0.0056, 0.72 * force.y * along);
    }
    // De l'aile du nez à la commissure : le pli qui fait un sourire.
    if (force.z > 0.02 && q.y > 0.44 && q.y < 0.64 && q.x < 0.18) {
        let t = clamp((q.y - 0.462) / 0.135, 0.0, 1.0);
        let line = 0.079 + 0.050 * t * (1.35 - 0.35 * t);
        let along = smoothstep(0.455, 0.50, q.y) * (1.0 - smoothstep(0.530, 0.605, q.y));
        sum += furrow(q.x - line, normalize(vec2<f32>(1.0, -0.37)), 0.0100, 0.66 * force.z * along);
    }
    // Le coin des yeux, en patte d'oie, et le dessous de la paupière.
    if (force.w > 0.02 && q.x > 0.05 && q.x < 0.22 && q.y > 0.34 && q.y < 0.47) {
        let p = q - vec2<f32>(0.146, 0.396);
        let r = length(p);
        let a = atan2(p.y, p.x);
        let along = smoothstep(0.008, 0.020, r) * (1.0 - smoothstep(0.034, 0.056, r));
        for (var i = -1; i <= 1; i++) {
            let ray = 0.10 + 0.50 * f32(i);
            let g = vec2<f32>(-sin(ray), cos(ray));
            let facing = step(abs(a - ray), 0.8);
            sum += furrow(dot(p, g), g, 0.0038, 0.60 * force.w * along * facing);
        }
        let e = (q - vec2<f32>(0.108, 0.396)) / vec2<f32>(0.050, 0.036);
        let ring = length(e);
        let under = smoothstep(0.25, 0.75, e.y / max(ring, 0.01));
        sum += furrow((ring - 1.0) * 0.036, normalize(e / vec2<f32>(0.050, 0.036) + vec2<f32>(0.0, 1e-4)), 0.0056, 0.26 * force.w * under);
    }
    return vec3<f32>(sum.x * side, sum.y, min(sum.z, 1.0)) * near;
}

fn zone(uv: vec2<f32>, center: vec2<f32>, radius: vec2<f32>) -> f32 {
    let v = (uv - center) / radius;
    return exp(-dot(v, v));
}

fn skin_material(flags: u32, uv: vec2<f32>, base: vec3<f32>, distance: f32,
                 curvature: f32, gloss: f32, grain: Grain) -> Skin {
    var s = Skin(base, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0);
    if ((flags & 128u) == 0u || frame.light_count.w < 1.0) {
        return s;
    }
    let close = 1.0 - smoothstep(160.0, 640.0, distance);
    s.quality = select(1.0, frame.light_count.w, close > 0.0);
    let loss = f32((flags >> 9u) & 255u) / 255.0;
    let blood = select(1.0 - loss, frame.camera_forward.w, frame.camera_forward.w >= 0.0);
    let effort = f32((flags >> 17u) & 127u) / 127.0;
    let dry = f32((flags >> 24u) & 15u) / 15.0;
    let rads = f32(flags >> 28u) / 15.0;

    // Même base sur le cou et les mains. Les accents suivent les UV de la tête
    // déformée, indépendamment de la pose, des expressions et de la caméra.
    var flush = 0.0;
    var thin = 0.0;
    var oil = 0.0;
    var wet = 0.0;
    if ((flags & 256u) != 0u && close > 0.0) {
        let q = vec2<f32>(abs(uv.x - 0.5), uv.y);
        let cheek = zone(q, vec2<f32>(0.14, 0.47), vec2<f32>(0.084, 0.070));
        let nose = zone(q, vec2<f32>(0.0, 0.455), vec2<f32>(0.052, 0.051));
        let lips = zone(q, vec2<f32>(0.0, 0.57), vec2<f32>(0.088, 0.028));
        let ears = zone(q, vec2<f32>(0.37, 0.485), vec2<f32>(0.061, 0.105));
        flush = close * min(1.0, cheek + lips + ears + 0.58 * nose);
        thin = close * min(1.0, ears + 0.24 * nose);
        wet = close * lips;
        oil = close * (nose + 0.5 * zone(q, vec2<f32>(0.0, 0.26), vec2<f32>(0.14, 0.08)));
    }

    // FaceGen contient déjà la pigmentation au repos. Appliquer seulement
    // l'écart d'absorption, en lumière linéaire. Les tons foncés diffusent moins.
    let tone = smoothstep(0.018, 0.42, luminance(base));
    let perfusion = blood * (1.0 + 0.19 * flush + effort * (0.18 + 0.29 * flush));
    let delta = (perfusion - 1.0) * (0.54 + 0.46 * tone);
    let absorption = exp(vec3<f32>(0.14, -0.29, -0.37) * delta);
    let pale = mix(base, vec3<f32>(luminance(base)), (1.0 - blood) * 0.32);
    let stress = smoothstep(0.35, 1.0, rads);
    // Le sang n'affleure pas partout pareil, et la lumière se perd dans un pore.
    let blotch = (grain.tone - 0.5) * 0.5;
    let speckle = (vec3<f32>(1.0) + blotch * vec3<f32>(0.10, -0.22, -0.20)) * (1.0 - 0.20 * grain.pit);
    s.albedo = pale * speckle * absorption * (vec3<f32>(1.0) - stress * vec3<f32>(0.09, 0.03, 0.12));
    s.curve = clamp(0.32 + curvature * 0.75 + thin * 0.28, 0.0, 1.0);
    s.moisture = clamp(0.23 + 0.24 * oil + 0.29 * effort + 0.22 * wet + 4.0 * gloss - 0.18 * dry, 0.04, 0.96);
    s.sheen = (1.0 - 0.62 * grain.pit) * (0.86 + 0.28 * grain.tone);
    s.scatter = close * (0.54 + 0.39 * tone) * (1.0 - dry * 0.23);
    s.transmission = thin * (0.12 + 0.88 * blood) * s.scatter;
    return s;
}

fn skin_diffuse(s: Skin, cosine: f32, lambert: f32, back: f32) -> vec3<f32> {
    if (s.quality == 0.0) { return vec3<f32>(lambert); }
    // Approximation à faible coût et à distance. Le rouge franchit plus
    // largement le passage à l'ombre. La lumière reçue reste celle de la source.
    let wrap = vec3<f32>(0.36, 0.22, 0.17);
    var profile = max(vec3<f32>(cosine) + wrap, vec3<f32>(0.0)) / (1.0 + wrap);
    if (s.quality >= 2.0) {
        let size = vec2<f32>(textureDimensions(skin_profile, 0));
        let p = vec2<f32>(cosine * 0.5 + 0.5, s.curve);
        let uv = (clamp(p, vec2<f32>(0.0), vec2<f32>(1.0)) * (size - 1.0) + 0.5) / size;
        let table = textureSampleLevel(skin_profile, s_diffuse, uv, 0.0).rgb;
        profile = mix(profile, table, 0.84 * s.scatter);
    }
    let through = s.transmission * max(-cosine, 0.0) * (0.3 + 0.7 * back * back);
    return mix(vec3<f32>(lambert), profile, s.scatter)
         + vec3<f32>(0.64, 0.105, 0.049) * through;
}

// Ce que la peau renvoie de la pièce ou du ciel. Sans ce voile, seules les lampes brillaient, et un visage à
// l'ombre avait l'air moulé dans la cire.
fn skin_veil(s: Skin, nv: f32) -> f32 {
    let x = 1.0 - nv;
    let x2 = x * x;
    return s.sheen * (0.40 + 0.75 * s.moisture) * (0.016 + 0.06 * x2 * x2 * x);
}

// Deux lobes de surface, indépendants du pigment. La normale détaillée
// conserve les petits reliefs sur les zones brillantes.
fn skin_highlight(s: Skin, n: vec3<f32>, eye: vec3<f32>, light: vec3<f32>) -> f32 {
    let h = eye + light;
    let nh = clamp(dot(n, h) * inverseSqrt(max(dot(h, h), 1e-10)), 0.0, 1.0);
    let rim = pow(1.0 - clamp(dot(eye, n), 0.0, 1.0), 5.0);
    let peaks = 0.024 * pow(nh, 15.0) + (0.018 + 0.10 * s.moisture) * pow(nh, 96.0);
    return s.sheen * (0.45 + s.moisture) * peaks * (1.0 + 1.4 * rim) * max(dot(n, light), 0.0);
}
