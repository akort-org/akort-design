//! Outline builder for strokes of changing width (`variableWidthPoints`).

use kurbo::{CubicBez, ParamCurve, ParamCurveDeriv, Point, Vec2};
use tiny_skia::{LineCap, LineJoin, Path, PathBuilder};

use super::arclen::{
    ContourSeg, is_finite_f32, is_finite_f32_point, is_real_corner, prepare_contours,
};
use super::caps::CapShape;
use super::offset::{MAX_HALVINGS, PART_BYTES, push_cap_with_half, push_join_with_half, side_of};
use crate::error::{DesignError, DesignResult};
use crate::ir::{Stroke, StrokeAlign, StrokeCap, StrokeJoin, WidthPoint};
use crate::raster::{MemoryReservation, RequestMemoryBudget};

use profile::{POS_EPS, ProfileNotes, WidthProfile};

mod profile;

const CURVE_TOL_PX: f64 = 0.002;
const CUSP_MIN_HALVINGS: u32 = 6;

/// Whether the variable-width builder produced an outline or deferred to the plain stroker.
pub(crate) enum VariableWidthResult {
    Drawn(Option<Path>),
    FallbackEven,
}

/// Result of building a variable-width stroke outline, together with any approximation diagnostics.
pub(crate) struct VariableWidthOutcome {
    pub(crate) outline: VariableWidthResult,
    pub(crate) diagnostics: Vec<(&'static str, String)>,
}

#[derive(Debug, Clone, Copy)]
enum Edge {
    Line(Point, Point),
    Quad(Point, Point, Point),
    Cubic(CubicBez),
}

impl Edge {
    fn start(self) -> Point {
        match self {
            Self::Line(p0, _) | Self::Quad(p0, _, _) => p0,
            Self::Cubic(c) => c.p0,
        }
    }

    fn end(self) -> Point {
        match self {
            Self::Line(_, p1) | Self::Quad(_, _, p1) => p1,
            Self::Cubic(c) => c.p3,
        }
    }

    fn reverse(self) -> Self {
        match self {
            Self::Line(p0, p1) => Self::Line(p1, p0),
            Self::Quad(p0, p1, p2) => Self::Quad(p2, p1, p0),
            Self::Cubic(c) => Self::Cubic(CubicBez::new(c.p3, c.p2, c.p1, c.p0)),
        }
    }
}

fn offset_and_deriv(
    seg: &ContourSeg,
    profile: &WidthProfile,
    piece: usize,
    total_len: f64,
    weight: f64,
    t: f64,
    sign: f64,
) -> (Point, Vec2, f64) {
    let p = seg.curve.eval(t);
    let d1_curve = seg.curve.deriv();
    let d1 = d1_curve.eval(t).to_vec2();
    let d2 = d1_curve.deriv().eval(t).to_vec2();
    let speed = d1.hypot();
    let q = ((seg.s_start + seg.arclen_at(t)) / total_len).clamp(0.0, 1.0);
    let (a, da_dq) = profile.eval_piece(piece, q);
    let h = weight * a;
    if speed > 1e-9 {
        let tangent = d1 / speed;
        let normal = side_of(tangent);
        let kappa = d1.cross(d2) / (speed * speed * speed);
        let factor = 1.0 - sign * h * kappa;
        let dh_dt = weight * da_dq * (speed / total_len);
        let pos = p + normal * (sign * h);
        let deriv = d1 * factor + normal * (sign * dh_dt);
        (pos, deriv, factor)
    } else {
        let tangent = if t <= 0.5 { seg.ends[0] } else { seg.ends[1] };
        let normal = side_of(tangent);
        (p + normal * (sign * h), Vec2::ZERO, 1.0)
    }
}

struct Builder<'b> {
    pb: PathBuilder,
    parts: usize,
    reserved: MemoryReservation,
    budget: &'b RequestMemoryBudget,
    overflowed: bool,
}

