//! Outline builder for strokes of changing width (`variableWidthPoints`).

use kurbo::{CubicBez, ParamCurve, Point};
use tiny_skia::{LineCap, LineJoin, Path, PathBuilder};

use super::arclen::{
    ChordSeg, is_finite_f32, is_finite_f32_point, is_real_corner, prepare_chord_contours,
};
use super::caps::CapShape;
use super::offset::{PART_BYTES, push_cap_with_half, push_join_with_half, side_of};
use crate::error::{DesignError, DesignResult};
use crate::ir::{Stroke, StrokeAlign, StrokeCap, StrokeJoin, WidthPoint};
use crate::raster::{MemoryReservation, RequestMemoryBudget};

use profile::{POS_EPS, ProfileNotes, WidthProfile};

mod profile;

const CURVE_END_STUB_START: f64 = 0.05;
const CURVE_END_STUB_END: f64 = 0.95;
const CURVE_SUBDIV_TOL_REL: f64 = 0.01;
const MAX_SUBDIV_DEPTH: u32 = 8;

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

    fn pb_points(self) -> usize {
        match self {
            Self::Line(..) => 1,
            Self::Quad(..) => 2,
            Self::Cubic(..) => 3,
        }
    }
}

struct EdgeList {
    items: Vec<Edge>,
    res: MemoryReservation,
}

impl EdgeList {
    fn new(budget: &RequestMemoryBudget) -> DesignResult<Self> {
        Ok(Self {
            items: Vec::new(),
            res: budget.try_reserve(0)?,
        })
    }

    fn push(&mut self, edge: Edge, budget: &RequestMemoryBudget) -> DesignResult<()> {
        let cap = self.items.capacity();
        if self.items.len() == cap {
            let ovf = || DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: budget.limit_bytes() as u64,
            };
            let next = if cap == 0 {
                4
            } else {
                cap.checked_mul(2).ok_or_else(ovf)?
            };
            let next_bytes = next
                .checked_mul(std::mem::size_of::<Edge>())
                .ok_or_else(ovf)?;
            self.res.resize(next_bytes)?;
            self.items
                .try_reserve_exact(next - self.items.len())
                .map_err(|_| ovf())?;
            let actual_bytes = self
                .items
                .capacity()
                .checked_mul(std::mem::size_of::<Edge>())
                .ok_or_else(ovf)?;
            if actual_bytes > self.res.bytes() {
                self.res.resize(actual_bytes)?;
            }
        }
        self.items.push(edge);
        Ok(())
    }

    fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    fn clear(&mut self) {
        self.items.clear();
    }

    fn as_slice(&self) -> &[Edge] {
        &self.items
    }
}

struct Builder<'b> {
    pb: PathBuilder,
    pb_verbs: usize,
    pb_points: usize,
    extra_pb_bytes: usize,
    reserved: MemoryReservation,
    budget: &'b RequestMemoryBudget,
    overflowed: bool,
    hit_depth_limit: bool,
    had_curved_interior_knot: bool,
}

impl Builder<'_> {
    fn reserve_pb(
        &mut self,
        add_verbs: usize,
        add_points: usize,
        add_extra: usize,
    ) -> DesignResult<()> {
        let ovf = || DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: u64::MAX,
            max: self.budget.limit_bytes() as u64,
        };
        let verbs = self.pb_verbs.checked_add(add_verbs).ok_or_else(ovf)?;
        let points = self.pb_points.checked_add(add_points).ok_or_else(ovf)?;
        let extra = self.extra_pb_bytes.checked_add(add_extra).ok_or_else(ovf)?;
        let verbs_cap = if verbs == 0 {
            0
        } else {
            verbs.checked_next_power_of_two().ok_or_else(ovf)?.max(8)
        };
        let points_cap = if points == 0 {
            0
        } else {
            points.checked_next_power_of_two().ok_or_else(ovf)?.max(4)
        };
        let needed = verbs_cap
            .checked_add(points_cap.checked_mul(8).ok_or_else(ovf)?)
            .and_then(|n| n.checked_add(extra))
            .ok_or_else(ovf)?;
        if needed > self.reserved.bytes() {
            self.reserved.resize(needed)?;
        }
        self.pb_verbs = verbs;
        self.pb_points = points;
        self.extra_pb_bytes = extra;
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

