// Cover-pass paint shaders for SourceOver; every entry point returns premultiplied RGBA.

struct PosVertex {
    @location(0) pos: vec2<f32>,
}

// Byte layouts frozen by `pack.rs`.
struct Stop {
    color: vec4<f32>,
    pos_and_pad: vec4<f32>,
}

struct PaintUniform {
    color: vec4<f32>,
    inv_ts_row0: vec4<f32>,
    inv_ts_row1: vec4<f32>,
    paint_ts_row0: vec4<f32>,
    paint_ts_row1: vec4<f32>,
    node_params: vec4<f32>,
    kind_params: vec4<u32>,
    size_params: vec4<f32>,
    filters0: vec4<f32>,
    filters1: vec4<f32>,
}

const PAINT_KIND_SOLID: u32 = 0u;
const PAINT_KIND_LINEAR: u32 = 1u;
const PAINT_KIND_RADIAL: u32 = 2u;
const PAINT_KIND_ANGULAR: u32 = 3u;
const PAINT_KIND_DIAMOND: u32 = 4u;
const PAINT_KIND_IMAGE: u32 = 5u;

const PAINT_FLAG_NEAREST: u32 = 4u;
const PAINT_FLAG_REPEAT: u32 = 8u;
const PAINT_FLAG_IMAGE_FILTERS: u32 = 16u;
const PAINT_FLAG_MINIFIED: u32 = 64u;

const TAU: f32 = 6.2831855;
const WINDING_RADIX: f32 = 1024.0;

@group(0) @binding(0) var<uniform> u: PaintUniform;
@group(0) @binding(1) var<storage, read> stops: array<Stop>;

@group(1) @binding(0) var img_tex: texture_2d<f32>;
// Declared for the frozen layout only: images use textureLoad for CPU-exact weights and filters.
@group(1) @binding(1) var img_sampler: sampler;
@group(1) @binding(2) var cov_tex: texture_2d<f32>;
@group(1) @binding(3) var winding_msaa: texture_multisampled_2d<f32>;

// Must stay identical in stencil.wgsl, paint.wgsl and blend.wgsl so @invariant positions agree.
fn target_to_clip(p: vec2<f32>, z: f32) -> vec4<f32> {
    let viewport = u.size_params.zw;
    return vec4<f32>(p.x / viewport.x * 2.0 - 1.0, 1.0 - p.y / viewport.y * 2.0, z, 1.0);
}

// ---- Shared paint evaluation: keep byte-identical in paint.wgsl and blend.wgsl. ----

fn has_flag(flag: u32) -> bool {
    return (u.kind_params.w & flag) != 0u;
}

// All samples of a pixel evaluate paint at its center, exactly like the CPU rasterizer.
fn pixel_center(pos: vec2<f32>) -> vec2<f32> {
    return floor(pos) + vec2<f32>(0.5);
}

fn premultiply(color: vec4<f32>) -> vec4<f32> {
    let c = clamp(color, vec4<f32>(0.0), vec4<f32>(1.0));
    return vec4<f32>(c.rgb * c.a, c.a);
}

// Target px -> node-local px -> unit node box -> paint_ts (gradient space or unit image UV).
fn paint_point(center: vec2<f32>) -> vec2<f32> {
    let p = vec3<f32>(center, 1.0);
    let local = vec2<f32>(dot(u.inv_ts_row0.xyz, p), dot(u.inv_ts_row1.xyz, p));
    let inv_size = vec2<f32>(1.0) / max(u.node_params.xy, vec2<f32>(1e-4));
    let unit = vec3<f32>(local * inv_size, 1.0);
    return vec2<f32>(dot(u.paint_ts_row0.xyz, unit), dot(u.paint_ts_row1.xyz, unit));
}

fn is_before_stop(t: f32, stop: u32, upper_tie: bool) -> bool {
    let pos = stops[stop].pos_and_pad.x;
    return t < pos || (t == pos && !upper_tie);
}

