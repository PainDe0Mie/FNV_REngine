// Les fumées et les flammes en volume. Voir `puffs.rs`, qui range leurs mesures à la place des
// coordonnées de texture d'un quad : il n'en a pas l'usage.

@group(0) @binding(6) var t_puff_noise: texture_3d<f32>;

/// Volutes d'un rayon de bouffée, en tuiles de bruit.
const PUFF_GRAIN: f32 = 0.34;

struct VolumeOutput {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) world_position: vec3<f32>,
    /// Le centre de la bouffée, ou le pied du feu.
    @location(1) @interpolate(flat) anchor: vec3<f32>,
    @location(2) @interpolate(flat) radius: f32,
    /// x = âge ou hauteur, y = graine.
    @location(3) @interpolate(flat) extra: vec2<f32>,
    @location(4) @interpolate(flat) color: vec4<f32>,
    @location(5) @interpolate(flat) flags: u32,
}

/// Un quad face à l'œil. Quand l'œil est dans le volume, le milieu peut être derrière lui : le quad
/// couvre alors l'écran.
fn cover(corner: vec2<f32>, middle: vec3<f32>, half: f32) -> vec3<f32> {
    let eye = frame.camera_pos.xyz;
    let right = normalize(frame.camera_right.xyz);
    let up = normalize(frame.camera_up.xyz);
    if (distance(middle, eye) > half * 1.45) {
        return middle + (right * corner.x + up * corner.y) * (2.0 * half);
    }
    let wide = 2.2 * frame.camera_right.w;
    return eye + (normalize(frame.camera_forward.xyz) + right * (corner.x * wide * frame.camera_up.w) + up * (corner.y * wide)) * 64.0;
}

/// Le carré se tourne ici vers l'œil : la simulation ne passe pas à chaque image sur les effets
/// lointains, et une fenêtre les regarde d'ailleurs. Sa demi-largeur est en tête de la matrice.
@vertex
fn vs_volume(model: VertexInput, instance: InstanceInput) -> VolumeOutput {
    var out: VolumeOutput;
    out.world_position = cover(model.position.xy, instance.model_matrix_3.xyz, instance.model_matrix_0.x);
    out.clip_position = frame.view_proj * vec4<f32>(out.world_position, 1.0);
    out.anchor = instance.model_matrix_2.xyz;
    out.radius = instance.alpha_threshold;
    out.extra = instance.uv_offset;
    out.color = instance.tint;
    out.flags = instance.flags;
    return out;
}

/// Le trajet du regard dans un quad de volume : de l'œil vers ce pixel, arrêté par le décor.
struct Sight {
    way: vec3<f32>,
    /// Distance du décor le long du regard.
    stop: f32,
    grain: f32,
}

fn sight(in: VolumeOutput) -> Sight {
    let toward = in.world_position - frame.camera_pos.xyz;
    let reach = length(toward);
    let nf = frame.view_params.xy;
    let here = nf.x * nf.y / (nf.y - in.clip_position.z * (nf.y - nf.x));
    return Sight(toward / reach, water_z(vec2<i32>(in.clip_position.xy)) / max(here, 1e-3) * reach,
                 dither_threshold(in.clip_position.xy));
}

/// Une bouffée au point `p`, son rayon valant 1. En vieillissant elle se défait au lieu de pâlir.
fn puff_thickness(p: vec3<f32>, seed: vec3<f32>, age: f32, fine: bool) -> f32 {
    let reach = dot(p, p);
    if (reach >= 1.0) { return 0.0; }
    let large = textureSampleLevel(t_puff_noise, s_diffuse, p * (PUFF_GRAIN * 0.8) + seed.yzx, 0.0).r;
    let curl = textureSampleLevel(t_puff_noise, s_diffuse, p * PUFF_GRAIN + seed + large * vec3<f32>(0.13, 0.10, 0.17), 0.0).g;
    // Le bord recule là où le bruit est fort : sans cela, chaque bouffée restait une boule de coton.
    let inside = 1.0 - reach * mix(1.0, 2.0, curl);
    if (inside <= 0.0) { return 0.0; }
    var shape = large * 0.62 + 0.24;
    if (fine) {
        let small = textureSampleLevel(t_puff_noise, s_diffuse, p * (PUFF_GRAIN * 2.6) - seed.zxy + curl * vec3<f32>(0.09, 0.12, 0.10), 0.0).g;
        shape = large * 0.62 + small * 0.38;
    }
    return smoothstep(0.0, 0.55, shape - 1.0 + mix(1.38, 1.05, age) * sqrt(inside)) * min(inside * 2.0, 1.0);
}

