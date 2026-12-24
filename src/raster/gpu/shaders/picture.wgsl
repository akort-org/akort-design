// Reduces the picture that one pass of Figma draws of a tile to its cells, with the mean and the store of raster/exact.

struct PictureUniform {
    offset: vec2<i32>, // from the cells of the lattice to those of the target
    corner: vec2<i32>, // texel of the whole picture at the first pixel of `picture`
    across: vec2<u32>, // weights of the left and the right texel of a cell, out of HALVES_ONE
    down: vec2<u32>,
    per_cell: i32,     // texels of the picture along each side of a cell, 1 or 2
    pass_index: u32,
    is_export: u32,    // whether a mean goes through a half float
}

@group(0) @binding(0) var<uniform> u: PictureUniform;
// Only the sample of the pass lies where Figma has one.
@group(0) @binding(1) var picture: texture_multisampled_2d<f32>;

struct CellOutput {
    @location(0) color: vec4<f32>,
    @builtin(sample_mask) samples: u32,
}

@vertex
fn vs_fullscreen(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    let corner = vec2<f32>(f32((vid << 1u) & 2u), f32(vid & 2u));
    return vec4<f32>(corner * 2.0 - vec2<f32>(1.0), 0.0, 1.0);
}

fn sample_bytes(at: vec2<i32>) -> vec4<u32> {
    if any(at < vec2<i32>(0)) || any(at >= vec2<i32>(textureDimensions(picture))) {
        return vec4<u32>(0u);
    }
    return vec4<u32>(textureLoad(picture, at, i32(u.pass_index)) * 255.0 + vec4<f32>(0.5));
}

// 255 bytes of HALVES_ONE squared.
const SUM_ONE: u32 = 66846720u;

// The 4096ths of a mean that is a sum of weighted bytes, like `store_mean`.
fn mean_level(sum: u32) -> u32 {
    // 2^-17 more.
    let raised = sum + 510u;
    if u.is_export == 0u {
        return raised / (SUM_ONE / 4096u);
    }
    // A half float has 11 digits: whole parts of 2^-(10 + shift).
    var shift = 0u;
    while shift < 14u && (raised << shift) < SUM_ONE {
        shift += 1u;
    }
    let one = SUM_ONE / 1024u;
    let digits = (raised << shift) / one;
    let twice_rest = 2u * ((raised << shift) % one);
    let up = twice_rest > one || (twice_rest == one && (digits & 1u) == 1u);
    return ((digits + u32(up)) << 2u) >> shift;
}

@fragment
fn fs_reduce(@builtin(position) pos: vec4<f32>) -> CellOutput {
    let first = (vec2<i32>(pos.xy) - u.offset) * u.per_cell - u.corner;
    var bytes = sample_bytes(first);
    if u.per_cell == 2 {
        let top = bytes * u.across.x + sample_bytes(first + vec2<i32>(1, 0)) * u.across.y;
        let bottom = sample_bytes(first + vec2<i32>(0, 1)) * u.across.x
            + sample_bytes(first + vec2<i32>(1, 1)) * u.across.y;
        let sum = top * u.down.x + bottom * u.down.y;
        let level = vec4<u32>(
            mean_level(sum.r),
            mean_level(sum.g),
            mean_level(sum.b),
            mean_level(sum.a),
        );
        bytes = (min(level, vec4<u32>(4096u)) * 255u + vec4<u32>(2047u)) >> vec4<u32>(12u);
    }
    return CellOutput(vec4<f32>(bytes) * 0.003921568627451, 1u << u.pass_index);
}
