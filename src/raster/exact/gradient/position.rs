//! The position `t` of a canvas point in the table, in f32 additions and multiplications.
//!
//! A radial position needs a square root, and cards round theirs differently. So the root is only
//! estimated, with Newton's method, and then corrected by comparing its square with the squared
//! distance in integers. The result is the exact root rounded down, whatever the estimate's last bits.
//! An angular position needs an arctangent, which every card computes in its own way. So it has steps of its own here.

use std::f32::consts::{FRAC_1_PI, FRAC_PI_2, PI, TAU};

use kurbo::{Affine, Vec2};

use super::super::paint_space::{NodeBox, PaintSpace};

/// `t = 1` in the units of [`GradientSpace::position`]: 1/256 of a table entry.
pub const POSITION_ONE: u32 = 1 << 18;

/// Below this square the position is 0.
const MIN_SQUARE: f32 = 1.0 / (1_u64 << 38) as f32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GradientShape {
    Linear,
    Radial,
    Angular,
    Diamond,
}

/// Maps canvas texels to a gradient, as the constants a shader reads.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GradientSpace {
    pub shape: GradientShape,
    /// Linear: `t` is the first coordinate. The others measure from the centre in radii: radial takes
    /// the length, diamond the sum of both distances, angular the turn from the first axis.
    pub space: PaintSpace,
}

impl GradientSpace {
    /// `None` when the node has no area on the canvas or a constant is not finite.
    pub fn new(
        shape: GradientShape,
        node_to_canvas: Affine,
        node_size: [f32; 2],
        paint: Affine,
    ) -> Option<Self> {
        let paint = match shape {
            GradientShape::Linear => paint,
            _ => paint.then_translate(Vec2::new(-0.5, -0.5)).then_scale(2.0),
        };
        let space = NodeBox::snapped(node_to_canvas, node_size).paint_space(paint);
        space.is_finite().then_some(Self { shape, space })
    }

    /// The same gradient for texels that are counted from `origin`.
    pub fn seen_from(self, origin: [i32; 2]) -> Self {
        Self {
            space: self.space.seen_from(origin),
            ..self
        }
    }

    /// `floor(t * POSITION_ONE + 1/2)` at a point in canvas texels, with `t` clamped to 0..1.
    pub fn position(&self, point: [f32; 2]) -> u32 {
        let [x, y] = self.space.at(point);
        let half_steps = match self.shape {
            GradientShape::Linear => half_steps(x),
            GradientShape::Radial => root_in_half_steps(x * x + y * y),
            GradientShape::Angular => half_steps(turn_of([x, y])),
            GradientShape::Diamond => half_steps(x.abs() + y.abs()),
        };
        half_steps.div_ceil(2)
    }
}

/// `(atan(sqrt(s)) / sqrt(s) - 1) / s` for `s` in 0..1 as a polynomial, from `s^0` on; the largest relative error is 3e-9.
const ATAN: [f32; 9] = [
    -0.333_333_02,
    0.199_985_74,
    -0.142_644_85,
    0.109_533_45,
    -0.084_065_914,
    0.058_008_1,
    -0.031_225_577,
    0.010_939_094,
    -0.001_798_884_8,
];
/// A point closer to the centre has no angle.
const MIN_DISTANCE: f32 = 1e-30;

/// The turn from the first axis, 0..1; `turn_of` of exact.wgsl has the same steps, each rounded on its own.
///
/// The steps matter, not only the angle: the rounded inverse, the fold at 45 degrees and the subtractions from the
/// rounded constants are those that a shader's `atan2` was seen to take, and Figma's pixels show them.
pub fn turn_of([x, y]: [f32; 2]) -> f32 {
    let (across, down) = (x.abs(), y.abs());
    let large = across.max(down);
    if large < MIN_DISTANCE {
        return 0.0;
    }
    let ratio = across.min(down) * (1.0 / large);
    let square = ratio * ratio;
    let series = ATAN.iter().rev().copied();
    let series = series
        .reduce(|sum, next| sum * square + next)
        .unwrap_or(0.0);
    let mut angle = ratio + ratio * square * series;
    if down > across {
        angle = FRAC_PI_2 - angle;
    }
    if x < 0.0 {
        angle = PI - angle;
    }
    if y < 0.0 {
        angle = TAU - angle;
    }
    angle * (0.5 * FRAC_1_PI)
}

/// `floor(2 * POSITION_ONE * t)` with `t` clamped to 0..1.
fn half_steps(t: f32) -> u32 {
    (t.clamp(0.0, 1.0) * (2 * POSITION_ONE) as f32) as u32
}

/// `floor(2 * POSITION_ONE * sqrt(square))`, at most `2 * POSITION_ONE`, without a square root.
fn root_in_half_steps(square: f32) -> u32 {
    if square >= 1.0 {
        return 2 * POSITION_ONE;
    }
    if square < MIN_SQUARE {
        return 0;
    }
    corrected_root(square, estimated_root(square))
}

/// Newton's method for `1 / sqrt`; it may be off by one, so fused products do no harm here.
fn estimated_root(square: f32) -> u32 {
    let mut inverse = f32::from_bits(0x5f37_59df - (square.to_bits() >> 1));
    for _ in 0..3 {
        inverse *= 1.5 - 0.5 * square * inverse * inverse;
    }
    (square * inverse * (2 * POSITION_ONE) as f32) as u32
}

/// The exact root from an estimate that is off by at most one.
fn corrected_root(square: f32, estimate: u32) -> u32 {
    let bits = square.to_bits();
    let (exponent, mantissa) = (bits >> 23, (bits & 0x007f_ffff) | 0x0080_0000);
    // The low 32 bits of floor(square * 2^38) are enough: the remainder is below 2^21.
    let scaled = if exponent >= 112 {
        mantissa << (exponent - 112)
    } else {
        mantissa >> (112 - exponent)
    };
    let remainder = scaled
        .wrapping_sub(estimate.wrapping_mul(estimate))
        .cast_signed();
    if remainder < 0 {
        estimate - 1
    } else {
        estimate + u32::from(remainder.unsigned_abs() > 2 * estimate)
    }
}

#[cfg(test)]
mod tests;
