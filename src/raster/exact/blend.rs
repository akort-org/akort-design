//! S2m: a stored source over its backdrop in any blend mode, in f32 with one store; blend_modes.wgsl has the same steps.

use super::store::{over, store};
use crate::ir::BlendMode;

type Rgb = [f32; 3];

fn channels(value: impl Fn(usize) -> f32) -> Rgb {
    std::array::from_fn(value)
}

/// Both colours are premultiplied bytes; rgb may exceed alpha and stays that way.
pub fn blend(mode: BlendMode, source: [u8; 4], destination: [u8; 4]) -> [u8; 4] {
    if matches!(mode, BlendMode::PassThrough | BlendMode::Normal) {
        return over(source, destination);
    }
    let unit = |bytes: [u8; 4]| bytes.map(|byte| f32::from(byte) / 255.0);
    let ([sr, sg, sb, sa], [dr, dg, db, da]) = (unit(source), unit(destination));
    let (s, d) = ([sr, sg, sb], [dr, dg, db]);
    let term = if source[3] > 0 && destination[3] > 0 {
        blend_term(mode, s, d, sa, da)
    } else {
        [0.0; 3]
    };
    let [r, g, b] = channels(|c| (s[c] * (1.0 - da) + d[c] * (1.0 - sa)) + term[c]);
    [r, g, b, sa + da * (1.0 - sa)].map(store)
}

/// `sa * da * B(cb, cs)` of premultiplied colours: the one place with a mode's formula, next to `blend_term` of blend_modes.wgsl.
fn blend_term(mode: BlendMode, s: Rgb, d: Rgb, sa: f32, da: f32) -> Rgb {
    let (sd, ds, both) = (s.map(|v| v * da), d.map(|v| v * sa), sa * da);
    match mode {
        BlendMode::PassThrough | BlendMode::Normal => sd,
        BlendMode::Darken => channels(|c| sd[c].min(ds[c])),
        BlendMode::Multiply => channels(|c| s[c] * d[c]),
        BlendMode::LinearBurn => channels(|c| ((sd[c] + ds[c]) - both).max(0.0)),
        BlendMode::ColorBurn => channels(|c| color_burn(s[c], d[c], sa, da)),
        BlendMode::Lighten => channels(|c| sd[c].max(ds[c])),
        BlendMode::Screen => channels(|c| (sd[c] + ds[c]) - s[c] * d[c]),
        BlendMode::LinearDodge => channels(|c| (sd[c] + ds[c]).min(both)),
        BlendMode::ColorDodge => channels(|c| color_dodge(s[c], d[c], sa, da)),
        BlendMode::Overlay => channels(|c| hard_light(d[c], s[c], da, sa)),
        BlendMode::SoftLight => channels(|c| soft_light(s[c], d[c], sa, da)),
        BlendMode::HardLight => channels(|c| hard_light(s[c], d[c], sa, da)),
        BlendMode::Difference => channels(|c| (sd[c] - ds[c]).abs()),
        BlendMode::Exclusion => channels(|c| (sd[c] + ds[c]) - 2.0 * (s[c] * d[c])),
        BlendMode::Hue => set_lum(set_sat(s, sat(d) * sa), lum(d) * sa, both),
        BlendMode::Saturation => set_lum(set_sat(d, sat(s) * da), lum(d) * sa, both),
        BlendMode::Color => set_lum(sd, lum(d) * sa, both),
        BlendMode::Luminosity => set_lum(ds, lum(s) * da, both),
    }
}

fn color_burn(s: f32, d: f32, sa: f32, da: f32) -> f32 {
    let distance = (da - d) * sa;
    if d >= da {
        sa * da
    } else if distance >= s * da {
        0.0
    } else {
        sa * (da - distance / s)
    }
}

fn color_dodge(s: f32, d: f32, sa: f32, da: f32) -> f32 {
    let (light, room) = (d * sa, sa - s);
    if d <= 0.0 {
        0.0
    } else if light >= room * da {
        sa * da
    } else {
        sa * (light / room)
    }
}

fn hard_light(s: f32, d: f32, sa: f32, da: f32) -> f32 {
    if 2.0 * s <= sa {
        2.0 * (s * d)
    } else {
        sa * da - 2.0 * ((da - d) * (sa - s))
    }
}

fn soft_light(s: f32, d: f32, sa: f32, da: f32) -> f32 {
    let m = if d < da { d / da } else { 1.0 };
    let bias = 2.0 * s - sa;
    if bias <= 0.0 {
        return d * (sa + bias * (1.0 - m));
    }
    let delta = if 4.0 * d <= da {
        ((16.0 * m - 12.0) * m + 3.0) * m
    } else {
        m.sqrt() - m
    };
    d * sa + da * bias * delta
}

fn lum([r, g, b]: Rgb) -> f32 {
    r * 0.3 + g * 0.59 + b * 0.11
}

fn min_channel([r, g, b]: Rgb) -> f32 {
    r.min(g.min(b))
}

fn max_channel([r, g, b]: Rgb) -> f32 {
    r.max(g.max(b))
}

fn sat(color: Rgb) -> f32 {
    max_channel(color) - min_channel(color)
}

/// W3C `ClipColor` for colours up to `limit = sa * da`.
fn clip_color(color: Rgb, limit: f32) -> Rgb {
    let (l, lo, hi) = (lum(color), min_channel(color), max_channel(color));
    let towards_gray = |color: Rgb, share: f32| color.map(|v| l + (v - l) * share);
    let mut clipped = color;
    if lo < 0.0 && l > lo {
        clipped = towards_gray(clipped, l.max(0.0) / (l - lo));
    }
    if hi > limit && hi > l {
        clipped = towards_gray(clipped, (limit - l).max(0.0) / (hi - l));
    }
    clipped.map(|v| v.clamp(0.0, limit))
}

fn set_lum(color: Rgb, l: f32, limit: f32) -> Rgb {
    let shift = l - lum(color);
    clip_color(color.map(|v| v + shift), limit)
}

/// The scale of `color` does not matter.
fn set_sat(color: Rgb, saturation: f32) -> Rgb {
    let lo = min_channel(color);
    let above = color.map(|v| v - lo);
    let range = max_channel(above);
    if range <= 0.0 {
        return [0.0; 3];
    }
    above.map(|v| v / range * saturation)
}

#[cfg(test)]
mod tests;