/// La brume de `shade_model`, sans ses nappes de bruit.
fn puff_haze(world: vec3<f32>, far: f32) -> f32 {
    if (frame.fog_params.z <= 0.0) { return 0.0; }
    let travelled = clamp((far - frame.fog_params.x) / max(frame.fog_params.y - frame.fog_params.x, 1.0), 0.0, 1.0);
    let height = max((world.z + frame.camera_pos.z) * 0.5 - 4000.0, 0.0);
    let density = pow(travelled, frame.fog_color.w) * frame.fog_params.z
        * clamp(exp(-height / max(frame.fog_params.w, 1.0)), 0.15, 1.0);
    return density + (1.0 - density) * frame.horizon.w * smoothstep(2100.0, 27000.0, far) * 0.68;
}

fn puff_out(color: vec4<f32>) -> SceneOutput {
    var out: SceneOutput;
    out.color = color;
    out.surface = vec4<f32>(0.0);
    return out;
}

/// L'astre qui éclaire la scène.
fn lit_by() -> vec3<f32> {
    return select(frame.moon.xyz, frame.sun_direction.xyz, frame.sun_direction.w >= frame.sunlight.w);
}

/// Ce qu'une fumée renvoie vers l'œil. `share` : la part du soleil, puis celle du ciel.
fn smoke_light(world: vec3<f32>, way: vec3<f32>, star: vec3<f32>, color: vec3<f32>, share: vec2<f32>, far: f32) -> vec3<f32> {
    let sun_seen = clamp(frame.sun_direction.z * 5.0 + 0.5, 0.0, 1.0);
    let moon_seen = clamp(frame.moon.z * 5.0 + 0.5, 0.0, 1.0);
    let power = frame.sun_direction.w * sun_seen + 0.6 * frame.sunlight.w * moon_seen;
    let d = 1.3025 - 1.1 * dot(way, star);
    let phase = 0.50 + 0.42 * 0.6975 / (d * sqrt(d));
    let lamps = local_lights(world, vec3<f32>(0.0), -way, -way, 0.0, Skin(color, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0), no_matter(color));
    let sky = frame.ambient.rgb * (share.y * frame.dusk.w * (1.0 - 0.35 * frame.horizon.w));
    let sun = frame.sunlight.rgb * (share.x * phase * power * SUN_GAIN * frame.dusk.w * sun_shadow(world, star));
    let beyond = frame.haze.w * smoothstep(4096.0, 16384.0, far);
    return mix(color * (sky + sun + lamps.diffuse), mix(frame.fog_color.rgb, distant_air(), beyond), puff_haze(world, far));
}

