//! Outline builder for strokes of changing width (`variableWidthPoints`).

use kurbo::{CubicBez, ParamCurve, ParamCurveDeriv, PathSeg, Point, Vec2};
use tiny_skia::{LineCap, LineJoin, Path, PathBuilder};

use super::caps::CapShape;
use super::dashes::contours;
use super::offset::{
    MAX_HALVINGS, PART_BYTES, SMOOTH, ends_of, is_line, push_cap_with_half, push_join_with_half,
    side_of,
};
use crate::error::{DesignError, DesignResult};
use crate::ir::{Stroke, StrokeAlign, StrokeCap, StrokeJoin, WidthPoint};
use crate::raster::{MemoryReservation, RequestMemoryBudget};

use profile::{POS_EPS, ProfileNotes, WidthProfile};

mod profile;

const ARC_STEPS: usize = 64;
const CURVE_TOL_PX: f64 = 0.002;
const CUSP_MIN_HALVINGS: u32 = 6;

const GL5_X: [f64; 5] = [
    0.046_910_077_030_668_02,
    0.230_765_344_947_158_45,
    0.5,
    0.769_234_655_052_841_5,
    0.953_089_922_969_331_9,
];
const GL5_W: [f64; 5] = [
    0.118_463_442_528_094_54,
    0.239_314_335_249_683_24,
    0.284_444_444_444_444_44,
    0.239_314_335_249_683_24,
    0.118_463_442_528_094_54,
];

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

fn gl5_arclen(curve: &CubicBez, a: f64, b: f64) -> f64 {
    let dt = b - a;
    if dt <= 0.0 {
        return 0.0;
    }
    let deriv = curve.deriv();
    let mut sum = 0.0;
    for (&x, &w) in GL5_X.iter().zip(&GL5_W) {
        sum += w * deriv.eval(a + x * dt).to_vec2().hypot();
    }
    sum * dt
}

struct ContourSeg {
    curve: CubicBez,
    ends: [Vec2; 2],
    is_straight: bool,
    s_start: f64,
    len: f64,
    arc_table: Option<[f64; ARC_STEPS + 1]>,
}

impl ContourSeg {
    fn new(seg: PathSeg, s_start: f64) -> Option<Self> {
        let curve = seg.to_cubic();
        let ends = ends_of(&curve)?;
        let is_straight = matches!(seg, PathSeg::Line(_)) || is_line(&curve);
        if is_straight {
            let len = (curve.p3 - curve.p0).hypot();
            if len <= 0.0 || !len.is_finite() {
                return None;
            }
            let straight = CubicBez::new(
                curve.p0,
                curve.p0.lerp(curve.p3, 1.0 / 3.0),
                curve.p0.lerp(curve.p3, 2.0 / 3.0),
                curve.p3,
            );
            return Some(Self {
                curve: straight,
                ends,
                is_straight: true,
                s_start,
                len,
                arc_table: None,
            });
        }
        let mut table = [0.0_f64; ARC_STEPS + 1];
        for step in 0..ARC_STEPS {
            let a = step as f64 / ARC_STEPS as f64;
            let b = (step + 1) as f64 / ARC_STEPS as f64;
            table[step + 1] = table[step] + gl5_arclen(&curve, a, b);
        }
        let len = table[ARC_STEPS];
        if len <= 0.0 || !len.is_finite() {
            return None;
        }
        Some(Self {
            curve,
            ends,
            is_straight: false,
            s_start,
            len,
            arc_table: Some(table),
        })
    }

    fn arclen_at(&self, t: f64) -> f64 {
        if t <= 0.0 {
            return 0.0;
        }
        if t >= 1.0 {
            return self.len;
        }
        let Some(table) = &self.arc_table else {
            return t * self.len;
        };
        let scaled = t * ARC_STEPS as f64;
        let idx = (scaled.floor() as usize).min(ARC_STEPS - 1);
        let t0 = idx as f64 / ARC_STEPS as f64;
        table[idx] + gl5_arclen(&self.curve, t0, t)
    }

    fn param_at_arclen(&self, target_s: f64) -> f64 {
        if target_s <= 0.0 {
            return 0.0;
        }
        if target_s >= self.len {
            return 1.0;
        }
        let Some(table) = &self.arc_table else {
            return target_s / self.len;
        };
        let idx = table
            .partition_point(|&s| s <= target_s)
            .saturating_sub(1)
            .min(ARC_STEPS - 1);
        let (mut lo, mut hi) = (
            idx as f64 / ARC_STEPS as f64,
            (idx + 1) as f64 / ARC_STEPS as f64,
        );
        let span = table[idx + 1] - table[idx];
        let mut t = if span > 0.0 {
            lo + (hi - lo) * ((target_s - table[idx]) / span)
        } else {
            0.5 * (lo + hi)
        };
        let deriv = self.curve.deriv();
        for _ in 0..8 {
            let err = self.arclen_at(t) - target_s;
            if err.abs() <= 1e-11 * self.len {
                break;
            }
            if err < 0.0 {
                lo = t;
            } else {
                hi = t;
            }
            let speed = deriv.eval(t).to_vec2().hypot();
            let next = if speed > 1e-9 {
                t - err / speed
            } else {
                0.5 * (lo + hi)
            };
            t = if next > lo && next < hi {
                next
            } else {
                0.5 * (lo + hi)
            };
        }
        t
    }

