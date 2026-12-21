use tiny_skia::{
    FillRule, LineCap, LineJoin, Path, PathBuilder, PathSegment, Point, Rect, Stroke as SkiaStroke,
    StrokeDash,
};

use super::{STROKE_PLAIN_SEGMENT_EST_BYTES, dash_and_stroke_budgeted};
use crate::error::{DesignError, DesignResult};
use crate::ir::{CornerRadii, Stroke, StrokeAlign, StrokeCap, StrokeJoin, StrokeWeights};
use crate::raster::{MemoryReservation, RequestMemoryBudget};

pub(super) fn build_skia_stroke(stroke: &Stroke, width: f32) -> SkiaStroke {
    let line_cap = match stroke.cap {
        StrokeCap::None | StrokeCap::LineArrow | StrokeCap::TriangleArrow => LineCap::Butt,
        StrokeCap::Round => LineCap::Round,
        StrokeCap::Square => LineCap::Square,
    };
    let line_join = match stroke.join {
        StrokeJoin::Miter => LineJoin::Miter,
        StrokeJoin::Bevel => LineJoin::Bevel,
        StrokeJoin::Round => LineJoin::Round,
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
        width: width.max(0.0),
        miter_limit: stroke.miter_limit.max(1.0),
        line_cap,
        line_join,
        dash,
    }
}

pub(super) fn has_distinct_per_side_weights(sw: StrokeWeights, base: f32) -> bool {
    let eps = 1e-4;
    (sw.top - base).abs() > eps
        || (sw.right - base).abs() > eps
        || (sw.bottom - base).abs() > eps
        || (sw.left - base).abs() > eps
}

#[allow(clippy::too_many_arguments)]
fn push_elliptical_rounded_rect(
    pb: &mut PathBuilder,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    rx_tl: f32,
    ry_tl: f32,
    rx_tr: f32,
    ry_tr: f32,
    rx_br: f32,
    ry_br: f32,
    rx_bl: f32,
    ry_bl: f32,
    smoothing: f32,
) {
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return;
    }
    let clean_pair = |rx: f32, ry: f32| -> (f32, f32) {
        let rx = if rx.is_finite() { rx.max(0.0) } else { 0.0 };
        let ry = if ry.is_finite() { ry.max(0.0) } else { 0.0 };
        if rx <= 1e-4 || ry <= 1e-4 {
            (0.0, 0.0)
        } else {
            (rx, ry)
        }
    };
    let (mut rx_tl, mut ry_tl) = clean_pair(rx_tl, ry_tl);
    let (mut rx_tr, mut ry_tr) = clean_pair(rx_tr, ry_tr);
    let (mut rx_br, mut ry_br) = clean_pair(rx_br, ry_br);
    let (mut rx_bl, mut ry_bl) = clean_pair(rx_bl, ry_bl);

    if rx_tl <= 1e-4 && rx_tr <= 1e-4 && rx_br <= 1e-4 && rx_bl <= 1e-4 {
        if let Some(rect) = Rect::from_xywh(x, y, w, h) {
            pb.push_rect(rect);
        }
        return;
    }

    let mut scale = 1.0_f32;
    if rx_tl + rx_tr > w {
        scale = scale.min(w / (rx_tl + rx_tr));
    }
    if rx_bl + rx_br > w {
        scale = scale.min(w / (rx_bl + rx_br));
    }
    if ry_tl + ry_bl > h {
        scale = scale.min(h / (ry_tl + ry_bl));
    }
    if ry_tr + ry_br > h {
        scale = scale.min(h / (ry_tr + ry_br));
    }
    rx_tl *= scale;
    ry_tl *= scale;
    rx_tr *= scale;
    ry_tr *= scale;
    rx_br *= scale;
    ry_br *= scale;
    rx_bl *= scale;
    ry_bl *= scale;

    let s = if smoothing.is_finite() {
        smoothing.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let kappa = 0.552_284_8_f32;
    let ext_factor = 1.0 + s * 0.52;
    let handle_ratio = kappa + s * 0.12;

    let clamp_ext = |r: f32, other: f32, edge: f32| -> f32 {
        let max_shoulder = (edge - other).max(r);
        (r * ext_factor).min(max_shoulder).min(edge * 0.5)
    };

    let tl_x = clamp_ext(rx_tl, rx_tr, w);
    let tr_x = clamp_ext(rx_tr, rx_tl, w);
    let tr_y = clamp_ext(ry_tr, ry_br, h);
    let br_y = clamp_ext(ry_br, ry_tr, h);
    let br_x = clamp_ext(rx_br, rx_bl, w);
    let bl_x = clamp_ext(rx_bl, rx_br, w);
    let bl_y = clamp_ext(ry_bl, ry_tl, h);
    let tl_y = clamp_ext(ry_tl, ry_bl, h);

    let x1 = x + w;
    let y1 = y + h;
    pb.move_to(x + tl_x, y);
    pb.line_to(x1 - tr_x, y);
    if rx_tr > 1e-4 && ry_tr > 1e-4 {
        pb.cubic_to(
            x1 - tr_x + tr_x * handle_ratio,
            y,
            x1,
            y + tr_y - tr_y * handle_ratio,
            x1,
            y + tr_y,
        );
    }
    pb.line_to(x1, y1 - br_y);
    if rx_br > 1e-4 && ry_br > 1e-4 {
        pb.cubic_to(
            x1,
            y1 - br_y + br_y * handle_ratio,
            x1 - br_x + br_x * handle_ratio,
            y1,
            x1 - br_x,
            y1,
        );
    }
    pb.line_to(x + bl_x, y1);
    if rx_bl > 1e-4 && ry_bl > 1e-4 {
        pb.cubic_to(
            x + bl_x - bl_x * handle_ratio,
            y1,
            x,
            y1 - bl_y + bl_y * handle_ratio,
            x,
            y1 - bl_y,
        );
    }
    pb.line_to(x, y + tl_y);
    if rx_tl > 1e-4 && ry_tl > 1e-4 {
        pb.cubic_to(
            x,
            y + tl_y - tl_y * handle_ratio,
            x + tl_x - tl_x * handle_ratio,
            y,
            x + tl_x,
            y,
        );
    }
    pb.close();
}

