// Masks of Booleans, which hold 0 or 1 for each sample.

struct BooleanUniform {
    corner: vec2<i32>, // texel of the target under the first one of `a`
    axis: vec2<i32>,
    radius: i32,
    op: u32,
}

const BOOLEAN_UNION: u32 = 0u;
const BOOLEAN_INTERSECT: u32 = 1u;
const BOOLEAN_SUBTRACT: u32 = 2u;

@group(0) @binding(0) var<uniform> u: BooleanUniform;
@group(0) @binding(1) var a: texture_multisampled_2d<f32>;
@group(0) @binding(2) var b: texture_multisampled_2d<f32>;

@vertex
fn vs_fullscreen(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    let corner = vec2<f32>(f32((vid << 1u) & 2u), f32(vid & 2u));
    return vec4<f32>(corner * 2.0 - vec2<f32>(1.0), 0.0, 1.0);
}

fn texel_of_a(pos: vec4<f32>) -> vec2<i32> {
    return vec2<i32>(floor(pos.xy)) - u.corner;
}

fn lies_in_a(at: vec2<i32>) -> bool {
    return all(at >= vec2<i32>(0)) && all(at < vec2<i32>(textureDimensions(a)));
}

fn a_covers(at: vec2<i32>, s: u32) -> bool {
    return lies_in_a(at) && textureLoad(a, at, s).r >= 0.5;
}

fn mask(covered: bool) -> vec4<f32> {
    return vec4<f32>(select(0.0, 1.0, covered));
}

@fragment
fn fs_boolean_combine(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    let at = texel_of_a(pos);
    let in_a = a_covers(at, s);
    let in_b = textureLoad(b, at, s).r >= 0.5;
    switch u.op {
        case BOOLEAN_UNION: {
            return mask(in_a || in_b);
        }
        case BOOLEAN_INTERSECT: {
            return mask(in_a && in_b);
        }
        case BOOLEAN_SUBTRACT: {
            return mask(in_a && !in_b);
        }
        default: {
            return mask(in_a != in_b);
        }
    }
}

@fragment
fn fs_boolean_move(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    return mask(a_covers(texel_of_a(pos), s));
}

@fragment
fn fs_boolean_dilate(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    let at = texel_of_a(pos);
    for (var step = -u.radius; step <= u.radius; step++) {
        if a_covers(at + u.axis * step, s) {
            return mask(true);
        }
    }
    return mask(false);
}

// What lies beyond the edges of `a` does not count, as on the CPU.
@fragment
fn fs_boolean_erode(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    let at = texel_of_a(pos);
    for (var step = -u.radius; step <= u.radius; step++) {
        let read = at + u.axis * step;
        if lies_in_a(read) && !a_covers(read, s) {
            return mask(false);
        }
    }
    return mask(true);
}

// Rounded mean of the samples, for effects that read one value per texel.
@fragment
fn fs_boolean_average(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let at = texel_of_a(pos);
    var covered = 0u;
    for (var s = 0u; s < 4u; s++) {
        covered += select(0u, 1u, a_covers(at, s));
    }
    return vec4<f32>(f32((covered * 255u + 2u) / 4u) * 0.003921568627451);
}
