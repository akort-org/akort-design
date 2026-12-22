// Stencil fan, cover and depth-clip vertices plus the float high-winding fragments.

struct PosVertex {
    @location(0) pos: vec2<f32>,
}

// Byte layout frozen by `pack.rs::PaintUniform`.
struct PaintUniform {
    color: vec4<f32>,
    inv_ts_row0: vec4<f32>,
    inv_ts_row1: vec4<f32>,
    paint_ts_row0: vec4<f32>,
    paint_ts_row1: vec4<f32>,
    node_params: vec4<f32>,
    kind_params: vec4<u32>,
    size_params: vec4<f32>,
    filters0: vec4<f32>,
    filters1: vec4<f32>,
}

// Winding units carried by one count of the Rg16Float `y` channel.
const WINDING_RADIX: f32 = 1024.0;
const INV_WINDING_RADIX: f32 = 0.0009765625;

@group(0) @binding(0) var<uniform> u: PaintUniform;

// R16Float or Rg16Float winding; the current R16Float chunk in `fs_high_winding_carry`.
@group(1) @binding(0) var winding_msaa: texture_multisampled_2d<f32>;
// Running Rg16Float (lo, hi) total from the previous chunk; must not be the current render target.
@group(1) @binding(1) var accum_rg16f: texture_multisampled_2d<f32>;

// Must stay identical in stencil.wgsl, paint.wgsl and blend.wgsl so @invariant positions agree.
fn target_to_clip(p: vec2<f32>, z: f32) -> vec4<f32> {
    let viewport = u.size_params.zw;
    return vec4<f32>(p.x / viewport.x * 2.0 - 1.0, 1.0 - p.y / viewport.y * 2.0, z, 1.0);
}

@vertex
fn vs_stencil(v: PosVertex) -> @invariant @builtin(position) vec4<f32> {
    return target_to_clip(v.pos, 0.0);
}

@vertex
fn vs_cover_quad(v: PosVertex) -> @invariant @builtin(position) vec4<f32> {
    return target_to_clip(v.pos, 0.0);
}

// Draw 3 vertices without a vertex buffer; z = 1.0 marks the touched samples as clipped.
@vertex
fn vs_fullscreen_depth(@builtin(vertex_index) vid: u32) -> @invariant @builtin(position) vec4<f32> {
    let x = f32((vid << 1u) & 2u) * 2.0 - 1.0;
    let y = f32(vid & 2u) * 2.0 - 1.0;
    return vec4<f32>(x, y, 1.0, 1.0);
}

// For stencil- or depth-only draws in a pass with a color attachment (write mask must be empty).
@fragment
fn fs_no_color() {
}

// Additive One/One blending accumulates the signed winding per sample.
@fragment
fn fs_high_winding_r16f(@builtin(front_facing) ff: bool) -> @location(0) vec4<f32> {
    return vec4<f32>(select(-1.0, 1.0, ff), 0.0, 0.0, 0.0);
}

// Adds one chunk within [-1024, 1024] to the running total and renormalizes it to |lo| < 1024.
@fragment
fn fs_high_winding_carry(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    let coord = vec2<i32>(pos.xy);
    let chunk = textureLoad(winding_msaa, coord, i32(s)).x;
    let accum = textureLoad(accum_rg16f, coord, i32(s)).xy;
    let total = accum.x + chunk;
    let carry = trunc(total * INV_WINDING_RADIX);
    return vec4<f32>(total - carry * WINDING_RADIX, accum.y + carry, 0.0, 0.0);
}

// R16Float loads return y = 0, so one formula decodes both winding formats.
fn load_winding(pos: vec2<f32>, s: u32) -> f32 {
    let value = textureLoad(winding_msaa, vec2<i32>(pos), i32(s));
    return value.x + value.y * WINDING_RADIX;
}

// Normal clip: keeps only samples outside the clip path, which then receive depth 1.0.
@fragment
fn fs_high_winding_clip_normal(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) {
    if (abs(load_winding(pos.xy, s)) >= 0.5) {
        discard;
    }
}

// Inverted clip: keeps only samples inside the clip path, which then receive depth 1.0.
@fragment
fn fs_high_winding_clip_inverted(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) {
    if (abs(load_winding(pos.xy, s)) < 0.5) {
        discard;
    }
}