pub(super) fn build_per_side_stroke_path(
    w: f32,
    h: f32,
    radii: CornerRadii,
    smoothing: f32,
    sw: StrokeWeights,
    align: StrokeAlign,
) -> Option<(Path, FillRule)> {
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return None;
    }
    let clean = |v: f32| if v.is_finite() { v.max(0.0) } else { 0.0 };
    let top = clean(sw.top);
    let right = clean(sw.right);
    let bottom = clean(sw.bottom);
    let left = clean(sw.left);
    if top <= 0.0 && right <= 0.0 && bottom <= 0.0 && left <= 0.0 {
        return None;
    }

    let mut tl = clean(radii.top_left);
    let mut tr = clean(radii.top_right);
    let mut br = clean(radii.bottom_right);
    let mut bl = clean(radii.bottom_left);
    let mut base_scale = 1.0_f32;
    if tl + tr > w {
        base_scale = base_scale.min(w / (tl + tr));
    }
    if bl + br > w {
        base_scale = base_scale.min(w / (bl + br));
    }
    if tl + bl > h {
        base_scale = base_scale.min(h / (tl + bl));
    }
    if tr + br > h {
        base_scale = base_scale.min(h / (tr + br));
    }
    tl *= base_scale;
    tr *= base_scale;
    br *= base_scale;
    bl *= base_scale;

    let (ot, or_, ob, ol, it, ir, ib, il) = match align {
        StrokeAlign::Inside => (0.0, 0.0, 0.0, 0.0, top, right, bottom, left),
        StrokeAlign::Center => (
            top * 0.5,
            right * 0.5,
            bottom * 0.5,
            left * 0.5,
            top * 0.5,
            right * 0.5,
            bottom * 0.5,
            left * 0.5,
        ),
        StrokeAlign::Outside => (top, right, bottom, left, 0.0, 0.0, 0.0, 0.0),
    };

    let ow = w + ol + or_;
    let oh = h + ot + ob;
    if ow <= 0.0 || oh <= 0.0 {
        return None;
    }
    let out_r = |r: f32, offset: f32| if r > 1e-4 { r + offset } else { 0.0 };
    let mut pb = PathBuilder::new();
    push_elliptical_rounded_rect(
        &mut pb,
        -ol,
        -ot,
        ow,
        oh,
        out_r(tl, ol),
        out_r(tl, ot),
        out_r(tr, or_),
        out_r(tr, ot),
        out_r(br, or_),
        out_r(br, ob),
        out_r(bl, ol),
        out_r(bl, ob),
        smoothing,
    );

    let iw = (w - il - ir).max(0.0);
    let ih = (h - it - ib).max(0.0);
    if iw > 0.0 && ih > 0.0 {
        push_elliptical_rounded_rect(
            &mut pb,
            il,
            it,
            iw,
            ih,
            (tl - il).max(0.0),
            (tl - it).max(0.0),
            (tr - ir).max(0.0),
            (tr - it).max(0.0),
            (br - ir).max(0.0),
            (br - ib).max(0.0),
            (bl - il).max(0.0),
            (bl - ib).max(0.0),
            smoothing,
        );
        pb.finish().map(|p| (p, FillRule::EvenOdd))
    } else {
        pb.finish().map(|p| (p, FillRule::Winding))
    }
}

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