// `upper_tie`: tiny-skia linear/radial take the later hard stop; their t stays unclamped for stops at 0.
fn sample_stops(raw_t: f32, upper_tie: bool, opacity: f32) -> vec4<f32> {
    // Angular/diamond clamp like the CPU, which takes the first of several stops at 1 beyond them.
    let t = select(clamp(raw_t, 0.0, 1.0), raw_t, upper_tie);
    // `gradient_stop_reads` in replay_draw/paint.rs charges every read of `stops` below.
    let first = u.kind_params.y;
    let count = u.kind_params.z;
    if (count == 0u) {
        return vec4<f32>(0.0);
    }
    let last = first + count - 1u;

    var lo = first;
    var hi = first;
    var k = 0.0;
    if (count > 1u && !is_before_stop(t, first, upper_tie)) {
        if (t >= stops[last].pos_and_pad.x) {
            lo = last;
            hi = last;
        } else {
            // `t` is never before stop `lo` but before stop `hi`; halving ends within 32 steps.
            hi = last;
            while (hi - lo > 1u) {
                let mid = lo + (hi - lo) / 2u;
                if (is_before_stop(t, mid, upper_tie)) {
                    hi = mid;
                } else {
                    lo = mid;
                }
            }
            let p0 = stops[lo].pos_and_pad.x;
            let span = stops[hi].pos_and_pad.x - p0;
            if (span > 1e-6) {
                k = (t - p0) / span;
            }
        }
    }

    var c0 = stops[lo].color;
    var c1 = stops[hi].color;
    if (upper_tie) {
        c0 = clamp(c0, vec4<f32>(0.0), vec4<f32>(1.0));
        c1 = clamp(c1, vec4<f32>(0.0), vec4<f32>(1.0));
    }
    let color = c0 + (c1 - c0) * k;
    return premultiply(vec4<f32>(color.rgb, color.a * opacity));
}

// Mirrors Rust `rem_euclid(TAU) / TAU`, which yields 1.0 when a tiny negative angle rounds to TAU.
fn angular_param(d: vec2<f32>) -> f32 {
    if (d.x == 0.0 && d.y == 0.0) {
        return 0.0;
    }
    var angle = atan2(d.y, d.x);
    if (angle < 0.0) {
        angle = angle + TAU;
    }
    return angle / TAU;
}

fn quantize_unorm8(v: vec3<f32>) -> vec3<f32> {
    return floor(clamp(v, vec3<f32>(0.0), vec3<f32>(1.0)) * 255.0 + vec3<f32>(0.5)) / 255.0;
}

// `filters.rs::apply_image_filters` for one premultiplied texel, including its 8-bit rounding.
fn apply_image_filters(texel: vec4<f32>) -> vec4<f32> {
    if (texel.a <= 0.0) {
        return vec4<f32>(0.0);
    }
    let lo = vec4<f32>(-1.0);
    let hi = vec4<f32>(1.0);
    let f0 = clamp(u.filters0, vec4<f32>(-4.0, lo.xyz), vec4<f32>(4.0, hi.xyz));
    let f1 = clamp(u.filters1, lo, hi);
    let temperature = f0.w * 0.15;
    let tint = f1.x * 0.15;

    var c = quantize_unorm8(texel.rgb / texel.a) * exp2(f0.x);
    c = (c - vec3<f32>(0.5)) * (1.0 + f0.y) + vec3<f32>(0.5);
    let luma = dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
    c = vec3<f32>(luma) + (c - vec3<f32>(luma)) * (1.0 + f0.z);
    c = c + vec3<f32>(temperature, tint, -temperature);
    if (luma > 0.5) {
        c = c + vec3<f32>(f1.y * 0.25 * (luma - 0.5) * 2.0);
    } else {
        c = c + vec3<f32>(f1.z * 0.25 * (0.5 - luma) * 2.0);
    }
    return vec4<f32>(quantize_unorm8(quantize_unorm8(c) * texel.a), texel.a);
}

fn load_image_texel(coord: vec2<i32>, size: vec2<i32>, wrap: bool) -> vec4<f32> {
    let clamped = clamp(coord, vec2<i32>(0), size - vec2<i32>(1));
    let wrapped = ((coord % size) + size) % size;
    let texel = textureLoad(img_tex, select(clamped, wrapped, wrap), 0);
    if (has_flag(PAINT_FLAG_IMAGE_FILTERS)) {
        return apply_image_filters(texel);
    }
    return texel;
}

fn image_size() -> vec2<f32> {
    return max(u.size_params.xy, vec2<f32>(1.0));
}

// Unit image UV -> texels with Pad or Repeat.
fn image_position(uv: vec2<f32>) -> vec2<f32> {
    let size = image_size();
    let tiled = select(uv, uv - floor(uv), has_flag(PAINT_FLAG_REPEAT));
    // One texel of slack keeps the i32 conversion in range without changing any padded result.
    return clamp(tiled * size, vec2<f32>(-1.0), size + vec2<f32>(1.0));
}