impl Builder<'_> {
    fn charge(&mut self) -> DesignResult<()> {
        self.parts += 1;
        let bytes = self.parts.saturating_mul(PART_BYTES);
        if bytes > self.reserved.bytes() {
            let more = bytes.checked_mul(2).ok_or(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: self.budget.limit_bytes() as u64,
            })?;
            self.reserved.resize(more)?;
        }
        Ok(())
    }

    fn check_point(&mut self, p: Point) -> bool {
        if is_finite_f32_point(p) {
            true
        } else {
            self.overflowed = true;
            false
        }
    }

    fn move_to(&mut self, p: Point) {
        if self.check_point(p) {
            self.pb.move_to(p.x as f32, p.y as f32);
        }
    }

    fn line_to_if_moved(&mut self, prev: Point, to: Point) {
        if !self.check_point(to) {
            return;
        }
        if (to.x as f32) != (prev.x as f32) || (to.y as f32) != (prev.y as f32) {
            self.pb.line_to(to.x as f32, to.y as f32);
        }
    }

    fn edge(&mut self, edge: Edge) {
        match edge {
            Edge::Line(p0, p1) => self.line_to_if_moved(p0, p1),
            Edge::Quad(_, p1, p2) => {
                if self.check_point(p1) && self.check_point(p2) {
                    self.pb
                        .quad_to(p1.x as f32, p1.y as f32, p2.x as f32, p2.y as f32);
                }
            }
            Edge::Cubic(c) => {
                if c.p0 == c.p1 && c.p2 == c.p3 {
                    self.line_to_if_moved(c.p0, c.p3);
                } else if self.check_point(c.p1) && self.check_point(c.p2) && self.check_point(c.p3)
                {
                    self.pb.cubic_to(
                        c.p1.x as f32,
                        c.p1.y as f32,
                        c.p2.x as f32,
                        c.p2.y as f32,
                        c.p3.x as f32,
                        c.p3.y as f32,
                    );
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_straight_subinterval(
    builder: &mut Builder<'_>,
    seg: &ContourSeg,
    profile: &WidthProfile,
    piece: usize,
    total_len: f64,
    weight: f64,
    (ta, tb): (f64, f64),
    out: &mut Vec<[Edge; 2]>,
) -> DesignResult<bool> {
    let pa = seg.curve.eval(ta);
    let pb = seg.curve.eval(tb);
    let normal = side_of(seg.ends[0]);
    let qa = ((seg.s_start + ta * seg.len) / total_len).clamp(0.0, 1.0);
    let qb = ((seg.s_start + tb * seg.len) / total_len).clamp(0.0, 1.0);
    let dq = qb - qa;
    let (aa, daa) = profile.eval_piece(piece, qa);
    let (ab, dab) = profile.eval_piece(piece, qb);
    let h0 = weight * aa;
    let h3 = weight * ab;
    let h1 = weight * (aa + (dq / 3.0) * daa);
    let h2 = weight * (ab - (dq / 3.0) * dab);
    let has_width = h0 > 0.0 || h1 > 0.0 || h2 > 0.0 || h3 > 0.0;
    builder.charge()?;
    if profile.is_piece_linear(piece) {
        let pair = [-1.0, 1.0]
            .map(|sign| Edge::Line(pa + normal * (sign * h0), pb + normal * (sign * h3)));
        out.push(pair);
    } else if profile.is_piece_quadratic(piece) {
        let mid = pa.midpoint(pb);
        let h_mid = weight * (aa + 0.5 * dq * daa);
        let pair = [-1.0, 1.0].map(|sign| {
            Edge::Quad(
                pa + normal * (sign * h0),
                mid + normal * (sign * h_mid),
                pb + normal * (sign * h3),
            )
        });
        out.push(pair);
    } else {
        let c1 = pa.lerp(pb, 1.0 / 3.0);
        let c2 = pa.lerp(pb, 2.0 / 3.0);
        let pair = [-1.0, 1.0].map(|sign| {
            Edge::Cubic(CubicBez::new(
                pa + normal * (sign * h0),
                c1 + normal * (sign * h1),
                c2 + normal * (sign * h2),
                pb + normal * (sign * h3),
            ))
        });
        out.push(pair);
    }
    Ok(has_width)
}

#[allow(clippy::too_many_arguments)]
fn fit_curve_subinterval(
    builder: &mut Builder<'_>,
    seg: &ContourSeg,
    profile: &WidthProfile,
    piece: usize,
    total_len: f64,
    weight: f64,
    tol2: f64,
    (ta, tb): (f64, f64),
    halvings: u32,
    out: &mut Vec<[Edge; 2]>,
) -> DesignResult<()> {
    let dt = tb - ta;
    let mut cubics = [CubicBez::new(Point::ZERO, Point::ZERO, Point::ZERO, Point::ZERO); 2];
    let mut ok = true;
    for (idx, sign) in [-1.0, 1.0].into_iter().enumerate() {
        let (oa, oda, fa) = offset_and_deriv(seg, profile, piece, total_len, weight, ta, sign);
        let (ob, odb, fb) = offset_and_deriv(seg, profile, piece, total_len, weight, tb, sign);
        let p1 = oa + oda * (dt / 3.0);
        let p2 = ob - odb * (dt / 3.0);
        let cubic = if [p1.x, p1.y, p2.x, p2.y].iter().all(|v| v.is_finite()) {
            CubicBez::new(oa, p1, p2, ob)
        } else {
            CubicBez::new(oa, oa, ob, ob)
        };
        cubics[idx] = cubic;
        if ok && halvings < MAX_HALVINGS {
            let tm = 0.5 * (ta + tb);
            let (_, _, fm) = offset_and_deriv(seg, profile, piece, total_len, weight, tm, sign);
            let cusp_flip =
                (fa * fb < 0.0 || fa * fm < 0.0 || fm * fb < 0.0) && halvings < CUSP_MIN_HALVINGS;
            if cusp_flip {
                ok = false;
            } else {
                for u in [0.25, 0.5, 0.75] {
                    let (ot, _, _) =
                        offset_and_deriv(seg, profile, piece, total_len, weight, ta + u * dt, sign);
                    if (ot - cubic.eval(u)).hypot2() > tol2 {
                        ok = false;
                        break;
                    }
                }
            }
        }
    }
    if ok || halvings >= MAX_HALVINGS {
        builder.charge()?;
        out.push(cubics.map(Edge::Cubic));
        return Ok(());
    }
    let tm = 0.5 * (ta + tb);
    fit_curve_subinterval(
        builder,
        seg,
        profile,
        piece,
        total_len,
        weight,
        tol2,
        (ta, tm),
        halvings + 1,
        out,
    )?;
    fit_curve_subinterval(
        builder,
        seg,
        profile,
        piece,
        total_len,
        weight,
        tol2,
        (tm, tb),
        halvings + 1,
        out,
    )
}

fn build_seg_parts(
    builder: &mut Builder<'_>,
    seg: &ContourSeg,
    profile: &WidthProfile,
    total_len: f64,
    weight: f64,
    tol2: f64,
    out: &mut Vec<[Edge; 2]>,
) -> DesignResult<bool> {
    let q_start = (seg.s_start / total_len).clamp(0.0, 1.0);
    let q_end = ((seg.s_start + seg.len) / total_len).clamp(0.0, 1.0);
    let mut breaks: Vec<f64> = vec![0.0];
    let first_knot = profile.knots.partition_point(|k| k.x <= q_start + POS_EPS);
    for knot in &profile.knots[first_knot..] {
        if knot.x >= q_end - POS_EPS {
            break;
        }
        let local_s = knot.x * total_len - seg.s_start;
        let t = seg.param_at_arclen(local_s);
        if let Some(&prev) = breaks.last()
            && t > prev + POS_EPS
            && t < 1.0 - POS_EPS
        {
            breaks.push(t);
        }
    }
    breaks.push(1.0);
    let mut has_width = false;
    for pair in breaks.windows(2) {
        let (ta, tb) = (pair[0], pair[1]);
        let q_mid = ((seg.s_start + seg.arclen_at(0.5 * (ta + tb))) / total_len).clamp(0.0, 1.0);
        let piece = profile.piece_for(q_mid);
        if seg.is_straight {
            has_width |= emit_straight_subinterval(
                builder,
                seg,
                profile,
                piece,
                total_len,
                weight,
                (ta, tb),
                out,
            )?;
        } else {
            let qa = ((seg.s_start + seg.arclen_at(ta)) / total_len).clamp(0.0, 1.0);
            let qb = ((seg.s_start + seg.arclen_at(tb)) / total_len).clamp(0.0, 1.0);
            has_width |= profile.eval_piece(piece, qa).0 > 0.0
                || profile.eval_piece(piece, q_mid).0 > 0.0
                || profile.eval_piece(piece, qb).0 > 0.0;
            fit_curve_subinterval(
                builder,
                seg,
                profile,
                piece,
                total_len,
                weight,
                tol2,
                (ta, tb),
                0,
                out,
            )?;
        }
    }
    Ok(has_width)
}

fn emit_run_ring(builder: &mut Builder<'_>, start_pt: Point, end_pt: Point, parts: &[[Edge; 2]]) {
    let (Some(first), Some(last)) = (parts.first(), parts.last()) else {
        return;
    };
    builder.move_to(start_pt);
    builder.line_to_if_moved(start_pt, first[0].start());
    for [left, _] in parts {
        builder.edge(*left);
    }
    builder.line_to_if_moved(last[0].end(), end_pt);
    builder.line_to_if_moved(end_pt, last[1].end());
    for [_, right] in parts.iter().rev() {
        builder.edge(right.reverse());
    }
    builder.pb.close();
}

#[allow(clippy::too_many_arguments)]
fn push_approximation_diagnostics(
    diagnostics: &mut Vec<(&'static str, String)>,
    notes: &ProfileNotes,
    had_curve: bool,
    had_closed: bool,
    had_corner: bool,
    effective_align: StrokeAlign,
    line_cap: LineCap,
    non_empty_contours: usize,
) {
    let items = [
        (
            had_curve,
            "the changing width of this stroke is approximated: up to about a third of a pixel beside Figma's edge on curves",
        ),
        (
            notes.larger_descent,
            "a width point has a descent larger than its ascent; both sides use its ascent",
        ),
        (
            notes.monotonic_inner,
            "the changing width keeps rising or falling through an inner point; its slope there is approximated",
        ),
        (
            notes.nonzero_segment,
            "a width point names a segment other than 0; positions run by length along the whole line",
        ),
        (
            notes.clamped_values,
            "some width points had out-of-range, duplicate or invalid values and were clamped",
        ),
        (
            had_closed,
            "the changing width of a closed stroke is approximated",
        ),
        (
            effective_align != StrokeAlign::Center,
            "the changing width of an inside or outside stroke is approximated",
        ),
        (
            had_corner,
            "the changing width of this stroke is approximated at its corners",
        ),
        (
            line_cap != LineCap::Butt && non_empty_contours > 0,
            "the changing width of this stroke is approximated at its round or square caps",
        ),
        (
            non_empty_contours > 1,
            "the changing width of a stroke with several subpaths is applied to each subpath separately",
        ),
    ];
    for (flag, msg) in items {
        if flag {
            diagnostics.push(("VariableStrokeWidthApproximated", msg.to_owned()));
        }
    }
}

/// Half-widths `(h_start, h_end, h_max)` along a centered stroke from `WidthProfile::build`.
pub(crate) fn variable_width_half_extents(
    points: &[WidthPoint],
    weight: f32,
) -> Option<(f32, f32, f32)> {
    if points.is_empty() || !weight.is_finite() || weight <= 0.0 {
        return None;
    }
    let (profile, _) = WidthProfile::build(points).ok()?;
    let w = f64::from(weight);
    let (h0, h1, hmax) = (
        w * profile.eval(0.0),
        w * profile.eval(1.0),
        w * profile.max_ascent,
    );
    let (h0, h1, hmax) = (h0 as f32, h1 as f32, hmax as f32);
    (h0.is_finite() && h1.is_finite() && hmax.is_finite()).then_some((h0, h1, hmax))
}

/// Builds the filled outline of a stroke with `variableWidthPoints`, or reports why it fell back.
pub(crate) fn variable_width_stroke_outline(
    path: &Path,
    stroke: &Stroke,
    open_shape: bool,
    points: &[WidthPoint],
    budget: &RequestMemoryBudget,
) -> DesignResult<VariableWidthOutcome> {
    let mut diagnostics = Vec::new();
    if !stroke.weight.is_finite() || stroke.weight <= 0.0 {
        return Ok(VariableWidthOutcome {
            outline: VariableWidthResult::Drawn(None),
            diagnostics,
        });
    }
    if !stroke.dash_pattern.is_empty() {
        diagnostics.push((
            "StrokeLookNotDrawn",
            "the changing width of this stroke is ignored on dashed strokes; it is an even line"
                .to_owned(),
        ));
        return Ok(VariableWidthOutcome {
            outline: VariableWidthResult::FallbackEven,
            diagnostics,
        });
    }
    if CapShape::is_head(stroke.cap) {
        diagnostics.push((
            "StrokeLookNotDrawn",
            "the changing width of this stroke is ignored with line heads; it is an even line"
                .to_owned(),
        ));
        return Ok(VariableWidthOutcome {
            outline: VariableWidthResult::FallbackEven,
            diagnostics,
        });
    }
    let (profile, notes) = match WidthProfile::build(points) {
        Ok(built) => built,
        Err(diag) => {
            diagnostics.push(diag);
            return Ok(VariableWidthOutcome {
                outline: VariableWidthResult::FallbackEven,
                diagnostics,
            });
        }
    };

    let effective_align = if open_shape {
        StrokeAlign::Center
    } else {
        stroke.align
    };
    let effective_weight = if effective_align == StrokeAlign::Center {
        f64::from(stroke.weight)
    } else {
        f64::from(stroke.weight) * 2.0
    };
    if !is_finite_f32(effective_weight) || !is_finite_f32(effective_weight * profile.max_ascent) {
        diagnostics.push((
            "StrokeLookNotDrawn",
            "the changing width of this stroke overflows finite coordinates; it is an even line"
                .to_owned(),
        ));
        return Ok(VariableWidthOutcome {
            outline: VariableWidthResult::FallbackEven,
            diagnostics,
        });
    }

    let line_cap = match stroke.cap {
        StrokeCap::Round => LineCap::Round,
        StrokeCap::Square => LineCap::Square,
        _ => LineCap::Butt,
    };
    let line_join = match stroke.join {
        StrokeJoin::Miter => LineJoin::Miter,
        StrokeJoin::Bevel => LineJoin::Bevel,
        StrokeJoin::Round => LineJoin::Round,
    };
    let miter_limit = if stroke.miter_limit.is_finite() {
        stroke.miter_limit.max(1.0)
    } else {
        4.0
    };
    let join_look = (line_join, miter_limit);

    let tol = CURVE_TOL_PX.min((effective_weight * profile.max_ascent * 1e-3).max(1e-4));
    let tol2 = tol * tol;

    let (prepared_contours, _contour_res) = prepare_contours(path, budget)?;
    let max_contour_segs = prepared_contours
        .iter()
        .map(|c| c.segs.len())
        .max()
        .unwrap_or(0);
    let _corners_res = budget.try_reserve(max_contour_segs)?;
    let mut builder = Builder {
        pb: PathBuilder::new(),
        parts: 0,
        reserved: budget.try_reserve(path.verbs().len().saturating_mul(PART_BYTES))?,
        budget,
        overflowed: false,
    };

    let mut had_curve = false;
    let mut had_closed = false;
    let mut had_corner = false;
    let mut non_empty_contours = 0usize;
    let mut had_zero_length_with_cap = false;

    for contour in &prepared_contours {
        let segs = &contour.segs;
        let is_closed = contour.is_closed;
        let total_len = contour.total_len;
        if segs.is_empty() || total_len <= POS_EPS {
            if line_cap != LineCap::Butt {
                had_zero_length_with_cap = true;
            }
            continue;
        }
        non_empty_contours += 1;
        had_closed |= is_closed;
        had_curve |= segs.iter().any(|seg| !seg.is_straight);

        let count = segs.len();
        let mut corners = vec![false; count];
        for i in 0..count {
            let next = (i + 1) % count;
            if (is_closed || i + 1 < count) && is_real_corner(segs[i].ends[1], segs[next].ends[0]) {
                corners[i] = true;
                had_corner = true;
            }
        }

        let mut run_parts: Vec<[Edge; 2]> = Vec::new();
        let mut run_has_width = false;
        let mut run_start = segs[0].curve.p0;
        for (i, seg) in segs.iter().enumerate() {
            if run_parts.is_empty() {
                run_start = seg.curve.p0;
                run_has_width = false;
            }
            run_has_width |= build_seg_parts(
                &mut builder,
                seg,
                &profile,
                total_len,
                effective_weight,
                tol2,
                &mut run_parts,
            )?;
            if corners[i] || i + 1 == count {
                if run_has_width {
                    emit_run_ring(&mut builder, run_start, seg.curve.p3, &run_parts);
                }
                run_parts.clear();
            }
        }

        for (i, &is_corner) in corners.iter().enumerate() {
            if !is_corner {
                continue;
            }
            let next = (i + 1) % count;
            let q = if next == 0 {
                0.0
            } else {
                (segs[next].s_start / total_len).clamp(0.0, 1.0)
            };
            let half = effective_weight * profile.eval(q);
            if half > 0.0 {
                let reach = half * f64::from(miter_limit);
                let at = segs[next].curve.p0;
                if !is_finite_f32(at.x + reach)
                    || !is_finite_f32(at.x - reach)
                    || !is_finite_f32(at.y + reach)
                    || !is_finite_f32(at.y - reach)
                {
                    builder.overflowed = true;
                } else {
                    builder.charge()?;
                    push_join_with_half(
                        &mut builder.pb,
                        at,
                        [segs[i].ends[1], segs[next].ends[0]],
                        half,
                        join_look,
                    );
                }
            }
        }

        if !is_closed && line_cap != LineCap::Butt {
            let h_start = effective_weight * profile.eval(0.0);
            if h_start > 0.0 {
                let at = segs[0].curve.p0;
                let reach = h_start * std::f64::consts::SQRT_2;
                if !is_finite_f32(at.x + reach)
                    || !is_finite_f32(at.x - reach)
                    || !is_finite_f32(at.y + reach)
                    || !is_finite_f32(at.y - reach)
                {
                    builder.overflowed = true;
                } else {
                    builder.charge()?;
                    push_cap_with_half(&mut builder.pb, at, -segs[0].ends[0], h_start, line_cap);
                }
            }
            let last = &segs[count - 1];
            let h_end = effective_weight * profile.eval(1.0);
            if h_end > 0.0 {
                let at = last.curve.p3;
                let reach = h_end * std::f64::consts::SQRT_2;
                if !is_finite_f32(at.x + reach)
                    || !is_finite_f32(at.x - reach)
                    || !is_finite_f32(at.y + reach)
                    || !is_finite_f32(at.y - reach)
                {
                    builder.overflowed = true;
                } else {
                    builder.charge()?;
                    push_cap_with_half(&mut builder.pb, at, last.ends[1], h_end, line_cap);
                }
            }
        }
    }

    if builder.overflowed {
        diagnostics.push((
            "StrokeLookNotDrawn",
            "the changing width of this stroke overflows finite coordinates; it is an even line"
                .to_owned(),
        ));
        return Ok(VariableWidthOutcome {
            outline: VariableWidthResult::FallbackEven,
            diagnostics,
        });
    }

    if non_empty_contours == 0 && had_zero_length_with_cap {
        diagnostics.push((
            "StrokeLookNotDrawn",
            "the changing width of this zero-length stroke is ignored; it is an even line"
                .to_owned(),
        ));
        return Ok(VariableWidthOutcome {
            outline: VariableWidthResult::FallbackEven,
            diagnostics,
        });
    }

    push_approximation_diagnostics(
        &mut diagnostics,
        &notes,
        had_curve,
        had_closed,
        had_corner,
        effective_align,
        line_cap,
        non_empty_contours,
    );

    Ok(VariableWidthOutcome {
        outline: VariableWidthResult::Drawn(builder.pb.finish()),
        diagnostics,
    })
}

#[cfg(test)]
mod tests;
