//! Dashes that fit each side of an outline, as Figma lays them.
use std::borrow::Cow;

use kurbo::{CubicBez, Line, ParamCurve, PathSeg, QuadBez};
use tiny_skia::{Path, PathBuilder, PathSegment, Point, Stroke as SkiaStroke};

use super::offset::stroke_outline;
use super::{MAX_STROKE_DASH_REPEATS, STROKE_SEGMENT_EST_BYTES};
use crate::error::{DesignError, DesignResult};
use crate::raster::{MemoryReservation, RequestMemoryBudget};

/// The numbers that Figma uses: it drops every zero, so `[0, 8]` draws like `[8]`; empty for a solid line.
fn lengths(pattern: &[f32]) -> Vec<f32> {
    if !pattern.iter().all(|v| v.is_finite() && *v >= 0.0) {
        return Vec::new();
    }
    pattern.iter().copied().filter(|v| *v > 0.0).collect()
}

/// `path`, or its dashes, which fit each segment of it.
pub(crate) fn dashes_of<'a>(
    path: &'a Path,
    pattern: &[f32],
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<(Cow<'a, Path>, Option<MemoryReservation>)>> {
    let pattern = lengths(pattern);
    if pattern.is_empty() {
        return Ok(Some((Cow::Borrowed(path), None)));
    }
    let dashes = fit_dashes(path, &pattern, budget)?;
    Ok(dashes.map(|(path, res)| (Cow::Owned(path), Some(res))))
}

