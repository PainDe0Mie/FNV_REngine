// Les nuages en volume : le tapis de matière, ce que l'œil en voit et l'ombre qu'il porte.
// Voir `clouds.rs`, qui fixe BASE, THICK et TILE.
struct Snapshot {
    // xy = l'œil dans le repère du vent, z = son altitude, w = couverture
    eye: vec4<f32>,
    // xyz = vers l'astre, w = âge, qui fait bourgeonner les nuages
    light: vec4<f32>,
    projection: vec4<f32>,
};
@group(0) @binding(0) var<uniform> shot: Snapshot;
@group(0) @binding(1) var t_noise: texture_3d<f32>;
@group(0) @binding(2) var s_noise: sampler;

/// Ce qu'un cumulus arrête de lumière par unité : on n'y voit pas à quarante mètres.
const THICKNESS: f32 = 0.00042;
const FARTHEST: f32 = 2400000.0;

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    return vec4<f32>(f32(i32(index) / 2) * 4.0 - 1.0, f32(i32(index) & 1) * 4.0 - 1.0, 0.0, 1.0);
}

/// La matière en un point, de 0 à 1. `coarse` est la taille de ce qu'on regarde, en unités.
fn matter_at(p: vec3<f32>, coarse: f32, fine: bool) -> f32 {
    let h = (p.z - BASE) / THICK;
    if (h <= 0.0 || h >= 1.0) { return 0.0; }
    let cover = shot.eye.w;
    // Le bruit est étalé sur [0, 1] à parts égales : le seuil est donc la part de ciel couverte.
    let field = textureSampleLevel(t_noise, s_noise, vec3<f32>(p.xy / TILE, 0.37 + 0.2 * shot.light.w), 0.0).r;
    let heart = smoothstep(1.0 - cover, 1.0 - cover + 0.42, field);
    if (heart <= 0.0) { return 0.0; }
    // Une base plate, et un sommet d'autant plus haut que le nuage est large.
    let top = mix(0.22, 1.0, heart);
    let profile = smoothstep(0.0, 0.09, h) * (1.0 - smoothstep(0.35 * top, top, h));
    let lod = log2(max(coarse / (TILE / 4.0 / 128.0), 1.0));
    let shape = textureSampleLevel(t_noise, s_noise, vec3<f32>(p.xy, p.z * 1.3) / (TILE / 4.0) + vec3<f32>(0.0, 0.0, shot.light.w), lod).r;
    var d = min(1.30 * sqrt(heart) * profile - 0.72 * (1.0 - shape), 1.0);
    if (d <= 0.0) { return 0.0; }
    if (fine) {
        let near = log2(max(coarse / (TILE / 14.0 / 128.0), 1.0));
        let lumps = textureSampleLevel(t_noise, s_noise, p / (TILE / 14.0) + vec3<f32>(0.0, 0.0, 3.0 * shot.light.w), near).g;
        let tufts = textureSampleLevel(t_noise, s_noise, p / (TILE / 61.0), near + 2.1).g;
        // Le bas s'effiloche, le haut bourgeonne.
        let curl = 0.62 * lumps + 0.38 * tufts;
        let worn = 0.58 * mix(curl, 1.0 - curl, clamp(4.0 * h, 0.0, 1.0));
        d = (d - worn) / (1.0 - worn);
    } else {
        d = (d - 0.27) / 0.73;
    }
    // Le bord monte vite, le cœur reste plein.
    return clamp(2.4 * d, 0.0, 1.0);
}

fn forward(mu: f32, g: f32) -> f32 {
    let d = 1.0 + g * g - 2.0 * g * mu;
    return (1.0 - g * g) / (d * sqrt(d));
}

/// L'épaisseur de nuage entre un point et l'astre.
fn toward_star(p: vec3<f32>) -> f32 {
    var depth = 0.0;
    var step = 1100.0;
    var at = 0.0;
    for (var i = 0; i < 5; i++) {
        depth += matter_at(p + shot.light.xyz * (at + 0.5 * step), step, i < 2) * step;
        at += step;
        step *= 1.9;
    }
    return depth * THICKNESS;
}

