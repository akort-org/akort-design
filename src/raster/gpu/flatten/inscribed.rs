//! A polygon inside a contour, from which clips learn what the contour certainly fills.

use std::f64::consts::FRAC_PI_2;

use super::{CanvasTransform, to_frame};
use crate::error::DesignResult;
use crate::raster::exact::curve::{GridPoint, Segment};
use crate::raster::outline::{Outline, Step};

/// Straight pieces that stand in for a curve.
pub(super) const PIECES: usize = 8;

/// The point of a curve at `t`, in units.
fn point_at(curve: &Segment, t: f64) -> [f64; 2] {
    let s = 1.0 - t;
    let mix = |points: &[GridPoint], weights: &[f64]| {
        [0, 1].map(|axis: usize| {
            let weighted = points.iter().zip(weights);
            weighted
                .map(|(p, weight)| f64::from(p[axis]) * weight)
                .sum()
        })
    };
    match curve {
        Segment::Line(points) => mix(points, &[s, t]),
        Segment::Quad(points) => mix(points, &[s * s, 2.0 * s * t, t * t]),
        // Within a unit of the curve, far less than samples lie from texel edges.
        Segment::Cubic(_) | Segment::Warped(_) => {
            let weights = [s * s * s, 3.0 * s * s * t, 3.0 * s * t * t, t * t * t];
            mix(curve.points(), &weights)
        }
        Segment::Arc(_) => {
            // The ellipse through the ends is within a unit of the circle, far less than samples lie from texel edges.
            let (sin, cos) = (t * FRAC_PI_2).sin_cos();
            mix(curve.points(), &[1.0 - sin, sin + cos - 1.0, 1.0 - cos])
        }
    }
}

/// On which side of its chord a curve lies: 1, -1 or 0 for a line; `None` for both.
fn bulge(curve: &Segment) -> Option<i64> {
    let ([ax, ay], [bx, by]) = (curve.start().map(i64::from), curve.end().map(i64::from));
    let sides = curve.points().iter().map(|point| {
        let [x, y] = point.map(i64::from);
        ((bx - ax) * (y - ay) - (by - ay) * (x - ax)).signum()
    });
    let (least, most) = sides.fold((0, 0), |(a, b), side| (a.min(side), b.max(side)));
    (least == 0 || most == 0).then_some(least + most)
}

/// Twice the area of a closed polygon; its sign is the side of the edges that the inside lies on.
pub(in crate::raster::gpu) fn doubled_area(polygon: &[[f32; 2]]) -> f64 {
    let Some(&anchor) = polygon.first() else {
        return 0.0;
    };
    let [ax, ay] = anchor.map(f64::from);
    let turns = polygon.windows(2).map(|edge| {
        let [[bx, by], [cx, cy]] = [edge[0], edge[1]].map(|p| p.map(f64::from));
        (bx - ax) * (cy - ay) - (by - ay) * (cx - ax)
    });
    turns.sum()
}

/// Corners on the single contour of `outline`, at most `capacity`; empty if a curve bulges inwards.
pub(super) fn inscribed(
    outline: &Outline<'_>,
    canvas_ts: &CanvasTransform,
    capacity: usize,
) -> DesignResult<Vec<[f32; 2]>> {
    let mut polygon = Vec::with_capacity(capacity);
    let (mut least, mut most, mut is_simple) = (0, 0, true);
    outline.walk(canvas_ts, &mut |step| {
        match step {
            // A start without anything to draw leaves no corner behind.
            Step::Start(start) if polygon.len() < 2 => {
                polygon.clear();
                polygon.push(start);
            }
            Step::Start(_) | Step::Close => {}
            Step::Line(to) => polygon.push(to),
            Step::Curve(curve) => {
                match bulge(&curve) {
                    Some(side) => (least, most) = (least.min(side), most.max(side)),
                    None => is_simple = false,
                }
                let places = (1..=PIECES).map(|piece| piece as f64 / PIECES as f64);
                let origin = canvas_ts.origin();
                polygon.extend(places.map(|t| to_frame(point_at(&curve, t), origin)));
            }
        }
        Ok(())
    })?;
    let turn = doubled_area(&polygon);
    // The inside is on the side of `turn`, so curves have to lie on the other one.
    let is_outward = if turn > 0.0 { most == 0 } else { least == 0 };
    if !(is_simple && is_outward) {
        polygon.clear();
    }
    Ok(polygon)
}
