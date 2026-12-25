// Stencil fan, cover and depth-clip vertices plus the float high-winding fragments.

struct PosVertex {
    @location(0) pos: vec2<f32>,
}

// Byte layout frozen by `pack.rs::PaintUniform`.
struct PaintUniform {
    color: vec4<f32>,
    paint_ts_row0: vec4<f32>,
    paint_ts_row1: vec4<f32>,
    paint_params: vec4<f32>,
    kind_params: vec4<u32>,
    size_params: vec4<f32>,
    image_x: vec4<u32>,
    image_y: vec4<u32>,
    image_from: vec4<i32>,
    image_to: vec4<i32>,
}

// Winding units carried by one count of the Rg16Float `y` channel.
const WINDING_RADIX: f32 = 1024.0;
const INV_WINDING_RADIX: f32 = 0.0009765625;

@group(0) @binding(0) var<uniform> u: PaintUniform;

// R16Float or Rg16Float winding; the current R16Float chunk in `fs_high_winding_carry`.
@group(1) @binding(0) var winding_msaa: texture_multisampled_2d<f32>;
// Running Rg16Float (lo, hi) total from the previous chunk; must not be the current render target.
@group(1) @binding(1) var accum_rg16f: texture_multisampled_2d<f32>;

// Must stay identical in stencil.wgsl and paint_eval.wgsl so @invariant positions agree.
fn target_to_clip(p: vec2<f32>, z: f32) -> vec4<f32> {
    let viewport = u.size_params.zw;
    return vec4<f32>(p.x / viewport.x * 2.0 - 1.0, 1.0 - p.y / viewport.y * 2.0, z, 1.0);
}

@vertex
fn vs_stencil(v: PosVertex) -> @invariant @builtin(position) vec4<f32> {
    return target_to_clip(v.pos, 0.0);
}

// Byte layout of `CurveRow`: a texel row with a winding of 1 or -1, and `start[k] <= x < end[k]` for sample k.
struct CurveRowIn {
    @location(0) row_and_winding: vec2<u32>,
    @location(1) start: vec4<u32>,
    @location(2) end: vec4<u32>,
}

struct CurveRowOut {
    @invariant @builtin(position) pos: vec4<f32>,
    @location(0) @interpolate(flat) start: vec4<u32>,
    @location(1) @interpolate(flat) end: vec4<u32>,
}

// Two triangles over the texels of a row, counter-clockwise on the screen for winding 1.
@vertex
fn vs_curve_row(@builtin(vertex_index) corner: u32, row: CurveRowIn) -> CurveRowOut {
    // An uncovered sample has a start and an end of 0.
    let starts = select(vec4<u32>(0xFFFFu), row.start, row.end > vec4<u32>(0u));
    let left = min(min(starts.x, starts.y), min(starts.z, starts.w));
    let right = max(max(row.end.x, row.end.y), max(row.end.z, row.end.w));
    let is_clockwise = row.row_and_winding.y != 1u;
    let is_right = (((0x2Cu >> corner) & 1u) == 1u) != is_clockwise;
    let y = row.row_and_winding.x + ((0x32u >> corner) & 1u);
    var out: CurveRowOut;
    out.pos = target_to_clip(vec2<f32>(f32(select(left, right, is_right)), f32(y)), 0.0);
    out.start = row.start;
    out.end = row.end;
    return out;
}

fn row_samples(pos: vec4<f32>, start: vec4<u32>, end: vec4<u32>) -> u32 {
    let x = vec4<u32>(u32(pos.x));
    let bits = select(vec4<u32>(0u), vec4<u32>(1u, 2u, 4u, 8u), (start <= x) & (x < end));
    return bits.x | bits.y | bits.z | bits.w;
}

@fragment
fn fs_curve_row(row: CurveRowOut) -> @builtin(sample_mask) u32 {
    return row_samples(row.pos, row.start, row.end);
}

struct RowWinding {
    @location(0) winding: vec4<f32>,
    @builtin(sample_mask) samples: u32,
}

@fragment
fn fs_curve_row_r16f(row: CurveRowOut, @builtin(front_facing) ff: bool) -> RowWinding {
    let samples = row_samples(row.pos, row.start, row.end);
    return RowWinding(vec4<f32>(select(-1.0, 1.0, ff), 0.0, 0.0, 0.0), samples);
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
    // Whole numbers, which is what `round` says here.
    let total = round(accum.x + chunk);
    let carry = trunc(total * INV_WINDING_RADIX);
    return vec4<f32>(total - carry * WINDING_RADIX, round(accum.y) + carry, 0.0, 0.0);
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
