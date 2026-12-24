//! S11: the colour of gradients, from the paint's stops to the stored texel.
//!
//! A paint becomes a table of 1,024 premultiplied colours with two bytes per channel. Figma reads it
//! with one filtered sample, which NVIDIA cards compute with 8-bit weights; here that is integer
//! arithmetic. We measured the rule on Figma's own exports: 0 to 3 wrong pixels per test file.
//!
//! [`GradientSpace::position`] finds the place in the table, [`GradientTable::sample`] reads it and
//! [`dithered_texel`] stores the texel. A shader repeats these three with the same bits on every card:
//! they use integers and single f32 additions and multiplications. No product may be fused with a
//! following addition unless it is exact, so a shader wraps the others in `unfused`.
//!
//! Nobody has measured the positions of angular and diamond gradients yet. Paint opacity below 1 is
//! measured for [`FigmaRounding::Plugin`] only.

mod position;

pub use position::{GradientShape, GradientSpace, POSITION_ONE};

use sha2::{Digest as _, Sha256};

use super::FigmaRounding;
use super::noise::{DITHER_FACTOR, NOISE_ONE};
use super::store::{dithered, store, store_level};
use crate::ir::ColorRgba;

pub const TABLE_ENTRIES: usize = 1024;

const LAST_ENTRY: u32 = TABLE_ENTRIES as u32 - 1;
const HALF_ENTRY: u32 = POSITION_ONE / TABLE_ENTRIES as u32 / 2;

/// A sampled alpha of 1.
const OPAQUE: u32 = 65_535;

/// The unit of sampled and dithered colours.
const STEP: f32 = 1.0 / 65_536.0;

/// Fraction bits of `257 * n` in units of 1/65536.
const DITHER_FRACTION_BITS: u32 = NOISE_ONE.ilog2() - 1;
const DITHER_FRACTION_ONE: u32 = 1 << DITHER_FRACTION_BITS;

/// The factor from `2n - 1` in units of [`NOISE_ONE`] to a dither offset; exact.
const DITHER_UNIT: f32 = DITHER_FACTOR as f32 * STEP / NOISE_ONE as f32;

/// Premultiplied 16-bit colours at `i / 1023`, without the paint's opacity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GradientTable {
    entries: Vec<[u16; 4]>,
}

impl GradientTable {
    /// Length of [`Self::to_storage_bytes`].
    pub const STORAGE_BYTES: usize = TABLE_ENTRIES * size_of::<[u16; 4]>();

    /// Memory that [`Self::new`] uses for so many stops, the table included.
    pub const fn build_bytes(stops: usize) -> usize {
        stops
            .saturating_mul(size_of::<Stop>())
            .saturating_add(Self::STORAGE_BYTES)
    }

    /// The table of straight colours at their positions; `None` without stops, which paint nothing.
    pub fn new(
        shape: GradientShape,
        stops: impl IntoIterator<Item = (f32, ColorRgba)>,
    ) -> Option<Self> {
        let mut stops = sorted_stops(stops);
        if shape == GradientShape::Angular {
            close_circle(&mut stops);
        }
        let (first, last) = (stops.first()?, stops.last()?);
        let entries = (0..TABLE_ENTRIES)
            .map(|index| {
                let t = index as f64 / f64::from(LAST_ENTRY);
                let next = stops.partition_point(|stop| stop.position <= t);
                premultiplied_u16(match (next.checked_sub(1), stops.get(next)) {
                    (None, _) => first.color,
                    (_, None) => last.color,
                    (Some(previous), Some(next)) => stops[previous].mix(next, t),
                })
            })
            .collect();
        Some(Self { entries })
    }

    /// Names the table of these stops, for a cache.
    pub fn key(
        shape: GradientShape,
        stops: impl IntoIterator<Item = (f32, ColorRgba)>,
    ) -> [u8; 32] {
        let mut digest = Sha256::new();
        digest.update([u8::from(shape == GradientShape::Angular)]);
        for (position, color) in stops {
            for value in [position, color.r, color.g, color.b, color.a] {
                digest.update(value.to_le_bytes());
            }
        }
        digest.finalize().into()
    }

    /// The table as WGSL `array<vec2<u32>, 1024>`, each entry `(r | g << 16, b | a << 16)`.
    pub fn to_storage_bytes(&self) -> Vec<u8> {
        let channels = self.entries.iter().flatten();
        channels.flat_map(|channel| channel.to_le_bytes()).collect()
    }

    /// The filtered colour in 1/65535 at a position in 1/[`POSITION_ONE`].
    pub fn sample(&self, position: u32) -> [u32; 4] {
        let shifted = position.min(POSITION_ONE) + HALF_ENTRY;
        let (next, weight) = (shifted / (2 * HALF_ENTRY), shifted % (2 * HALF_ENTRY));
        let near = self.entries[next.saturating_sub(1) as usize];
        let far = self.entries[next.min(LAST_ENTRY) as usize];
        std::array::from_fn(|channel| filter(near[channel].into(), far[channel].into(), weight))
    }
}

struct Stop {
    position: f64,
    color: [f64; 4],
}

