// Lecture des ombres de lampe. Deux cartes par lampe : un cube pour le décor, et une tuile
// d'atlas par personnage qu'elle éclaire. Voir `lamps.rs`.
struct LampMaps {
    // Première tuile, nombre de tuiles, plan proche, plan lointain.
    slots: array<vec4<f32>, LAMP_SLOTS>,
    tile_matrix: array<mat4x4<f32>, LAMP_TILES>,
    // xyz = axe, w = distance de la lampe au personnage.
    axis: array<vec4<f32>, LAMP_TILES>,
    // xy = coin dans l'atlas, z = poids, w = texel à une unité de la lampe.
    place: array<vec4<f32>, LAMP_TILES>,
    // xy = une unité vue d'une unité, en coordonnées d'atlas.
    scale: array<vec4<f32>, LAMP_TILES>,
    // xy = spirale sur tous les prélèvements, zw = la même sur la première moitié.
    disk: array<vec4<f32>, LAMP_TAPS>,
    // Première tuile du soleil, nombre de tuiles. Leur axe est la sphère du personnage.
    sun: vec4<f32>,
};
@group(2) @binding(3) var t_lamp_room: texture_depth_cube_array;
@group(2) @binding(4) var t_lamp_people: texture_depth_2d;
@group(2) @binding(5) var<uniform> lamp_maps: LampMaps;

// Demi-taille d'une lampe, en unités : c'est elle qui floute une ombre loin de ce qui la porte.
const LAMP_SIZE: f32 = 4.0;

// Rend x = la part de lumière qui arrive, y = le poids de l'ombre (0 = lampe sans ombre).
// `geometric` est la normale de la géométrie : celle du relief ferait grouiller le décalage.
fn lamp_shadow(light: u32, world: vec3<f32>, geometric: vec3<f32>) -> vec2<f32> {
    let code = frame.lamp_shadow[light / 4u][light % 4u];
    if (code < 1.0) { return vec2<f32>(1.0, 0.0); }
    let slot = u32(code) - 1u;
    let weight = min(fract(code) / 0.98, 1.0);
    let lamp = frame.light_position[light];
    let gap = lamp.xyz - world;
    let distance = max(length(gap), 1e-3);
    let toward = gap / distance;
    let nl = dot(geometric, toward);
    if (RAYS && frame.materials.z >= 1.0) {
        let lift = min(16.0 * max(-nl, 0.0), 8.0);
        let away = geometric * smoothstep(-0.2, 0.1, nl);
        return vec2<f32>(mix(1.0, lamp_ray(lamp.xyz, world, away, lift), weight), weight);
    }
    let slope = sqrt(max(1.0 - nl * nl, 0.0));
    // Une surface qui tourne le dos à la lampe reçoit encore un peu de lumière de biais (voir le
    // débord de `local_lights`), et la peau en diffuse. Elle est derrière elle-même : on la
    // cherche plus près de la lampe, de l'épaisseur d'une joue, pour que son propre corps ne
    // coupe pas ce passage d'un trait.
    let wrap = min(16.0 * max(-nl, 0.0), 8.0);
    // Vers l'extérieur de la surface, sauf quand elle tourne le dos.
    let outward = geometric * smoothstep(-0.2, 0.1, nl);

    let side = select(vec3<f32>(0.0, 0.0, 1.0), vec3<f32>(1.0, 0.0, 0.0), abs(toward.z) > 0.9);
    let t = normalize(cross(side, toward));
    let b = cross(toward, t);

    // --- Le décor ---
    let planes = lamp_maps.slots[slot];
    let texel = 2.0 * distance / LAMP_FACE;
    let blur = 0.6 + 0.010 * distance;
    let start = -gap + outward * (0.4 + slope * (texel + blur)) + toward * (wrap + 0.4 + texel);
    let k = planes.w / (planes.w - planes.z);
    // Quatre prélèvements d'accord entre eux suffisent : seule la pénombre, quelques pour cent de
    // l'image, paie les autres.
    var room = 0.0;
    for (var i = 0u; i < LAMP_TAPS / 2u; i++) {
        if (i == 4u && (room <= 0.0 || room >= 4.0)) { room *= 2.0; break; }
        let tap = lamp_maps.disk[LAMP_TAPS / 2u - 1u - i].zw * blur;
        let ray = start + t * tap.x + b * tap.y;
        let a = abs(ray);
        let major = max(max(a.x, max(a.y, a.z)), 1e-3);
        room += textureSampleCompareLevel(t_lamp_room, s_shadow, ray, i32(slot), k - k * planes.z / major);
    }
    var lit = room * 2.0 / f32(LAMP_TAPS);
    if (lit <= 0.0) { return vec2<f32>(1.0 - weight, weight); }

    // --- Les personnages ---
    let first = u32(planes.x);
    for (var i = first; i < first + u32(planes.y); i++) {
        let axis = lamp_maps.axis[i];
        let place = lamp_maps.place[i];
        let fine = place.w * distance;
        // Au contact l'ombre est nette, au sol elle s'étale avec la distance au corps.
        let spread = max(0.35 + LAMP_SIZE * max(distance - axis.w, 0.0) / axis.w, 1.3 * fine);
        let probe = world + outward * (0.15 + slope * (fine + 0.8 * spread)) + toward * (wrap + 0.1 + fine);
        let clip = lamp_maps.tile_matrix[i] * vec4<f32>(probe, 1.0);
        if (clip.w <= 1.0 || any(abs(clip.xy) >= vec2<f32>(clip.w)) || clip.z <= 0.0) { continue; }
        let ndc = clip.xyz / clip.w;
        let at = place.xy + vec2<f32>(0.5 + 0.5 * ndc.x, 0.5 - 0.5 * ndc.y) * LAMP_TILE;
        let reach = lamp_maps.scale[i].xy * (spread / clip.w);
        let low = place.xy + 1.0 / LAMP_ATLAS;
        let high = place.xy + LAMP_TILE - 1.0 / LAMP_ATLAS;
        var seen = 0.0;
        for (var j = 0u; j < LAMP_TAPS; j++) {
            if (j == 5u && (seen <= 0.0 || seen >= 5.0)) { seen *= f32(LAMP_TAPS) / 5.0; break; }
            let uv = clamp(at + lamp_maps.disk[(j * 7u + 15u) % LAMP_TAPS].xy * reach, low, high);
            seen += textureSampleCompareLevel(t_lamp_people, s_shadow, uv, min(ndc.z, 1.0));
        }
        lit = min(lit, mix(1.0, seen / f32(LAMP_TAPS), place.z));
    }
    return vec2<f32>(mix(1.0, lit, weight), weight);
}

