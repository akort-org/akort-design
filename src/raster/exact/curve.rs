//! S13: which samples lie between a curve and its chord.
//!
//! Figma does not flatten curves. It draws a cubic with triangles over its control points, which are
//! placed in canvas texels and rounded to 1/256 texel ([`snap_point`]), and tests every sample against
//! the exact curve ([`Warped`]). We draw a curve as one chord of the triangle fan and add
//! [`CurveRow`]s for the area between chord and curve.
//!
//! The loop runs along the curve and back along the chord. Its winding is positive where it runs
//! counter-clockwise on the screen, as in a fan. A sample on the chord follows the top-left rule: a
//! left or top edge covers it. A sample on the curve lies outside: no row that ends at this branch of
//! the curve covers it. The corners of a [`RoundedRect`] can be true circles instead; a sample on such
//! a circle is inside.
//!
//! Chords are decided in integers. The places where a curve crosses a line of samples are f64, from
//! add, multiply, divide and square root only, so every platform finds the same rows. A sample within
//! f64 rounding of the curve counts as on it; that is below 1e-6 of a 1/256 texel for curves of up to
//! 4,096 texels.

use std::ops::Range;

use crate::error::{DesignError, DesignResult};

mod arc;
mod crossings;
mod prepare;
pub mod reference;
mod rounded_rect;
mod warped;

pub use arc::Arc;
pub use crossings::line_crossing;
pub use prepare::CurveArea;
pub use rounded_rect::{RectUse, RoundedRect};
pub use warped::{Warped, drawn_parts, part_of};

pub const UNITS_PER_TEXEL: i32 = 256;

/// Largest absolute coordinate in canvas texels, 64 times the longest canvas; it keeps chords in i64.
pub const MAX_COORDINATE_TEXELS: i32 = 1 << 21;

/// The most rows one curve needs per texel row.
pub const MAX_ROWS_PER_TEXEL_ROW: usize = 6;

const COORDINATE_LIMIT: &str = "MAX_CURVE_COORDINATE_TEXELS";

/// Points closer to the grid than this share of a unit are on it.
const QUANTA_PER_UNIT: f64 = 1024.0;

/// Figma draws the canvas in tiles of this many texels, each with clip coordinates of its own.
pub const TILE_TEXELS: f64 = 512.0;

/// A point in 1/256 texel of the canvas.
pub type GridPoint = [i32; 2];

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Segment {
    Line([GridPoint; 2]),
    Quad([GridPoint; 3]),
    /// A cubic through the grid points themselves.
    Cubic([GridPoint; 4]),
    Warped(Warped),
    Arc(Arc),
}

impl Segment {
    /// The points whose convex hull holds the segment.
    pub fn points(&self) -> &[GridPoint] {
        match self {
            Self::Line(points) => points,
            Self::Quad(points) => points,
            Self::Cubic(points) => points,
            Self::Warped(warped) => &warped.points,
            Self::Arc(arc) => &arc.points,
        }
    }

    pub fn start(&self) -> GridPoint {
        self.points()[0]
    }

    pub fn end(&self) -> GridPoint {
        let points = self.points();
        points[points.len() - 1]
    }
}

/// The texels that rows are cut to, as canvas positions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TexelWindow {
    columns: Range<i32>,
    rows: Range<i32>,
}

impl TexelWindow {
    pub fn new(columns: Range<i32>, rows: Range<i32>) -> DesignResult<Self> {
        for range in [&columns, &rows] {
            if range.start > range.end {
                return Err(DesignError::InvalidParams(format!(
                    "curve window {range:?} is out of order"
                )));
            }
            for edge in [range.start, range.end] {
                check_coordinate(u64::from(edge.unsigned_abs()))?;
            }
            let side = u64::from(range.end.abs_diff(range.start));
            if side > u64::from(u16::MAX) {
                return Err(DesignError::LimitExceeded {
                    limit: "MAX_CURVE_WINDOW_TEXELS",
                    actual: side,
                    max: u64::from(u16::MAX),
                });
            }
        }
        Ok(Self { columns, rows })
    }
}

/// Samples of one texel row that share one winding; positions count from the window's corner.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CurveRow {
    pub row: u16,
    /// 1 or -1.
    pub winding: i16,
    /// Sample `k` is covered in the texels `start[k]..end[k]`; both are 0 where it is not covered.
    pub start: [u16; 4],
    pub end: [u16; 4],
}

/// Rounds canvas texels to the grid with ties to even, by way of the f32 clip coordinates that Figma has.
pub fn snap_point(texels: [f64; 2]) -> DesignResult<GridPoint> {
    let [x, y] = texels;
    Ok([snap(x)?, snap(y)?])
}

fn snap(texels: f64) -> DesignResult<i32> {
    if !texels.is_finite() {
        return Err(DesignError::InvalidParams(format!(
            "curve coordinate {texels} is not finite"
        )));
    }
    // The cast saturates.
    check_coordinate(texels.abs().ceil() as u64)?;
    Ok(nearest_unit(texels) as i32)
}

/// The grid line next to a coordinate in texels, as whole units, by the rounding of [`snap_point`].
pub fn nearest_unit(texels: f64) -> f64 {
    let tile = (texels / TILE_TEXELS).floor() * TILE_TEXELS;
    let half = TILE_TEXELS / 2.0;
    // Two roundings: the place in the tile, then the step to its middle.
    let clip = (texels - tile) as f32 / half as f32 - 1.0;
    let units = (f64::from(clip) + 1.0) * half * f64::from(UNITS_PER_TEXEL);
    units.round_ties_even() + tile * f64::from(UNITS_PER_TEXEL)
}

fn check_coordinate(texels: u64) -> DesignResult<()> {
    let max = u64::from(MAX_COORDINATE_TEXELS.unsigned_abs());
    if texels > max {
        return Err(DesignError::LimitExceeded {
            limit: COORDINATE_LIMIT,
            actual: texels,
            max,
        });
    }
    Ok(())
}

fn check_points(points: &[GridPoint]) -> DesignResult<()> {
    let largest = points.iter().flatten().map(|v| v.unsigned_abs()).max();
    let units_per_texel = UNITS_PER_TEXEL.unsigned_abs();
    check_coordinate(u64::from(
        largest.unwrap_or_default().div_ceil(units_per_texel),
    ))
}

const _: () = assert!(size_of::<CurveRow>() == 20);
const _: () = assert!(2 * crate::limits::HARD_MAX_RENDER_EDGE <= u16::MAX as u32);
const _: () = assert!(64 * 2 * crate::limits::HARD_MAX_RENDER_EDGE == MAX_COORDINATE_TEXELS as u32);

#[cfg(test)]
mod tests;
