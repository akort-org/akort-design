// Covers whose every fragment has stored alpha 0 or 255: solids and images, for which fixed-function blending is exact on every adapter.

struct PosVertex {
    @location(0) pos: vec2<f32>,
}

@vertex
fn vs_cover(v: PosVertex) -> @invariant @builtin(position) vec4<f32> {
    return target_to_clip(v.pos, 0.0);
}

fn direct_paint(pos: vec2<f32>, s: u32) -> vec4<f32> {
    if (u.kind_params.x == PAINT_KIND_IMAGE) {
        return target_color(store(image_paint(pos, s)));
    }
    return target_color(store(solid_paint()));
}

@fragment
fn fs_paint_direct(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return direct_paint(pos.xy, 0u);
}

// Images with `PAINT_FLAG_TEXELS`, whose samples read different texels.
@fragment
fn fs_paint_direct_texels(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    return target_color(store(placed_image(pos.xy, s)));
}

@fragment
fn fs_paint_direct_high_winding(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    if (abs(load_winding(pos.xy, s)) < 0.5) {
        discard;
    }
    return direct_paint(pos.xy, s);
}
