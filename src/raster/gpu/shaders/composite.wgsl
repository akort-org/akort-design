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

// fs_mask_extract flag bit in u.modes.z.
const MASK_LUMINANCE: u32 = 1u;
// fs_boolean_combine operators in u.modes.z.
const BOOLEAN_UNION: u32 = 0u;
const BOOLEAN_INTERSECT: u32 = 1u;
const BOOLEAN_SUBTRACT: u32 = 2u;
const BOOLEAN_EXCLUDE: u32 = 3u;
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

// The bound is never reached; it keeps drivers from fusing a product into a following add (CPU rounds both).
fn unfused(product: vec4<f32>) -> vec4<f32> {
    return min(product, vec4<f32>(65536.0));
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

// Rounded mean of four texels, given their sum, with rgb kept <= a.
fn box_average(sum: vec4<u32>) -> vec4<u32> {
    let avg = (sum + vec4<u32>(2u)) >> vec4<u32>(2u);
    let a = min(avg.a, 255u);
    return vec4<u32>(min(avg.rgb, vec3<u32>(a)), a);
}

fn msaa_average(at: vec2<i32>) -> vec4<u32> {
    return box_average(to_bytes(textureLoad(tex_c_msaa, at, 0))
        + to_bytes(textureLoad(tex_c_msaa, at, 1))
        + to_bytes(textureLoad(tex_c_msaa, at, 2))
        + to_bytes(textureLoad(tex_c_msaa, at, 3)));
}

// surface.rs lerp_premul_pixel; its alpha ~= 1 shortcut rounds to the same bytes.
fn lerp_premul(d: vec4<u32>, s: vec4<u32>, t: f32) -> vec4<f32> {
    let mixed = unfused(vec4<f32>(d) * (1.0 - t)) + unfused(vec4<f32>(s) * t);
    let q = round_half_away(mixed);
    let a = clamp(q.a, 0.0, 255.0);
    return vec4<f32>(clamp(q.rgb, vec3<f32>(0.0), vec3<f32>(a)), a) / 255.0;
}

// surface.rs source_over_premul; b * (255 - fa) / 255 is never halfway, so integers give the same bytes.
fn source_over(fg: vec4<u32>, bg: vec4<u32>) -> vec4<u32> {
    let sum = fg + (bg * (255u - fg.a) + vec4<u32>(127u)) / vec4<u32>(255u);
    let a = min(sum.a, 255u);
    return vec4<u32>(min(sum.rgb, vec3<u32>(a)), a);
}

// f32(byte) / 255.0 rounded as on the CPU; WGSL division may be 2.5 ULP off, which flips rounding ties.
fn byte_to_unit(byte: u32) -> f32 {
    if byte == 0u {
        return 0.0;
    }
    let shift = firstLeadingBit(byte) + 1u;
    let fraction = byte * 0x01010101u;
    let mantissa = (fraction >> shift) + ((fraction >> (shift - 1u)) & 1u);
    return bitcast<f32>(((shift + 118u) << 23u) + (mantissa - 0x800000u));
}

// Correctly rounded n / d for normal positive values with n <= d; zero n gives zero.
fn div_exact(n: f32, d: f32) -> f32 {
    if n <= 0.0 {
        return 0.0;
    }
    let n_bits = bitcast<u32>(n);
    let d_bits = bitcast<u32>(d);
    let divisor = (d_bits & 0x7fffffu) | 0x800000u;
    var remainder = (n_bits & 0x7fffffu) | 0x800000u;
    var exponent = 127u + (n_bits >> 23u) - (d_bits >> 23u);
    if remainder < divisor {
        remainder = remainder << 1u;
        exponent -= 1u;
    }
    var quotient = 0u;
    for (var i = 0u; i < 25u; i++) {
        quotient = quotient << 1u;
        if remainder >= divisor {
            remainder -= divisor;
            quotient |= 1u;
        }
        remainder = remainder << 1u;
    }
    let mantissa = (quotient >> 1u) + (quotient & 1u);
    return bitcast<f32>((exponent << 23u) + (mantissa - 0x800000u));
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
    return lerp_premul(backdrop, to_bytes(textureLoad(tex_a, at, 0)), opacity());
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

// tex_a: full-target layer; tex_b: blurred backdrop region; tex_c_msaa: original backdrop, averaged per pixel.
@fragment
fn fs_normal_bg_blur_lerp(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let at = target_texel(pos);
    let region_at = region_texel(pos);
    let dst = msaa_average(at);
    var backdrop = dst;
    if in_region(region_at) {
        backdrop = to_bytes(textureLoad(tex_b, region_at, 0));
    }
    let layer = to_bytes(textureLoad(tex_a, at, 0));
    return lerp_premul(dst, source_over(layer, backdrop), opacity());
}

// tex_a: PassThrough layer region; tex_b: destination snapshot in target pixels, returned as is outside the region.
@fragment
fn fs_passthrough_lerp(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let dst = to_bytes(textureLoad(tex_b, target_texel(pos), 0));
    let at = region_texel(pos);
    if !in_region(at) {
        return from_bytes(dst);
    }
    return lerp_premul(dst, to_bytes(textureLoad(tex_a, at, 0)), opacity());
}

// tex_a: mask source. Luminance keeps tiny-skia's f32 order because ceil() exposes its last-bit rounding.
@fragment
fn fs_mask_extract(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let p = to_bytes(textureLoad(tex_a, target_texel(pos), 0));
    if (u.modes.z & MASK_LUMINANCE) == 0u {
        return coverage(p.a);
    }
    if p.a == 0u {
        return coverage(0u);
    }
    let a = byte_to_unit(p.a);
    let straight = vec4<f32>(
        div_exact(byte_to_unit(p.r), a),
        div_exact(byte_to_unit(p.g), a),
        div_exact(byte_to_unit(p.b), a),
        0.0,
    );
    let weighted = unfused(straight * vec4<f32>(0.2126, 0.7152, 0.0722, 0.0));
    let luma = (weighted.r + weighted.g) + weighted.b;
    return coverage(u32(ceil(clamp((luma * a) * 255.0, 0.0, 255.0))));
}

// tex_a: content; tex_b: R8 mask; (c * m + 255) >> 8 is tiny-skia's lowp DestinationIn, used by apply_mask.
@fragment
fn fs_mask_apply(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let at = target_texel(pos);
    let content = to_bytes(textureLoad(tex_a, at, 0));
    let mask = to_bytes(textureLoad(tex_b, at, 0)).r;
    let masked = (content * mask + vec4<u32>(255u)) >> vec4<u32>(8u);
    return from_bytes(vec4<u32>(min(masked.rgb, vec3<u32>(masked.a)), masked.a));
}

// tex_a: accumulated R8 coverage; tex_b: next operand's R8 coverage.
@fragment
fn fs_boolean_combine(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let at = target_texel(pos);
    let a = to_bytes(textureLoad(tex_a, at, 0)).r;
    let b = to_bytes(textureLoad(tex_b, at, 0)).r;
    var combined = 0u;
    switch u.modes.z {
        case BOOLEAN_INTERSECT: {
            combined = mul_coverage(a, b);
        }
        case BOOLEAN_SUBTRACT: {
            combined = mul_coverage(a, 255u - b);
        }
        case BOOLEAN_EXCLUDE: {
            combined = min((a * (255u - b) + b * (255u - a) + 127u) / 255u, 255u);
        }
        case BOOLEAN_UNION, default: {
            combined = 255u - mul_coverage(255u - a, 255u - b);
        }
    }
    return coverage(combined);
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
    let eff_a = byte_to_unit(shadow) * tint.a;
    let a = clamp(round_half_away(vec4<f32>(eff_a * 255.0)).a, 0.0, 255.0);
    let rgb = round_half_away(vec4<f32>(tint.rgb * a, 0.0)).rgb;
    return vec4<f32>(clamp(rgb, vec3<f32>(0.0), vec3<f32>(a)), a) / 255.0;
}

// tex_c_msaa: 4x layer or coverage target; explicit rounded average per pixel.
@fragment
fn fs_resolve_msaa_rgba(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return from_bytes(msaa_average(target_texel(pos)));
}

// tex_a: finished premultiplied surface, copied unscaled; pixels outside the region are transparent.
@fragment
fn fs_present(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let at = region_texel(pos);
    if !in_region(at) {
        return vec4<f32>(0.0);
    }
    return textureLoad(tex_a, at, 0);
}
