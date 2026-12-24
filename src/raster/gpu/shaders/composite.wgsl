// Layer, mask, Boolean, shadow, resolve and present passes; all colour is premultiplied bytes.
// u.params.yz is the integer target-pixel origin of the region texture, and u.size.xy is that texture's extent.

struct CompositeUniform {
    color: vec4<f32>,
    params: vec4<f32>, // (opacity, offset_x, offset_y, 0)
    size: vec4<f32>,   // (src_w, src_h, dst_w, dst_h)
    modes: vec4<u32>,  // (mode, blend_mode, flags, 0)
}

@group(0) @binding(0) var<uniform> u: CompositeUniform;

@group(1) @binding(0) var tex_a: texture_2d<f32>;
@group(1) @binding(1) var tex_b: texture_2d<f32>;
@group(1) @binding(2) var tex_c_msaa: texture_multisampled_2d<f32>;
@group(1) @binding(3) var tex_sampler: sampler;

// fs_divide_coverage flag bit in u.modes.z.
const COVERAGE_IN_TEX_B: u32 = 1u;
// fs_shadow_tint_knockout flag bits in u.modes.z: drop shadow hidden behind its node, inner shadow kept inside it.
const SHADOW_KNOCK_OUT_SHAPE: u32 = 1u;
const SHADOW_KEEP_INSIDE_SHAPE: u32 = 2u;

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

fn to_bytes(texel: vec4<f32>) -> vec4<u32> {
    return vec4<u32>(round_half_away(texel * 255.0));
}

fn from_bytes(bytes: vec4<u32>) -> vec4<f32> {
    return vec4<f32>(bytes) / 255.0;
}

fn coverage(byte: u32) -> vec4<f32> {
    return vec4<f32>(f32(byte) / 255.0, 0.0, 0.0, 1.0);
}

// CPU coverage product: a * b / 255 rounded to nearest.
fn mul_coverage(a: u32, b: u32) -> u32 {
    return (a * b + 127u) / 255u;
}

fn target_texel(pos: vec4<f32>) -> vec2<i32> {
    return vec2<i32>(pos.xy);
}

fn region_texel(pos: vec4<f32>) -> vec2<i32> {
    return vec2<i32>(pos.xy) - vec2<i32>(u.params.yz);
}

fn in_region(at: vec2<i32>) -> bool {
    return all(at >= vec2<i32>(0)) && all(at < vec2<i32>(u.size.xy));
}

fn opacity() -> f32 {
    return clamp(u.params.x, 0.0, 1.0);
}

// Rounded mean of four texels, given their sum. Dither leaves rgb above alpha, and it stays there until S5.
fn box_average(sum: vec4<u32>) -> vec4<u32> {
    return (sum + vec4<u32>(2u)) >> vec4<u32>(2u);
}

fn msaa_average(at: vec2<i32>) -> vec4<u32> {
    return box_average(to_bytes(textureLoad(tex_c_msaa, at, 0))
        + to_bytes(textureLoad(tex_c_msaa, at, 1))
        + to_bytes(textureLoad(tex_c_msaa, at, 2))
        + to_bytes(textureLoad(tex_c_msaa, at, 3)));
}

// tex_a: blurred backdrop region; tex_c_msaa: original backdrop in target pixels, returned as is outside the region.
@fragment
fn fs_bg_blur_lerp_msaa(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    let backdrop = to_bytes(textureLoad(tex_c_msaa, target_texel(pos), i32(s)));
    let at = region_texel(pos);
    if !in_region(at) {
        return from_bytes(backdrop);
    }
    let blurred = to_bytes(textureLoad(tex_a, at, 0));
    return from_bytes(fade_seeded(blurred, backdrop, store(vec4<f32>(opacity())).x));
}

// tex_a: pixels to write to every sample; tex_b: the other version of the same region. Where both agree, nothing was
// drawn there and the samples keep their own values.
@fragment
fn fs_overwrite_changed(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let at = region_texel(pos);
    if !in_region(at) {
        discard;
    }
    let bytes = to_bytes(textureLoad(tex_a, at, 0));
    if all(bytes == to_bytes(textureLoad(tex_b, at, 0))) {
        discard;
    }
    return from_bytes(bytes);
}

// tex_a: layer; tex_b: what lies below it, of the same size.
@fragment
fn fs_layer_over(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let at = target_texel(pos);
    let layer = to_bytes(textureLoad(tex_a, at, 0));
    return from_bytes(over(layer, to_bytes(textureLoad(tex_b, at, 0))));
}

// tex_a: R8 coverage; tex_b: R8 coverage to take away from it.
@fragment
fn fs_mask_subtract(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let at = target_texel(pos);
    let a = to_bytes(textureLoad(tex_a, at, 0)).r;
    let b = to_bytes(textureLoad(tex_b, at, 0)).r;
    return coverage(mul_coverage(a, 255u - b));
}

// tex_a: blurred canvas without what is cut off, not divided by its weights; tex_b: the coverage that is left, blurred alike. Without it the alpha of tex_a is that coverage.
@fragment
fn fs_divide_coverage(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let at = target_texel(pos);
    let sum = textureLoad(tex_a, at, 0);
    var covered = sum.a;
    if (u.modes.z & COVERAGE_IN_TEX_B) != 0u {
        covered = textureLoad(tex_b, at, 0).a;
    }
    let part = min(sum, vec4<f32>(covered));
    let color = vec4<f32>(
        div_exact(part.r, covered),
        div_exact(part.g, covered),
        div_exact(part.b, covered),
        div_exact(part.a, covered),
    );
    return from_bytes(vec4<u32>(unfused(color * 255.0) + vec4<f32>(0.5)));
}

// tex_a: spread and blurred R8 shadow region; tex_b: unblurred R8 shape on the same grid; u.color: straight RGBA.
@fragment
fn fs_shadow_tint_knockout(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let at = region_texel(pos);
    if !in_region(at) {
        return vec4<f32>(0.0);
    }
    var shadow = to_bytes(textureLoad(tex_a, at, 0)).r;
    let shape = to_bytes(textureLoad(tex_b, at, 0)).r;
    if (u.modes.z & SHADOW_KNOCK_OUT_SHAPE) != 0u {
        shadow = mul_coverage(shadow, 255u - shape);
    }
    if (u.modes.z & SHADOW_KEEP_INSIDE_SHAPE) != 0u {
        shadow = mul_coverage(shadow, shape);
    }
    let tint = clamp(u.color, vec4<f32>(0.0), vec4<f32>(1.0));
    // `tinted` of raster/exact/store.rs.
    let color = vec4<f32>(tint.rgb * tint.a, tint.a);
    return target_color(store(color * units(vec4<u32>(shadow))));
}

// tex_c_msaa: 4x layer or coverage target; explicit rounded average per pixel.
@fragment
fn fs_resolve_msaa_rgba(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return from_bytes(msaa_average(target_texel(pos)));
}

// tex_a: finished premultiplied surface, copied unscaled; pixels outside the region are transparent.
fn presented(pos: vec4<f32>) -> vec4<f32> {
    let at = region_texel(pos);
    if !in_region(at) {
        return vec4<f32>(0.0);
    }
    return textureLoad(tex_a, at, 0);
}

@fragment
fn fs_present(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return presented(pos);
}

// For a canvas in premultiplied mode, where rgb above alpha has no defined look.
@fragment
fn fs_present_canvas(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let texel = presented(pos);
    return vec4<f32>(min(texel.rgb, vec3<f32>(texel.a)), texel.a);
}