// L'ombre fine que les gens proches portent au soleil, sur eux-mêmes et sur ce qui les touche : le nez sur la
// lèvre, le chapeau sur le front, le menton sur le cou. Plus loin, celle des cascades suffit.
// Ce que le dernier appel a trouvé, pour qui veut teinter la pénombre.
var<private> cut_by_body: f32 = 1.0;

fn person_sun(world: vec3<f32>, n: vec3<f32>) -> f32 {
    let toward = frame.shadow_light.xyz;
    var lit = 1.0;
    let first = u32(lamp_maps.sun.x);
    for (var i = first; i < first + u32(lamp_maps.sun.y); i++) {
        let body = lamp_maps.axis[i];
        let near = 1.0 - smoothstep(0.85, 1.0, distance(world, body.xyz) / body.w);
        if (near <= 0.0) { continue; }
        let place = lamp_maps.place[i];
        let nl = dot(n, toward);
        let slope = sqrt(max(1.0 - nl * nl, 0.0));
        let wrap = min(16.0 * max(-nl, 0.0), 8.0);
        let outward = n * smoothstep(-0.2, 0.1, nl);
        let spread = max(0.35, 1.6 * place.w);
        let probe = world + outward * (0.12 + slope * (place.w + 0.8 * spread)) + toward * (wrap + 0.1 + place.w);
        let clip = lamp_maps.tile_matrix[i] * vec4<f32>(probe, 1.0);
        if (any(abs(clip.xy) >= vec2<f32>(1.0)) || clip.z <= 0.0) { continue; }
        let at = place.xy + vec2<f32>(0.5 + 0.5 * clip.x, 0.5 - 0.5 * clip.y) * LAMP_TILE;
        let low = place.xy + 1.0 / LAMP_ATLAS;
        let high = place.xy + LAMP_TILE - 1.0 / LAMP_ATLAS;
        var seen = 0.0;
        for (var j = 0u; j < LAMP_TAPS; j++) {
            if (j == 5u && (seen <= 0.0 || seen >= 5.0)) { seen *= f32(LAMP_TAPS) / 5.0; break; }
            let uv = clamp(at + lamp_maps.disk[(j * 7u + 15u) % LAMP_TAPS].xy * lamp_maps.scale[i].xy * spread, low, high);
            seen += textureSampleCompareLevel(t_lamp_people, s_shadow, uv, min(clip.z, 1.0));
        }
        lit = min(lit, mix(1.0, seen / f32(LAMP_TAPS), place.z * near));
    }
    return lit;
}

// Le rouge voyage plus loin sous la peau : la pénombre y vire au chaud avant de s'éteindre.
fn skin_penumbra(s: Skin, lit: f32) -> vec3<f32> {
    return mix(vec3<f32>(lit), pow(vec3<f32>(lit), vec3<f32>(0.55, 0.88, 1.0)), s.scatter);
}
