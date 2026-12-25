//! Which texel a sample reads that lies on an edge: the place that Figma's card interpolates over the quad of an image.
//!
//! Figma draws an image as a quad of two triangles in each tile of 512 canvas texels, once per pass, with
//! the vertices moved by the offset of the pass. The card turns the vertices of a triangle into a plane,
//! whose numbers it cuts to the 24 bits of an f32. So a sample on an edge ends a hair below it or not, by
//! tile, pass and triangle. This is that arithmetic in integers; no card takes part in it, and every one
//! gives the same picture. It gives all of 33,472 places that an RTX 4090 interpolated, and the 670 pixels
//! of the avatars in sds that such samples decide.
//!
//! The card looks 1 / area up in a table of its own. That is the nearest f32 where the odd part of the area
//! is short, as for nearly all those places. For other areas it can be one step beside it; this takes the
//! exact quotient, the nearest f32, all the same: a copy of the table would describe one maker of cards.

use std::cmp::Ordering;

use crate::raster::exact::curve::UNITS_PER_TEXEL;
use crate::raster::exact::{PASS_COUNT, SAMPLE_OFFSETS_SIXTEENTHS};

/// The sides of a tile of the canvas, in texels.
pub const TILE_TEXELS: i32 = 512;
const TILE_UNITS: i64 = TILE_TEXELS as i64 * UNITS;
const UNITS: i64 = UNITS_PER_TEXEL as i64;
/// `log2` of [`UNITS_PER_TEXEL`].
const UNIT_BITS: i32 = 8;
/// The card counts the samples of a triangle from a corner on a grid of 4 texels.
const ANCHOR_UNITS: i64 = 4 * UNITS;
const SIGNIFICANT_BITS: u32 = f32::MANTISSA_DIGITS;
/// Bits below the leading one with which the card adds the place of a vertex.
const SUM_BITS: i32 = 29;
/// Longest side in units; a larger node, twice as large as any canvas, does not need this.
const MAX_SIDE: i64 = 1 << 24;

/// `digits * 2^exponent`, exact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Real {
    digits: i128,
    exponent: i32,
}

/// How many bits the size of a number has.
fn bits(value: i128) -> i32 {
    value
        .unsigned_abs()
        .checked_ilog2()
        .map_or(0, |last| last as i32 + 1)
}

impl Real {
    const ZERO: Self = Self {
        digits: 0,
        exponent: 0,
    };

    fn is_one(self) -> bool {
        self.exponent <= 0 && self.digits == 1 << -self.exponent
    }

    /// The nearest f32 of a fraction with a positive denominator, halves to even.
    fn nearest(numerator: i128, denominator: i128) -> Self {
        if numerator == 0 {
            return Self::ZERO;
        }
        // One or two bits more than an f32 has, and one that says whether anything is left.
        let shift = SIGNIFICANT_BITS as i32 + 2 - (bits(numerator) - bits(denominator));
        let (numerator, denominator) = if shift >= 0 {
            (numerator << shift, denominator)
        } else {
            (numerator, denominator << -shift)
        };
        let (whole, rest) = (numerator.abs() / denominator, numerator.abs() % denominator);
        let digits = 2 * whole + i128::from(rest != 0);
        let cut = bits(digits) - SIGNIFICANT_BITS as i32;
        let half = 1 << (cut - 1);
        let kept = digits >> cut;
        let left = digits - (kept << cut);
        let is_up = left > half || (left == half && kept & 1 == 1);
        Self {
            digits: (kept + i128::from(is_up)) * numerator.signum(),
            exponent: cut - shift - 1,
        }
    }

    /// The power of two above the value.
    fn magnitude(self) -> i32 {
        bits(self.digits) + self.exponent
    }

    /// Cut towards 0 to whole multiples of `2^exponent`.
    fn aligned(self, exponent: i32) -> Self {
        let shift = self.exponent - exponent;
        let digits = if shift >= 0 {
            self.digits << shift
        } else {
            self.digits / (1_i128 << (-shift).min(126))
        };
        Self { digits, exponent }
    }

