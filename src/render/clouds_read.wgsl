
@group(0) @binding(7) var cloud_shadow: texture_2d<f32>;
@group(0) @binding(8) var cloud_sampler: sampler;
@group(0) @binding(9) var cloud_map: texture_2d_array<f32>;

/// Ce que les nuages laissent passer de l'astre jusqu'à ce point.
fn cloud_shade(world: vec3<f32>) -> f32 {
    let star = frame.clouds[0];
    if (star.w <= 0.0) { return 1.0; }
    let foot = world.xy + star.xy * (max(CLOUD_BASE - world.z, 0.0) / star.z) - frame.clouds[1].xy;
    return 1.0 - star.w * (1.0 - textureSampleLevel(cloud_shadow, cloud_sampler, foot / CLOUD_TILE, 0.0).r);
}

fn cloud_page(ray: vec3<f32>, shift: vec2<f32>, layer: f32, scale: f32) -> vec4<f32> {
    // Le vent et l'œil ont bougé depuis que la carte est faite : on y relit le nuage là où il était.
    let way = normalize(vec3<f32>(ray.xy + shift * ray.z, ray.z));
    let uv = way.xy / ((1.0 + way.z) * CLOUD_EDGE) * 0.5 + 0.5;
    return textureSampleLevel(cloud_map, cloud_sampler, uv * scale, i32(layer), 0.0);
}

struct CloudView {
    opacity: f32,
    // Part de l'astre et part du ciel que renvoie le nuage, déjà pesées par l'opacité.
    sun: f32,
    sky: f32,
    // Ce que l'air du trajet laisse voir de lui.
    clear: f32,
};

fn clouds_toward(ray: vec3<f32>) -> CloudView {
    if (frame.clouds[1].w <= 0.0 || ray.z <= 0.012) { return CloudView(0.0, 0.0, 0.0, 1.0); }
    let a = cloud_page(ray, frame.clouds[2].xy, frame.clouds[3].x, frame.clouds[3].z);
    let b = cloud_page(ray, frame.clouds[2].zw, frame.clouds[3].y, frame.clouds[3].w);
    let page = mix(a, b, frame.clouds[1].z);
    let near = page.w / max(page.x, 1e-3);
    let fade = smoothstep(0.012, 0.05, ray.z);
    return CloudView(page.x * fade, page.y * page.y * CLOUD_BRIGHT * fade, page.z * page.z * fade,
                     exp(-near * near * CLOUD_FARTHEST / 950000.0));
}

/// Le ciel derrière les nuages, puis eux. `star` est la couleur de l'astre, `dome` celle du ciel.
fn clouds_over(behind: vec3<f32>, ray: vec3<f32>, star: vec3<f32>, dome: vec3<f32>) -> vec3<f32> {
    let seen = clouds_toward(ray);
    if (seen.opacity <= 0.0) { return behind; }
    let lit = star * seen.sun + dome * seen.sky;
    return behind * (1.0 - seen.opacity) + mix(behind * seen.opacity, lit, seen.clear);
}

/// Les mêmes, dans un reflet qui ne trouve pas son ciel à l'écran.
fn clouds_mirrored(behind: vec3<f32>, ray: vec3<f32>) -> vec3<f32> {
    let day = smoothstep(-0.08, 0.17, frame.sun_direction.z);
    let star = frame.sunlight.rgb * mix(0.10 * frame.sunlight.w, 0.95, day);
    return clouds_over(behind, ray, star, mix(frame.sky_upper.rgb, frame.horizon.rgb, 0.45) * 0.80);
}
