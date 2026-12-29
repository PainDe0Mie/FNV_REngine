// Le grain des habits, voir `fabric.rs`. Les bits 30 et 31 disent de quoi est faite la pièce : 1 toile,
// 2 cuir, 3 une tenue entière, où la brillance peinte départage au pixel la toile du cuir.
const CLOTH_SPAN: f32 = 10.0;

// Une image, lue à la taille voulue quelle que soit la densité du placage : chaque tenue déplie ses pièces à
// sa façon. Le nombre de répétitions va par doublements, et l'on passe en fondu de l'un au suivant.
fn worn_grain(layer: i32, uv: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>, units: f32) -> vec4<f32> {
    let wide = log2(clamp(units / CLOTH_SPAN, 1.0, 256.0));
    let octave = floor(wide);
    let t = smoothstep(0.30, 0.70, wide - octave);
    let few = exp2(octave);
    if (t <= 0.0) { return textureSampleGrad(t_grains, s_grains, uv * few, layer, dx * few, dy * few); }
    let many = few * 2.0;
    let b = textureSampleGrad(t_grains, s_grains, uv * many, layer, dx * many, dy * many);
    if (t >= 1.0) { return b; }
    return mix(textureSampleGrad(t_grains, s_grains, uv * few, layer, dx * few, dy * few), b, t);
}

struct Worn {
    slope: vec2<f32>,
    // Ce que la teinte en garde.
    shade: f32,
}

fn cloth_grain(flags: u32, uv: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>, distance: f32, units: f32, mask: f32) -> Worn {
    let made = flags >> 30u;
    let near = 1.0 - smoothstep(90.0, 260.0, distance);
    if (made == 0u || (flags & (128u | 16384u)) != 0u || frame.materials.x == 0.0 || near <= 0.0) { return Worn(vec2<f32>(0.0), 1.0); }
    let hide = select(f32(made == 2u), smoothstep(0.20, 0.42, mask), made == 3u);
    var g = vec4<f32>(0.0);
    if (hide < 1.0) { g += worn_grain(6, uv, dx, dy, units) * (1.0 - hide); }
    if (hide > 0.0) { g += worn_grain(7, uv, dx, dy, units) * hide; }
    // Entre deux fils, la lumière se perd ; et une étoffe n'est jamais teinte partout pareil.
    let pit = clamp(1.0 - g.x / 0.044, 0.0, 1.0);
    let shade = (1.0 - 0.34 * pit) * (0.90 + 0.28 * g.w);
    return Worn(g.yz * near, mix(1.0, shade, near));
}

// Les mèches : la pente de la surface, et un ton propre à chacune.
fn hair_strands(flags: u32, uv: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>, distance: f32, units: f32) -> vec3<f32> {
    let near = 1.0 - smoothstep(90.0, 260.0, distance);
    if (matter_kind(flags) != KIND_HAIR || near <= 0.0) { return vec3<f32>(0.0, 0.0, 0.0); }
    let g = worn_grain(8, uv, dx, dy, units);
    return vec3<f32>(g.y, g.z, g.w - 0.5) * near;
}
