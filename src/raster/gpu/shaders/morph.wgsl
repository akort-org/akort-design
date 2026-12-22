// Separable dilate/erode of R8Unorm coverage; the entry point fixes both axis and operator.

struct MorphUniform {
    params: vec4<u32>, // (dir_x, dir_y, radius, op)
    size: vec4<f32>,   // (src_w, src_h, 0, 0)
}

@group(0) @binding(0) var<uniform> u: MorphUniform;

@group(1) @binding(0) var src_alpha_tex: texture_2d<f32>;

const DIR_H: vec2<i32> = vec2<i32>(1, 0);
const DIR_V: vec2<i32> = vec2<i32>(0, 1);

@vertex
fn vs_fullscreen(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    let corner = vec2<f32>(f32((vid << 1u) & 2u), f32(vid & 2u));
    return vec4<f32>(corner * 2.0 - vec2<f32>(1.0), 0.0, 1.0);
}

// Inclusive offsets of the CPU window [i - radius, i + radius], cut at the texture edges.
fn window(index: i32, len: i32) -> vec2<i32> {
    let radius = i32(min(u.params.z, u32(len)));
    return vec2<i32>(max(-radius, -index), min(radius, len - 1 - index));
}

fn dilate(at: vec2<i32>, dir: vec2<i32>, span: vec2<i32>) -> vec4<f32> {
    var best = 0.0;
    for (var o = span.x; o <= span.y; o++) {
        best = max(best, textureLoad(src_alpha_tex, at + dir * o, 0).r);
        if best >= 1.0 {
            break;
        }
    }
    return vec4<f32>(best, 0.0, 0.0, 1.0);
}

fn erode(at: vec2<i32>, dir: vec2<i32>, span: vec2<i32>) -> vec4<f32> {
    var best = 1.0;
    for (var o = span.x; o <= span.y; o++) {
        best = min(best, textureLoad(src_alpha_tex, at + dir * o, 0).r);
        if best <= 0.0 {
            break;
        }
    }
    return vec4<f32>(best, 0.0, 0.0, 1.0);
}

@fragment
fn fs_dilate_h(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let at = vec2<i32>(pos.xy);
    return dilate(at, DIR_H, window(at.x, i32(u.size.x)));
}

@fragment
fn fs_dilate_v(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let at = vec2<i32>(pos.xy);
    return dilate(at, DIR_V, window(at.y, i32(u.size.y)));
}

@fragment
fn fs_erode_h(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let at = vec2<i32>(pos.xy);
    return erode(at, DIR_H, window(at.x, i32(u.size.x)));
}

@fragment
fn fs_erode_v(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let at = vec2<i32>(pos.xy);
    return erode(at, DIR_V, window(at.y, i32(u.size.y)));
}
