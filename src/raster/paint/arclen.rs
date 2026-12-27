//! High-precision Gauss-Legendre arc-length parameterization for stroked contours.

use kurbo::{CubicBez, Line, ParamCurve, ParamCurveDeriv, PathSeg, Point, QuadBez, Vec2};
use tiny_skia::{Path, PathSegment};

use super::offset::{SMOOTH, ends_of, is_line};
use crate::error::{DesignError, DesignResult};
use crate::raster::{MemoryReservation, RequestMemoryBudget};

const ARC_STEPS: usize = 64;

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

/// Whether `v` stays finite after narrowing to `f32` for `tiny_skia::PathBuilder`.
#[inline]
pub(super) fn is_finite_f32(v: f64) -> bool {
    (v as f32).is_finite()
}

/// Whether both coordinates of `p` stay finite after narrowing to `f32`.
#[inline]
pub(super) fn is_finite_f32_point(p: Point) -> bool {
    is_finite_f32(p.x) && is_finite_f32(p.y)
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

pub(super) struct ContourSeg {
    pub(super) curve: CubicBez,
    pub(super) ends: [Vec2; 2],
    pub(super) is_straight: bool,
    pub(super) s_start: f64,
    pub(super) len: f64,
    arc_table: Option<Box<[f64; ARC_STEPS + 1]>>,
}

impl ContourSeg {
    pub(super) fn new(seg: PathSeg, s_start: f64) -> Option<Self> {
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
        let mut table = Box::new([0.0_f64; ARC_STEPS + 1]);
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

    pub(super) fn arclen_at(&self, t: f64) -> f64 {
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

    pub(super) fn param_at_arclen(&self, target_s: f64) -> f64 {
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

    pub(super) fn point_and_tangent_at(&self, local_s: f64) -> (Point, Vec2) {
        let t = self.param_at_arclen(local_s);
        let pos = self.curve.eval(t);
        if self.is_straight {
            return (pos, self.ends[0]);
        }
        let deriv = self.curve.deriv().eval(t).to_vec2();
        let speed = deriv.hypot();
        let tangent = if speed > 1e-9 {
            deriv / speed
        } else if t <= 0.5 {
            self.ends[0]
        } else {
            self.ends[1]
        };
        (pos, tangent)
    }
}

pub(super) struct PreparedContour {
    pub(super) segs: Vec<ContourSeg>,
    pub(super) is_closed: bool,
    pub(super) total_len: f64,
}

/// Reserves contour and arc-table memory up front, then builds parameterized contours.
pub(super) fn prepare_contours(
    path: &Path,
    budget: &RequestMemoryBudget,
) -> DesignResult<(Vec<PreparedContour>, MemoryReservation)> {
    let mut n_contours = 0usize;
    let mut n_segs = 0usize;
    let mut n_curved = 0usize;
    for seg in path.segments() {
        match seg {
            PathSegment::MoveTo(_) => n_contours = n_contours.saturating_add(1),
            PathSegment::LineTo(_) | PathSegment::Close => n_segs = n_segs.saturating_add(1),
            PathSegment::QuadTo(_, _) | PathSegment::CubicTo(_, _, _) => {
                n_segs = n_segs.saturating_add(1);
                n_curved = n_curved.saturating_add(1);
            }
        }
    }
    let overflow = || DesignError::LimitExceeded {
        limit: "MAX_PEAK_REQUEST_BYTES",
        actual: u64::MAX,
        max: budget.limit_bytes() as u64,
    };
    let seg_bytes = n_segs
        .checked_mul(std::mem::size_of::<ContourSeg>())
        .ok_or_else(overflow)?;
    let arc_bytes = n_curved
        .checked_mul(std::mem::size_of::<[f64; ARC_STEPS + 1]>())
        .ok_or_else(overflow)?;
    let contour_bytes = n_contours
        .checked_mul(std::mem::size_of::<PreparedContour>())
        .ok_or_else(overflow)?;
    let total_bytes = seg_bytes
        .checked_add(arc_bytes)
        .and_then(|v| v.checked_add(contour_bytes))
        .ok_or_else(overflow)?;
    let reservation = budget.try_reserve(total_bytes)?;

    let of = |p: tiny_skia::Point| Point::new(f64::from(p.x), f64::from(p.y));
    let mut out = Vec::with_capacity(n_contours);
    let (mut start, mut last) = (Point::ZERO, Point::ZERO);
    let mut iter = path.segments();
    while let Some(segment) = iter.next() {
        let seg = match segment {
            PathSegment::MoveTo(p) => {
                (start, last) = (of(p), of(p));
                let cap = iter
                    .clone()
                    .take_while(|s| !matches!(s, PathSegment::MoveTo(_)))
                    .count();
                out.push(PreparedContour {
                    segs: Vec::with_capacity(cap),
                    is_closed: false,
                    total_len: 0.0,
                });
                continue;
            }
            PathSegment::LineTo(p) => PathSeg::Line(Line::new(last, of(p))),
            PathSegment::QuadTo(q, p) => PathSeg::Quad(QuadBez::new(last, of(q), of(p))),
            PathSegment::CubicTo(a, b, p) => {
                PathSeg::Cubic(CubicBez::new(last, of(a), of(b), of(p)))
            }
            PathSegment::Close => PathSeg::Line(Line::new(last, start)),
        };
        last = seg.end();
        let Some(contour) = out.last_mut() else {
            continue;
        };
        contour.is_closed |= segment == PathSegment::Close;
        if let Some(cseg) = ContourSeg::new(seg, contour.total_len) {
            contour.total_len += cseg.len;
            contour.segs.push(cseg);
        }
    }
    Ok((out, reservation))
}

pub(super) fn is_real_corner(before: Vec2, after: Vec2) -> bool {
    before.cross(after).abs() >= SMOOTH || before.dot(after) <= 0.0
}

/// Evaluates `(point, unit_tangent)` at arc length `s` along a sequence of contour segments.
pub(super) fn sample_contour(segs: &[ContourSeg], is_closed: bool, s: f64) -> (Point, Vec2) {
    let count = segs.len();
    let idx = segs
        .partition_point(|seg| seg.s_start + seg.len < s)
        .min(count - 1);
    let seg = &segs[idx];
    let local_s = (s - seg.s_start).clamp(0.0, seg.len);
    let (pt, tan) = seg.point_and_tangent_at(local_s);

    // At a sharp corner between two segments, average incoming and outgoing tangents symmetrically.
    let eps = 1e-6;
    if local_s <= eps && (idx > 0 || is_closed) {
        let prev = &segs[(idx + count - 1) % count];
        if is_real_corner(prev.ends[1], seg.ends[0]) {
            let sum = prev.ends[1] + seg.ends[0];
            if sum.hypot() > 1e-9 {
                return (seg.curve.p0, sum.normalize());
            }
            return (seg.curve.p0, seg.ends[0]);
        }
    } else if seg.len - local_s <= eps && (idx + 1 < count || is_closed) {
        let next = &segs[(idx + 1) % count];
        if is_real_corner(seg.ends[1], next.ends[0]) {
            let sum = seg.ends[1] + next.ends[0];
            if sum.hypot() > 1e-9 {
                return (seg.curve.p3, sum.normalize());
            }
            return (seg.curve.p3, seg.ends[1]);
        }
    }
    (pt, tan)
}