@fragment
fn fs_puff(in: VolumeOutput) -> SceneOutput {
    beyond_opening(in.clip_position, in.flags);
    let eye = frame.camera_pos.xyz;
    let center = in.anchor;
    let radius = in.radius;
    let age = in.extra.x;
    let look = sight(in);
    let from_center = eye - center;
    let b = dot(from_center, look.way);
    let c = dot(from_center, from_center) - radius * radius;
    let gap = b * b - c;
    if (gap <= 0.0) { discard; }
    let root = sqrt(gap);
    let enter = max(-b - root, 8.0);
    let leave = min(-b + root, look.stop);
    if (leave <= enter) { discard; }

    let seed = fract(vec3<f32>(in.extra.y, in.extra.y * 7.31, in.extra.y * 3.77)) - vec3<f32>(0.0, 0.0, in.extra.x * 0.22);
    let far = max(-b, 1.0);
    // Un pas par septième de bouffée de près ; au loin, elle tient dans quelques pixels.
    let near = radius / far;
    let steps = select(select(4.0, 6.0, near > 0.06), 9.0, near > 0.25);
    let stride = 2.0 * radius / steps;

    let star = lit_by();
    // L'épaisseur se règle pour qu'au milieu la bouffée arrête ce que la texture du jeu arrêtait.
    let depth = -log(1.0 - min(in.color.a, 0.96)) * 1.15 / radius;

    var through = 1.0;
    var direct = 0.0;
    var ambient = 0.0;
    var along = enter + stride * look.grain;
    for (var k = 0; k < 9; k++) {
        if (along >= leave || through < 0.03) { break; }
        let p = (from_center + look.way * along) / radius;
        let thick = puff_thickness(p, seed, age, near > 0.012);
        if (thick > 0.004) {
            let taken = 1.0 - exp(-depth * thick * stride);
            let cover = puff_thickness(p + star * 0.30, seed, age, near > 0.10)
                + 0.9 * puff_thickness(p + star * 0.70, seed, age, false);
            let share = through * taken;
            direct += share * (0.10 + 0.90 * exp(-min(depth * radius, 2.6) * 1.05 * cover));
            ambient += share * (0.72 + 0.28 * p.z) * (1.0 - 0.38 * thick);
            through *= 1.0 - taken;
        }
        along += stride;
    }
    let weight = 1.0 - through;
    if (weight < 0.004) { discard; }

    let world = eye + look.way * clamp(-b, enter, leave);
    var lit = smoke_light(world, look.way, star, in.color.rgb, vec2<f32>(direct, ambient) / weight, far);
    if ((in.flags & FLAG_UNLIT) != 0u) {
        lit += in.color.rgb * (0.25 + 1.5 * direct / weight) * (1.0 - 0.6 * puff_haze(world, far));
    }

    // L'œil qui entre dans une bouffée la traverse sans qu'elle claque devant lui.
    let shown = smoothstep(0.15, 1.0, length(from_center) / radius);
    return puff_out(vec4<f32>(lit, weight * shown));
}

/// Ce qui brûle sous l'émetteur, en hauteurs : les flammes du jeu y débordent de leur rayon.
const FLAME_FOOT: f32 = 0.2;

/// Un feu entier : une langue qui se rétrécit, tordue de plus en plus haut par un bruit qui monte.
/// `p` part du pied du foyer, x et y en rayons, z en hauteurs.
fn flame_heat(p: vec3<f32>, slim: f32, seed: vec3<f32>, time: f32) -> f32 {
    let aside = length(p.xy);
    if (p.z <= -FLAME_FOOT || p.z >= 1.0 || aside >= 1.45) { return 0.0; }
    let rise = p.z * slim;
    let q = vec3<f32>(p.xy * 0.21, rise * 0.11 - time * 0.42) + seed;
    let sway = textureSampleLevel(t_puff_noise, s_diffuse, q * 0.55, 0.0).rg - 0.5;
    let bent = p.xy + sway * (0.25 + 1.5 * p.z);
    let n = textureSampleLevel(t_puff_noise, s_diffuse, vec3<f32>(bent * 0.24, rise * 0.13 - time * 0.60) + seed, 0.0).rg;
    let fine = textureSampleLevel(t_puff_noise, s_diffuse, vec3<f32>(bent * 0.62 + n.xy * 0.10, rise * 0.30 - time * 1.05) + seed.zxy, 0.0).g;
    let licks = n.x * 0.50 + n.y * 0.24 + fine * 0.26;
    // Le foyer s'arrondit au pied et s'effile en haut.
    let width = 0.95 * sqrt(clamp((p.z + FLAME_FOOT) * 4.0, 0.0, 1.0)) * pow(max(1.0 - p.z, 0.0), 0.85);
    let core = 1.0 - length(bent) / max(width, 0.02);
    // Une langue qui se tord sortait de son volume, et s'y coupait d'un trait vertical.
    return smoothstep(0.02, 0.92, core * 1.35 + (licks - 0.60) * (1.0 + 2.3 * p.z)) * (1.0 - smoothstep(0.95, 1.42, aside));
}