fn eval_seg_side(
    seg: &ChordSeg,
    profile: &WidthProfile,
    total_len: f64,
    weight: f64,
    sign: f64,
    q: f64,
) -> (Point, f64) {
    let local_s = (q * total_len - seg.s_start).clamp(0.0, seg.len);
    let (pos, normal) = seg.sample_local(local_s);
    let h = weight * profile.eval(q);
    (pos + normal * (sign * h), h)
}

#[allow(clippy::too_many_arguments)]
fn subdivide_curve_side(
    builder: &mut Builder<'_>,
    seg: &ChordSeg,
    profile: &WidthProfile,
    total_len: f64,
    weight: f64,
    sign: f64,
    (qa, qb): (f64, f64),
    depth: u32,
    out: &mut EdgeList,
) -> DesignResult<bool> {
    let dq = qb - qa;
    let (p0, h0) = eval_seg_side(seg, profile, total_len, weight, sign, qa);
    let (pa, ha) = eval_seg_side(seg, profile, total_len, weight, sign, qa + 0.25 * dq);
    let (pb, hb) = eval_seg_side(seg, profile, total_len, weight, sign, qa + 0.75 * dq);
    let (p3, h3) = eval_seg_side(seg, profile, total_len, weight, sign, qb);
    let p1 = Point::new(
        (24.0 * pa.x - 8.0 * pb.x - 10.0 * p0.x + 3.0 * p3.x) / 9.0,
        (24.0 * pa.y - 8.0 * pb.y - 10.0 * p0.y + 3.0 * p3.y) / 9.0,
    );
    let p2 = Point::new(
        (24.0 * pb.x - 8.0 * pa.x - 10.0 * p3.x + 3.0 * p0.x) / 9.0,
        (24.0 * pb.y - 8.0 * pa.y - 10.0 * p3.y + 3.0 * p0.y) / 9.0,
    );
    let cubic = CubicBez::new(p0, p1, p2, p3);
    let qm = 0.5 * (qa + qb);
    let (om, hm) = eval_seg_side(seg, profile, total_len, weight, sign, qm);
    let has_width = h0 > 0.0 || ha > 0.0 || hm > 0.0 || hb > 0.0 || h3 > 0.0;
    let bm = cubic.eval(0.5);
    let euc_mid = (bm - om).hypot();
    let ctrl_len = (p1 - p0).hypot() + (p2 - p1).hypot() + (p3 - p2).hypot();
    if ctrl_len > 1e-9 && euc_mid > CURVE_SUBDIV_TOL_REL * ctrl_len {
        if depth < MAX_SUBDIV_DEPTH {
            let mut w = has_width;
            w |= subdivide_curve_side(
                builder,
                seg,
                profile,
                total_len,
                weight,
                sign,
                (qa, qm),
                depth + 1,
                out,
            )?;
            w |= subdivide_curve_side(
                builder,
                seg,
                profile,
                total_len,
                weight,
                sign,
                (qm, qb),
                depth + 1,
                out,
            )?;
            return Ok(w);
        }
        builder.hit_depth_limit = true;
    }
    out.push(Edge::Cubic(cubic), builder.budget)?;
    Ok(has_width)
}

