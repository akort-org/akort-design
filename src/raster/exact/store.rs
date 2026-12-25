use crate::ir::ColorRgba;
use crate::ir::backend::FigmaRounding;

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
pub fn dithered(color: [f32; 4], offset: f32) -> [f32; 4] {
    let [red, green, blue, alpha] = color.map(|channel| (channel + offset).abs());
    let is_opaque = color[3] >= FULL_ALPHA;
    [red, green, blue, if is_opaque { 1.0 } else { alpha }]
}

/// S9 for an inner shadow blurred as a picture: `rest` is the part of the light that is missing, and the noise lies on that light.
pub fn dithered_rest(ink: [f32; 4], rest: f32, offset: f32) -> [f32; 4] {
    let shown = if rest >= FULL_ALPHA {
        1.0
    } else {
        (rest - offset).abs()
    };
    ink.map(|channel| channel * shown)
}

/// One over 255 bytes of 65,536 parts; the shaders have the same digits.
const PART_TO_UNIT: f32 = 5.983_839e-8;

/// What a linear sampler reads for `parts`, bytes that are weighed by 65,536 parts in all, in units.
///
/// An export reads its pictures in half floats, ties to even. Those below 2^-14 have fewer digits, which no store can tell.
pub fn sampled(parts: u32, mode: FigmaRounding) -> f32 {
    let value = parts as f32 * PART_TO_UNIT;
    match mode {
        FigmaRounding::Plugin => value,
        FigmaRounding::Export => {
            let bits = value.to_bits();
            f32::from_bits((bits + 0xfff + (bits >> 13 & 1)) & !0x1fff)
        }
    }
}

/// S2: a stored premultiplied source over a premultiplied destination.
pub fn over(source: [u8; 4], destination: [u8; 4]) -> [u8; 4] {
    let transparency = 255 - u32::from(source[3]);
    std::array::from_fn(|channel| {
        let backdrop = (2 * u32::from(destination[channel]) * transparency + 255) / 510;
        saturate(u32::from(source[channel]) + backdrop)
    })
}

/// What a pixel of a luminance mask leaves: the luminance of the premultiplied colour, times the alpha once more.
pub fn luminance(pixel: [u8; 4]) -> u8 {
    let [r, g, b, a] = pixel.map(|channel| f32::from(channel) / 255.0);
    let luma = r * 0.2126 + g * 0.7152 + b * 0.0722;
    (luma * a * 255.0).clamp(0.0, 255.0).ceil() as u8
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