    /// Cut towards 0 to the bits of an f32.
    fn cut(self) -> Self {
        let exponent = self.magnitude() - SIGNIFICANT_BITS as i32;
        if self.digits == 0 || exponent <= self.exponent {
            return self;
        }
        self.aligned(exponent)
    }

    fn times(self, factor: i64) -> Self {
        Self {
            digits: self.digits * i128::from(factor),
            ..self
        }
    }

    /// The product as the multiplier of the card gives it, which adds a little for the digits that it leaves out.
    fn times_on_card(self, other: Self) -> Self {
        let [a, b] = [self, other].map(|v| v.aligned(v.magnitude() - SIGNIFICANT_BITS as i32));
        let product = a.digits * b.digits;
        Self {
            digits: product + (product.signum() << 20),
            exponent: a.exponent + b.exponent,
        }
        .cut()
    }

    fn minus(self, other: Self) -> Self {
        let exponent = self.exponent.min(other.exponent);
        Self {
            digits: self.aligned(exponent).digits - other.aligned(exponent).digits,
            exponent,
        }
    }

    /// In 1/2^64.
    fn fixed(self) -> i128 {
        self.aligned(-(u64::BITS as i32)).digits
    }
}

/// The quad of an upright image that is read texel by texel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CardQuad {
    /// Corner of the node on the canvas in 1/256 texel, and its sides from there.
    corner: [i64; 2],
    side: [i64; 2],
    /// Place on the image at the corner and at the end of each side.
    ends: [[Real; 2]; 2],
    /// Its growth per canvas texel.
    growth: [Real; 2],
}

/// [`CardQuad::starts`]: by pass, axis and triangle.
pub type TileStarts = [[[u64; 2]; 2]; PASS_COUNT];

#[derive(Debug, Clone, Copy)]
struct Vertex {
    at: [i64; 2],
    /// Whether it lies at the end of a side.
    is_end: [bool; 2],
}

impl CardQuad {
    /// `axes` are the corner and the side of the node per axis, in units, and `ends` the exact fractions there.
    pub(super) fn new(axes: [[i64; 2]; 2], ends: [[(i128, i128); 2]; 2]) -> Option<Self> {
        let side = axes.map(|[_, side]| side);
        if side.iter().any(|side| *side == 0 || side.abs() >= MAX_SIDE) {
            return None;
        }
        let ends = ends.map(|ends| ends.map(|(top, bottom)| Real::nearest(top, bottom)));
        let [width, height] = side.map(|side| i128::from(side.abs()));
        let per_area = Real::nearest(1 << (2 * UNIT_BITS), width * height);
        let growth = [0, 1].map(|axis: usize| {
            let other = side[1 - axis].abs();
            let per_side = Real {
                exponent: per_area.exponent - UNIT_BITS,
                ..per_area.times(other)
            };
            let per_side = per_side.cut();
            let [start, end] = ends[axis];
            let (start, end) = if side[axis] > 0 {
                (start, end)
            } else {
                (end, start)
            };
            if start.digits == 0 && end.is_one() {
                return per_side;
            }
            let reach = end.minus(start);
            let reach = if reach.exponent >= 0 {
                Real::nearest(reach.digits << reach.exponent, 1)
            } else {
                Real::nearest(reach.digits, 1 << -reach.exponent)
            };
            per_side.times_on_card(reach)
        });
        let is_fine = |growth: &Real| growth.exponent >= UNIT_BITS - u64::BITS as i32;
        growth.iter().all(is_fine).then_some(Self {
            corner: axes.map(|[corner, _]| corner),
            side,
            ends,
            growth,
        })
    }

    pub fn sides(&self) -> [i64; 2] {
        self.side
    }

    /// The growth of the place per 1/256 texel, in 1/2^64.
    pub(super) fn steps(&self) -> [u64; 2] {
        self.growth.map(|growth| {
            let per_unit = Real {
                exponent: growth.exponent - UNIT_BITS,
                ..growth
            };
            per_unit.fixed() as u64
        })
    }

