//! The position `t` of a canvas point in the table, in f32 additions and multiplications.
//!
//! A radial position needs a square root, and cards round theirs differently. So the root is only
//! estimated, with Newton's method, and then corrected by comparing its square with the squared
//! distance in integers. The result is the exact root rounded down, whatever the estimate's last bits.

use crate::ir::Transform2D;

/// `t = 1` in the units of [`GradientSpace::position`]: 1/256 of a table entry.
pub const POSITION_ONE: u32 = 1 << 18;

/// Parts of a canvas texel to which a card snaps the corners of a shape.
const SNAP_STEPS: f64 = 256.0;

/// Off-diagonal terms below this count as an unrotated node, as in the measured rule.
const UNROTATED_BELOW: f64 = 1e-9;

/// The smallest node side the renderers divide by.
const MIN_NODE_SIDE: f32 = 1e-4;

/// Below this square the position is 0.
const MIN_SQUARE: f32 = 1.0 / (1_u64 << 38) as f32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GradientShape {
    Linear,
    Radial,
}

/// Maps canvas texels to a gradient, as the constants a shader reads.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GradientSpace {
    pub shape: GradientShape,
    /// The node's corner in canvas texels, snapped unless the node is rotated.
    pub origin: [f32; 2],
    /// Factors of x and y from the origin, and an offset. Linear: `t` is row 0. Radial: its length.
    pub rows: [[f32; 3]; 2],
}

impl GradientSpace {
    /// `None` when the node has no area on the canvas or a constant is not finite.
    pub fn new(
        shape: GradientShape,
        node_to_canvas: Transform2D,
        node_size: [f32; 2],
        paint: Transform2D,
    ) -> Option<Self> {
        let (origin, [[ax, bx], [ay, by]]) = node_edges(node_to_canvas, node_size);
        let determinant = ax * by - bx * ay;
        let inverse = [
            [by / determinant, -bx / determinant],
            [-ay / determinant, ax / determinant],
        ];
        // Radial rows measure from the centre in radii.
        let (scale, center) = match shape {
            GradientShape::Linear => (1.0, 0.0),
            GradientShape::Radial => (2.0, 0.5),
        };
        let row = |[u, v, offset]: [f32; 3]| {
            let (u, v, offset) = (f64::from(u), f64::from(v), f64::from(offset));
            [
                scale * (u * inverse[0][0] + v * inverse[1][0]),
                scale * (u * inverse[0][1] + v * inverse[1][1]),
                scale * (offset - center),
            ]
            .map(|constant| constant as f32)
        };
        let space = Self {
            shape,
            origin: origin.map(|corner| corner as f32),
            rows: [
                row([paint.m00, paint.m01, paint.m02]),
                row([paint.m10, paint.m11, paint.m12]),
            ],
        };
        let mut constants = space.origin.iter().chain(space.rows.iter().flatten());
        constants.all(|c| c.is_finite()).then_some(space)
    }

    /// `floor(t * POSITION_ONE + 1/2)` at a point in canvas texels, with `t` clamped to 0..1.
    pub fn position(&self, point: [f32; 2]) -> u32 {
        let from_origin = [point[0] - self.origin[0], point[1] - self.origin[1]];
        let along = |[x, y, offset]: [f32; 3]| (x * from_origin[0] + y * from_origin[1]) + offset;
        let half_steps = match self.shape {
            GradientShape::Linear => {
                (along(self.rows[0]).clamp(0.0, 1.0) * (2 * POSITION_ONE) as f32) as u32
            }
            GradientShape::Radial => {
                let (x, y) = (along(self.rows[0]), along(self.rows[1]));
                root_in_half_steps(x * x + y * y)
            }
        };
        half_steps.div_ceil(2)
    }
}

/// The node's corner on the canvas, and its two sides from there as columns.
fn node_edges(node_to_canvas: Transform2D, node_size: [f32; 2]) -> ([f64; 2], [[f64; 2]; 2]) {
    let ts = node_to_canvas;
    let [width, height] = node_size.map(|side| f64::from(side.max(MIN_NODE_SIDE)));
    let (x, y) = (f64::from(ts.m02), f64::from(ts.m12));
    let (right, down) = (f64::from(ts.m00) * width, f64::from(ts.m11) * height);
    let (skew_x, skew_y) = (f64::from(ts.m01), f64::from(ts.m10));
    if skew_x.abs() + skew_y.abs() >= UNROTATED_BELOW {
        let sides = [[right, skew_x * height], [skew_y * width, down]];
        return ([x, y], sides);
    }
    let sides = [[snapped_side(x, right), 0.0], [0.0, snapped_side(y, down)]];
    ([snap(x), snap(y)], sides)
}

fn snap(coordinate: f64) -> f64 {
    (coordinate * SNAP_STEPS + 0.5).floor() / SNAP_STEPS
}

/// A side between snapped ends; one that would vanish, such as the height of a line, stays as it is.
fn snapped_side(start: f64, side: f64) -> f64 {
    let snapped = snap(start + side) - snap(start);
    if snapped == 0.0 { side } else { snapped }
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
