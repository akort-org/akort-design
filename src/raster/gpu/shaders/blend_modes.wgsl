// S2m: one source over one backdrop in any blend mode, with the steps and the evidence of raster/exact/blend.rs; needs exact.wgsl.

// Ids from `pack.rs::blend_mode_id`; 0 (PassThrough) and 1 (Normal) are plain "over".
// Added to the id of a mode in an export, whose draws read stored bytes as half floats.
const BLEND_HALF_FLOAT: u32 = 128u;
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

// The helpers take premultiplied colours and return `sa * da * B(cb, cs)`.

fn color_burn(s: f32, d: f32, sa: f32, da: f32) -> f32 {
    if d >= da {
        return unfused1(sa * da);
    }
    let distance = unfused1(unfused1(da - d) * sa);
    if distance >= unfused1(s * da) {
        return 0.0;
    }
    return unfused1(sa * unfused1(da - div_exact(distance, s)));
}

fn color_dodge(s: f32, d: f32, sa: f32, da: f32) -> f32 {
    if d <= 0.0 {
        return 0.0;
    }
    let light = unfused1(d * sa);
    let room = unfused1(sa - s);
    if light >= unfused1(room * da) {
        return unfused1(sa * da);
    }
    return unfused1(sa * div_exact(light, room));
}

fn hard_light(s: vec3<f32>, d: vec3<f32>, sa: f32, da: f32) -> vec3<f32> {
    let dark = 2.0 * unfused3(s * d);
    let rest = unfused3(unfused3(vec3<f32>(da) - d) * unfused3(vec3<f32>(sa) - s));
    let light = vec3<f32>(unfused1(sa * da)) - 2.0 * rest;
    return select(light, dark, 2.0 * s <= vec3<f32>(sa));
}

// Not known for backdrops below 0.6, see raster/exact/blend.rs.
fn soft_light(s: f32, d: f32, sa: f32, da: f32) -> f32 {
    var m = 1.0;
    if d < da {
        m = div_exact(d, da);
    }
    let bias = unfused1(2.0 * s - sa);
    if bias > 0.0 {
        return unfused1(d * unfused1(sa + unfused1(bias * unfused1(1.0 - m))));
    }
    let root = unfused1(unfused1(da * bias) * unfused1(sqrt_exact(m) - m));
    return max(unfused1(d * sa) + root, 0.0);
}

fn lum(c: vec3<f32>) -> f32 {
    let parts = unfused3(c * vec3<f32>(0.3, 0.59, 0.11));
    return unfused1(unfused1(parts.r + parts.g) + parts.b);
}

fn min_channel(c: vec3<f32>) -> f32 {
    return min(c.r, min(c.g, c.b));
}

fn max_channel(c: vec3<f32>) -> f32 {
    return max(c.r, max(c.g, c.b));
}

fn sat(c: vec3<f32>) -> f32 {
    return unfused1(max_channel(c) - min_channel(c));
}

// W3C ClipColor for colours up to `limit = sa * da`.
fn clip_color(c: vec3<f32>, limit: f32) -> vec3<f32> {
    let l = lum(c);
    let lo = min_channel(c);
    let hi = max_channel(c);
    var clipped = c;
    if lo < 0.0 && l > lo {
        let rest = unfused3(clipped - vec3<f32>(l));
        clipped = unfused3(vec3<f32>(l) + unfused3(rest * div_exact(l, l - lo)));
    }
    if hi > limit && hi > l {
        let rest = unfused3(clipped - vec3<f32>(l));
        clipped = unfused3(vec3<f32>(l) + unfused3(rest * div_exact(limit - l, hi - l)));
    }
    return clamp(clipped, vec3<f32>(0.0), vec3<f32>(limit));
}