/// Une carte du ciel : le disque unité est la demi-sphère, l'horizon sur son bord. Cette projection
/// garde les formes, et donne à l'horizon, qu'on regarde le plus, deux fois la finesse du zénith.
@fragment
fn fs_sky(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    let p = (at.xy * shot.projection.x / SIDE * 2.0 - 1.0) * EDGE;
    let r2 = dot(p, p);
    let ray = vec3<f32>(2.0 * p, 1.0 - r2) / (1.0 + r2);
    if (ray.z <= 0.012) { return vec4<f32>(0.0); }
    let start = max(BASE - shot.eye.z, 0.0) / ray.z;
    if (start > FARTHEST) { return vec4<f32>(0.0); }
    let end = min((BASE + THICK - shot.eye.z) / ray.z, start + 420000.0);
    let steps = i32(mix(84.0, 44.0, clamp(ray.z * 1.6, 0.0, 1.0)));
    let stride = (end - start) / f32(steps);
    let grain = fract(52.9829189 * fract(dot(floor(at.xy), vec2<f32>(0.06711056, 0.00583715))));
    let short = 0.2 * stride;
    let footprint = max(start * 2.0 / SIDE, 0.6 * short);

    let mu = dot(ray, shot.light.xyz);
    let phase = vec3<f32>(mix(forward(mu, -0.18), forward(mu, 0.72), 0.55), forward(mu, 0.32), forward(mu, 0.12));
    var through = 1.0;
    var sun = 0.0;
    var sky = 0.0;
    var far = 0.0;
    // De grands pas dans le ciel vide, puis cinq fois plus courts dès qu'un nuage est touché, en
    // repartant d'un pas en arrière. Le bruit de départ ne décale alors plus sa surface : à grands
    // pas seulement, il y laissait des rayures.
    var along = start + stride * grain;
    var inside = false;
    var empty = 0;
    for (var i = 0; i < 150 && along < end; i++) {
        let q = vec3<f32>(shot.eye.xyz + ray * along);
        let d = matter_at(q, footprint, true);
        if (!inside) {
            if (d > 0.0) {
                inside = true;
                empty = 0;
                along = max(along - stride + short, start + short * grain);
            } else {
                along += stride;
            }
            continue;
        }
        along += short;
        if (d <= 0.002) {
            empty += 1;
            inside = empty < 8;
            continue;
        }
        empty = 0;
        let depth = toward_star(q);
        // La lumière rebondit de goutte en goutte : trois ordres, chacun plus faible, moins arrêté
        // et moins dirigé. Un seul laissait le cœur des nuages noir.
        let direct = 0.62 * exp(-depth) * phase.x + 0.34 * exp(-0.36 * depth) * phase.y + 0.24 * exp(-0.09 * depth) * phase.z;
        let h = clamp((q.z - BASE) / THICK, 0.0, 1.0);
        let kept = 1.0 - exp(-d * THICKNESS * short);
        // Le bord d'un nuage est plus sombre que son corps vu dos à l'astre.
        let powder = mix(1.0, 1.0 - exp(-3.0 * d), 0.4 * clamp(0.5 - 0.5 * mu, 0.0, 1.0));
        sun += through * kept * direct * powder;
        sky += through * kept * (0.42 + 0.58 * h) * mix(1.0, 0.72, d);
        far += through * kept * along;
        through *= 1.0 - kept;
        if (through < 0.012) { break; }
    }
    let opacity = 1.0 - through;
    if (opacity < 0.004) { return vec4<f32>(0.0); }
    return vec4<f32>(opacity, sqrt(clamp(sun / BRIGHT, 0.0, 1.0)), sqrt(clamp(sky, 0.0, 1.0)), sqrt(clamp(far / opacity / FARTHEST, 0.0, 1.0)) * opacity);
}

/// L'ombre du tapis, vue depuis sa base et le long de l'astre. Elle se répète avec lui.
@fragment
fn fs_shadow(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    let foot = vec3<f32>(at.xy / SHADE * TILE, BASE);
    let climb = shot.light.xyz / max(shot.light.z, 0.2);
    var depth = 0.0;
    let stride = THICK / 14.0;
    for (var i = 0; i < 14; i++) {
        depth += matter_at(foot + climb * (stride * (f32(i) + 0.5)), TILE / SHADE, false);
    }
    return vec4<f32>(exp(-depth * stride * length(climb) * THICKNESS * 0.8), 0.0, 0.0, 1.0);
}
