// Paint covers that read their backdrop and return the finished pixel; their pipelines must not blend again.

struct PosVertex {
    @location(0) pos: vec2<f32>,
}

const PAINT_FLAG_BLANK_BACKDROP: u32 = 128u;
const PAINT_BLEND_SHIFT: u32 = 16u;
const PAINT_BLEND_MASK: u32 = 255u;

// A snapshot of the destination, which may not be the current render target.
@group(2) @binding(0) var backdrop_msaa: texture_multisampled_2d<f32>;

fn blend_mode() -> u32 {
    return (u.kind_params.w >> PAINT_BLEND_SHIFT) & PAINT_BLEND_MASK;
}

fn blend_paint_msaa(pos: vec2<f32>, s: u32) -> vec4<f32> {
    let src = eval_paint(pos, s);
    var below = vec4<f32>(0.0);
    if (!has_flag(PAINT_FLAG_BLANK_BACKDROP)) {
        below = textureLoad(backdrop_msaa, vec2<i32>(pos), i32(s));
    }
    return blend_over_texel(blend_mode(), src, below);
}

@vertex
fn vs_cover(v: PosVertex) -> @invariant @builtin(position) vec4<f32> {
    return target_to_clip(v.pos, 0.0);
}

@fragment
fn fs_paint_blend_msaa(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    return blend_paint_msaa(pos.xy, s);
}

@fragment
fn fs_paint_blend_high_winding(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    if (abs(load_winding(pos.xy, s)) < 0.5) {
        discard;
    }
    return blend_paint_msaa(pos.xy, s);
}
