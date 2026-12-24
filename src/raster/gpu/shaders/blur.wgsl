// Exact separable Gaussian, PassThrough delta blur and cap-fallback pyramid passes.
// Every pass covers its whole target; source, original and target texels share one grid of u.size.xy.

struct BlurUniform {
    params: vec4<u32>, // (dir_x, dir_y, radius, mode)
    size: vec4<f32>,   // (src_w, src_h, sigma, scale)
}

@group(0) @binding(0) var<uniform> u: BlurUniform;
// Normalized Gaussian weights for |offset| = 0..=radius, i.e. the CPU kernel from its centre outwards.
@group(0) @binding(1) var<storage, read> weights: array<f32>;

@group(1) @binding(0) var src_tex: texture_2d<f32>;
@group(1) @binding(1) var orig_tex: texture_2d<f32>;
@group(1) @binding(2) var delta_sint_tex: texture_2d<i32>;
@group(1) @binding(3) var lin_sampler: sampler;

const MAX_RADIUS: u32 = 256u;
const Q_SCALE: f32 = 64.0;
const INV_Q_SCALE: f32 = 0.015625;
const DIR_H: vec2<i32> = vec2<i32>(1, 0);
const DIR_V: vec2<i32> = vec2<i32>(0, 1);

@vertex
fn vs_fullscreen(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    let corner = vec2<f32>(f32((vid << 1u) & 2u), f32(vid & 2u));
    return vec4<f32>(corner * 2.0 - vec2<f32>(1.0), 0.0, 1.0);
}

// Matches Rust f32::round() on integer outputs (i16/u8); note -0.0 maps to +0.0
// which produces identical integer results after i32/u32 conversion (F208).
fn round_half_away(v: vec4<f32>) -> vec4<f32> {
    let a = abs(v);
    let f = floor(a);
    let r = select(f, f + vec4<f32>(1.0), (a - f) >= vec4<f32>(0.5));
    return select(-r, r, v >= vec4<f32>(0.0));
}

fn clamp_texel(at: vec2<i32>) -> vec2<i32> {
    return clamp(at, vec2<i32>(0), vec2<i32>(u.size.xy) - vec2<i32>(1));
}

fn src_bytes(at: vec2<i32>) -> vec4<f32> {
    return round_half_away(textureLoad(src_tex, at, 0) * 255.0);
}

fn orig_bytes(at: vec2<i32>) -> vec4<f32> {
    return round_half_away(textureLoad(orig_tex, at, 0) * 255.0);
}

fn kernel_radius() -> i32 {
    return i32(min(u.params.z, MAX_RADIUS));
}

// Taps run from -radius to +radius because the CPU's f32 sum depends on that order.
fn convolve_src(at: vec2<i32>) -> vec4<f32> {
    let dir = vec2<i32>(u.params.xy);
    let radius = kernel_radius();
    var acc = vec4<f32>(0.0);
    for (var o = -radius; o <= radius; o++) {
        acc += unfused(src_bytes(clamp_texel(at + dir * o)) * weights[u32(abs(o))]);
    }
    return acc;
}

fn quantize(v: vec4<f32>) -> vec4<f32> {
    return clamp(round_half_away(v), vec4<f32>(0.0), vec4<f32>(255.0));
}

// src_tex: Rgba8Unorm premultiplied; direction from u.params.xy.
@fragment
fn fs_blur_rgba(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return quantize(convolve_src(vec2<i32>(pos.xy))) / 255.0;
}

// src_tex: R8Unorm coverage; direction from u.params.xy.
@fragment
fn fs_blur_alpha(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let q = round_half_away(convolve_src(vec2<i32>(pos.xy)));
    return vec4<f32>(clamp(q.r, 0.0, 255.0) / 255.0, 0.0, 0.0, 1.0);
}

// Taps beyond the texture are left out, for a later division by what the others weigh.
@fragment
fn fs_blur_covered(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let at = vec2<i32>(pos.xy);
    let dir = vec2<i32>(u.params.xy);
    let radius = kernel_radius();
    var acc = vec4<f32>(0.0);
    for (var o = -radius; o <= radius; o++) {
        let tap = at + dir * o;
        if all(tap == clamp_texel(tap)) {
            acc += unfused(textureLoad(src_tex, tap, 0) * weights[u32(abs(o))]);
        }
    }
    return acc;
}

// Pass 1 to Rgba16Sint: horizontal blur of (src_tex = blended layer) - (orig_tex = destination).
@fragment
fn fs_passthrough_delta_h(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<i32> {
    let at = vec2<i32>(pos.xy);
    let radius = kernel_radius();
    var acc = vec4<f32>(0.0);
    for (var o = -radius; o <= radius; o++) {
        let tap = clamp_texel(at + DIR_H * o);
        let delta = src_bytes(tap) - orig_bytes(tap);
        acc += unfused(delta * weights[u32(abs(o))]);
    }
    let q = round_half_away(acc * Q_SCALE);
    return vec4<i32>(clamp(q, vec4<f32>(-32767.0), vec4<f32>(32767.0)));
}

// Pass 2: vertical blur of delta_sint_tex added to orig_tex; u.size.w is the effective opacity.
@fragment
fn fs_passthrough_delta_v(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let at = vec2<i32>(pos.xy);
    let radius = kernel_radius();
    var acc = vec4<f32>(0.0);
    for (var o = -radius; o <= radius; o++) {
        let q = vec4<f32>(textureLoad(delta_sint_tex, clamp_texel(at + DIR_V * o), 0));
        acc += unfused(q * weights[u32(abs(o))]);
    }
    let eff_alpha = clamp(u.size.w, 0.0, 1.0);
    let d = acc * INV_Q_SCALE;
    return quantize(orig_bytes(at) + unfused(d * eff_alpha)) / 255.0;
}

// Cap-fallback pyramid only: u.size.xy is the larger source, the target is ceil(source / 2).
@fragment
fn fs_downsample_blur_2x(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let base = vec2<i32>(pos.xy) * 2;
    let sum = src_bytes(clamp_texel(base))
        + src_bytes(clamp_texel(base + vec2<i32>(1, 0)))
        + src_bytes(clamp_texel(base + vec2<i32>(0, 1)))
        + src_bytes(clamp_texel(base + vec2<i32>(1, 1)));
    return quantize(sum * 0.25) / 255.0;
}

// Cap-fallback pyramid only: u.size.xy is the smaller source, u.size.w is target size / source size (2.0 per level).
@fragment
fn fs_upsample_linear(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let half_texel = vec2<f32>(0.5);
    let at = clamp(pos.xy / u.size.w, half_texel, u.size.xy - half_texel);
    let uv = at / vec2<f32>(textureDimensions(src_tex));
    return textureSampleLevel(src_tex, lin_sampler, uv, 0.0);
}