pub(super) fn build_skia_order_rrect(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radii: CornerRadii,
    smoothing: f32,
) -> Option<Path> {
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return None;
    }
    let mut tl = radii.top_left.max(0.0);
    let mut tr = radii.top_right.max(0.0);
    let mut br = radii.bottom_right.max(0.0);
    let mut bl = radii.bottom_left.max(0.0);
    if tl <= 1e-4 && tr <= 1e-4 && br <= 1e-4 && bl <= 1e-4 {
        return Rect::from_xywh(x, y, w, h).map(PathBuilder::from_rect);
    }
    let mut scale = 1.0_f32;
    if tl + tr > w {
        scale = scale.min(w / (tl + tr));
    }
    if bl + br > w {
        scale = scale.min(w / (bl + br));
    }
    if tl + bl > h {
        scale = scale.min(h / (tl + bl));
    }
    if tr + br > h {
        scale = scale.min(h / (tr + br));
    }
    tl *= scale;
    tr *= scale;
    br *= scale;
    bl *= scale;
    let s = smoothing.clamp(0.0, 1.0);
    let k = 0.552_284_8_f32 + s * 0.12;
    let mut pb = PathBuilder::new();
    // Start at the top-left arc entry (x, y + tl) clockwise to match Skia RRect dash phase.
    pb.move_to(x, y + tl);
    if tl > 1e-4 {
        pb.cubic_to(x, y + tl - tl * k, x + tl - tl * k, y, x + tl, y);
    }
    pb.line_to(x + w - tr, y);
    if tr > 1e-4 {
        pb.cubic_to(
            x + w - tr + tr * k,
            y,
            x + w,
            y + tr - tr * k,
            x + w,
            y + tr,
        );
    }
    pb.line_to(x + w, y + h - br);
    if br > 1e-4 {
        pb.cubic_to(
            x + w,
            y + h - br + br * k,
            x + w - br + br * k,
            y + h,
            x + w - br,
            y + h,
        );
    }
    pb.line_to(x + bl, y + h);
    if bl > 1e-4 {
        pb.cubic_to(
            x + bl - bl * k,
            y + h,
            x,
            y + h - bl + bl * k,
            x,
            y + h - bl,
        );
    }
    pb.line_to(x, y + tl);
    pb.close();
    pb.finish()
}
