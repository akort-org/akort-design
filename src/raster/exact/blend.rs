//! S2m: a source over its backdrop in any blend mode; blend_modes.wgsl has the same steps.
//!
//! Figma lets the card blend Normal, Screen, Linear dodge and Exclusion, on the stored source. A shader
//! computes the other modes in f32, with one store, from bytes that an export reads as half floats. Measured on
//! Figma's exports of 34 layers, at opacities of 100 % and 40 %, and of 38 fills of a node, at 10 % to 100 %; nothing is known of Linear dodge and Linear burn over a translucent backdrop.

use super::FigmaRounding;
use super::store::{over, saturate, store};
use crate::ir::BlendMode;

type Rgb = [f32; 3];

fn channels(value: impl Fn(usize) -> f32) -> Rgb {
    std::array::from_fn(value)
}

/// Both colours are premultiplied bytes; rgb may exceed alpha and stays that way.
///
/// This is the rule of fills and shadows, whose source is stored in every mode. Layers follow [`blend_layer`].
#[inline]
pub fn blend(
    mode: BlendMode,
    source: [u8; 4],
    destination: [u8; 4],
    rounding: FigmaRounding,
) -> [u8; 4] {
    let unit = |bytes: [u8; 4]| bytes.map(|byte| read_unit(byte, rounding));
    blend_on_card(mode, source, destination)
        .unwrap_or_else(|| blend_in_shader(mode, unit(source), unit(destination)))
}

/// S7 and S2m: a premultiplied layer under its opacity over the pixels below it.
pub fn blend_layer(
    mode: BlendMode,
    layer: [u8; 4],
    opacity: f32,
    destination: [u8; 4],
    rounding: FigmaRounding,
) -> [u8; 4] {
    let source = layer.map(|byte| read_unit(byte, rounding) * opacity);
    blend_on_card(mode, source.map(store), destination).unwrap_or_else(|| {
        let below = destination.map(|byte| read_unit(byte, rounding));
        blend_in_shader(mode, source, below)
    })
}

/// Premultiplied `source` blended `SRC_ATOP` over stored premultiplied `destination` (preserving `destination[3]`).
pub fn blend_atop(
    mode: BlendMode,
    source: [f32; 4],
    destination: [u8; 4],
    rounding: FigmaRounding,
) -> [u8; 4] {
    if destination[3] == 0 {
        return [0; 4];
    }
    let sa = source[3];
    if sa <= 0.0 {
        return destination;
    }
    let [dr, dg, db, da] = destination.map(|byte| read_unit(byte, rounding));
    let (s, d) = ([source[0], source[1], source[2]], [dr, dg, db]);
    let term = atop_term(mode, s, d, sa, da);
    let clear = 1.0 - sa;
    let [r, g, b] = channels(|c| d[c] * clear + term[c]).map(store);
    [r, g, b, destination[3]]
}

fn atop_term(mode: BlendMode, s: Rgb, d: Rgb, sa: f32, da: f32) -> Rgb {
    match mode {
        BlendMode::PassThrough | BlendMode::Normal => s.map(|v| v * da),
        BlendMode::Screen => channels(|c| (s[c] * da + d[c] * sa) - s[c] * d[c]),
        BlendMode::LinearDodge => {
            let both = sa * da;
            channels(|c| (s[c] * da + d[c] * sa).min(both))
        }
        BlendMode::Exclusion => channels(|c| (s[c] * da + d[c] * sa) - 2.0 * (s[c] * d[c])),
        other => blend_term(other, s, d, sa, da),
    }
}

/// A stored byte as the next draw reads it: `byte / 255`, which is a half float in export mode.
pub(super) fn read_unit(byte: u8, rounding: FigmaRounding) -> f32 {
    let unit = f32::from(byte) / 255.0;
    match rounding {
        // None of these quotients is a tie or below the normal half floats.
        FigmaRounding::Export => f32::from_bits((unit.to_bits() + 0x1000) & !0x1fff),
        FigmaRounding::Plugin => unit,
    }
}

/// The modes with integer steps on stored bytes; `None` for the others.
#[inline]
fn blend_on_card(mode: BlendMode, source: [u8; 4], destination: [u8; 4]) -> Option<[u8; 4]> {
    let blended = |channel: fn(u32, u32) -> u32| {
        let [r, g, b, _] =
            std::array::from_fn(|c| saturate(channel(source[c].into(), destination[c].into())));
        [r, g, b, over(source, destination)[3]]
    };
    Some(match mode {
        BlendMode::PassThrough | BlendMode::Normal => over(source, destination),
        BlendMode::Screen => blended(|s, d| s + (2 * d * (255 - s) + 255) / 510),
        BlendMode::LinearDodge => blended(|s, d| s + d),
        BlendMode::Exclusion => blended(|s, d| (2 * (s * (255 - d) + d * (255 - s)) + 255) / 510),
        _ => return None,
    })
}

fn blend_in_shader(
    mode: BlendMode,
    [sr, sg, sb, sa]: [f32; 4],
    [dr, dg, db, da]: [f32; 4],
) -> [u8; 4] {
    let (s, d) = ([sr, sg, sb], [dr, dg, db]);
    let term = if sa > 0.0 && da > 0.0 {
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
        // The card blends these, see `blend_on_card`.
        BlendMode::PassThrough
        | BlendMode::Normal
        | BlendMode::Screen
        | BlendMode::LinearDodge
        | BlendMode::Exclusion => sd,
        BlendMode::Darken => channels(|c| sd[c].min(ds[c])),
        BlendMode::Multiply => channels(|c| s[c] * d[c]),
        // Below 0 where the mix of both sides is not: only the store ends the sum at 0.
        BlendMode::LinearBurn => channels(|c| (sd[c] + ds[c]) - both),
        BlendMode::ColorBurn => channels(|c| color_burn(s[c], d[c], sa, da)),
        BlendMode::Lighten => channels(|c| sd[c].max(ds[c])),
        BlendMode::ColorDodge => channels(|c| color_dodge(s[c], d[c], sa, da)),
        BlendMode::Overlay => channels(|c| hard_light(d[c], s[c], da, sa)),
        BlendMode::SoftLight => channels(|c| soft_light(s[c], d[c], sa, da)),
        BlendMode::HardLight => channels(|c| hard_light(s[c], d[c], sa, da)),
        BlendMode::Difference => channels(|c| (sd[c] - ds[c]).abs()),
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

/// The two halves of the W3C formula change places in Figma: a dark source takes the root.
///
/// Measured for backdrops above 0.6 only; W3C has a third case below 0.25, which is not known here.
fn soft_light(s: f32, d: f32, sa: f32, da: f32) -> f32 {
    let m = if d < da { d / da } else { 1.0 };
    let bias = 2.0 * s - sa;
    if bias > 0.0 {
        return d * (sa + bias * (1.0 - m));
    }
    (d * sa + da * bias * (m.sqrt() - m)).max(0.0)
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
