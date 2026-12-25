//! The shapes at the ends of a line.
use std::borrow::Cow;
use std::f32::consts::FRAC_1_SQRT_2;

use tiny_skia::{LineCap, LineJoin, Path, PathBuilder, Point, Stroke as SkiaStroke};

use super::dashes::{Side, contours};
use super::offset::{ends_of, stroke_outline};
use crate::error::DesignResult;
use crate::ir::{Stroke, StrokeCap};
use crate::raster::RequestMemoryBudget;
use crate::raster::vector_outline::push_half_circle;

const TAN_30: f32 = 0.577_350_3;
/// Length of an arrow head in weights: a triangle with equal sides in carbon 122858:3028, whose weight is 4.
const HEAD: f32 = 5.0;
/// Length of a leg of the open arrow in weights, at 45 degrees, from the oracle's cells capl-line-arrow and cap-line-arrow.
const LEG: f32 = 4.5;

/// Radius of the circle in weights: no pixel of the oracle's cells lc-circle and vc-circle is off.
const RADIUS: f32 = 8.0 / 3.0;

/// Sizes of a cap in weights of its stroke.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct CapShape {
    /// How far before the tip the line itself ends.
    pub(crate) line_end: f32,
    /// How far the cap reaches from the tip.
    pub(crate) reach: f32,
}

impl CapShape {
    pub(crate) fn of(cap: StrokeCap) -> Self {
        let (line_end, reach) = match cap {
            StrokeCap::None | StrokeCap::Round => (0.0, 0.5),
            StrokeCap::Square => (0.0, FRAC_1_SQRT_2),
            StrokeCap::LineArrow => (0.0, LEG + 0.5),
            StrokeCap::TriangleArrow => (HEAD - 0.5, HEAD * 2.0 * TAN_30),
            StrokeCap::TriangleFilled => (HEAD - 0.5, HEAD + 0.5),
            StrokeCap::Diamond => (0.0, HEAD * TAN_30),
            StrokeCap::Circle => (0.0, RADIUS),
        };
        Self { line_end, reach }
    }

    /// Whether the cap is a shape of its own instead of an end of the line.
    pub(crate) fn is_head(cap: StrokeCap) -> bool {
        !matches!(cap, StrokeCap::None | StrokeCap::Round | StrokeCap::Square)
    }
}

/// Where a line ends and the direction in which it leaves the end; every cap but the full arrow reaches beyond it.
pub(crate) struct LineEnd {
    pub(crate) tip: Point,
    pub(crate) outward: [f32; 2],
}

/// The two ends of each open subpath of `path`, `None` for a closed one or one without a length.
///
/// A head that cuts the line points from the cut to the tip, which on a curve is not the direction of the end.
pub(crate) fn line_ends(
    path: &Path,
    weight: f32,
    cap: impl Fn(usize) -> [StrokeCap; 2],
) -> Vec<Option<[LineEnd; 2]>> {
    let ends = contours(path).into_iter().enumerate();
    let ends = ends.map(|(at, (sides, is_closed))| {
        let whole: f64 = sides.iter().map(Side::length).sum();
        if is_closed || whole <= 0.0 {
            return None;
        }
        let end = |cap: StrokeCap, is_last: bool| {
            let cut = f64::from(CapShape::of(cap).line_end * weight);
            // A hundredth of the weight gives the direction of the end itself.
            let near = f64::from(weight * 0.01).min(whole);
            let back = if cut > 0.0 && cut < whole { cut } else { near };
            let place =
                |length: f64| point_at(&sides, if is_last { whole - length } else { length });
            let (tip, from) = (place(0.0), place(back));
            let side = if is_last { sides.last() } else { sides.first() };
            let tangents = side.and_then(|side| ends_of(&side.segment().to_cubic()));
            let outward = match tangents {
                // The same direction as that of the line, whose corners the cap shares.
                Some([_, end]) if cut <= 0.0 && is_last => end,
                Some([start, _]) if cut <= 0.0 => -start,
                _ => (tip - from).normalize(),
            };
            LineEnd {
                tip: Point::from_xy(tip.x as f32, tip.y as f32),
                outward: [outward.x as f32, outward.y as f32],
            }
        };
        let [first, last] = cap(at);
        Some([end(first, false), end(last, true)])
    });
    ends.collect()
}

