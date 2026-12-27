// Reduces the picture that one pass of Figma draws of a tile to its cells, with the mean and the store of raster/exact.

struct PictureUniform {
    offset: vec2<i32>, // from the cells of the lattice to those of the target
    corner: vec2<i32>, // texel of the whole picture at the first pixel of `picture`
    across: vec2<u32>, // weights of the left and the right texel of a cell, out of HALVES_ONE
    down: vec2<u32>,
    per_cell: i32,     // texels of the picture along each side of a cell, 1 or 2
    pass_index: u32,
    is_export: u32,    // whether a mean goes through a half float
    has_below: u32,    // whether the cells are laid over those of `below`
}

@group(0) @binding(0) var<uniform> u: PictureUniform;
// Only the sample of the pass lies where Figma has one.
@group(0) @binding(1) var picture: texture_multisampled_2d<f32>;

// The finished cells below, of the size of the target; a stand-in if there are none.
@group(0) @binding(2) var below: texture_multisampled_2d<f32>;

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

// The 4096ths of a colour in 1/65535 that was read, or of one over a byte below it: Figma blends it before it is stored.
fn level_over(read: vec4<u32>, ground: vec4<u32>) -> vec4<u32> {
    if u.is_export != 0u {
        // In 1/65536.
        let half = half_float(read);
        let sum = half * 255u + (65536u - half.a) * ground;
        return sum / 4080u;
    }
    let sum = read * 255u + (65535u - read.a) * ground;
    // `sum * 4096 / (255 * 65535)` in two steps that fit.
    let one = vec4<u32>(16711425u);
    let first = sum * 128u;
    return (first / one) * 32u + (first % one) * 32u / one;
}

@fragment
fn fs_reduce(@builtin(position) pos: vec4<f32>) -> CellOutput {
    let first = (vec2<i32>(pos.xy) - u.offset) * u.per_cell - u.corner;
    var bytes = sample_bytes(first);
    if u.per_cell == 1 {
        if u.has_below != 0u {
            let texel = textureLoad(below, vec2<i32>(pos.xy), i32(u.pass_index));
            let ground = vec4<u32>(round(texel * 255.0));
            bytes = over(bytes, ground);
        }
        return CellOutput(vec4<f32>(bytes) * 0.003921568627451, 1u << u.pass_index);
    }
    if u.per_cell == 2 || u.has_below != 0u {
        let top = bytes * u.across.x + sample_bytes(first + vec2<i32>(1, 0)) * u.across.y;
        let bottom = sample_bytes(first + vec2<i32>(0, 1)) * u.across.x
            + sample_bytes(first + vec2<i32>(1, 1)) * u.across.y;
        let sum = top * u.down.x + bottom * u.down.y;
        var ground = vec4<u32>(0u);
        if u.has_below != 0u {
            let texel = textureLoad(below, vec2<i32>(pos.xy), i32(u.pass_index));
            ground = vec4<u32>(round(texel * 255.0));
        }
        // The four weights make 2^18, and each is a multiple of 4.
        let level = level_over(linear_read(sum / 4u), ground);
        bytes = (min(level, vec4<u32>(4096u)) * 255u + vec4<u32>(2047u)) >> vec4<u32>(12u);
    }
    return CellOutput(vec4<f32>(bytes) * 0.003921568627451, 1u << u.pass_index);
}