fn sample_image_nearest(uv: vec2<f32>) -> vec4<f32> {
    return load_image_texel(vec2<i32>(floor(image_position(uv))), vec2<i32>(image_size()), false);
}

// Figma's reduced images: 16 nearest taps per output pixel, which is 4 per pixel of the 2x canvas.
fn sample_image_minified(center: vec2<f32>) -> vec4<f32> {
    let t0 = sample_image_nearest(paint_point(center + vec2<f32>(-0.125, -0.375)));
    let t1 = sample_image_nearest(paint_point(center + vec2<f32>(0.375, -0.125)));
    let t2 = sample_image_nearest(paint_point(center + vec2<f32>(-0.375, 0.125)));
    let t3 = sample_image_nearest(paint_point(center + vec2<f32>(0.125, 0.375)));
    return (t0 + t1 + t2 + t3) * 0.25;
}

// tiny-skia nearest/bilinear sampling with Pad or Repeat; filters run before interpolation.
fn sample_image(uv: vec2<f32>) -> vec4<f32> {
    if (has_flag(PAINT_FLAG_NEAREST)) {
        return sample_image_nearest(uv);
    }
    let dims = vec2<i32>(image_size());
    let wrap = has_flag(PAINT_FLAG_REPEAT);
    let xy = image_position(uv);
    let base = floor(xy - vec2<f32>(0.5));
    let w = xy - vec2<f32>(0.5) - base;
    let ij = vec2<i32>(base);
    let t00 = load_image_texel(ij, dims, wrap);
    let t10 = load_image_texel(ij + vec2<i32>(1, 0), dims, wrap);
    let t01 = load_image_texel(ij + vec2<i32>(0, 1), dims, wrap);
    let t11 = load_image_texel(ij + vec2<i32>(1, 1), dims, wrap);
    return mix(mix(t00, t10, w.x), mix(t01, t11, w.x), w.y);
}

fn eval_paint(center: vec2<f32>) -> vec4<f32> {
    let opacity = clamp(u.node_params.z, 0.0, 1.0);
    let kind = u.kind_params.x;
    if (kind == PAINT_KIND_SOLID) {
        return premultiply(vec4<f32>(u.color.rgb, u.color.a * opacity));
    }
    let p = paint_point(center);
    let d = p - vec2<f32>(0.5);
    var result = vec4<f32>(0.0);
    switch kind {
        case PAINT_KIND_LINEAR: {
            result = sample_stops(p.x, true, opacity);
        }
        case PAINT_KIND_RADIAL: {
            result = sample_stops(length(d) * 2.0, true, opacity);
        }
        case PAINT_KIND_ANGULAR: {
            result = sample_stops(angular_param(d), false, opacity);
        }
        case PAINT_KIND_DIAMOND: {
            result = sample_stops((abs(d.x) + abs(d.y)) * 2.0, false, opacity);
        }
        case PAINT_KIND_IMAGE: {
            if (has_flag(PAINT_FLAG_MINIFIED)) {
                result = sample_image_minified(center) * opacity;
            } else {
                result = sample_image(p) * opacity;
            }
        }
        default: {
        }
    }
    return result;
}

fn load_coverage(pos: vec2<f32>) -> f32 {
    return textureLoad(cov_tex, vec2<i32>(pos), 0).r;
}

// R16Float loads return y = 0, so one formula decodes both winding formats.
fn load_winding(pos: vec2<f32>, s: u32) -> f32 {
    let value = textureLoad(winding_msaa, vec2<i32>(pos), i32(s));
    return value.x + value.y * WINDING_RADIX;
}

// ---- End of shared paint evaluation. ----

@vertex
fn vs_cover(v: PosVertex) -> @invariant @builtin(position) vec4<f32> {
    return target_to_clip(v.pos, 0.0);
}

@fragment
fn fs_paint_src_over(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return eval_paint(pixel_center(pos.xy));
}

@fragment
fn fs_paint_mask_src_over(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return eval_paint(pixel_center(pos.xy)) * load_coverage(pos.xy);
}

@fragment
fn fs_paint_high_winding(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    if (abs(load_winding(pos.xy, s)) < 0.5) {
        discard;
    }
    return eval_paint(pixel_center(pos.xy));
}
