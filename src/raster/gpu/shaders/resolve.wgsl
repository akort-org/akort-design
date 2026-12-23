// Final pass from the root's samples to the output pixel: rules S3 and S4 of raster/exact, in integers.

struct PassStore {
    packed: array<vec4<u32>, 64>, // the byte for every sum of four bytes, little-endian
}

@group(0) @binding(0) var<uniform> pass_store: PassStore;
@group(0) @binding(1) var root: texture_multisampled_2d<f32>;

const BYTE_TO_UNIT: f32 = 0.003921568627451;

@vertex
fn vs_fullscreen(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    let corner = vec2<f32>(f32((vid << 1u) & 2u), f32(vid & 2u));
    return vec4<f32>(corner * 2.0 - vec2<f32>(1.0), 0.0, 1.0);
}

fn sample_bytes(at: vec2<i32>, s: i32) -> vec4<u32> {
    return vec4<u32>(textureLoad(root, at, s) * 255.0 + 0.5);
}

fn stored(sum: u32) -> u32 {
    let word = pass_store.packed[sum >> 4u][(sum >> 2u) & 3u];
    return (word >> ((sum & 3u) * 8u)) & 255u;
}

// S3: the byte of pass s from the 2x2 texels at base.
fn pass_2x(base: vec2<i32>, s: i32) -> vec4<u32> {
    let sum = sample_bytes(base, s)
        + sample_bytes(base + vec2<i32>(1, 0), s)
        + sample_bytes(base + vec2<i32>(0, 1), s)
        + sample_bytes(base + vec2<i32>(1, 1), s);
    return vec4<u32>(stored(sum.r), stored(sum.g), stored(sum.b), stored(sum.a));
}

fn blend_pass(pass_bytes: vec4<u32>, accumulated: vec4<u32>, weight: u32) -> vec4<u32> {
    return (pass_bytes * weight + accumulated * (255u - weight) + vec4<u32>(127u)) / vec4<u32>(255u);
}

// S4: passes 0, 2 and 1 blended onto pass 3.
fn blend_passes(p0: vec4<u32>, p1: vec4<u32>, p2: vec4<u32>, p3: vec4<u32>) -> vec4<f32> {
    let bytes = blend_pass(p1, blend_pass(p2, blend_pass(p0, p3, 127u), 85u), 64u);
    return vec4<f32>(bytes) * BYTE_TO_UNIT;
}

// The root is exactly twice the output size.
@fragment
fn fs_final_2x(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let base = vec2<i32>(pos.xy) * 2;
    return blend_passes(pass_2x(base, 0), pass_2x(base, 1), pass_2x(base, 2), pass_2x(base, 3));
}

// The root has the output size; S3 is left out, because it keeps four equal bytes.
@fragment
fn fs_final_1x(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let at = vec2<i32>(pos.xy);
    return blend_passes(sample_bytes(at, 0), sample_bytes(at, 1), sample_bytes(at, 2), sample_bytes(at, 3));
}