/// The area of a stroke whose dashes fit each segment of `path`; `None` without any.
pub(crate) fn fit_and_stroke_budgeted(
    path: &Path,
    pattern: &[f32],
    stroke: &SkiaStroke,
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<(Path, MemoryReservation)>> {
    let Some((dashes, _res)) = dashes_of(path, pattern, budget)? else {
        return Ok(None);
    };
    stroke_outline(&dashes, stroke, budget)
}

/// Figma takes a curve for this many chords between equal steps of its parameter, wherever it needs a length:
/// so all 59 dashes of umcode 6:197, 6:203 and 6:204 end within 2e-7 of the stored place.
const CHORDS: u32 = 32;

pub(super) struct Side {
    segment: PathSeg,
    length: f64,
}

/// A dash, or the part of one that lies on one side, between two parameters of it.
struct Span {
    side: usize,
    from: f64,
    to: f64,
}

fn chords(segment: PathSeg) -> impl Iterator<Item = f64> {
    let at = move |step: u32| segment.eval(f64::from(step) / f64::from(CHORDS));
    (0..CHORDS).map(move |step| (at(step + 1) - at(step)).hypot())
}

fn length_of(segment: PathSeg) -> f64 {
    match segment {
        PathSeg::Line(line) => (line.p1 - line.p0).hypot(),
        curve => chords(curve).sum(),
    }
}

impl Side {
    pub(super) fn segment(&self) -> PathSeg {
        self.segment
    }

    pub(super) fn length(&self) -> f64 {
        self.length
    }

    pub(super) fn point_at(&self, length: f64) -> kurbo::Point {
        self.segment.eval(self.parameter_at(length))
    }

    /// Adds the part between two lengths along the side.
    pub(super) fn push_between(&self, from: f64, to: f64, starts: bool, pb: &mut PathBuilder) {
        let span = Span {
            side: 0,
            from: self.parameter_at(from),
            to: self.parameter_at(to),
        };
        self.push_to(&span, starts, pb);
    }

    /// The parameter where `length` of the side lies behind.
    fn parameter_at(&self, length: f64) -> f64 {
        if length <= 0.0 {
            0.0
        } else if length >= self.length {
            1.0
        } else if matches!(self.segment, PathSeg::Line(_)) {
            length / self.length
        } else {
            let mut passed = 0.0;
            for (from, chord) in chords(self.segment).enumerate() {
                if length <= passed + chord {
                    return (from as f64 + (length - passed) / chord) / f64::from(CHORDS);
                }
                passed += chord;
            }
            1.0
        }
    }

    /// The whole patterns that fit best, at least one.
    fn repeats(&self, period: f64) -> f64 {
        (self.length / period + 0.5).floor().max(1.0)
    }

    /// Dashes along the side, from the middle of the first dash of the pattern.
    fn push_spans(&self, side: usize, pattern: &[f32], period: f64, spans: &mut Vec<Span>) {
        let scale = self.length / (self.repeats(period) * period);
        // The end is often the middle of a dash, which rounding must not turn into a gap.
        let slack = self.length * 1e-9;
        let mut at = -f64::from(pattern[0]) * 0.5 * scale;
        for (i, dash) in pattern.iter().cycle().enumerate() {
            let next = at + f64::from(*dash) * scale;
            if i % 2 == 0 && next > slack {
                let end = if next > self.length - slack {
                    self.length
                } else {
                    next
                };
                spans.push(Span {
                    side,
                    from: self.parameter_at(at),
                    to: self.parameter_at(end),
                });
            }
            at = next;
            if at >= self.length - slack {
                break;
            }
        }
    }

    fn push_to(&self, span: &Span, starts: bool, pb: &mut PathBuilder) {
        let part = self.segment.subsegment(span.from..span.to);
        let xy = |p: kurbo::Point| (p.x as f32, p.y as f32);
        if starts {
            let (x, y) = xy(part.start());
            pb.move_to(x, y);
        }
        let (x, y) = xy(part.end());
        match part {
            PathSeg::Line(_) => pb.line_to(x, y),
            PathSeg::Quad(q) => pb.quad_to(xy(q.p1).0, xy(q.p1).1, x, y),
            PathSeg::Cubic(c) => {
                let ((ax, ay), (bx, by)) = (xy(c.p1), xy(c.p2));
                pb.cubic_to(ax, ay, bx, by, x, y);
            }
        }
    }
}

/// The subpaths of `path`, each with whether it is closed.
pub(super) fn contours(path: &Path) -> Vec<(Vec<Side>, bool)> {
    let of = |p: Point| kurbo::Point::new(f64::from(p.x), f64::from(p.y));
    let n_contours = path
        .segments()
        .filter(|s| matches!(s, PathSegment::MoveTo(_)))
        .count();
    let mut out: Vec<(Vec<Side>, bool)> = Vec::with_capacity(n_contours);
    let (mut start, mut last) = (kurbo::Point::ZERO, kurbo::Point::ZERO);
    let mut iter = path.segments();
    while let Some(segment) = iter.next() {
        let side = match segment {
            PathSegment::MoveTo(p) => {
                (start, last) = (of(p), of(p));
                let cap = iter
                    .clone()
                    .take_while(|s| !matches!(s, PathSegment::MoveTo(_)))
                    .count();
                out.push((Vec::with_capacity(cap), false));
                continue;
            }
            PathSegment::LineTo(p) => PathSeg::Line(Line::new(last, of(p))),
            PathSegment::QuadTo(q, p) => PathSeg::Quad(QuadBez::new(last, of(q), of(p))),
            PathSegment::CubicTo(a, b, p) => {
                PathSeg::Cubic(CubicBez::new(last, of(a), of(b), of(p)))
            }
            PathSegment::Close => PathSeg::Line(Line::new(last, start)),
        };
        last = side.end();
        let Some((sides, is_closed)) = out.last_mut() else {
            continue;
        };
        *is_closed |= segment == PathSegment::Close;
        let length = length_of(side);
        // A length that is no number must reach the check of the limits.
        if length != 0.0 {
            sides.push(Side {
                segment: side,
                length,
            });
        }
    }
    out
}

/// Whether a side is the arc of a rounded corner: a curve that goes on from a straight side without a turn.
///
/// One that is shorter than a dash stays whole, as in 517 of 521 real frames.
fn is_corner(sides: &[Side], at: usize, is_closed: bool) -> bool {
    if matches!(sides[at].segment, PathSeg::Line(_)) {
        return false;
    }
    let direction = |side: &Side, at_end: bool| {
        let near = side.length * 1e-3;
        let place = |length: f64| side.point_at(if at_end { side.length - length } else { length });
        let along = if at_end {
            place(0.0) - place(near)
        } else {
            place(near) - place(0.0)
        };
        along.normalize()
    };
    let goes_on = |before: usize, after: usize| {
        let (before, after) = (&sides[before], &sides[after]);
        let is_straight = |side: &Side| matches!(side.segment, PathSeg::Line(_));
        (is_straight(before) || is_straight(after))
            && direction(before, true).dot(direction(after, false)) > 0.999
    };
    let n = sides.len();
    ((is_closed || at > 0) && goes_on((at + n - 1) % n, at))
        || ((is_closed || at + 1 < n) && goes_on(at, (at + 1) % n))
}

/// Cuts `path` into open dashes, whose ends lie in the middle of the sides' first and last dash.
///
/// Two half dashes that meet at a vertex stay one line, so that the vertex keeps its join.
fn fit_dashes(
    path: &Path,
    pattern: &[f32],
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<(Path, MemoryReservation)>> {
    let limit = |limit, actual: f64| DesignError::LimitExceeded {
        limit,
        actual: actual as u64,
        max: MAX_STROKE_DASH_REPEATS as u64,
    };
    let mut n_contours = 0usize;
    let mut n_segs = 0usize;
    for seg in path.segments() {
        match seg {
            PathSegment::MoveTo(_) => n_contours = n_contours.saturating_add(1),
            _ => n_segs = n_segs.saturating_add(1),
        }
    }
    let contour_bytes = n_contours
        .saturating_mul(std::mem::size_of::<(Vec<Side>, bool)>())
        .saturating_add(n_segs.saturating_mul(std::mem::size_of::<Side>()));
    let initial_bytes = path
        .verbs()
        .len()
        .saturating_mul(STROKE_SEGMENT_EST_BYTES)
        .max(contour_bytes);
    let mut res = budget.try_reserve(initial_bytes)?;
    let period: f64 = pattern.iter().copied().map(f64::from).sum();
    let contours = contours(path);
    let mut count = 0.0_f64;
    for side in contours.iter().flat_map(|(sides, _)| sides) {
        if !side.length.is_finite() {
            return Err(limit("stroke_dash_overflow", f64::MAX));
        }
        count += (side.repeats(period) + 1.0) * pattern.len().div_ceil(2) as f64;
    }
    if count == 0.0 {
        return Ok(None);
    }
    if count.is_nan() || count > MAX_STROKE_DASH_REPEATS {
        return Err(limit("stroke_dash_segments", count));
    }
    let bytes = (count as usize).saturating_mul(STROKE_SEGMENT_EST_BYTES);
    res.resize(res.bytes().saturating_add(bytes))?;

    let mut pb = PathBuilder::new();
    let mut spans = Vec::new();
    for (sides, is_closed) in &contours {
        spans.clear();
        for (i, side) in sides.iter().enumerate() {
            if side.length < f64::from(pattern[0]) && is_corner(sides, i, *is_closed) {
                spans.push(Span {
                    side: i,
                    from: 0.0,
                    to: 1.0,
                });
            } else {
                side.push_spans(i, pattern, period, &mut spans);
            }
        }
        let n = spans.len();
        let goes_on = |i: usize| {
            let (this, next): (&Span, &Span) = (&spans[i], &spans[(i + 1) % n]);
            (*is_closed || i + 1 < n)
                && this.to == 1.0
                && next.from == 0.0
                && next.side == (this.side + 1) % sides.len()
        };
        let first = (0..n).find(|&i| !goes_on((i + n - 1) % n));
        for step in 0..n {
            let i = (first.unwrap_or(0) + step) % n;
            let starts = match first {
                Some(_) => !goes_on((i + n - 1) % n),
                None => step == 0,
            };
            sides[spans[i].side].push_to(&spans[i], starts, &mut pb);
        }
        if n > 0 && first.is_none() {
            pb.close();
        }
    }
    Ok(pb.finish().map(|path| (path, res)))
}

#[cfg(test)]
#[path = "dashes_tests.rs"]
mod tests;
