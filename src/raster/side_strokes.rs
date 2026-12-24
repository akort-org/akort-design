//! Strokes of a box whose sides have weights of their own.
use kurbo::{Affine, BezPath, Point, Vec2};
use tiny_skia::{Path, PathBuilder, PathSegment};

use super::boolean_outline::{BooleanShape, outline_of, skia_path};
use super::build_rounded_rect_path;
use super::paint::dashes_of;
use crate::error::DesignResult;
use crate::ir::{BooleanOp, CornerRadii, StrokeAlign, StrokeWeights};
use crate::limits::RequestMemoryBudget;

/// A box, and how each of its sides is stroked.
pub(crate) struct SideStrokes<'a> {
    pub(crate) size: [f32; 2],
    pub(crate) radii: CornerRadii,
    pub(crate) smoothing: f32,
    pub(crate) weights: StrokeWeights,
    pub(crate) align: StrokeAlign,
    pub(crate) dashes: &'a [f32],
}

impl SideStrokes<'_> {
    /// The area of all sides, `None` when there is none, or why it was not found.
    ///
    /// Figma draws every side as a straight line from corner to corner, whatever the radii are, and cuts it at the
    /// round box: the corner of an inside stroke has a square inner edge, and that of an outside one a square outer edge.
    pub(crate) fn area(
        &self,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<Result<Option<Path>, &'static str>> {
        let [w, h] = self.size;
        let Some(round) = build_rounded_rect_path(w, h, self.radii, self.smoothing) else {
            return Ok(Ok(None));
        };
        let StrokeWeights {
            top,
            right,
            bottom,
            left,
        } = self.weights;
        let share = if self.align == StrokeAlign::Center {
            0.5
        } else {
            1.0
        };
        let clean = |weight: f32| {
            if weight.is_finite() {
                weight.max(0.0)
            } else {
                0.0
            }
        };
        let reach = [top, right, bottom, left].map(|weight| clean(weight) * share);
        let corners = [[0.0, 0.0], [w, 0.0], [w, h], [0.0, h]];
        let mut lines = Vec::new();
        for (at, reach_here) in reach.into_iter().enumerate() {
            if reach_here <= 0.0 {
                continue;
            }
            let next = (at + 1) % 4;
            let mut side = PathBuilder::new();
            side.move_to(corners[at][0], corners[at][1]);
            side.line_to(corners[next][0], corners[next][1]);
            let Some(side) = side.finish() else {
                continue;
            };
            if let Some((dashes, _res)) = dashes_of(&side, self.dashes, budget)? {
                lines.extend(bands(&dashes, f64::from(reach_here)));
            }
            // Where two sides meet outside the box, their join is a square.
            if reach[next] > 0.0 && self.align != StrokeAlign::Inside {
                lines.push(join(corners[next], next, reach_here, reach[next]));
            }
        }
        let lines = lines.into_iter().map(|outline| BooleanShape::Leaf {
            outline,
            even_odd: false,
        });
        let lines = BooleanShape::Combine {
            op: BooleanOp::Union,
            parts: lines.collect(),
        };
        let op = match self.align {
            StrokeAlign::Inside => BooleanOp::Intersect,
            StrokeAlign::Outside => BooleanOp::Subtract,
            StrokeAlign::Center => BooleanOp::Union,
        };
        let mut parts = vec![lines];
        if self.align != StrokeAlign::Center {
            parts.push(BooleanShape::leaf(&round, Affine::IDENTITY, false));
        }
        let area = outline_of(&BooleanShape::Combine { op, parts });
        Ok(area.map(|area| area.and_then(|area| skia_path(&area, Affine::IDENTITY))))
    }
}

/// Every line of `dashes`, `reach` to both sides.
fn bands(dashes: &Path, reach: f64) -> Vec<BezPath> {
    let mut from = Point::ZERO;
    let mut bands = Vec::new();
    for segment in dashes.segments() {
        match segment {
            PathSegment::MoveTo(p) => from = Point::new(f64::from(p.x), f64::from(p.y)),
            PathSegment::LineTo(p) => {
                let to = Point::new(f64::from(p.x), f64::from(p.y));
                let along = (to - from).normalize() * reach;
                let beside = Vec2::new(-along.y, along.x);
                bands.push(polygon([
                    from + beside,
                    to + beside,
                    to - beside,
                    from - beside,
                ]));
                from = to;
            }
            PathSegment::QuadTo(..) | PathSegment::CubicTo(..) | PathSegment::Close => {}
        }
    }
    bands
}

/// The square outside corner `at` of the box, counted clockwise from the top left, between the side that ends there and the one that starts.
fn join([x, y]: [f32; 2], at: usize, ending: f32, starting: f32) -> BezPath {
    let corner = Point::new(f64::from(x), f64::from(y));
    let [ending, starting] = [ending, starting].map(f64::from);
    // The outward normals of the two sides.
    let (a, b) = match at {
        0 => (Vec2::new(-ending, 0.0), Vec2::new(0.0, -starting)),
        1 => (Vec2::new(0.0, -ending), Vec2::new(starting, 0.0)),
        2 => (Vec2::new(ending, 0.0), Vec2::new(0.0, starting)),
        _ => (Vec2::new(0.0, ending), Vec2::new(-starting, 0.0)),
    };
    polygon([corner, corner + a, corner + a + b, corner + b])
}

fn polygon(points: [Point; 4]) -> BezPath {
    let mut path = BezPath::new();
    path.move_to(points[0]);
    for point in &points[1..] {
        path.line_to(*point);
    }
    path.close_path();
    path
}

#[cfg(test)]
#[path = "side_strokes_tests.rs"]
mod tests;
