// Shadows of large layers: reads the blurred cells of raster/exact/lattice.rs with the steps of `LatticeTables::evaluate`.

struct LatticeUniform {
    origin: vec2<i32>, // root texel of the frame's first pixel
    first: vec2<i32>,  // root texel of the first column and the first row in `steps`
    columns: u32,
    stride: u32,     // cells per row of `cells`
    blend_mode: u32, // `pack.rs::blend_mode_id`
}

// Byte layout frozen by `upload_tables` in replay_effects/lattice.rs.
struct LatticeStep {
    low: u32,
    high: u32,
    share: u32, // of `high`, out of SHARE_ONE
}

@group(0) @binding(0) var<uniform> u: LatticeUniform;
// Every column, then every row.
@group(0) @binding(1) var<storage, read> steps: array<LatticeStep>;
// Premultiplied bytes, red lowest.
@group(0) @binding(2) var<storage, read> cells: array<u32>;
// A snapshot of the target.
@group(0) @binding(3) var backdrop: texture_multisampled_2d<f32>;
@group(0) @binding(4) var noise_tile: texture_2d<u32>;

@vertex
fn vs_fullscreen(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    let corner = vec2<f32>(f32((vid << 1u) & 2u), f32(vid & 2u));
    return vec4<f32>(corner * 2.0 - vec2<f32>(1.0), 0.0, 1.0);
}

const SHARE_ONE: u32 = 4096u;
// One over 255 bytes of 65,536 parts; `LatticeTables::evaluate` has the same digits.
const PART_TO_UNIT: f32 = 5.98383920e-8;

fn cell(down: u32, across: u32) -> vec4<u32> {
    let bytes = cells[down * u.stride + across];
    return (vec4<u32>(bytes) >> vec4<u32>(0u, 8u, 16u, 24u)) & vec4<u32>(255u);
}

fn evaluate(texel: vec2<i32>) -> vec4<f32> {
    let at = vec2<u32>(texel - u.first);
    let x = steps[at.x];
    let y = steps[u.columns + at.y];
    let top = cell(y.low, x.low) * (SHARE_ONE - x.share) + cell(y.low, x.high) * x.share;
    let bottom = cell(y.high, x.low) * (SHARE_ONE - x.share) + cell(y.high, x.high) * x.share;
    let sum = top * (SHARE_ONE - y.share) + bottom * y.share;
    return unfused(vec4<f32>(sum >> vec4<u32>(8u)) * PART_TO_UNIT);
}

@fragment
fn fs_lattice(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    let texel = vec2<i32>(floor(pos.xy)) + u.origin;
    let color = evaluate(texel);
    if color.a <= 0.0 {
        discard;
    }
    let source = dithered(color, noise_at(noise_tile, texel));
    return blend_over_texel(u.blend_mode, source, textureLoad(backdrop, vec2<i32>(pos.xy), s));
}