/// Du rouge sombre des pointes au jaune presque blanc du cœur.
fn flame_color(heat: f32) -> vec3<f32> {
    return vec3<f32>(1.0, 0.27, 0.035) * smoothstep(0.0, 0.40, heat)
        + vec3<f32>(0.75, 0.62, 0.14) * smoothstep(0.35, 1.0, heat);
}

@fragment
fn fs_flame(in: VolumeOutput) -> SceneOutput {
    beyond_opening(in.clip_position, in.flags);
    let look = sight(in);
    let wide = in.radius;
    let tall = in.extra.x;
    let seed = fract(vec3<f32>(in.extra.y, in.extra.y * 5.17, in.extra.y * 2.39));
    // Une boîte couchée sur le foyer, un peu plus large que lui : les langues s'y tordent.
    let size = vec3<f32>(wide * 1.45, wide * 1.45, tall);
    let eye = (frame.camera_pos.xyz - in.anchor) / size;
    let ray = look.way / size;
    let steep = select(ray, vec3<f32>(1e-7), abs(ray) < vec3<f32>(1e-7));
    let a = (vec3<f32>(-1.0, -1.0, -FLAME_FOOT) - eye) / steep;
    let b = (vec3<f32>(1.0) - eye) / steep;
    let near = min(a, b);
    let past = max(a, b);
    let enter = max(max(near.x, near.y), max(near.z, 4.0));
    let leave = min(min(past.x, past.y), min(past.z, look.stop));
    if (leave <= enter) { discard; }

    let steps = clamp(ceil((leave - enter) / (wide * 0.16)), 4.0, 16.0);
    let stride = (leave - enter) / steps;
    let time = frame.camera_pos.w;
    // Une flamme cache ce qui brûle derrière elle. Additionnées sans fin, les langues d'un grand
    // foyer et ses trois ou quatre feux superposés donnaient un blanc uni, sans une flamme lisible.
    var glow = vec3<f32>(0.0);
    var through = 1.0;
    for (var k = 0.0; k < steps; k += 1.0) {
        let at = eye + ray * (enter + stride * (k + look.grain));
        let heat = flame_heat(vec3<f32>(at.xy * 1.45, at.z), tall / wide, seed, time);
        let taken = 1.0 - exp(-FLAME_DEPTH * heat * stride / wide);
        glow += through * taken * flame_color(heat);
        through *= 1.0 - taken;
    }
    // Le halo part de ce qui dépasse le seuil, et ses six étages s'additionnent. Réglée pour le jour,
    // la flamme le dépassait la nuit de trois fois : elle suit donc ce que l'œil prend pour du blanc.
    glow *= FLAME_GAIN * min(frame.tonemap.z, 2.2) / max(frame.tonemap.x, 0.01);
    let far = distance(in.anchor, frame.camera_pos.xyz);
    glow *= 1.0 - puff_haze(in.anchor, far);
    return puff_out(vec4<f32>(glow * in.color.rgb, 1.0 - through) * in.color.a);
}

struct PlumeOutput {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) world_position: vec3<f32>,
    /// w = clarté au sommet.
    @location(1) @interpolate(flat) origin: vec4<f32>,
    /// w = durée de vie.
    @location(2) @interpolate(flat) velocity: vec4<f32>,
    @location(3) @interpolate(flat) gravity: vec3<f32>,
    /// Rayons au foyer et au sommet, fin de l'apparition, début de la disparition.
    @location(4) @interpolate(flat) shape: vec4<f32>,
    /// w = épaisseur de la colonne.
    @location(5) @interpolate(flat) color: vec4<f32>,
    @location(6) @interpolate(flat) seed: f32,
    @location(7) @interpolate(flat) flags: u32,
}

