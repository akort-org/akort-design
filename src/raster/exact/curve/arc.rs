//! The corners of rounded rectangles, which Figma draws as true circles in some places.

use super::crossings::sample_x;
use super::{GridPoint, UNITS_PER_TEXEL};

/// One unit in the steps that radii count in; every f32 radius of at least `2^-14` texel is exact.
pub(super) const RADIUS_ONE: i64 = 1 << 30;

/// A quarter of a circle, or of an ellipse whose axes are parallel to the canvas, that touches two sides of a rectangle, made by [`super::RoundedRect::outline`].
///
/// The sides are on the grid; radius and centre are not. Crossings are f64 from basic operations and a
/// square root, the same on every platform. A sample exactly on the circle is inside.
/// Where the circle meets a side, the side's top-left rule decides; no export has been checked there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Arc {
    /// Start, the rectangle's corner, end; both ends are the first grid points past the arc.
    pub(super) points: [GridPoint; 3],
    /// Half axes across and down.
    pub(super) radii: [i64; 2],
    pub(super) is_left: bool,
    pub(super) is_top: bool,
}

/// `units` must be within the coordinate range.
pub(super) fn fixed_radius(units: f64) -> i64 {
    (units * RADIUS_ONE as f64).round() as i64
}

impl Arc {
    /// The first texel whose sample is right of the arc; `y` is between its ends.
    pub(super) fn first_texel(&self, y: i32, pass: usize) -> i64 {
        let [start, [side, level], end] = self.points;
        let reach = i64::from((start[0] - side).abs() + (end[0] - side).abs());
        let inset = self.inset(i64::from((y - level).abs()));
        let side = i64::from(side);
        let edge = if self.is_left {
            side + inset.min(reach)
        } else if inset == 0 {
            // The right side excludes its samples.
            side
        } else {
            // The circle includes its samples, but beyond `reach` the opposite corner takes over.
            side - (inset - 1).min(reach)
        };
        let per_texel = i64::from(UNITS_PER_TEXEL);
        (edge - i64::from(sample_x(pass)) + per_texel - 1).div_euclid(per_texel)
    }

    /// Whether the opposite corner has taken a part, so that the arc can lie on both sides of its chord.
    pub(super) fn is_shortened(&self) -> bool {
        let [start, corner, end] = self.points;
        let reach = |axis: usize| (start[axis] + end[axis] - 2 * corner[axis]).abs();
        [0, 1]
            .into_iter()
            .any(|axis| i64::from(reach(axis)) * RADIUS_ONE < self.radii[axis])
    }

    /// The smallest whole distance from the upright side that is inside, at a distance from the level side.
    ///
    /// A sample can only be on the circle if the radius is on the grid, and then f64 finds the exact root.
    fn inset(&self, from_level: i64) -> i64 {
        let [across, down] = self.radii.map(|radius| radius as f64 / RADIUS_ONE as f64);
        let level = from_level as f64;
        if level >= down {
            return 0;
        }
        // The factor of a circle is exactly 1.
        let stretch = across / down;
        (across - (level * (2.0 * down - level)).sqrt() * stretch).ceil() as i64
    }
}
