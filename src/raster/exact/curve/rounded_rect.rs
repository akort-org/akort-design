use super::arc::{Arc, fixed_radius};
use super::{Segment, UNITS_PER_TEXEL, snap, snap_point};
use crate::error::{DesignError, DesignResult};

/// Handle length of Figma's cubic quarter circles.
const KAPPA: f64 = 0.552_284_749_8;

/// What an outline is for: Figma draws the same corners differently.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RectUse {
    /// A fill or a clip.
    Area,
    /// The outer or inner edge of a stroke.
    StrokeRing,
}

/// A rectangle with rounded corners whose sides are parallel to the canvas; for a rotation or uneven scale, callers draw cubics.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RoundedRect {
    /// Left, top, right and bottom in canvas texels; a mirrored rectangle has them in reverse.
    pub edges: [f64; 4],
    /// Radii in canvas texels at (left, top), (right, top), (right, bottom) and (left, bottom), already limited by `clamp_corner_radii`.
    pub radii: [f64; 4],
    /// The same downwards; other than `radii` only for an ellipse, which is a rectangle without sides.
    pub radii_down: [f64; 4],
    /// Whether corner smoothing is above 0. A corner with room for it has an outline of its own.
    pub is_smoothed: bool,
    pub used_as: RectUse,
}

impl RoundedRect {
    /// The closed outline, clockwise on the screen from the top left: each corner, then the side after it.
    ///
    /// Corners are circles only for fills and clips with four equal radii and no smoothing. For these
    /// the edges are rounded to the grid but the radius is not. All others are cubics, whose points are rounded.
    pub fn outline(&self) -> DesignResult<[Segment; 8]> {
        let Self {
            edges: [mut left, mut top, mut right, mut bottom],
            mut radii,
            mut radii_down,
            ..
        } = *self;
        if !radii
            .iter()
            .chain(&radii_down)
            .all(|radius| radius.is_finite() && *radius >= 0.0)
        {
            return Err(DesignError::InvalidParams(format!(
                "corner radii {radii:?} and {radii_down:?} must be 0 or more"
            )));
        }
        for radius in radii.into_iter().chain(radii_down) {
            snap(radius)?;
        }
        if left > right {
            (left, right) = (right, left);
            for radii in [&mut radii, &mut radii_down] {
                *radii = [radii[1], radii[0], radii[3], radii[2]];
            }
        }
        if top > bottom {
            (top, bottom) = (bottom, top);
            for radii in [&mut radii, &mut radii_down] {
                *radii = [radii[3], radii[2], radii[1], radii[0]];
            }
        }
        let edges = [left, top, right, bottom];
        let is_circular = self.used_as == RectUse::Area
            && !self.is_smoothed
            && [radii, radii_down]
                .iter()
                .all(|radii| radii.iter().all(|radius| *radius == radii[0]));
        let corners = if is_circular {
            arcs(edges, [radii[0], radii_down[0]])?.map(Segment::Arc)
        } else {
            cubics(edges, radii, radii_down)?
        };
        let side =
            |index: usize| Segment::Line([corners[index].end(), corners[(index + 1) % 4].start()]);
        Ok(std::array::from_fn(|index| {
            if index % 2 == 0 {
                corners[index / 2]
            } else {
                side(index / 2)
            }
        }))
    }
}

fn arcs([left, top, right, bottom]: [f64; 4], radii: [f64; 2]) -> DesignResult<[Arc; 4]> {
    let halves = [right - left, bottom - top].map(|side| side / 2.0);
    let [across, down] = radii;
    let limited = if across == down {
        [across.min(halves[0].min(halves[1])); 2]
    } else {
        [across.min(halves[0]), down.min(halves[1])]
    };
    let radii = limited.map(|radius| radius * f64::from(UNITS_PER_TEXEL));
    let ([left, top], [right, bottom]) = (snap_point([left, top])?, snap_point([right, bottom])?);
    let whole = radii.map(|radius| radius.ceil() as i32);
    // Rounded sides can be too short for both arcs by a unit; then the second gets what the first leaves.
    let reaches = |axis: usize, low: i32, high: i32| {
        let first = whole[axis].min(high - low);
        [first, whole[axis].min(high - low - first)]
    };
    let [from_left, from_right] = reaches(0, left, right);
    let [from_top, from_bottom] = reaches(1, top, bottom);
    let radii = radii.map(fixed_radius);
    let arc = |points, is_left, is_top| Arc {
        points,
        radii,
        is_left,
        is_top,
    };
    Ok([
        arc(
            [[left, top + from_top], [left, top], [left + from_left, top]],
            true,
            true,
        ),
        arc(
            [
                [right - from_right, top],
                [right, top],
                [right, top + from_top],
            ],
            false,
            true,
        ),
        arc(
            [
                [right, bottom - from_bottom],
                [right, bottom],
                [right - from_right, bottom],
            ],
            false,
            false,
        ),
        arc(
            [
                [left + from_left, bottom],
                [left, bottom],
                [left, bottom - from_bottom],
            ],
            true,
            false,
        ),
    ])
}

fn cubics(
    [left, top, right, bottom]: [f64; 4],
    radii: [f64; 4],
    radii_down: [f64; 4],
) -> DesignResult<[Segment; 4]> {
    // The corner point, then the directions along the sides to the start and to the end.
    let corners = [
        ([left, top], [0.0, 1.0], [1.0, 0.0]),
        ([right, top], [-1.0, 0.0], [0.0, 1.0]),
        ([right, bottom], [0.0, -1.0], [-1.0, 0.0]),
        ([left, bottom], [1.0, 0.0], [0.0, -1.0]),
    ];
    let mut segments = [Segment::Line([[0; 2]; 2]); 4];
    for (index, ([x, y], to_start, to_end)) in corners.into_iter().enumerate() {
        let radii = [radii[index], radii_down[index]];
        let handle = 1.0 - KAPPA;
        let place = |[dx, dy]: [f64; 2], share: f64| {
            let [across, down] = radii.map(|radius| radius * share);
            [x + dx * across, y + dy * down]
        };
        let points = [
            place(to_start, 1.0),
            place(to_start, handle),
            place(to_end, handle),
            place(to_end, 1.0),
        ];
        // Whole powers of 2 between texels and the units of the node change no comparison of lengths in f32.
        let own = points.map(|[x, y]| [(x - left) as f32, (y - top) as f32]);
        segments[index] = Segment::of_cubic(points, own)?;
    }
    Ok(segments)
}
