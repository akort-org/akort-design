// Paint evaluation of paint.wgsl and blend.wgsl; it stands in front of both.

// Byte layouts frozen by `pack.rs`.
struct PaintUniform {
    color: vec4<f32>,
    paint_ts_row0: vec4<f32>,
    paint_ts_row1: vec4<f32>,
    paint_params: vec4<f32>,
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
const PAINT_FLAG_HALF_FLOAT: u32 = 256u;

const TEXEL_TO_STEPS: f32 = 256.0;
const STEP_TO_TEXELS: f32 = 0.00390625;

// `raster/exact/gradient`: t = 1 in 1/256 of a table entry.
const POSITION_ONE: u32 = 262144u;
const TABLE_END: u32 = 1023u;
const DITHER_FACTOR: u32 = 257u;
const TAU: f32 = 6.2831855;
const WINDING_RADIX: f32 = 1024.0;

@group(0) @binding(0) var<uniform> u: PaintUniform;
@group(0) @binding(1) var<storage, read> gradient_table: array<vec2<u32>, 1024>;
@group(0) @binding(2) var noise_tile: texture_2d<u32>;

@group(1) @binding(0) var img_tex: texture_2d<f32>;
// Declared for the frozen layout only: images use textureLoad for CPU-exact weights and filters.
@group(1) @binding(1) var img_sampler: sampler;
@group(1) @binding(2) var cov_tex: texture_2d<f32>;
@group(1) @binding(3) var winding_msaa: texture_multisampled_2d<f32>;

// Must stay identical in stencil.wgsl and paint_eval.wgsl so @invariant positions agree.
fn target_to_clip(p: vec2<f32>, z: f32) -> vec4<f32> {
    let viewport = u.size_params.zw;
    return vec4<f32>(p.x / viewport.x * 2.0 - 1.0, 1.0 - p.y / viewport.y * 2.0, z, 1.0);
}

fn has_flag(flag: u32) -> bool {
    return (u.kind_params.w & flag) != 0u;
}

// All samples of a pixel evaluate an image at its center.
fn pixel_center(pos: vec2<f32>) -> vec2<f32> {
    return floor(pos) + vec2<f32>(0.5);
}

// The canvas texel under a fragment, for `noise_at(noise_tile, ..)`.
fn canvas_texel(pos: vec2<f32>) -> vec2<i32> {
    return vec2<i32>(floor(pos)) + vec2<i32>(u.paint_params.yz);
}

fn premultiply(color: vec4<f32>) -> vec4<f32> {
    let c = clamp(color, vec4<f32>(0.0), vec4<f32>(1.0));
    return vec4<f32>(c.rgb * c.a, c.a);
}

// `PaintSpace::at`: a point of the target as unit image UV, or in the space of `GradientSpace`.
fn paint_point(point: vec2<f32>) -> vec2<f32> {
    // Whole numbers, so every target that shows a texel of the canvas gets the same distance.
    let steps = point * TEXEL_TO_STEPS - vec2<f32>(u.paint_ts_row0.w, u.paint_ts_row1.w);
    let from_corner = (steps * STEP_TO_TEXELS).xyxy;
    let products = unfused(vec4<f32>(u.paint_ts_row0.xy, u.paint_ts_row1.xy) * from_corner);
    return (products.xz + products.yw) + vec2<f32>(u.paint_ts_row0.z, u.paint_ts_row1.z);
}

// `floor(2 * POSITION_ONE * t)`.
fn half_steps(t: f32) -> u32 {
    return u32(clamp(t, 0.0, 1.0) * 524288.0);
}

// `root_in_half_steps`: the integer correction hides the last bits of the estimate.
fn root_in_half_steps(square: f32) -> u32 {
    if (square >= 1.0) {
        return 2u * POSITION_ONE;
    }
    if (square < 3.637978807091713e-12) {
        return 0u;
    }
    let bits = bitcast<u32>(square);
    var inverse = bitcast<f32>(0x5f3759dfu - (bits >> 1u));
    for (var i = 0u; i < 3u; i++) {
        inverse = inverse * (1.5 - unfused1(0.5 * square * inverse * inverse));
    }
    let estimate = u32(square * inverse * 524288.0);

    let exponent = bits >> 23u;
    let mantissa = (bits & 0x7fffffu) | 0x800000u;
    var scaled = 0u;
    if (exponent >= 112u) {
        scaled = mantissa << (exponent - 112u);
    } else {
        scaled = mantissa >> (112u - exponent);
    }
    let remainder = bitcast<i32>(scaled - estimate * estimate);
    if (remainder < 0) {
        return estimate - 1u;
    }
    return estimate + u32(u32(remainder) > 2u * estimate);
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

// `GradientSpace::position` at a point of the target.
fn gradient_position(point: vec2<f32>) -> u32 {
    let p = paint_point(point);
    var steps = 0u;
    switch u.kind_params.x {
        case PAINT_KIND_LINEAR: {
            steps = half_steps(p.x);
        }
        case PAINT_KIND_RADIAL: {
            steps = root_in_half_steps(unfused1(p.x * p.x) + unfused1(p.y * p.y));
        }
        case PAINT_KIND_ANGULAR: {
            steps = half_steps(angular_param(p));
        }
        default: {
            steps = half_steps(abs(p.x) + abs(p.y));
        }
    }
    return (steps + 1u) >> 1u;
}

fn gradient_entry(index: u32) -> vec4<u32> {
    let entry = gradient_table[index];
    return vec4<u32>(entry.x & 0xffffu, entry.x >> 16u, entry.y & 0xffffu, entry.y >> 16u);
}

// `GradientTable::sample`: the filtered colour in 1/65535.
fn sample_gradient(position: u32) -> vec4<u32> {
    let shifted = min(position, POSITION_ONE) + 128u;
    let next = shifted >> 8u;
    let weight = shifted & 255u;
    // `GRADIENT_READS` in replay_draw/paint.rs charges these two and the noise.
    let near = gradient_entry(max(next, 1u) - 1u);
    let far = gradient_entry(min(next, TABLE_END));
    let low_from_far = u32(weight >= 128u);
    let high = (near >> vec4<u32>(8u)) * (255u - weight + low_from_far)
        + (far >> vec4<u32>(8u)) * (weight - low_from_far);
    let low = select(near, far, low_from_far == 1u) & vec4<u32>(255u);
    return ((high + low) * 257u + 128u) >> vec4<u32>(8u);
}

// `f16(f32(sampled / 65535))` in 1/65536.
fn half_float(sampled: vec4<u32>) -> vec4<u32> {
    let is_tie = sampled == vec4<u32>(65455u) | sampled == vec4<u32>(65519u);
    let value = sampled + vec4<u32>(is_tie);
    let shift = firstLeadingBit(max(value, vec4<u32>(1024u))) - vec4<u32>(10u);
    return ((value + ((vec4<u32>(1u) << shift) >> vec4<u32>(1u))) >> shift) << shift;
}

// `f32(sampled / 65535)`; every product is exact.
fn unit_quotient(sampled: vec4<u32>) -> vec4<f32> {
    let first = unfused(vec4<f32>(sampled) * 1.52587890625e-5);
    let second = unfused(first * 1.52587890625e-5);
    let third = unfused(second * 1.52587890625e-5);
    return first + (second + third);
}

// The bytes of `floor(4096 * |color + (2n - 1) * 257 / 65536|)` for a colour in 1/65536.
fn dithered_store(color: vec4<u32>, noise: u32) -> vec4<u32> {
    let dither = noise * DITHER_FACTOR;
    let steps = vec4<i32>(color + vec4<u32>(dither >> 19u)) - vec4<i32>(i32(DITHER_FACTOR));
    let rest = u32((dither & 0x7ffffu) != 0u);
    let below = (vec4<u32>(abs(steps)) - vec4<u32>(rest)) >> vec4<u32>(4u);
    let above = vec4<u32>(abs(steps)) >> vec4<u32>(4u);
    let level = min(select(above, below, steps < vec4<i32>(0)), vec4<u32>(4096u));
    return (level * 255u + vec4<u32>(2047u)) >> vec4<u32>(12u);
}

// `dithered_texel`; Figma stores every gradient before it blends it.
fn gradient_paint(pos: vec2<f32>, point: vec2<f32>) -> vec4<u32> {
    let sampled = sample_gradient(gradient_position(point));
    let opacity = paint_opacity();
    let is_half = has_flag(PAINT_FLAG_HALF_FLOAT);
    let noise = noise_at(noise_tile, canvas_texel(pos));
    var color = vec4<f32>(0.0);
    if (is_half) {
        let half = half_float(sampled);
        if (opacity >= 1.0) {
            return select(dithered_store(half, noise.units), vec4<u32>(0u), sampled.a == 0u);
        }
        color = vec4<f32>(half) * 1.52587890625e-5;
    } else {
        color = unit_quotient(sampled);
    }
    color = unfused(color * opacity);
    if (color.a <= 0.0) {
        return vec4<u32>(0u);
    }
    return store(abs(color + vec4<f32>(noise.offset)));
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

fn paint_opacity() -> f32 {
    return clamp(u.paint_params.x, 0.0, 1.0);
}

fn solid_paint() -> vec4<f32> {
    return premultiply(vec4<f32>(u.color.rgb, u.color.a * paint_opacity()));
}

fn image_paint(center: vec2<f32>) -> vec4<f32> {
    if (has_flag(PAINT_FLAG_MINIFIED)) {
        return sample_image_minified(center) * paint_opacity();
    }
    return sample_image(paint_point(center)) * paint_opacity();
}

// The paint of sample `s` of the fragment at `pos`.
fn eval_paint(pos: vec2<f32>, s: u32) -> vec4<f32> {
    switch u.kind_params.x {
        case PAINT_KIND_SOLID: {
            return solid_paint();
        }
        case PAINT_KIND_IMAGE: {
            return image_paint(pixel_center(pos));
        }
        default: {
            return target_color(gradient_paint(pos, floor(pos) + sample_offset(s)));
        }
    }
}

fn load_coverage(pos: vec2<f32>) -> f32 {
    return textureLoad(cov_tex, vec2<i32>(pos), 0).r;
}

// R16Float loads return y = 0, so one formula decodes both winding formats.
fn load_winding(pos: vec2<f32>, s: u32) -> f32 {
    let value = textureLoad(winding_msaa, vec2<i32>(pos), i32(s));
    return value.x + value.y * WINDING_RADIX;
}
