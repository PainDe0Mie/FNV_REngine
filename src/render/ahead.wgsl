// La profondeur des feuillages et des grillages, posée avant leur lumière.
//
// Le rejet est celui de `shade_model`, au calcul près. La lumière le refait : deux feuilles tombent
// souvent à la même profondeur, et celle qui est trouée à cet endroit peindrait sinon l'autre.

@fragment
fn fs_ahead(in: VertexOutput) {
    let finer = select(1.0, frame.menu.y, frame.temporal.w > 0.0);
    let ddx = dpdx(in.uv) * finer;
    let ddy = dpdy(in.uv) * finer;
    var lod_fade = in.lod_fade;
    if (lod_fade > 1.0) {
        lod_fade = saturate((distance(in.world_position, frame.camera_pos.xyz) - lod_fade + 1.0) / LOD_FADE_BAND);
    }
    if (lod_fade < 1.0) {
        let threshold = dither_threshold(in.clip_position.xy);
        if (lod_fade >= 0.0) {
            if (threshold >= lod_fade) { discard; }
        } else if (threshold < -lod_fade) {
            discard;
        }
    }
    let base = textureSampleGrad(t_diffuse, s_diffuse, in.uv, ddx, ddy);
    let hold = select(in.color.a, 1.0, (in.flags & FLAG_SWAY) != 0u);
    let away = distance(in.world_position, frame.camera_pos.xyz);
    let least = hold_at(in.flags, in.alpha_threshold, hold, in.clip_position.xy, away, in.uv);
    if (hair_alpha(in.flags, base.a, hold, in.uv, ddx, ddy, away) < least) { discard; }
}
