// Paint covers that read their backdrop and return the finished pixel; their pipelines must not blend again.

struct PosVertex {
    @location(0) pos: vec2<f32>,
}

const PAINT_FLAG_MASK: u32 = 1u;
const PAINT_FLAG_BLANK_BACKDROP: u32 = 128u;
const PAINT_BLEND_SHIFT: u32 = 16u;
const PAINT_BLEND_MASK: u32 = 255u;

// Snapshots of the destination; neither may be the current render target.
@group(2) @binding(0) var backdrop_msaa: texture_multisampled_2d<f32>;
@group(2) @binding(1) var backdrop_1x: texture_2d<f32>;

fn blend_mode() -> u32 {
    return (u.kind_params.w >> PAINT_BLEND_SHIFT) & PAINT_BLEND_MASK;
}

fn blend_paint_msaa(pos: vec2<f32>, s: u32) -> vec4<f32> {
    var src = eval_paint(pixel_center(pos));
    if (has_flag(PAINT_FLAG_MASK)) {
        src = src * load_coverage(pos);
    }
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

// `img_tex` holds a premultiplied layer aligned with the target; paint_params.x is its opacity.
@fragment
fn fs_composite_blend_1x(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let coord = vec2<i32>(pos.xy);
    let src = textureLoad(img_tex, coord, 0) * clamp(u.paint_params.x, 0.0, 1.0);
    return blend_over_texel(blend_mode(), src, textureLoad(backdrop_1x, coord, 0));
}
