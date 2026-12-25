use super::FigmaRounding;
use super::blend::read_unit;
use crate::ir::ColorRgba;

pub(super) const STORE_LEVELS: u32 = 4096;

pub(super) const fn store_level(level: u32) -> u8 {
    let level = if level > STORE_LEVELS {
        STORE_LEVELS
    } else {
        level
    };
    ((level * 255 + 2047) >> 12) as u8
}

/// S1: the byte an RGBA8 target keeps for a shader value.
#[inline]
pub fn store(value: f32) -> u8 {
    let level = value * STORE_LEVELS as f32;
    store_level(level.clamp(0.0, STORE_LEVELS as f32) as u32)
}

/// S1 of a straight colour under a coverage, as premultiplied bytes; every channel is stored on its own, not multiplied with the stored alpha.
pub fn tinted(color: ColorRgba, coverage: u8) -> [u8; 4] {
    let [r, g, b, a] = [color.r, color.g, color.b, color.a].map(|v| v.clamp(0.0, 1.0));
    let covered = f32::from(coverage) / 255.0;
    [r * a, g * a, b * a, a].map(|channel| store(channel * covered))
}

/// Alphas from here on are 1 up to the rounding of the sums that make them.
const FULL_ALPHA: f32 = 1.0 - 1.0 / 4_194_304.0;

/// S9: a premultiplied colour under the dither offset `e` of its texel, which all four channels share; still to be stored.
///
/// An alpha of 1 stays: gold has no alpha of 254 in opaque gradients or shadows, while their colours and every lower alpha are dithered.
#[inline]
pub fn dithered(color: [f32; 4], offset: f32) -> [f32; 4] {
    let [red, green, blue, alpha] = color.map(|channel| (channel + offset).abs());
    let is_opaque = color[3] >= FULL_ALPHA;
    [red, green, blue, if is_opaque { 1.0 } else { alpha }]
}

/// S9 for an inner shadow blurred as a picture of the light, which is stored with the noise on it; the shadow is what the stored light leaves.
///
/// Read from Figma's cells `in-ell` in `SHA-inner` and `ci-*-b6` in `N10-casters`, all in opaque black.
pub fn under_light(ink: [f32; 4], light: f32, offset: f32) -> [f32; 4] {
    let stored = if light <= 0.0 {
        0
    } else if light >= FULL_ALPHA {
        255
    } else {
        store((light + offset).abs())
    };
    let shown = f32::from(255 - stored) / 255.0;
    ink.map(|channel| channel * shown)
}

/// The same for a shadow from the lattice: `rest` is the part of the light that is missing.
pub fn dithered_rest(ink: [f32; 4], rest: f32, offset: f32) -> [f32; 4] {
    let shown = if rest >= FULL_ALPHA {
        1.0
    } else {
        (rest - offset).abs()
    };
    ink.map(|channel| channel * shown)
}

/// S2: a stored premultiplied source over a premultiplied destination.
#[inline]
pub fn over(source: [u8; 4], destination: [u8; 4]) -> [u8; 4] {
    let transparency = 255 - u32::from(source[3]);
    std::array::from_fn(|channel| {
        let backdrop = (2 * u32::from(destination[channel]) * transparency + 255) / 510;
        saturate(u32::from(source[channel]) + backdrop)
    })
}

/// What a pixel of a luminance mask leaves: the brightness of the premultiplied colour, times the alpha once more.
///
/// It is the root of the weighed squares: right for all 3,404 colours of the photo in Figma's cell `ma-luminance-image`.
pub fn luminance(pixel: [u8; 4], rounding: FigmaRounding) -> u8 {
    let [r, g, b, a] = pixel.map(|channel| read_unit(channel, rounding));
    let squares = r * r * 0.299 + g * g * 0.587 + b * b * 0.114;
    store(squares.sqrt() * a)
}

/// A premultiplied layer under a mask value: S1 of the exact product.
pub fn masked(layer: [u8; 4], mask: u8) -> [u8; 4] {
    layer.map(|channel| store_level(u32::from(channel) * u32::from(mask) * STORE_LEVELS / 65_025))
}

/// S6: a premultiplied layer faded over its backdrop by a stored opacity.
pub fn fade(layer: [u8; 4], destination: [u8; 4], opacity: u8) -> [u8; 4] {
    let opacity = u32::from(opacity);
    let transparency = 65_025 - opacity * u32::from(layer[3]);
    std::array::from_fn(|channel| {
        let sum = 255 * u32::from(layer[channel]) * opacity
            + u32::from(destination[channel]) * transparency;
        saturate((2 * sum + 65_025) / 130_050)
    })
}

/// S6p: a layer that started with the pixels of its parent, faded over them by a stored opacity.
pub fn fade_seeded(layer: [u8; 4], parent: [u8; 4], opacity: u8) -> [u8; 4] {
    let opacity = u32::from(opacity);
    std::array::from_fn(|channel| {
        let sum =
            u32::from(layer[channel]) * opacity + u32::from(parent[channel]) * (255 - opacity);
        saturate((2 * sum + 255) / 510)
    })
}

pub(super) fn saturate(value: u32) -> u8 {
    value.min(255) as u8
}
