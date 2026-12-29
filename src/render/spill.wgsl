// La lumière qui passe d'un lieu à l'autre par une porte ouverte ou une vitre. Voir `spill.rs`.

// Une arête d'un polygone lumineux vu d'un point, selon Lambert : le vecteur de son éclairement, déjà
// divisé par 2 pi. L'angle sur son sinus est une fraction ajustée (Heitz, 2016) : quatre `acos` par
// ouverture et par pixel coûtaient la moitié du calcul.
fn spill_edge(a: vec3<f32>, b: vec3<f32>) -> vec3<f32> {
    let x = dot(a, b);
    let y = abs(x);
    let v = (0.8543985 + (0.4965155 + 0.0145206 * y) * y) / (3.4175940 + (4.1616724 + y) * y);
    return cross(a, b) * select(0.5 * inverseSqrt(max(1.0 - x * x, 1e-7)) - v, v, x > 0.0);
}

fn spilled(p: vec3<f32>, n: vec3<f32>) -> vec3<f32> {
    var total = vec3<f32>(0.0);
    let rects = u32(frame.spill_count.x);
    for (var i = 0u; i < rects; i++) {
        let place = frame.spill_rects[3u * i];
        let face = frame.spill_rects[3u * i + 1u];
        let glow = frame.spill_rects[3u * i + 2u];
        let gap = place.xyz - p;
        let away = dot(gap, gap);
        let far = away / (place.w * place.w);
        // Rien ne revient derrière l'ouverture.
        let front = -dot(gap, face.xyz);
        if (far >= 1.0 || front <= 0.5) { continue; }
        var flux: vec3<f32>;
        if (away > 12.0 * (face.w * face.w + glow.w * glow.w)) {
            // De loin, elle ne vaut qu'un point.
            flux = gap * (1.2732 * face.w * glow.w * front / (away * away));
        } else {
            let side = vec3<f32>(-face.y, face.x, 0.0) * face.w;
            let up = vec3<f32>(0.0, 0.0, glow.w);
            let a = normalize(gap - side - up);
            let b = normalize(gap + side - up);
            let c = normalize(gap + side + up);
            let d = normalize(gap - side + up);
            flux = spill_edge(a, b) + spill_edge(b, c) + spill_edge(c, d) + spill_edge(d, a);
            flux *= sign(dot(flux, gap));
        }
        // Le bas d'une ouverture passe souvent sous l'horizon de la surface : la sphère de même
        // éclairement dit ce qu'il en reste.
        let size = length(flux);
        let part = max((size * size + dot(flux, n)) / (size + 1.0), 0.0);
        let fade = 1.0 - far;
        total += glow.rgb * (pow(part, SPREAD) * fade * fade);
    }
    let beams = u32(frame.spill_count.y);
    for (var i = 0u; i < beams; i++) {
        let lamp = frame.spill_beams[2u * i];
        let color = frame.spill_beams[2u * i + 1u];
        let way = lamp.xyz - p;
        let radius = frame.spill_radii[i / 4u][i % 4u];
        let left = 1.0 - dot(way, way) / (radius * radius);
        if (left <= 0.0) { continue; }
        let k = 3u * u32(color.w);
        let place = frame.spill_rects[k].xyz;
        let face = frame.spill_rects[k + 1u];
        let here = dot(p - place, face.xyz);
        let there = dot(lamp.xyz - place, face.xyz);
        if (here <= 0.5 || there >= -1.0) { continue; }
        let t = here / (here - there);
        let hit = p + way * t - place;
        // Une ampoule est large comme la main : le bord de la tache s'adoucit en s'éloignant.
        let soft = 0.8 + 9.0 * t;
        let across = abs(dot(hit, vec3<f32>(-face.y, face.x, 0.0)));
        let open = saturate((face.w - across) / soft + 0.5) * saturate((frame.spill_rects[k + 2u].w - abs(hit.z)) / soft + 0.5);
        if (open <= 0.0) { continue; }
        // Le mur ou le sol qui l'arrête.
        let far = length(way);
        let past = 1.0 - smoothstep(lamp.w, lamp.w + 30.0, t * far);
        let lit = saturate((dot(n, way) / far + 0.2) / 1.2);
        total += color.rgb * (open * past * lit * pow(left, fract(color.w) * 8.0));
    }
    return total;
}