fn set_lum(c: vec3<f32>, l: f32, limit: f32) -> vec3<f32> {
    return clip_color(unfused3(c + vec3<f32>(unfused1(l - lum(c)))), limit);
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
            // Below 0 where the mix of both sides is not: only the store ends the sum at 0.
            return unfused3(sd + ds) - vec3<f32>(both);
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

fn blends_on_card(mode: u32) -> bool {
    return mode <= BLEND_NORMAL || mode == BLEND_SCREEN || mode == BLEND_LINEAR_DODGE
        || mode == BLEND_EXCLUSION;
}

// The modes of `blends_on_card`, on stored bytes.
fn blend_on_card(mode: u32, s: vec4<u32>, d: vec4<u32>) -> vec4<u32> {
    let normal = over(s, d);
    var color = normal;
    switch mode {
        case BLEND_SCREEN: {
            color = s + (2u * d * (vec4<u32>(255u) - s) + vec4<u32>(255u)) / vec4<u32>(510u);
        }
        case BLEND_LINEAR_DODGE: {
            color = s + d;
        }
        case BLEND_EXCLUSION: {
            let parts = s * (vec4<u32>(255u) - d) + d * (vec4<u32>(255u) - s);
            color = (2u * parts + vec4<u32>(255u)) / vec4<u32>(510u);
        }
        default: {
        }
    }
    return vec4<u32>(min(color.rgb, vec3<u32>(255u)), normal.a);
}

// The other modes, on unstored colours.
fn blend_in_shader(mode: u32, s: vec4<f32>, d: vec4<f32>) -> vec4<u32> {
    var term = vec3<f32>(0.0);
    if s.a > 0.0 && d.a > 0.0 {
        term = unfused3(blend_term(mode, s.rgb, d.rgb, s.a, d.a));
    }
    let clear = unfused1(1.0 - s.a);
    let alone = unfused3(unfused3(s.rgb * unfused1(1.0 - d.a)) + unfused3(d.rgb * clear));
    return store(vec4<f32>(alone + term, s.a + unfused1(d.a * clear)));
}

// For fills and shadows. Both colours are stored bytes; rgb may exceed alpha and stays that way.
fn blend(id: u32, source: vec4<u32>, destination: vec4<u32>) -> vec4<u32> {
    let mode = id & (BLEND_HALF_FLOAT - 1u);
    if blends_on_card(mode) {
        return blend_on_card(mode, source, destination);
    }
    let is_half = (id & BLEND_HALF_FLOAT) != 0u;
    return blend_in_shader(mode, read_units(source, is_half), read_units(destination, is_half));
}

// S7 and S2m of a layer.
fn blend_layer(
    mode: u32,
    layer: vec4<u32>,
    opacity: f32,
    destination: vec4<u32>,
    is_half: bool,
) -> vec4<u32> {
    let source = unfused(read_units(layer, is_half) * opacity);
    if blends_on_card(mode) {
        return blend_on_card(mode, store(source), destination);
    }
    return blend_in_shader(mode, source, read_units(destination, is_half));
}

// What a target without fixed-function blending has to receive for an unstored source over a loaded backdrop texel.
fn blend_over_texel(id: u32, source: vec4<f32>, backdrop: vec4<f32>) -> vec4<f32> {
    let destination = vec4<u32>(round(backdrop * 255.0));
    return target_color(blend(id, store(source), destination));
}

// `exact::blend_atop`: premultiplied `source` blended SRC_ATOP over stored premultiplied `destination`.
fn blend_atop(id: u32, source: vec4<f32>, destination: vec4<u32>) -> vec4<u32> {
    if destination.a == 0u {
        return vec4<u32>(0u);
    }
    let sa = source.a;
    if sa <= 0.0 {
        return destination;
    }
    let mode = id & (BLEND_HALF_FLOAT - 1u);
    let is_half = (id & BLEND_HALF_FLOAT) != 0u;
    let d = read_units(destination, is_half);
    let s = source.rgb;
    var term = vec3<f32>(0.0);
    if mode <= BLEND_NORMAL {
        term = unfused3(s * d.a);
    } else if mode == BLEND_SCREEN {
        let sum = unfused3(unfused3(s * d.a) + unfused3(d.rgb * sa));
        term = unfused3(sum - unfused3(s * d.rgb));
    } else if mode == BLEND_LINEAR_DODGE {
        let sum = unfused3(unfused3(s * d.a) + unfused3(d.rgb * sa));
        term = min(sum, vec3<f32>(unfused1(sa * d.a)));
    } else if mode == BLEND_EXCLUSION {
        let sum = unfused3(unfused3(s * d.a) + unfused3(d.rgb * sa));
        term = unfused3(sum - 2.0 * unfused3(s * d.rgb));
    } else {
        term = unfused3(blend_term(mode, s, d.rgb, sa, d.a));
    }
    let clear = unfused1(1.0 - sa);
    let rgb = unfused3(unfused3(d.rgb * clear) + term);
    let out = store(vec4<f32>(rgb, 0.0));
    return vec4<u32>(out.rgb, destination.a);
}