    /// The triangle that holds a sample at `distance` units from the corner of the node: 0 beside its upper side, 1 below.
    ///
    /// They meet on the line from the corner to the opposite one. Like all left edges it belongs to what lies at its right.
    pub(super) fn triangle(&self, distance: [i64; 2]) -> usize {
        let [across, down] = [0, 1].map(|axis: usize| {
            i128::from(distance[axis].abs()) * i128::from(self.side[1 - axis].abs())
        });
        let is_first = match across.cmp(&down) {
            Ordering::Greater => true,
            Ordering::Equal => self.side[0] > 0,
            Ordering::Less => false,
        };
        usize::from(!is_first)
    }

    /// The place at the corner of the node, in 1/2^64, from which the samples of a tile are counted with [`Self::steps`].
    pub fn starts(&self, tile: [i32; 2]) -> TileStarts {
        let tile = tile.map(|index| i64::from(index) * TILE_UNITS);
        SAMPLE_OFFSETS_SIXTEENTHS.map(|offset| {
            let offset = offset.map(|part| i64::from(part) * (UNITS / 16));
            let vertex = |is_end: [bool; 2]| Vertex {
                at: [0, 1].map(|axis: usize| {
                    let end = if is_end[axis] { self.side[axis] } else { 0 };
                    self.corner[axis] + end + UNITS / 2 - offset[axis] - tile[axis]
                }),
                is_end,
            };
            let (first, last) = (vertex([false; 2]), vertex([true; 2]));
            let planes = [
                [first, vertex([true, false]), last],
                [first, last, vertex([false, true])],
            ]
            .map(|triangle| self.plane(triangle));
            [0, 1].map(|axis: usize| {
                planes.map(|(anchor, place)| {
                    // A sample at so many units from the corner lies that far from the middle of its texel.
                    let from_anchor =
                        self.corner[axis] - offset[axis] + UNITS / 2 - anchor[axis] - tile[axis];
                    let growth = self.growth[axis].times(from_anchor);
                    let grown = Real {
                        exponent: growth.exponent - UNIT_BITS,
                        ..growth
                    };
                    (place[axis].fixed() + grown.fixed()) as u64
                })
            })
        })
    }

    /// Where the card counts the samples of a triangle from, and the place there.
    fn plane(&self, triangle: [Vertex; 3]) -> ([i64; 2], [Real; 2]) {
        let [mut top, mut nearest] = [triangle[0]; 2];
        let order = |vertex: &Vertex| {
            let [x, y] = vertex.at;
            let [a, b] = vertex.at.map(|v| v.unsigned_abs().checked_ilog2());
            let is_outside = vertex.at.iter().any(|v| !(0..=TILE_UNITS).contains(v));
            (a.max(b), a.min(b), is_outside, y, x)
        };
        for vertex in triangle {
            if (vertex.at[1], vertex.at[0]) < (top.at[1], top.at[0]) {
                top = vertex;
            }
            if order(&vertex) < order(&nearest) {
                nearest = vertex;
            }
        }
        let anchor = top
            .at
            .map(|v| (v.div_euclid(ANCHOR_UNITS) * ANCHOR_UNITS).max(0));
        let place = [0, 1].map(|axis: usize| {
            let known = self.ends[axis][usize::from(nearest.is_end[axis])];
            let moved = self.growth[axis].times(nearest.at[axis] - anchor[axis]);
            let moved = Real {
                exponent: moved.exponent - UNIT_BITS,
                ..moved
            };
            if known.digits == 0 {
                return Real::ZERO.minus(moved).cut();
            }
            let magnitude = if moved.digits == 0 {
                known.magnitude()
            } else {
                known.magnitude().max(moved.magnitude())
            };
            known.minus(moved.aligned(magnitude - SUM_BITS)).cut()
        });
        (anchor, place)
    }
}

#[cfg(test)]
mod tests;
