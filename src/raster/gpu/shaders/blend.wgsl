// Advanced blend shaders returning the full premultiplied composite; pipelines must not blend again.

struct PosVertex {
    @location(0) pos: vec2<f32>,
}

const PAINT_FLAG_MASK: u32 = 1u;
const PAINT_BLEND_SHIFT: u32 = 16u;
const PAINT_BLEND_MASK: u32 = 255u;

// Ids from `pack.rs::blend_mode_id`; 0 (PassThrough) and 1 (Normal) are SourceOver.
const BLEND_DARKEN: u32 = 2u;
const BLEND_MULTIPLY: u32 = 3u;
const BLEND_LINEAR_BURN: u32 = 4u;
const BLEND_COLOR_BURN: u32 = 5u;
const BLEND_LIGHTEN: u32 = 6u;
const BLEND_SCREEN: u32 = 7u;
const BLEND_LINEAR_DODGE: u32 = 8u;
const BLEND_COLOR_DODGE: u32 = 9u;
const BLEND_OVERLAY: u32 = 10u;
const BLEND_SOFT_LIGHT: u32 = 11u;
const BLEND_HARD_LIGHT: u32 = 12u;
const BLEND_DIFFERENCE: u32 = 13u;
const BLEND_EXCLUSION: u32 = 14u;
const BLEND_HUE: u32 = 15u;
const BLEND_SATURATION: u32 = 16u;
const BLEND_COLOR: u32 = 17u;
const BLEND_LUMINOSITY: u32 = 18u;

// Snapshots of the destination; neither may be the current render target.
@group(2) @binding(0) var backdrop_msaa: texture_multisampled_2d<f32>;
@group(2) @binding(1) var backdrop_1x: texture_2d<f32>;

// Blend helpers return `sa * da * B(cb, cs)`; premultiplied compares keep W3C edge cases exact.

fn color_burn(s: f32, d: f32, sa: f32, da: f32) -> f32 {
    if (d >= da) {
        return sa * da;
    }
    if (s <= 0.0) {
        return 0.0;
    }
    return sa * (da - min(da, (da - d) * sa / s));
}

fn color_dodge(s: f32, d: f32, sa: f32, da: f32) -> f32 {
    if (d <= 0.0) {
        return 0.0;
    }
    if (s >= sa) {
        return sa * da;
    }
    return sa * min(da, d * sa / (sa - s));
}

fn hard_light(s: vec3<f32>, d: vec3<f32>, sa: f32, da: f32) -> vec3<f32> {
    let light = vec3<f32>(sa * da) - 2.0 * (vec3<f32>(da) - d) * (vec3<f32>(sa) - s);
    return select(light, 2.0 * s * d, 2.0 * s <= vec3<f32>(sa));
}

fn soft_light(s: f32, d: f32, sa: f32, da: f32) -> f32 {
    if (da <= 0.0) {
        return 0.0;
    }
    let m = d / da;
    let bias = 2.0 * s - sa;
    if (bias <= 0.0) {
        return d * (sa + bias * (1.0 - m));
    }
    var delta = sqrt(m) - m;
    if (4.0 * d <= da) {
        delta = ((16.0 * m - 12.0) * m + 3.0) * m;
    }
    return d * sa + da * bias * delta;
}

fn lum(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.3, 0.59, 0.11));
}

fn min_channel(c: vec3<f32>) -> f32 {
    return min(c.r, min(c.g, c.b));
}

fn max_channel(c: vec3<f32>) -> f32 {
    return max(c.r, max(c.g, c.b));
}

fn sat(c: vec3<f32>) -> f32 {
    return max_channel(c) - min_channel(c);
}

// W3C ClipColor scaled to `limit = sa * da`; tiny-skia 0.12 wrongly skips the low clip.
fn clip_color(c: vec3<f32>, limit: f32) -> vec3<f32> {
    let l = lum(c);
    let lo = min_channel(c);
    let hi = max_channel(c);
    let gray = vec3<f32>(l);
    var clipped = c;
    if (lo < 0.0 && l > lo) {
        clipped = gray + (clipped - gray) * l / (l - lo);
    }
    if (hi > limit && hi > l) {
        clipped = gray + (clipped - gray) * (limit - l) / (hi - l);
    }
    return clamp(clipped, vec3<f32>(0.0), vec3<f32>(limit));
}

fn set_lum(c: vec3<f32>, l: f32, limit: f32) -> vec3<f32> {
    return clip_color(c + vec3<f32>(l - lum(c)), limit);
}

fn set_sat(c: vec3<f32>, s: f32) -> vec3<f32> {
    let lo = min_channel(c);
    let range = max_channel(c) - lo;
    if (range <= 0.0) {
        return vec3<f32>(0.0);
    }
    return (c - vec3<f32>(lo)) * s / range;
}