fn point_at(sides: &[Side], length: f64) -> kurbo::Point {
    let mut passed = 0.0;
    for (at, side) in sides.iter().enumerate() {
        if length <= passed + side.length() || at + 1 == sides.len() {
            return side.point_at(length - passed);
        }
        passed += side.length();
    }
    kurbo::Point::ZERO
}

/// `path` as far as the heads of a stroke with one cap; `None` when they leave nothing of it.
pub(crate) fn line_between_heads(
    path: &Path,
    cap: StrokeCap,
    weight: f32,
) -> Option<Cow<'_, Path>> {
    if CapShape::of(cap).line_end <= 0.0 {
        return Some(Cow::Borrowed(path));
    }
    let end = CapShape::of(cap).line_end * weight;
    trim_ends(path, |_| [end; 2]).map(Cow::Owned)
}

/// `path` without the given lengths at the start and the end of each open subpath, which `cut` gives by its number.
pub(crate) fn trim_ends(path: &Path, cut: impl Fn(usize) -> [f32; 2]) -> Option<Path> {
    let mut pb = PathBuilder::new();
    for (at, (sides, is_closed)) in contours(path).iter().enumerate() {
        let [start, end] = if *is_closed { [0.0; 2] } else { cut(at) };
        let whole: f64 = sides.iter().map(Side::length).sum();
        let (from, to) = (f64::from(start), whole - f64::from(end));
        let (mut passed, mut starts) = (0.0, true);
        for side in sides {
            let (first, last) = (from.max(passed), to.min(passed + side.length()));
            if last > first {
                side.push_between(first - passed, last - passed, starts, &mut pb);
                starts = false;
            }
            passed += side.length();
        }
        if *is_closed && !starts {
            pb.close();
        }
    }
    pb.finish()
}

/// Adds the shape of `cap` at an end of a line, wound like an outline of the stroker.
pub(crate) fn push_cap(
    out: &mut PathBuilder,
    cap: StrokeCap,
    end: &LineEnd,
    stroke: &Stroke,
    budget: &RequestMemoryBudget,
) -> DesignResult<()> {
    let &LineEnd { tip, outward } = end;
    let [dx, dy] = outward;
    let at = |along: f32, across: f32| {
        Point::from_xy(
            tip.x + dx * along - dy * across,
            tip.y + dy * along + dx * across,
        )
    };
    let mut polygon = |points: &[Point]| {
        for (index, p) in points.iter().enumerate() {
            if index == 0 {
                out.move_to(p.x, p.y);
            } else {
                out.line_to(p.x, p.y);
            }
        }
        out.close();
    };
    let weight = stroke.weight;
    let half = weight * 0.5;
    match cap {
        StrokeCap::None => {}
        StrokeCap::Round => push_half_circle(out, tip, outward, half),
        StrokeCap::Square => {
            polygon(&[
                at(0.0, -half),
                at(half, -half),
                at(half, half),
                at(0.0, half),
            ]);
        }
        StrokeCap::TriangleArrow => {
            let (length, side) = (HEAD * weight, HEAD * weight * TAN_30);
            polygon(&[tip, at(-length, side), at(-length, -side)]);
        }
        StrokeCap::TriangleFilled => {
            // It narrows to the width of the line, whose corners it meets.
            let (length, side) = (HEAD * weight, HEAD * weight * TAN_30);
            polygon(&[
                at(-length, -half),
                at(0.0, -side),
                at(0.0, side),
                at(-length, half),
            ]);
        }
        StrokeCap::Diamond => {
            let side = HEAD * weight * TAN_30;
            polygon(&[at(side, 0.0), at(0.0, side), at(-side, 0.0), at(0.0, -side)]);
        }
        StrokeCap::Circle => {
            let radius = RADIUS * weight;
            // Upright, however the line runs.
            push_half_circle(out, tip, [1.0, 0.0], radius);
            push_half_circle(out, tip, [-1.0, 0.0], radius);
        }
        StrokeCap::LineArrow => {
            let leg = LEG * weight * FRAC_1_SQRT_2;
            let (a, b) = (at(-leg, leg), at(-leg, -leg));
            let mut chevron = PathBuilder::new();
            chevron.move_to(a.x, a.y);
            chevron.line_to(tip.x, tip.y);
            chevron.line_to(b.x, b.y);
            let Some(chevron) = chevron.finish() else {
                return Ok(());
            };
            let line = SkiaStroke {
                width: weight,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..SkiaStroke::default()
            };
            if let Some((stroked, _res)) = stroke_outline(&chevron, &line, budget)? {
                out.push_path(&stroked);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "caps_tests.rs"]
mod tests;
