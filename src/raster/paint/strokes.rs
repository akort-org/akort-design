use tiny_skia::{
    LineCap, LineJoin, Path, PathBuilder, PathSegment, Point, Stroke as SkiaStroke, StrokeDash,
};

use super::{STROKE_PLAIN_SEGMENT_EST_BYTES, dash_and_stroke_budgeted};
use crate::error::{DesignError, DesignResult};
use crate::ir::{Stroke, StrokeCap};
use crate::raster::vector_outline::push_half_circle;
use crate::raster::{MemoryReservation, RequestMemoryBudget};

fn unit_vec(dx: f32, dy: f32) -> Option<(f32, f32)> {
    let len_sq = dx * dx + dy * dy;
    if !len_sq.is_finite() || len_sq <= 1e-12 {
        return None;
    }
    let inv = 1.0 / len_sq.sqrt();
    Some((dx * inv, dy * inv))
}

fn for_each_open_subpath_endpoint(path: &Path, mut visit: impl FnMut(Point, (f32, f32))) {
    let mut start: Option<Point> = None;
    let mut curr = Point::from_xy(0.0, 0.0);
    let mut first_dir: Option<(f32, f32)> = None;
    let mut last_dir: Option<(f32, f32)> = None;
    let mut closed = false;

    let mut flush = |start: Option<Point>,
                     curr: Point,
                     first_dir: Option<(f32, f32)>,
                     last_dir: Option<(f32, f32)>,
                     closed: bool| {
        if !closed && let (Some(p_start), Some(d_start), Some(d_end)) = (start, first_dir, last_dir)
        {
            visit(p_start, d_start);
            visit(curr, d_end);
        }
    };

    for seg in path.segments() {
        match seg {
            PathSegment::MoveTo(p) => {
                flush(start, curr, first_dir, last_dir, closed);
                start = Some(p);
                curr = p;
                first_dir = None;
                last_dir = None;
                closed = false;
            }
            PathSegment::LineTo(p) => {
                if start.is_none() || closed {
                    start = Some(curr);
                    first_dir = None;
                    last_dir = None;
                    closed = false;
                }
                if first_dir.is_none() {
                    first_dir = unit_vec(curr.x - p.x, curr.y - p.y);
                }
                if let Some(d) = unit_vec(p.x - curr.x, p.y - curr.y) {
                    last_dir = Some(d);
                }
                curr = p;
            }
            PathSegment::QuadTo(c, p) => {
                if start.is_none() || closed {
                    start = Some(curr);
                    first_dir = None;
                    last_dir = None;
                    closed = false;
                }
                if first_dir.is_none() {
                    first_dir = unit_vec(curr.x - c.x, curr.y - c.y)
                        .or_else(|| unit_vec(curr.x - p.x, curr.y - p.y));
                }
                if let Some(d) =
                    unit_vec(p.x - c.x, p.y - c.y).or_else(|| unit_vec(p.x - curr.x, p.y - curr.y))
                {
                    last_dir = Some(d);
                }
                curr = p;
            }
            PathSegment::CubicTo(c1, c2, p) => {
                if start.is_none() || closed {
                    start = Some(curr);
                    first_dir = None;
                    last_dir = None;
                    closed = false;
                }
                if first_dir.is_none() {
                    first_dir = unit_vec(curr.x - c1.x, curr.y - c1.y)
                        .or_else(|| unit_vec(curr.x - c2.x, curr.y - c2.y))
                        .or_else(|| unit_vec(curr.x - p.x, curr.y - p.y));
                }
                if let Some(d) = unit_vec(p.x - c2.x, p.y - c2.y)
                    .or_else(|| unit_vec(p.x - c1.x, p.y - c1.y))
                    .or_else(|| unit_vec(p.x - curr.x, p.y - curr.y))
                {
                    last_dir = Some(d);
                }
                curr = p;
            }
            PathSegment::Close => {
                closed = true;
                if let Some(s) = start {
                    curr = s;
                }
            }
        }
    }
    flush(start, curr, first_dir, last_dir, closed);
}