#[allow(clippy::too_many_arguments)]
fn emit_straight_subinterval(
    builder: &mut Builder<'_>,
    seg: &ChordSeg,
    profile: &WidthProfile,
    piece: usize,
    total_len: f64,
    weight: f64,
    (qa, qb): (f64, f64),
    left_out: &mut EdgeList,
    right_out: &mut EdgeList,
) -> DesignResult<bool> {
    let ta = ((qa * total_len - seg.s_start) / seg.len).clamp(0.0, 1.0);
    let tb = ((qb * total_len - seg.s_start) / seg.len).clamp(0.0, 1.0);
    let pa = seg.curve.p0.lerp(seg.curve.p3, ta);
    let pb = seg.curve.p0.lerp(seg.curve.p3, tb);
    let normal = side_of(seg.ends[0]);
    let dq = qb - qa;
    let (aa, daa) = profile.eval_piece(piece, qa);
    let (ab, dab) = profile.eval_piece(piece, qb);
    let h0 = weight * aa;
    let h3 = weight * ab;
    let h1 = weight * (aa + (dq / 3.0) * daa);
    let h2 = weight * (ab - (dq / 3.0) * dab);
    if h1 < 0.0 || h2 < 0.0 {
        let mut w = false;
        w |= subdivide_curve_side(
            builder,
            seg,
            profile,
            total_len,
            weight,
            -1.0,
            (qa, qb),
            0,
            left_out,
        )?;
        w |= subdivide_curve_side(
            builder,
            seg,
            profile,
            total_len,
            weight,
            1.0,
            (qa, qb),
            0,
            right_out,
        )?;
        return Ok(w);
    }
    let has_width = h0 > 0.0 || h1 > 0.0 || h2 > 0.0 || h3 > 0.0;
    if profile.is_piece_linear(piece) {
        left_out.push(
            Edge::Line(pa - normal * h0, pb - normal * h3),
            builder.budget,
        )?;
        right_out.push(
            Edge::Line(pa + normal * h0, pb + normal * h3),
            builder.budget,
        )?;
    } else if profile.is_piece_quadratic(piece) {
        let mid = pa.midpoint(pb);
        let h_mid = weight * (aa + 0.5 * dq * daa);
        left_out.push(
            Edge::Quad(pa - normal * h0, mid - normal * h_mid, pb - normal * h3),
            builder.budget,
        )?;
        right_out.push(
            Edge::Quad(pa + normal * h0, mid + normal * h_mid, pb + normal * h3),
            builder.budget,
        )?;
    } else {
        let c1 = pa.lerp(pb, 1.0 / 3.0);
        let c2 = pa.lerp(pb, 2.0 / 3.0);
        left_out.push(
            Edge::Cubic(CubicBez::new(
                pa - normal * h0,
                c1 - normal * h1,
                c2 - normal * h2,
                pb - normal * h3,
            )),
            builder.budget,
        )?;
        right_out.push(
            Edge::Cubic(CubicBez::new(
                pa + normal * h0,
                c1 + normal * h1,
                c2 + normal * h2,
                pb + normal * h3,
            )),
            builder.budget,
        )?;
    }
    Ok(has_width)
}

#[allow(clippy::too_many_arguments)]
fn build_seg_edges(
    builder: &mut Builder<'_>,
    seg: &ChordSeg,
    profile: &WidthProfile,
    total_len: f64,
    weight: f64,
    left_out: &mut EdgeList,
    right_out: &mut EdgeList,
) -> DesignResult<bool> {
    let q_start = (seg.s_start / total_len).clamp(0.0, 1.0);
    let q_end = ((seg.s_start + seg.len) / total_len).clamp(0.0, 1.0);
    if q_end - q_start <= POS_EPS {
        return Ok(false);
    }

    if seg.is_straight() {
        let first_knot = profile.knots.partition_point(|k| k.x <= q_start + POS_EPS);
        let inner_count = profile.knots[first_knot..]
            .iter()
            .take_while(|k| k.x < q_end - POS_EPS)
            .count();
        let breaks_cap = inner_count + 2;
        let _breaks_res = builder
            .budget
            .try_reserve(breaks_cap.saturating_mul(std::mem::size_of::<f64>()))?;
        let mut breaks: Vec<f64> = Vec::with_capacity(breaks_cap);
        breaks.push(q_start);
        for knot in &profile.knots[first_knot..first_knot + inner_count] {
            if let Some(&prev) = breaks.last()
                && knot.x > prev + POS_EPS
            {
                breaks.push(knot.x);
            }
        }
        breaks.push(q_end);
        let mut has_width = false;
        for pair in breaks.windows(2) {
            let (qa, qb) = (pair[0], pair[1]);
            let piece = profile.piece_for(0.5 * (qa + qb));
            has_width |= emit_straight_subinterval(
                builder,
                seg,
                profile,
                piece,
                total_len,
                weight,
                (qa, qb),
                left_out,
                right_out,
            )?;
        }
        return Ok(has_width);
    }

    // Curved segments split at global q = 0.05, q = 0.95, segment borders, and interior width knots.
    if profile.knots.len() > 2 {
        builder.had_curved_interior_knot = true;
    }
    let first_knot = profile.knots.partition_point(|k| k.x <= q_start + POS_EPS);
    let inner_knots = profile.knots[first_knot..]
        .iter()
        .take_while(|k| k.x < q_end - POS_EPS);
    let cuts_cap = 4 + inner_knots.clone().count();
    let _cuts_res = builder
        .budget
        .try_reserve(cuts_cap.saturating_mul(2 * std::mem::size_of::<f64>()))?;
    let mut raw_cuts: Vec<f64> = Vec::with_capacity(cuts_cap);
    raw_cuts.push(q_start);
    for stub in [CURVE_END_STUB_START, CURVE_END_STUB_END] {
        if stub > q_start + POS_EPS && stub < q_end - POS_EPS {
            raw_cuts.push(stub);
        }
    }
    for knot in inner_knots {
        raw_cuts.push(knot.x);
    }
    raw_cuts.push(q_end);
    raw_cuts.sort_by(f64::total_cmp);
    let mut cuts: Vec<f64> = Vec::with_capacity(raw_cuts.len());
    for q in raw_cuts {
        if cuts.last().is_none_or(|&prev| q - prev > POS_EPS) {
            cuts.push(q);
        }
    }

    let mut has_width = false;
    for pair in cuts.windows(2) {
        let interval = (pair[0], pair[1]);
        has_width |= subdivide_curve_side(
            builder, seg, profile, total_len, weight, -1.0, interval, 0, left_out,
        )?;
        has_width |= subdivide_curve_side(
            builder, seg, profile, total_len, weight, 1.0, interval, 0, right_out,
        )?;
    }
    Ok(has_width)
}

