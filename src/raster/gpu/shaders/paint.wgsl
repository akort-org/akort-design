// Cover-pass paint shaders for SourceOver; every entry point returns premultiplied RGBA.

struct PosVertex {
    @location(0) pos: vec2<f32>,
}

@vertex
fn vs_cover(v: PosVertex) -> @invariant @builtin(position) vec4<f32> {
    return target_to_clip(v.pos, 0.0);
}

@fragment
fn fs_paint_src_over(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return eval_paint(pixel_center(pos.xy));
}

@fragment
fn fs_paint_mask_src_over(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return eval_paint(pixel_center(pos.xy)) * load_coverage(pos.xy);
}

@fragment
fn fs_paint_high_winding(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    if (abs(load_winding(pos.xy, s)) < 0.5) {
        discard;
    }
    return eval_paint(pixel_center(pos.xy));
}