impl Stop {
    fn mix(&self, next: &Self, t: f64) -> [f64; 4] {
        let span = next.position - self.position;
        std::array::from_fn(|channel| {
            let slope = (next.color[channel] - self.color[channel]) / span;
            slope * (t - self.position) + self.color[channel]
        })
    }
}

/// Stops as the renderers order them: clamped to 0..1, and equal positions keep their order.
fn sorted_stops(stops: impl IntoIterator<Item = (f32, ColorRgba)>) -> Vec<Stop> {
    let mut stops: Vec<Stop> = stops
        .into_iter()
        .map(|(position, color)| Stop {
            // The display list also moves a position that is not finite to 0.
            position: if position.is_finite() {
                f64::from(position.clamp(0.0, 1.0))
            } else {
                0.0
            },
            color: [color.r, color.g, color.b, color.a]
                .map(|channel| f64::from(channel.clamp(0.0, 1.0))),
        })
        .collect();
    stops.sort_by(|a, b| a.position.total_cmp(&b.position));
    stops
}

/// Repeats the last stop one turn before the first and the first one turn after the last: between them the colour
/// runs on around the circle. Stops at both 0 and 1 leave nothing between them.
fn close_circle(stops: &mut Vec<Stop>) {
    let turned = |stop: &Stop, turn: f64| Stop {
        position: stop.position + turn,
        color: stop.color,
    };
    let (Some(first), Some(last)) = (stops.first(), stops.last()) else {
        return;
    };
    if last.position - first.position < 1.0 {
        let (before, after) = (turned(last, -1.0), turned(first, 1.0));
        stops.insert(0, before);
        stops.push(after);
    }
}

fn premultiplied_u16([red, green, blue, alpha]: [f64; 4]) -> [u16; 4] {
    [red * alpha, green * alpha, blue * alpha, alpha]
        .map(|channel| (channel * 65_535.0 + 0.5).floor() as u16)
}

/// One linear sample 1/256 of the way from a row of high bytes to a row of low bytes.
fn filter(near: u32, far: u32, weight: u32) -> u32 {
    let low_from_far = u32::from(weight >= 128);
    let sum = (near >> 8) * (255 - weight + low_from_far)
        + (far >> 8) * (weight - low_from_far)
        + (near & 255) * (1 - low_from_far)
        + (far & 255) * low_from_far;
    (sum * 257 + 128) >> 8
}

/// The stored premultiplied texel of a sampled colour; `noise` is `NoiseTile::units_at` its texel.
/// An opaque colour keeps its alpha, as in [`dithered`].
pub fn dithered_texel(sampled: [u32; 4], opacity: f32, noise: u32, mode: FigmaRounding) -> [u8; 4] {
    if mode == FigmaRounding::Export && opacity >= 1.0 {
        let stored = |channel| store_level(dithered_level(half_float(channel), noise));
        return match sampled {
            [.., 0] => [0; 4],
            [red, green, blue, OPAQUE] => {
                let [red, green, blue] = [red, green, blue].map(stored);
                [red, green, blue, 255]
            }
            color => color.map(stored),
        };
    }
    let color = sampled.map(|channel| unit_color(channel, mode) * opacity);
    if color[3] <= 0.0 {
        return [0; 4];
    }
    // S9: the sum is rounded to f32, unlike the one above.
    let offset = dither_offset(noise);
    dithered(color, offset).map(store)
}

fn unit_color(sampled: u32, mode: FigmaRounding) -> f32 {
    match mode {
        FigmaRounding::Export => half_float(sampled) as f32 * STEP,
        FigmaRounding::Plugin => unit_quotient(sampled),
    }
}

/// `NoiseTile::at` for a texel with this noise.
fn dither_offset(noise: u32) -> f32 {
    (2.0 * noise as f32 - NOISE_ONE as f32) * DITHER_UNIT
}

/// `f16(f32(sampled / 65535))` in 1/65536.
fn half_float(sampled: u32) -> u32 {
    // As an f32 these two quotients lie on a tie, which goes up.
    let sampled = sampled + u32::from(sampled == 65_455 || sampled == 65_519);
    let unit = 1 << (sampled.max(1024).ilog2() - 10);
    (sampled + unit / 2) / unit * unit
}

/// `f32(sampled / 65535)` from exact products, as the first terms of the series in 1/65536.
fn unit_quotient(sampled: u32) -> f32 {
    let first = sampled as f32 * STEP;
    let second = sampled as f32 * (STEP * STEP);
    let third = sampled as f32 * (STEP * STEP * STEP);
    first + (second + third)
}

/// `floor(4096 * |color + (2n - 1) * 257 / 65536|)` for a colour in 1/65536, without rounding.
fn dithered_level(color: u32, noise: u32) -> u32 {
    let dither = noise * DITHER_FACTOR;
    let steps = (color + (dither >> DITHER_FRACTION_BITS)).cast_signed() - DITHER_FACTOR as i32;
    if steps >= 0 {
        return steps.unsigned_abs() >> 4;
    }
    let is_whole = dither.is_multiple_of(DITHER_FRACTION_ONE);
    (steps.unsigned_abs() - u32::from(!is_whole)) >> 4
}

#[cfg(test)]
mod tests;