    fn offset_and_deriv(
        &self,
        profile: &WidthProfile,
        piece: usize,
        total_len: f64,
        weight: f64,
        t: f64,
        sign: f64,
    ) -> (Point, Vec2, f64) {
        let p = self.curve.eval(t);
        let d1_curve = self.curve.deriv();
        let d1 = d1_curve.eval(t).to_vec2();
        let d2 = d1_curve.deriv().eval(t).to_vec2();
        let speed = d1.hypot();
        let q = ((self.s_start + self.arclen_at(t)) / total_len).clamp(0.0, 1.0);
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
            let tangent = if t <= 0.5 { self.ends[0] } else { self.ends[1] };
            let normal = side_of(tangent);
            (p + normal * (sign * h), Vec2::ZERO, 1.0)
        }
    }
}

struct Builder<'b> {
    pb: PathBuilder,
    parts: usize,
    reserved: MemoryReservation,
    budget: &'b RequestMemoryBudget,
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

    fn move_to(&mut self, p: Point) {
        self.pb.move_to(p.x as f32, p.y as f32);
    }

    fn line_to_if_moved(&mut self, prev: Point, to: Point) {
        if (to.x as f32) != (prev.x as f32) || (to.y as f32) != (prev.y as f32) {
            self.pb.line_to(to.x as f32, to.y as f32);
        }
    }

    fn edge(&mut self, edge: Edge) {
        match edge {
            Edge::Line(p0, p1) => self.line_to_if_moved(p0, p1),
            Edge::Quad(_, p1, p2) => {
                self.pb
                    .quad_to(p1.x as f32, p1.y as f32, p2.x as f32, p2.y as f32);
            }
            Edge::Cubic(c) => {
                if c.p0 == c.p1 && c.p2 == c.p3 {
                    self.line_to_if_moved(c.p0, c.p3);
                } else {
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

fn is_real_corner(before: Vec2, after: Vec2) -> bool {
    before.cross(after).abs() >= SMOOTH || before.dot(after) <= 0.0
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
        let (oa, oda, fa) = seg.offset_and_deriv(profile, piece, total_len, weight, ta, sign);
        let (ob, odb, fb) = seg.offset_and_deriv(profile, piece, total_len, weight, tb, sign);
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
            let (_, _, fm) = seg.offset_and_deriv(profile, piece, total_len, weight, tm, sign);
            let cusp_flip =
                (fa * fb < 0.0 || fa * fm < 0.0 || fm * fb < 0.0) && halvings < CUSP_MIN_HALVINGS;
            if cusp_flip {
                ok = false;
            } else {
                for u in [0.25, 0.5, 0.75] {
                    let (ot, _, _) =
                        seg.offset_and_deriv(profile, piece, total_len, weight, ta + u * dt, sign);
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
    for knot in &profile.knots {
        if knot.x > q_start + POS_EPS && knot.x < q_end - POS_EPS {
            let local_s = knot.x * total_len - seg.s_start;
            let t = seg.param_at_arclen(local_s);
            if let Some(&prev) = breaks.last()
                && t > prev + POS_EPS
                && t < 1.0 - POS_EPS
            {
                breaks.push(t);
            }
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
    if !effective_weight.is_finite() || !(effective_weight * profile.max_ascent).is_finite() {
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

    let raw_contours = contours(path);
    let mut builder = Builder {
        pb: PathBuilder::new(),
        parts: 0,
        reserved: budget.try_reserve(path.verbs().len().saturating_mul(PART_BYTES))?,
        budget,
    };

    let mut had_curve = false;
    let mut had_closed = false;
    let mut had_corner = false;
    let mut non_empty_contours = 0usize;
    let mut had_zero_length_with_cap = false;

    for (sides, is_closed) in &raw_contours {
        let mut segs: Vec<ContourSeg> = Vec::with_capacity(sides.len());
        let mut s_acc = 0.0_f64;
        for side in sides {
            if let Some(seg) = ContourSeg::new(side.segment(), s_acc) {
                s_acc += seg.len;
                segs.push(seg);
            }
        }
        let total_len = s_acc;
        if segs.is_empty() || total_len <= POS_EPS {
            if line_cap != LineCap::Butt {
                had_zero_length_with_cap = true;
            }
            continue;
        }
        non_empty_contours += 1;
        had_closed |= *is_closed;
        had_curve |= segs.iter().any(|seg| !seg.is_straight);

        let count = segs.len();
        let mut corners = vec![false; count];
        for i in 0..count {
            let next = (i + 1) % count;
            if (*is_closed || i + 1 < count) && is_real_corner(segs[i].ends[1], segs[next].ends[0])
            {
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
                builder.charge()?;
                push_join_with_half(
                    &mut builder.pb,
                    segs[next].curve.p0,
                    [segs[i].ends[1], segs[next].ends[0]],
                    half,
                    join_look,
                );
            }
        }

        if !*is_closed && line_cap != LineCap::Butt {
            let h_start = effective_weight * profile.eval(0.0);
            if h_start > 0.0 {
                builder.charge()?;
                push_cap_with_half(
                    &mut builder.pb,
                    segs[0].curve.p0,
                    -segs[0].ends[0],
                    h_start,
                    line_cap,
                );
            }
            let last = &segs[count - 1];
            let h_end = effective_weight * profile.eval(1.0);
            if h_end > 0.0 {
                builder.charge()?;
                push_cap_with_half(
                    &mut builder.pb,
                    last.curve.p3,
                    last.ends[1],
                    h_end,
                    line_cap,
                );
            }
        }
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