@vertex
fn vs_plume(model: VertexInput, instance: InstanceInput) -> PlumeOutput {
    var out: PlumeOutput;
    out.world_position = cover(model.position.xy, instance.model_matrix_3.xyz, instance.model_matrix_0.x);
    out.clip_position = frame.view_proj * vec4<f32>(out.world_position, 1.0);
    out.origin = instance.model_matrix_2;
    out.velocity = instance.model_matrix_1;
    out.gravity = instance.model_matrix_0.yzw;
    out.shape = instance.uv_matrix;
    out.color = vec4<f32>(instance.tint.rgb * instance.tint.rgb, instance.alpha_threshold);
    out.seed = instance.uv_offset.x;
    out.flags = instance.flags;
    return out;
}

/// L'âge d'une tranche à cette hauteur, et le rayon de la colonne là.
fn plume_age(in: PlumeOutput, height: f32) -> f32 {
    let v = in.velocity.z;
    let a = in.gravity.z;
    if (abs(a) < 0.5) { return height / v; }
    return (sqrt(max(v * v + 2.0 * a * height, 0.0)) - v) / a;
}

fn plume_width(in: PlumeOutput, u: f32) -> f32 {
    // Elle ne s'ouvre qu'une fois sortie : dans un conduit, elle en traverserait la paroi.
    return mix(in.shape.x, in.shape.y, pow(clamp((u - 0.09) / 0.91, 0.0, 1.0), 0.72));
}

/// x = matière en ce point, y = rayon de la colonne, z = part de vie.
fn plume_thickness(in: PlumeOutput, rel: vec3<f32>, fine: bool) -> vec3<f32> {
    let t = plume_age(in, max(rel.z, 0.0));
    let u = t / in.velocity.w;
    if (u >= 1.0 || rel.z < -0.5 * in.shape.x) { return vec3<f32>(0.0); }
    let r = plume_width(in, u);
    // Une tranche garde toute sa vie l'instant où elle est née : c'est lui qui la suit dans le bruit,
    // et les volutes montent donc à la vitesse de la fumée.
    let born = (frame.camera_pos.w - t) * in.velocity.z / (2.3 * (in.shape.x + in.shape.y));
    let shift = vec3<f32>(in.seed, in.seed * 5.3, -born);
    // La colonne serpente de plus en plus en s'éloignant du foyer.
    let sway = textureSampleLevel(t_puff_noise, s_diffuse, vec3<f32>(in.seed * 3.1, in.seed, -born * 0.31), 0.0).rg - 0.5;
    let axis = in.velocity.xy * t + 0.5 * in.gravity.xy * t * t + sway * (1.3 * r * min(u * 4.0, 1.0));
    let q = (rel.xy - axis) / r;
    if (dot(q, q) > 2.2) { return vec3<f32>(0.0, r, u); }
    let at = vec3<f32>(q * 0.24, 0.0) + shift + vec3<f32>(0.0, 0.0, u * 0.35);
    let large = textureSampleLevel(t_puff_noise, s_diffuse, at, 0.0).rg;
    // Des tourbillons, pas des entailles : le bruit déplace la matière avant de la creuser.
    let rolled = q + (large - 0.5) * (0.95 * min(0.35 + 2.0 * u, 1.0));
    let inside = 1.0 - dot(rolled, rolled);
    if (inside <= 0.0) { return vec3<f32>(0.0, r, u); }
    var shape = large.x * 0.55 + 0.24;
    if (fine) {
        let curl = textureSampleLevel(t_puff_noise, s_diffuse, vec3<f32>(rolled * 0.52, 0.0) + shift.yxz * vec3<f32>(1.0, 1.0, 2.1) + vec3<f32>(large.yx * 0.12, u), 0.0).g;
        let small = textureSampleLevel(t_puff_noise, s_diffuse, vec3<f32>(rolled * 1.25, 0.0) + shift * vec3<f32>(1.0, 1.0, 4.7) + vec3<f32>(0.0, curl * 0.16, u * 1.4), 0.0).g;
        // De près, une volute sans plus petite qu'elle a l'air floue.
        let tiny = textureSampleLevel(t_puff_noise, s_diffuse, vec3<f32>(rolled * 2.9, 0.0) + shift.yxz * vec3<f32>(1.0, 1.0, 11.0) + vec3<f32>(small * 0.2, 0.0, u * 3.2), 0.0).g;
        shape = large.x * 0.34 + curl * 0.34 + small * 0.20 + tiny * 0.12;
    }
    let fade = smoothstep(0.0, clamp(in.shape.z, 0.006, 0.03), u) * (1.0 - smoothstep(min(in.shape.w, 0.75), 1.0, u));
    let body = smoothstep(0.0, 0.50, shape - 1.0 + mix(1.50, 1.12, u) * sqrt(inside));
    return vec3<f32>(body * fade, r, u);
}

