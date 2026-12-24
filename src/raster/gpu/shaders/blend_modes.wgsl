// S2m: one source over one backdrop in any blend mode, with the steps of raster/exact/blend.rs; needs exact.wgsl.

// Ids from `pack.rs::blend_mode_id`; 0 (PassThrough) and 1 (Normal) are plain "over".
const BLEND_NORMAL: u32 = 1u;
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

const BLEND_BYTE_TO_UNIT: f32 = 0.003921568627451;

// The helpers take premultiplied colours and return `sa * da * B(cb, cs)`.

fn color_burn(s: f32, d: f32, sa: f32, da: f32) -> f32 {
    if d >= da {
        return unfused1(sa * da);
    }
    let distance = unfused1((da - d) * sa);
    if distance >= unfused1(s * da) {
        return 0.0;
    }
    return unfused1(sa * (da - div_exact(distance, s)));
}

fn color_dodge(s: f32, d: f32, sa: f32, da: f32) -> f32 {
    if d <= 0.0 {
        return 0.0;
    }
    let light = unfused1(d * sa);
    let room = sa - s;
    if light >= unfused1(room * da) {
        return unfused1(sa * da);
    }
    return unfused1(sa * div_exact(light, room));
}

fn hard_light(s: vec3<f32>, d: vec3<f32>, sa: f32, da: f32) -> vec3<f32> {
    let dark = 2.0 * unfused3(s * d);
    let rest = unfused3((vec3<f32>(da) - d) * (vec3<f32>(sa) - s));
    let light = vec3<f32>(unfused1(sa * da)) - 2.0 * rest;
    return select(light, dark, 2.0 * s <= vec3<f32>(sa));
}

fn soft_light(s: f32, d: f32, sa: f32, da: f32) -> f32 {
    var m = 1.0;
    if d < da {
        m = div_exact(d, da);
    }
    let bias = 2.0 * s - sa;
    if bias <= 0.0 {
        return unfused1(d * (sa + unfused1(bias * (1.0 - m))));
    }
    var delta = 0.0;
    if 4.0 * d <= da {
        delta = unfused1((unfused1((16.0 * m - 12.0) * m) + 3.0) * m);
    } else {
        delta = sqrt_exact(m) - m;
    }
    return unfused1(d * sa) + unfused1(unfused1(da * bias) * delta);
}

fn lum(c: vec3<f32>) -> f32 {
    let parts = unfused3(c * vec3<f32>(0.3, 0.59, 0.11));
    return (parts.r + parts.g) + parts.b;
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

// W3C ClipColor for colours up to `limit = sa * da`.
fn clip_color(c: vec3<f32>, limit: f32) -> vec3<f32> {
    let l = lum(c);
    let lo = min_channel(c);
    let hi = max_channel(c);
    var clipped = c;
    if lo < 0.0 && l > lo {
        clipped = vec3<f32>(l) + unfused3((clipped - vec3<f32>(l)) * div_exact(l, l - lo));
    }
    if hi > limit && hi > l {
        clipped = vec3<f32>(l) + unfused3((clipped - vec3<f32>(l)) * div_exact(limit - l, hi - l));
    }
    return clamp(clipped, vec3<f32>(0.0), vec3<f32>(limit));
}

fn set_lum(c: vec3<f32>, l: f32, limit: f32) -> vec3<f32> {
    return clip_color(c + vec3<f32>(l - lum(c)), limit);
}

// The scale of `c` does not matter.
fn set_sat(c: vec3<f32>, saturation: f32) -> vec3<f32> {
    let above = c - vec3<f32>(min_channel(c));
    let range = max_channel(above);
    if range <= 0.0 {
        return vec3<f32>(0.0);
    }
    let shares = vec3<f32>(
        div_exact(above.r, range),
        div_exact(above.g, range),
        div_exact(above.b, range),
    );
    return unfused3(shares * saturation);
}

// `sa * da * B(cb, cs)`: each mode has its formula here and in `blend_term` of raster/exact/blend.rs.
fn blend_term(mode: u32, s: vec3<f32>, d: vec3<f32>, sa: f32, da: f32) -> vec3<f32> {
    let sd = unfused3(s * da);
    let ds = unfused3(d * sa);
    let both = unfused1(sa * da);
    switch mode {
        case BLEND_DARKEN: {
            return min(sd, ds);
        }
        case BLEND_MULTIPLY: {
            return unfused3(s * d);
        }
        case BLEND_LINEAR_BURN: {
            return max((sd + ds) - vec3<f32>(both), vec3<f32>(0.0));
        }
        case BLEND_COLOR_BURN: {
            return vec3<f32>(
                color_burn(s.r, d.r, sa, da),
                color_burn(s.g, d.g, sa, da),
                color_burn(s.b, d.b, sa, da),
            );
        }
        case BLEND_LIGHTEN: {
            return max(sd, ds);
        }
        case BLEND_SCREEN: {
            return (sd + ds) - unfused3(s * d);
        }
        case BLEND_LINEAR_DODGE: {
            return min(sd + ds, vec3<f32>(both));
        }
        case BLEND_COLOR_DODGE: {
            return vec3<f32>(
                color_dodge(s.r, d.r, sa, da),
                color_dodge(s.g, d.g, sa, da),
                color_dodge(s.b, d.b, sa, da),
            );
        }
        case BLEND_OVERLAY: {
            return hard_light(d, s, da, sa);
        }
        case BLEND_SOFT_LIGHT: {
            return vec3<f32>(
                soft_light(s.r, d.r, sa, da),
                soft_light(s.g, d.g, sa, da),
                soft_light(s.b, d.b, sa, da),
            );
        }
        case BLEND_HARD_LIGHT: {
            return hard_light(s, d, sa, da);
        }
        case BLEND_DIFFERENCE: {
            return abs(sd - ds);
        }
        case BLEND_EXCLUSION: {
            return (sd + ds) - 2.0 * unfused3(s * d);
        }
        case BLEND_HUE: {
            return set_lum(set_sat(s, unfused1(sat(d) * sa)), unfused1(lum(d) * sa), both);
        }
        case BLEND_SATURATION: {
            return set_lum(set_sat(d, unfused1(sat(s) * da)), unfused1(lum(d) * sa), both);
        }
        case BLEND_COLOR: {
            return set_lum(sd, unfused1(lum(d) * sa), both);
        }
        case BLEND_LUMINOSITY: {
            return set_lum(ds, unfused1(lum(s) * da), both);
        }
        default: {
            return sd;
        }
    }
}

// Both colours are stored bytes; rgb may exceed alpha and stays that way.
fn blend(mode: u32, source: vec4<u32>, destination: vec4<u32>) -> vec4<u32> {
    if mode <= BLEND_NORMAL {
        return over(source, destination);
    }
    let s = units(source);
    let d = units(destination);
    var term = vec3<f32>(0.0);
    if source.a > 0u && destination.a > 0u {
        term = blend_term(mode, s.rgb, d.rgb, s.a, d.a);
    }
    let alone = unfused3(s.rgb * (1.0 - d.a)) + unfused3(d.rgb * (1.0 - s.a));
    return store(vec4<f32>(alone + term, s.a + unfused1(d.a * (1.0 - s.a))));
}

// What a target without fixed-function blending has to receive for an unstored source over a loaded backdrop texel.
fn blend_over_texel(mode: u32, source: vec4<f32>, backdrop: vec4<f32>) -> vec4<f32> {
    let destination = vec4<u32>(round(backdrop * 255.0));
    return vec4<f32>(blend(mode, store(source), destination)) * BLEND_BYTE_TO_UNIT;
}
