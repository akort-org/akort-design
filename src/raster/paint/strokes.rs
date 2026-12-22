use tiny_skia::{LineCap, LineJoin, Path, PathBuilder, PathSegment, Point, Stroke as SkiaStroke};

use super::{STROKE_PLAIN_SEGMENT_EST_BYTES, dash_and_stroke_budgeted};
use crate::error::{DesignError, DesignResult};
use crate::ir::{Stroke, StrokeCap};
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
    let w = stroke.weight.max(1.0);
    let arrow_len = w * 3.0;
    let arrow_half_w = w * 1.5;

    let mut pb = PathBuilder::new();
    for_each_open_subpath_endpoint(path, |tip, (dx, dy)| {
        let perp_x = -dy;
        let perp_y = dx;
        let base_x = tip.x - dx * arrow_len;
        let base_y = tip.y - dy * arrow_len;
        let w1_x = base_x + perp_x * arrow_half_w;
        let w1_y = base_y + perp_y * arrow_half_w;
        let w2_x = base_x - perp_x * arrow_half_w;
        let w2_y = base_y - perp_y * arrow_half_w;

        match stroke.cap {
            StrokeCap::TriangleArrow => {
                pb.move_to(tip.x, tip.y);
                pb.line_to(w1_x, w1_y);
                pb.line_to(w2_x, w2_y);
                pb.close();
            }
            StrokeCap::LineArrow => {
                pb.move_to(w1_x, w1_y);
                pb.line_to(tip.x, tip.y);
                pb.line_to(w2_x, w2_y);
            }
            _ => {}
        }
    });

    let Some(raw) = pb.finish() else {
        return Ok(None);
    };
    match stroke.cap {
        StrokeCap::TriangleArrow => Ok(Some((raw, raw_res))),
        StrokeCap::LineArrow => {
            let mut chevron_stroke = SkiaStroke {
                width: stroke.weight,
                line_cap: LineCap::Round,
                line_join: LineJoin::Miter,
                miter_limit: stroke.miter_limit.max(4.0),
                dash: None,
            };
            let stroked =
                dash_and_stroke_budgeted(&raw, &[], &mut chevron_stroke, res_scale, budget)?;
            drop(raw);
            drop(raw_res);
            Ok(stroked)
        }
        _ => Ok(None),
    }
}
