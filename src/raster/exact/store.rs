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

/// S2: a stored premultiplied source over a premultiplied destination.
pub fn over(source: [u8; 4], destination: [u8; 4]) -> [u8; 4] {
    let transparency = 255 - u32::from(source[3]);
    std::array::from_fn(|channel| {
        let backdrop = (2 * u32::from(destination[channel]) * transparency + 255) / 510;
        saturate(u32::from(source[channel]) + backdrop)
    })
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

/// A premultiplied colour without its transparency; nothing is known of one with alpha 0.
pub fn opaque(color: [u8; 4]) -> [u8; 4] {
    let alpha = u32::from(color[3]);
    if alpha == 0 {
        return color;
    }
    color.map(|channel| saturate((510 * u32::from(channel) + alpha) / (2 * alpha)))
}

pub(super) fn saturate(value: u32) -> u8 {
    value.min(255) as u8
}
