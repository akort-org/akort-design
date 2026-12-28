//! The shapes at the ends of a line.
use std::borrow::Cow;
use std::f32::consts::FRAC_1_SQRT_2;

use kurbo::{ParamCurve, PathSeg};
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
/// One `f32` ULP relative distance tolerance, matching `f32` path coordinates and stroke weights.
const TOUCH_REL_TOL: f64 = f32::EPSILON as f64;
const TOUCH_H_MIN: f64 = TOUCH_REL_TOL * (TOUCH_REL_TOL - 2.0);
const TOUCH_MIN_SQ: f64 = 1.0 + TOUCH_H_MIN;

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
            let side = if is_last { sides.last() } else { sides.first() };
            let tip = side.map_or(kurbo::Point::ZERO, |s| {
                if is_last {
                    s.segment().end()
                } else {
                    s.segment().start()
                }
            });
            let outward = if cut > 0.0
                && let Some((i, t)) = cut_from_end(&sides, cut, is_last)
            {
                (tip - sides[i].segment().eval(t)).normalize()
            } else {
                let tangents = side.and_then(|side| ends_of(&side.segment().to_cubic()));
                match tangents {
                    // The same direction as that of the line, whose corners the cap shares.
                    Some([_, end]) if is_last => end,
                    Some([start, _]) => -start,
                    None => {
                        let near = f64::from(weight * 0.01).min(whole);
                        let from = point_at(&sides, if is_last { whole - near } else { near });
                        (tip - from).normalize()
                    }
                }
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

/// First point walking from an end where the subpath reaches Euclidean distance `cut` from that tip.
fn cut_from_end(sides: &[Side], cut: f64, is_last: bool) -> Option<(usize, f64)> {
    let last_side = sides.len().checked_sub(1)?;
    if cut <= 0.0 {
        return Some(if is_last { (last_side, 1.0) } else { (0, 0.0) });
    }
    let tip = if is_last {
        sides[last_side].segment().end()
    } else {
        sides[0].segment().start()
    };
    for step in 0..sides.len() {
        let i = if is_last { last_side - step } else { step };
        if let Some(u) = segment_crosses_circle(sides[i].segment(), tip, cut, is_last) {
            return Some((i, if is_last { 1.0 - u } else { u }));
        }
    }
    None
}

fn segment_crosses_circle(seg: PathSeg, tip: kurbo::Point, cut: f64, reverse: bool) -> Option<f64> {
    let inv_cut = 1.0 / cut;
    if !inv_cut.is_finite() {
        return None;
    }
    let scaled = |p: kurbo::Point| (p - tip) * inv_cut;
    let eval_h = |u: f64| scaled(seg.eval(if reverse { 1.0 - u } else { u })).hypot2() - 1.0;
    if eval_h(0.0) >= TOUCH_H_MIN {
        return Some(0.0);
    }
    match seg {
        PathSeg::Line(line) => {
            let (a, b) = if reverse {
                (line.p1, line.p0)
            } else {
                (line.p0, line.p1)
            };
            let (sa, sb) = (scaled(a), scaled(b));
            let sb_sq = sb.hypot2();
            if sb_sq < TOUCH_MIN_SQ {
                return None;
            }
            if sb_sq < 1.0 {
                return Some(1.0);
            }
            let d = sb - sa;
            let aa = d.hypot2();
            if aa <= 0.0 || !aa.is_finite() {
                return None;
            }
            let (bb, cc) = (sa.dot(d), sa.hypot2() - 1.0);
            let disc = (bb * bb - aa * cc).max(0.0);
            Some(((-bb + disc.sqrt()) / aa).clamp(0.0, 1.0))
        }
        PathSeg::Quad(q) => {
            let pts = if reverse {
                [q.p2, q.p1, q.p0]
            } else {
                [q.p0, q.p1, q.p2]
            };
            let qv = pts.map(scaled);
            if qv.iter().all(|v| v.hypot2() < TOUCH_MIN_SQ) {
                return None;
            }
            first_circle_contact(deriv_quad(qv), eval_h)
        }
        PathSeg::Cubic(c) => {
            let pts = if reverse {
                [c.p3, c.p2, c.p1, c.p0]
            } else {
                [c.p0, c.p1, c.p2, c.p3]
            };
            let cv = pts.map(scaled);
            if cv.iter().all(|v| v.hypot2() < TOUCH_MIN_SQ) {
                return None;
            }
            first_circle_contact(deriv_cubic(cv), eval_h)
        }
    }
}

fn deriv_quad(q: [kurbo::Vec2; 3]) -> [f64; 4] {
    let v = [q[1] - q[0], q[2] - q[1]];
    [
        q[0].dot(v[0]),
        (q[0].dot(v[1]) + 2.0 * q[1].dot(v[0])) / 3.0,
        (2.0 * q[1].dot(v[1]) + q[2].dot(v[0])) / 3.0,
        q[2].dot(v[1]),
    ]
}

fn deriv_cubic(q: [kurbo::Vec2; 4]) -> [f64; 6] {
    let v = [q[1] - q[0], q[2] - q[1], q[3] - q[2]];
    [
        q[0].dot(v[0]),
        0.4 * q[0].dot(v[1]) + 0.6 * q[1].dot(v[0]),
        0.1 * q[0].dot(v[2]) + 0.6 * q[1].dot(v[1]) + 0.3 * q[2].dot(v[0]),
        0.3 * q[1].dot(v[2]) + 0.6 * q[2].dot(v[1]) + 0.1 * q[3].dot(v[0]),
        0.6 * q[2].dot(v[2]) + 0.4 * q[3].dot(v[1]),
        q[3].dot(v[2]),
    ]
}

fn split_bernstein<const N: usize>(mut work: [f64; N]) -> ([f64; N], [f64; N]) {
    let mut left = [0.0; N];
    let mut right = [0.0; N];
    left[0] = work[0];
    right[N - 1] = work[N - 1];
    for k in 1..N {
        for i in 0..N - k {
            work[i] = 0.5 * (work[i] + work[i + 1]);
        }
        left[k] = work[0];
        right[N - 1 - k] = work[N - 1 - k];
    }
    (left, right)
}

fn eval_bernstein<const N: usize>(mut work: [f64; N], s: f64) -> f64 {
    let t = 1.0 - s;
    for k in 1..N {
        for i in 0..N - k {
            work[i] = t * work[i] + s * work[i + 1];
        }
    }
    work[0]
}

fn sign_changes(b: &[f64]) -> (u8, i8) {
    let mut changes = 0u8;
    let mut first = 0i8;
    let mut prev = 0i8;
    for &c in b {
        let s = if c > 0.0 {
            1
        } else if c < 0.0 {
            -1
        } else {
            0
        };
        if s != 0 {
            if first == 0 {
                first = s;
            } else if s != prev {
                changes += 1;
            }
            prev = s;
        }
    }
    (changes, first)
}

fn find_deriv_roots<const M: usize>(deriv: [f64; M]) -> Vec<f64> {
    const MAX_DEPTH: u8 = 52;
    const MAX_VISITS: u32 = 2048;
    let mut roots = Vec::with_capacity(M);
    let mut stack = Vec::with_capacity(64);
    stack.push((deriv, 0.0_f64, 1.0_f64, 0_u8));
    let mut visits = 0_u32;
    while let Some((d, lo, hi, depth)) = stack.pop() {
        visits += 1;
        let (changes, first_sign) = sign_changes(&d);
        if changes == 0 {
            continue;
        }
        if changes == 1 {
            let (mut a, mut c) = (0.0_f64, 1.0_f64);
            for _ in 0..MAX_DEPTH {
                let s = 0.5 * (a + c);
                let v = eval_bernstein(d, s);
                if v == 0.0 {
                    a = s;
                    c = s;
                    break;
                }
                if (v > 0.0) == (first_sign > 0) {
                    a = s;
                } else {
                    c = s;
                }
            }
            roots.push(lo + (hi - lo) * 0.5 * (a + c));
            continue;
        }
        if depth >= MAX_DEPTH || visits >= MAX_VISITS {
            roots.push(0.5 * (lo + hi));
            continue;
        }
        let (left, right) = split_bernstein(d);
        let mid = 0.5 * (lo + hi);
        if left[M - 1] == 0.0 {
            roots.push(mid);
        }
        stack.push((right, mid, hi, depth + 1));
        stack.push((left, lo, mid, depth + 1));
    }
    roots.sort_by(f64::total_cmp);
    roots
}

/// First `u` in `[0, 1]` where distance reaches `cut` (or touches within `TOUCH_REL_TOL`), via monotone spans between `h'` roots.
fn first_circle_contact<const M: usize>(
    deriv: [f64; M],
    eval_h: impl Fn(f64) -> f64,
) -> Option<f64> {
    const BISECT_STEPS: u8 = 52;
    if !deriv.iter().all(|c| c.is_finite()) {
        return None;
    }
    let mut stops = find_deriv_roots(deriv);
    stops.retain(|&u| u > 0.0 && u < 1.0);
    stops.dedup();
    stops.push(1.0);
    let mut prev_u = 0.0;
    for idx in 0..stops.len() {
        let u = stops[idx];
        let hu = eval_h(u);
        if hu >= 0.0 {
            let (mut a, mut c) = (prev_u, u);
            for _ in 0..BISECT_STEPS {
                let mid = 0.5 * (a + c);
                if eval_h(mid) >= 0.0 {
                    c = mid;
                } else {
                    a = mid;
                }
            }
            return Some(0.5 * (a + c));
        }
        if hu >= TOUCH_H_MIN {
            let rises_next = stops
                .get(idx + 1)
                .is_some_and(|&next_u| eval_h(next_u) > hu);
            if !rises_next {
                return Some(u);
            }
        }
        prev_u = u;
    }
    None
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

/// `path` without the given Euclidean lengths at the start and the end of each open subpath.
pub(crate) fn trim_ends(path: &Path, cut: impl Fn(usize) -> [f32; 2]) -> Option<Path> {
    let mut pb = PathBuilder::new();
    for (at, (sides, is_closed)) in contours(path).iter().enumerate() {
        if sides.is_empty() {
            continue;
        }
        if *is_closed {
            for (i, side) in sides.iter().enumerate() {
                side.push_range(0.0, 1.0, i == 0, &mut pb);
            }
            pb.close();
            continue;
        }
        let [start, end] = cut(at);
        let Some((from_i, from_t)) = cut_from_end(sides, f64::from(start), false) else {
            continue;
        };
        let Some((to_i, to_t)) = cut_from_end(sides, f64::from(end), true) else {
            continue;
        };
        if from_i > to_i || (from_i == to_i && from_t >= to_t) {
            continue;
        }
        let mut starts = true;
        for (i, side) in sides.iter().enumerate().take(to_i + 1).skip(from_i) {
            let a = if i == from_i { from_t } else { 0.0 };
            let b = if i == to_i { to_t } else { 1.0 };
            if b > a {
                side.push_range(a, b, starts, &mut pb);
                starts = false;
            }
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