@fragment
fn fs_plume(in: PlumeOutput) -> SceneOutput {
    beyond_opening(in.clip_position, in.flags);
    var flat_in: VolumeOutput;
    flat_in.clip_position = in.clip_position;
    flat_in.world_position = in.world_position;
    let look = sight(flat_in);
    let eye = frame.camera_pos.xyz - in.origin.xyz;
    let life = in.velocity.w;
    let end = in.velocity.xyz * life + 0.5 * in.gravity * life * life;
    let axis = normalize(end);

    // Où le regard passe au plus près de la corde du panache : le rayon s'y lit.
    let along_axis = dot(look.way, axis);
    let side = look.way - axis * along_axis;
    let off = eye - axis * dot(eye, axis);
    let slant = max(dot(side, side), 1e-4);
    let closest = -dot(off, side) / slant;
    let there = eye.z + look.way.z * closest;
    let sag = 0.125 * length(in.gravity.xy) * life * life;
    let widest = 1.5 * in.shape.y + sag;
    let local = 1.5 * plume_width(in, plume_age(in, clamp(there, 0.0, end.z)) / life * 1.25 + 0.04) + sag;
    let wide = mix(local, widest, smoothstep(0.35, 0.8, abs(along_axis)));
    let miss = off + side * closest;
    let room = wide * wide - dot(miss, miss);
    if (room <= 0.0) { discard; }
    let reach = sqrt(room / slant);
    var enter = max(closest - reach, 8.0);
    var leave = min(closest + reach, look.stop);
    // Entre le foyer et le sommet.
    let climb = select(look.way.z, 1e-5, abs(look.way.z) < 1e-5);
    let low = (-0.5 * in.shape.x - eye.z) / climb;
    let high = (end.z - eye.z) / climb;
    enter = max(enter, min(low, high));
    leave = min(leave, max(low, high));
    if (leave <= enter) { discard; }

    let far = max(closest, enter);
    let near = wide / max(far, 1.0);
    let steps = clamp(ceil((leave - enter) / (wide * select(0.20, 0.13, near > 0.12))), 6.0, select(16.0, 30.0, near > 0.05));
    let stride = (leave - enter) / steps;
    let fine = near > 0.012;
    let star = lit_by();
    var through = 1.0;
    var direct = 0.0;
    var ambient = 0.0;
    var pale = 0.0;
    for (var k = 0.0; k < steps; k += 1.0) {
        let rel = eye + look.way * (enter + stride * (k + look.grain));
        let here = plume_thickness(in, rel, fine);
        if (here.x < 0.004) { continue; }
        let taken = 1.0 - exp(-here.x * in.color.w * stride / here.y * 0.85);
        let cover = plume_thickness(in, rel + star * (0.35 * here.y), fine).x
            + 1.1 * plume_thickness(in, rel + star * (0.90 * here.y), false).x;
        let share = through * taken;
        direct += share * (0.10 + 0.90 * exp(-max(in.color.w, 0.8) * 0.75 * cover));
        ambient += share * (1.0 - 0.45 * here.x);
        pale += share * here.z;
        through *= 1.0 - taken;
        if (through < 0.03) { break; }
    }
    let weight = 1.0 - through;
    if (weight < 0.004) { discard; }
    let color = in.color.rgb * mix(1.0, in.origin.w, pale / weight);
    let world = frame.camera_pos.xyz + look.way * far;
    return puff_out(vec4<f32>(smoke_light(world, look.way, star, color, vec2<f32>(direct, ambient) / weight, far), weight));
}