fn blend_term(mode: u32, s: vec3<f32>, d: vec3<f32>, sa: f32, da: f32) -> vec3<f32> {
    let sd = s * da;
    let ds = d * sa;
    let both = sa * da;
    var term = sd;
    switch mode {
        case BLEND_DARKEN: {
            term = min(sd, ds);
        }
        case BLEND_MULTIPLY: {
            term = s * d;
        }
        case BLEND_LINEAR_BURN: {
            term = max(sd + ds - vec3<f32>(both), vec3<f32>(0.0));
        }
        case BLEND_COLOR_BURN: {
            term = vec3<f32>(
                color_burn(s.r, d.r, sa, da),
                color_burn(s.g, d.g, sa, da),
                color_burn(s.b, d.b, sa, da),
            );
        }
        case BLEND_LIGHTEN: {
            term = max(sd, ds);
        }
        case BLEND_SCREEN: {
            term = sd + ds - s * d;
        }
        case BLEND_LINEAR_DODGE: {
            term = min(sd + ds, vec3<f32>(both));
        }
        case BLEND_COLOR_DODGE: {
            term = vec3<f32>(
                color_dodge(s.r, d.r, sa, da),
                color_dodge(s.g, d.g, sa, da),
                color_dodge(s.b, d.b, sa, da),
            );
        }
        case BLEND_OVERLAY: {
            term = hard_light(d, s, da, sa);
        }
        case BLEND_SOFT_LIGHT: {
            term = vec3<f32>(
                soft_light(s.r, d.r, sa, da),
                soft_light(s.g, d.g, sa, da),
                soft_light(s.b, d.b, sa, da),
            );
        }
        case BLEND_HARD_LIGHT: {
            term = hard_light(s, d, sa, da);
        }
        case BLEND_DIFFERENCE: {
            term = abs(sd - ds);
        }
        case BLEND_EXCLUSION: {
            term = sd + ds - 2.0 * s * d;
        }
        case BLEND_HUE: {
            term = set_lum(set_sat(s * sa, sat(d) * sa), lum(d) * sa, both);
        }
        case BLEND_SATURATION: {
            term = set_lum(set_sat(ds, sat(s) * da), lum(d) * sa, both);
        }
        case BLEND_COLOR: {
            term = set_lum(sd, lum(d) * sa, both);
        }
        case BLEND_LUMINOSITY: {
            term = set_lum(ds, lum(s) * da, both);
        }
        default: {
        }
    }
    return term;
}

// W3C compositing: co = (1 - da) * s + (1 - sa) * d + sa * da * B(cb, cs).
fn composite(src: vec4<f32>, dst: vec4<f32>) -> vec4<f32> {
    if (src.a <= 0.0) {
        return dst;
    }
    let mode = (u.kind_params.w >> PAINT_BLEND_SHIFT) & PAINT_BLEND_MASK;
    let alpha = src.a + dst.a * (1.0 - src.a);
    let rgb = src.rgb * (1.0 - dst.a) + dst.rgb * (1.0 - src.a)
        + blend_term(mode, src.rgb, dst.rgb, src.a, dst.a);
    return vec4<f32>(clamp(rgb, vec3<f32>(0.0), vec3<f32>(alpha)), alpha);
}

fn blend_paint_msaa(pos: vec2<f32>, s: u32) -> vec4<f32> {
    var src = eval_paint(pixel_center(pos));
    if (has_flag(PAINT_FLAG_MASK)) {
        src = src * load_coverage(pos);
    }
    return composite(src, textureLoad(backdrop_msaa, vec2<i32>(pos), i32(s)));
}

@vertex
fn vs_cover(v: PosVertex) -> @invariant @builtin(position) vec4<f32> {
    return target_to_clip(v.pos, 0.0);
}

@fragment
fn fs_paint_blend_msaa(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    return blend_paint_msaa(pos.xy, s);
}

@fragment
fn fs_paint_blend_high_winding(
    @builtin(position) pos: vec4<f32>,
    @builtin(sample_index) s: u32,
) -> @location(0) vec4<f32> {
    if (abs(load_winding(pos.xy, s)) < 0.5) {
        discard;
    }
    return blend_paint_msaa(pos.xy, s);
}

// `img_tex` holds a premultiplied layer aligned with the target; paint_params.x is its opacity.
@fragment
fn fs_composite_blend_1x(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let coord = vec2<i32>(pos.xy);
    let src = textureLoad(img_tex, coord, 0) * clamp(u.paint_params.x, 0.0, 1.0);
    return composite(src, textureLoad(backdrop_1x, coord, 0));
}