fn emit_run_ring(
    builder: &mut Builder<'_>,
    start_pt: Point,
    end_pt: Point,
    left_edges: &[Edge],
    right_edges: &[Edge],
) -> DesignResult<()> {
    let (Some(left_first), Some(left_last), Some(right_last)) =
        (left_edges.first(), left_edges.last(), right_edges.last())
    else {
        return Ok(());
    };
    let add_verbs = 5 + left_edges.len() + right_edges.len();
    let add_points = 4
        + left_edges.iter().map(|e| e.pb_points()).sum::<usize>()
        + right_edges.iter().map(|e| e.pb_points()).sum::<usize>();
    builder.reserve_pb(add_verbs, add_points, 0)?;
    builder.move_to(start_pt);
    builder.line_to_if_moved(start_pt, left_first.start());
    for &edge in left_edges {
        builder.edge(edge);
    }
    builder.line_to_if_moved(left_last.end(), end_pt);
    builder.line_to_if_moved(end_pt, right_last.end());
    for &edge in right_edges.iter().rev() {
        builder.edge(edge.reverse());
    }
    builder.pb.close();
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn emit_corner_join(
    builder: &mut Builder<'_>,
    prev: &ChordSeg,
    curr: &ChordSeg,
    profile: &WidthProfile,
    total_len: f64,
    weight: f64,
    line_join: LineJoin,
    miter_limit: f32,
) -> DesignResult<()> {
    let q_end = ((prev.s_start + prev.len) / total_len).clamp(0.0, 1.0);
    let q_start = (curr.s_start / total_len).clamp(0.0, 1.0);
    let (ap, dap) = profile.eval_at(q_end);
    let (ac, dac) = profile.eval_at(q_start);
    let hp = weight * ap;
    let hc = weight * ac;
    let max_h = hp.max(hc);
    if max_h <= 0.0 {
        return Ok(());
    }

    let at = curr.curve.p0;
    let tp = prev.ends[1];
    let tc = curr.ends[0];
    if line_join == LineJoin::Round {
        let reach = max_h * f64::from(miter_limit);
        if !is_finite_f32(at.x + reach)
            || !is_finite_f32(at.x - reach)
            || !is_finite_f32(at.y + reach)
            || !is_finite_f32(at.y - reach)
        {
            builder.overflowed = true;
        } else {
            builder.reserve_pb(0, 0, PART_BYTES)?;
            push_join_with_half(
                &mut builder.pb,
                at,
                [tp, tc],
                max_h,
                (line_join, miter_limit),
            );
        }
        return Ok(());
    }

    let cross = tp.cross(tc);
    let outer_sign = if cross >= 0.0 { -1.0 } else { 1.0 };
    let np = side_of(tp) * outer_sign;
    let nc = side_of(tc) * outer_sign;
    let p_end = at + np * hp;
    let p_start = at + nc * hc;
    if !is_finite_f32_point(at) || !is_finite_f32_point(p_end) || !is_finite_f32_point(p_start) {
        builder.overflowed = true;
        return Ok(());
    }

    let miter_pt = if line_join == LineJoin::Miter {
        let dhp = weight * dap / total_len;
        let dhc = weight * dac / total_len;
        // Figma outer miter rays tilt outward by +|dh/ds| * N_out even where dh/ds < 0.
        let dp = tp + np * dhp.abs();
        let dc = tc + nc * dhc.abs();
        let det = dp.cross(dc);
        if det.abs() > 1e-12 {
            let rhs = p_start - p_end;
            let t = rhs.cross(dc) / det;
            let u = rhs.cross(dp) / det;
            if t >= 0.0 && u <= 0.0 {
                let candidate = p_end + dp * t;
                let max_reach = f64::from(miter_limit) * max_h;
                if (candidate - at).hypot() <= max_reach && is_finite_f32_point(candidate) {
                    Some(candidate)
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };

    let (first_pt, second_pt) = if cross >= 0.0 {
        (p_end, p_start)
    } else {
        (p_start, p_end)
    };
    builder.reserve_pb(5, 4, 0)?;
    builder.move_to(at);
    builder.line_to_if_moved(at, first_pt);
    if let Some(m) = miter_pt {
        builder.line_to_if_moved(first_pt, m);
        builder.line_to_if_moved(m, second_pt);
    } else {
        builder.line_to_if_moved(first_pt, second_pt);
    }
    builder.pb.close();
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn push_approximation_diagnostics(
    diagnostics: &mut Vec<(&'static str, String)>,
    notes: &ProfileNotes,
    hit_depth_limit: bool,
    had_curved_interior_knot: bool,
    had_non_miter_corner: bool,
    effective_align: StrokeAlign,
    line_cap: LineCap,
    non_empty_contours: usize,
) {
    let items = [
        (
            hit_depth_limit,
            "the changing width of this curve hit the subdivision depth limit",
        ),
        (
            had_curved_interior_knot,
            "the changing width of this curve has interior width points; splitting at interior knots is approximated",
        ),
        (
            notes.clamped_values,
            "some width points had out-of-range, duplicate or invalid values and were clamped",
        ),
        (
            effective_align == StrokeAlign::Outside,
            "the changing width of an outside-aligned stroke is approximated",
        ),
        (
            had_non_miter_corner,
            "the changing width of this stroke is approximated at bevel or round corners",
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
    // Figma does not double strokeWeight for INSIDE (and OUTSIDE mirrors INSIDE).
    let effective_weight = f64::from(stroke.weight);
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

    let (prepared_contours, _contour_res) = prepare_chord_contours(path, budget)?;
    let max_contour_segs = prepared_contours
        .iter()
        .map(|c| c.segs.len())
        .max()
        .unwrap_or(0);
    let _corners_res = budget.try_reserve(max_contour_segs)?;
    let mut builder = Builder {
        pb: PathBuilder::new(),
        pb_verbs: 0,
        pb_points: 0,
        extra_pb_bytes: 0,
        reserved: budget.try_reserve(0)?,
        budget,
        overflowed: false,
        hit_depth_limit: false,
        had_curved_interior_knot: false,
    };

    let mut had_non_miter_corner = false;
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

        let count = segs.len();
        let mut corners = vec![false; count];
        for i in 0..count {
            let next = (i + 1) % count;
            if (is_closed || i + 1 < count) && is_real_corner(segs[i].ends[1], segs[next].ends[0]) {
                corners[i] = true;
                if line_join != LineJoin::Miter {
                    had_non_miter_corner = true;
                }
            }
        }

        let mut left_edges = EdgeList::new(budget)?;
        let mut right_edges = EdgeList::new(budget)?;
        let mut run_has_width = false;
        let mut run_start = segs[0].curve.p0;
        for (i, seg) in segs.iter().enumerate() {
            if left_edges.is_empty() {
                run_start = seg.curve.p0;
                run_has_width = false;
            }
            run_has_width |= build_seg_edges(
                &mut builder,
                seg,
                &profile,
                total_len,
                effective_weight,
                &mut left_edges,
                &mut right_edges,
            )?;
            if corners[i] || i + 1 == count {
                if run_has_width {
                    emit_run_ring(
                        &mut builder,
                        run_start,
                        seg.curve.p3,
                        left_edges.as_slice(),
                        right_edges.as_slice(),
                    )?;
                }
                left_edges.clear();
                right_edges.clear();
            }
        }

        for (i, &is_corner) in corners.iter().enumerate() {
            if !is_corner {
                continue;
            }
            let next = (i + 1) % count;
            emit_corner_join(
                &mut builder,
                &segs[i],
                &segs[next],
                &profile,
                total_len,
                effective_weight,
                line_join,
                miter_limit,
            )?;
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
                    builder.reserve_pb(0, 0, PART_BYTES)?;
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
                    builder.reserve_pb(0, 0, PART_BYTES)?;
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
        builder.hit_depth_limit,
        builder.had_curved_interior_knot,
        had_non_miter_corner,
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
