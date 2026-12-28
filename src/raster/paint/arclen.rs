//! 32-segment uniform-`t` chord arc-length parameterization shared by stroke effects.

use kurbo::{CubicBez, Line, ParamCurve, ParamCurveDeriv, PathSeg, Point, QuadBez, Vec2};
use tiny_skia::{Path, PathSegment};

use super::offset::{SMOOTH, ends_of, is_line, side_of};
use crate::error::{DesignError, DesignResult};
use crate::raster::{MemoryReservation, RequestMemoryBudget};

const CHORD_STEPS: usize = 32;
const BOUNDARY_EPS: f64 = 1e-12;
const DEG_LEN_EPS: f64 = 1e-9;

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

pub(super) fn is_real_corner(before: Vec2, after: Vec2) -> bool {
    before.cross(after).abs() >= SMOOTH || before.dot(after) <= 0.0
}

pub(super) struct ChordSeg {
    pub(super) curve: CubicBez,
    pub(super) s_start: f64,
    pub(super) len: f64,
    pub(super) ends: [Vec2; 2],
    chord_s: Option<Box<[f64; CHORD_STEPS + 1]>>,
}

impl ChordSeg {
    fn new(seg: PathSeg, s_start: f64) -> Option<Self> {
        let curve = match seg {
            PathSeg::Line(l) => CubicBez::new(
                l.p0,
                l.p0.lerp(l.p1, 1.0 / 3.0),
                l.p0.lerp(l.p1, 2.0 / 3.0),
                l.p1,
            ),
            PathSeg::Quad(q) => q.raise(),
            PathSeg::Cubic(c) => c,
        };
        let ends = ends_of(&curve)?;
        if matches!(seg, PathSeg::Line(_)) || is_line(&curve) {
            let len = (curve.p3 - curve.p0).hypot();
            if !len.is_finite() || len <= DEG_LEN_EPS {
                return None;
            }
            return Some(Self {
                curve,
                s_start,
                len,
                ends,
                chord_s: None,
            });
        }

        let mut lut = [0.0_f64; CHORD_STEPS + 1];
        let mut prev = curve.eval(0.0);
        let mut acc = 0.0_f64;
        for (i, slot) in lut.iter_mut().enumerate().skip(1) {
            let t = i as f64 / CHORD_STEPS as f64;
            let pt = curve.eval(t);
            acc += (pt - prev).hypot();
            *slot = acc;
            prev = pt;
        }
        if !acc.is_finite() || acc <= DEG_LEN_EPS {
            return None;
        }
        Some(Self {
            curve,
            s_start,
            len: acc,
            ends,
            chord_s: Some(Box::new(lut)),
        })
    }

    pub(super) fn is_straight(&self) -> bool {
        self.chord_s.is_none()
    }

    pub(super) fn sample_local(&self, local_s: f64) -> (Point, Vec2) {
        let s = local_s.clamp(0.0, self.len);
        let Some(lut) = self.chord_s.as_deref() else {
            let u = (s / self.len).clamp(0.0, 1.0);
            return (self.curve.p0.lerp(self.curve.p3, u), side_of(self.ends[0]));
        };
        let t = if s <= 0.0 {
            0.0
        } else if s >= self.len {
            1.0
        } else {
            let idx = lut
                .partition_point(|&v| v <= s)
                .saturating_sub(1)
                .min(CHORD_STEPS - 1);
            let s0 = lut[idx];
            let s1 = lut[idx + 1];
            let t0 = idx as f64 / CHORD_STEPS as f64;
            let t1 = (idx + 1) as f64 / CHORD_STEPS as f64;
            let span = s1 - s0;
            if span > 0.0 {
                t0 + (t1 - t0) * ((s - s0) / span)
            } else {
                t0
            }
        };
        let pt = self.curve.eval(t);
        let deriv = self.curve.deriv().eval(t).to_vec2();
        let speed = deriv.hypot();
        let tan = if speed > DEG_LEN_EPS {
            deriv / speed
        } else if t <= 0.5 {
            self.ends[0]
        } else {
            self.ends[1]
        };
        (pt, side_of(tan))
    }
}

pub(super) struct ChordContour {
    pub(super) segs: Vec<ChordSeg>,
    pub(super) is_closed: bool,
    pub(super) total_len: f64,
    pub(super) dot: Option<Point>,
}

/// Reserves contour and 32-chord LUT memory up front, then builds parameterized contours.
pub(super) fn prepare_chord_contours(
    path: &Path,
    budget: &RequestMemoryBudget,
) -> DesignResult<(Vec<ChordContour>, MemoryReservation)> {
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
        .checked_mul(std::mem::size_of::<ChordSeg>())
        .ok_or_else(overflow)?;
    let lut_bytes = n_curved
        .checked_mul(std::mem::size_of::<[f64; CHORD_STEPS + 1]>())
        .ok_or_else(overflow)?;
    let contour_bytes = n_contours
        .checked_mul(std::mem::size_of::<ChordContour>())
        .ok_or_else(overflow)?;
    let total_bytes = seg_bytes
        .checked_add(lut_bytes)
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
                out.push(ChordContour {
                    segs: Vec::with_capacity(cap),
                    is_closed: false,
                    total_len: 0.0,
                    dot: None,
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
        if contour.dot.is_none() {
            contour.dot = Some(start);
        }
        contour.is_closed |= segment == PathSegment::Close;
        if let Some(cseg) = ChordSeg::new(seg, contour.total_len) {
            contour.total_len += cseg.len;
            contour.segs.push(cseg);
        }
    }
    Ok((out, reservation))
}

/// Evaluates `(point, left_unit_normal)` at arc length `s`; corners take outgoing normal when `prefer_outgoing`.
pub(super) fn sample_chord_contour(
    segs: &[ChordSeg],
    s: f64,
    prefer_outgoing: bool,
) -> (Point, Vec2) {
    let last_idx = segs.len() - 1;
    let total = segs[last_idx].s_start + segs[last_idx].len;
    let sv = s.clamp(0.0, total);
    let idx = if prefer_outgoing {
        segs.partition_point(|seg| seg.s_start + seg.len <= sv + BOUNDARY_EPS)
            .min(last_idx)
    } else {
        segs.partition_point(|seg| seg.s_start + seg.len < sv - BOUNDARY_EPS)
            .min(last_idx)
    };
    let seg = &segs[idx];
    seg.sample_local(sv - seg.s_start)
}
