//! What the texture unit makes of a linear look-up; `linear_read` and `sampled` in exact.wgsl are the same.

use super::FigmaRounding;

/// The unit of half floats and of dithered colours.
pub(super) const STEP: f32 = 1.0 / 65_536.0;

/// What a linear sampler reads for `parts`, bytes that are weighed by 65,536 parts in all, in units.
///
/// The texture unit rounds to 16 bits, halves up; an export then keeps a half float of that.
pub fn sampled(parts: u32, mode: FigmaRounding) -> f32 {
    unit_color((parts * 257 + 0x8000) >> 16, mode)
}

/// A colour in 1/65535 that a texture unit read, in units.
pub fn unit_color(sampled: u32, mode: FigmaRounding) -> f32 {
    match mode {
        FigmaRounding::Export => half_float(sampled) as f32 * STEP,
        FigmaRounding::Plugin => unit_quotient(sampled),
    }
}

/// `f16(f32(sampled / 65535))` in 1/65536.
pub(super) fn half_float(sampled: u32) -> u32 {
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