pub(crate) fn build_arrow_caps_path_budgeted(
    path: &Path,
    stroke: &Stroke,
    res_scale: f32,
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<(Path, MemoryReservation)>> {
    if !matches!(stroke.cap, StrokeCap::LineArrow | StrokeCap::TriangleArrow)
        || !stroke.weight.is_finite()
        || stroke.weight <= 0.0
    {
        return Ok(None);
    }
    let mut endpoint_count = 0_usize;
    for_each_open_subpath_endpoint(path, |_, _| {
        endpoint_count = endpoint_count.saturating_add(1);
    });
    if endpoint_count == 0 {
        return Ok(None);
    }
    let est_bytes = endpoint_count
        .checked_mul(4)
        .and_then(|n| n.checked_mul(STROKE_PLAIN_SEGMENT_EST_BYTES))
        .ok_or(DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: u64::MAX,
            max: budget.limit_bytes() as u64,
        })?;
    let raw_res = budget.try_reserve(est_bytes)?;
    let mut pb = PathBuilder::new();
    let mut result = Ok(());
    for_each_open_subpath_endpoint(path, |tip, (dx, dy)| {
        if result.is_ok() {
            result = push_cap(
                &mut pb,
                stroke.cap,
                tip,
                [dx, dy],
                stroke,
                res_scale,
                budget,
            );
        }
    });
    result?;
    Ok(pb.finish().map(|path| (path, raw_res)))
}

/// Adds the shape of `cap` at the end `tip` of a line that leaves it in the direction `outward`, wound like an outline of the stroker.
pub(crate) fn push_cap(
    out: &mut PathBuilder,
    cap: StrokeCap,
    tip: Point,
    outward: [f32; 2],
    stroke: &Stroke,
    res_scale: f32,
    budget: &RequestMemoryBudget,
) -> DesignResult<()> {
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
    let half = stroke.weight * 0.5;
    let arrow = stroke.weight.max(1.0);
    let (length, half_width) = (arrow * 3.0, arrow * 1.5);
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
            polygon(&[tip, at(-length, half_width), at(-length, -half_width)]);
        }
        StrokeCap::LineArrow => {
            let (a, b) = (at(-length, half_width), at(-length, -half_width));
            let mut chevron = PathBuilder::new();
            chevron.move_to(a.x, a.y);
            chevron.line_to(tip.x, tip.y);
            chevron.line_to(b.x, b.y);
            let Some(chevron) = chevron.finish() else {
                return Ok(());
            };
            let mut line = SkiaStroke {
                width: stroke.weight,
                line_cap: LineCap::Round,
                line_join: LineJoin::Miter,
                miter_limit: stroke.miter_limit.max(4.0),
                dash: None,
            };
            let stroked = dash_and_stroke_budgeted(&chevron, &[], &mut line, res_scale, budget)?;
            if let Some((stroked, _res)) = stroked {
                out.push_path(&stroked);
            }
        }
    }
    Ok(())
}

/// The stroke of a centre line as Figma draws it, without arrows.
pub(crate) fn build_skia_stroke(stroke: &Stroke) -> SkiaStroke {
    let line_cap = match stroke.cap {
        StrokeCap::None | StrokeCap::LineArrow | StrokeCap::TriangleArrow => LineCap::Butt,
        StrokeCap::Round => LineCap::Round,
        StrokeCap::Square => LineCap::Square,
    };
    let line_join = match stroke.join {
        crate::ir::StrokeJoin::Miter => LineJoin::Miter,
        crate::ir::StrokeJoin::Bevel => LineJoin::Bevel,
        crate::ir::StrokeJoin::Round => LineJoin::Round,
    };
    let dash = if !stroke.dash_pattern.is_empty() {
        let mut arr: Vec<f32> = stroke
            .dash_pattern
            .iter()
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
            .collect();
        if arr.len() & 1 == 1 {
            let copy = arr.clone();
            arr.extend(copy);
        }
        StrokeDash::new(arr, 0.0)
    } else {
        None
    };
    SkiaStroke {
        width: stroke.weight.max(0.0),
        miter_limit: stroke.miter_limit.max(1.0),
        line_cap,
        line_join,
        dash,
    }
}
