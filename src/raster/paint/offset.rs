//! The outline of a stroke as Figma builds it: a ring for each segment, each cap and each join, all wound alike.
//!
//! Read from the `strokeGeometry` of six real files, where it gives 13,145 of 13,145 parts of offset curves.
use std::f64::consts::{FRAC_PI_2, PI};

use kurbo::{CubicBez, ParamCurve, ParamCurveDeriv, Point, Vec2};
use tiny_skia::{LineCap, LineJoin, Path, PathBuilder, PathSegment, Stroke as SkiaStroke};

use super::dashes::contours;
use crate::error::{DesignError, DesignResult};
use crate::raster::{MemoryReservation, RequestMemoryBudget};

/// Largest sum of the squared errors at both quarters of a part, in half widths.
///
/// Figma keeps a part with 0.000971 (dashstack 0:20111) and halves one with 0.000979 (the oracle's cell cap-triangle-arrow).
const TOLERANCE: f64 = 1.0 / 1024.0;
/// Parts are halved this often at most; none in the real files is shorter than a 128th.
pub(super) const MAX_HALVINGS: u32 = 10;
/// Directions that differ less count as parallel.
const PARALLEL: f64 = 1e-9;
/// A corner that turns less than this needs no join.
pub(super) const SMOOTH: f64 = 1e-6;
/// Most bytes that a ring of one part adds to a path.
pub(super) const PART_BYTES: usize = 128;

/// A quarter turn from the direction of a line to its side.
pub(super) fn side_of(direction: Vec2) -> Vec2 {
    Vec2::new(-direction.y, direction.x)
}

/// Unit tangents at both ends; `None` for a point.
pub(super) fn ends_of(c: &CubicBez) -> Option<[Vec2; 2]> {
    let direction = |towards: [Vec2; 3]| {
        let found = towards.into_iter().find(|v| v.hypot() > 1e-9)?;
        Some(found.normalize())
    };
    Some([
        direction([c.p1 - c.p0, c.p2 - c.p0, c.p3 - c.p0])?,
        direction([c.p3 - c.p2, c.p3 - c.p1, c.p3 - c.p0])?,
    ])
}

/// Whether the curve runs straight from its start to its end.
pub(super) fn is_line(c: &CubicBez) -> bool {
    let chord = c.p3 - c.p0;
    let length = chord.hypot();
    let beside = |p: Point| (chord.cross(p - c.p0) / length).abs() <= length * PARALLEL;
    let between = |p: Point| (0.0..=1.0).contains(&(chord.dot(p - c.p0) / (length * length)));
    length > 0.0 && [c.p1, c.p2].into_iter().all(|p| beside(p) && between(p))
}

/// The point of the exact offset curve.
fn offset_at(c: &CubicBez, t: f64, by: f64) -> Point {
    let tangent = c.deriv().eval(t).to_vec2();
    let length = tangent.hypot();
    if length > 0.0 {
        c.eval(t) + side_of(tangent / length) * by
    } else {
        c.eval(t)
    }
}

/// One cubic beside the part: it keeps both tangents and goes through the offset point of the middle.
fn beside(c: &CubicBez, [start, end]: [Vec2; 2], by: f64) -> Option<CubicBez> {
    let turn = start.cross(end);
    if turn.abs() < PARALLEL {
        return None;
    }
    let (p0, p3) = (c.p0 + side_of(start) * by, c.p3 + side_of(end) * by);
    let rest = (offset_at(c, 0.5, by) - p0.midpoint(p3)) * (8.0 / 3.0);
    let (first, second) = (rest.cross(end) / turn, rest.cross(start) / turn);
    Some(CubicBez::new(p0, p0 + start * first, p3 - end * second, p3))
}

fn is_close(c: &CubicBez, found: &CubicBez, by: f64) -> bool {
    let error = |t: f64| (offset_at(c, t, by) - found.eval(t)).hypot2();
    error(0.25) + error(0.75) <= TOLERANCE * by * by
}

/// Rings under construction, with the memory they take.
struct Outline<'b> {
    pb: PathBuilder,
    parts: usize,
    reserved: MemoryReservation,
    budget: &'b RequestMemoryBudget,
    half: f64,
}

impl Outline<'_> {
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

    fn line_to(&mut self, p: Point) {
        self.pb.line_to(p.x as f32, p.y as f32);
    }

    fn cubic_to(&mut self, [a, b, p]: [Point; 3]) {
        let [a, b, p] = [a, b, p].map(|p| [p.x as f32, p.y as f32]);
        self.pb.cubic_to(a[0], a[1], b[0], b[1], p[0], p[1]);
    }

    /// Both sides of a curve, halved until one cubic for each is close enough.
    fn sides(
        &mut self,
        curve: CubicBez,
        halvings: u32,
        out: &mut Vec<[CubicBez; 2]>,
    ) -> DesignResult<()> {
        let Some(ends) = ends_of(&curve) else {
            return Ok(());
        };
        let half = self.half;
        let found = [-half, half].map(|by| beside(&curve, ends, by).map(|side| (side, by)));
        if let [Some(left), Some(right)] = found {
            let is_last = halvings == MAX_HALVINGS;
            if is_last
                || [left, right]
                    .iter()
                    .all(|(side, by)| is_close(&curve, side, *by))
            {
                self.charge()?;
                out.push([left.0, right.0]);
                return Ok(());
            }
        } else if halvings == MAX_HALVINGS || is_line(&curve) {
            self.charge()?;
            out.push([-half, half].map(|by| {
                let [start, end] = ends.map(|end| side_of(end) * by);
                let (p0, p3) = (curve.p0 + start, curve.p3 + end);
                CubicBez::new(p0, p0, p3, p3)
            }));
            return Ok(());
        }
        let (first, second) = curve.subdivide();
        self.sides(first, halvings + 1, out)?;
        self.sides(second, halvings + 1, out)
    }

    /// The ring around one segment, through its ends.
    fn body(&mut self, curve: CubicBez) -> DesignResult<()> {
        let mut parts = Vec::new();
        self.sides(curve, 0, &mut parts)?;
        let (Some(first), Some(last)) = (parts.first(), parts.last()) else {
            return Ok(());
        };
        let edge = |outline: &mut Self, c: CubicBez| {
            if c.p0 == c.p1 && c.p2 == c.p3 {
                outline.line_to(c.p3);
            } else {
                outline.cubic_to([c.p1, c.p2, c.p3]);
            }
        };
        self.move_to(curve.p0);
        self.line_to(first[0].p0);
        for [left, _] in &parts {
            edge(self, *left);
        }
        self.line_to(curve.p3);
        self.line_to(last[1].p3);
        for [_, right] in parts.iter().rev() {
            edge(self, CubicBez::new(right.p3, right.p2, right.p1, right.p0));
        }
        self.pb.close();
        Ok(())
    }

    fn cap(&mut self, tip: Point, outward: Vec2, cap: LineCap) -> DesignResult<()> {
        if cap == LineCap::Butt {
            return Ok(());
        }
        self.charge()?;
        push_cap_with_half(&mut self.pb, tip, outward, self.half, cap);
        Ok(())
    }

    /// The wedge outside of a corner.
    fn join(
        &mut self,
        at: Point,
        directions: [Vec2; 2],
        look: (LineJoin, f32),
    ) -> DesignResult<()> {
        let [before, after] = directions;
        let (turn, cos) = (before.cross(after), before.dot(after));
        if turn.abs() < SMOOTH && cos > 0.0 {
            return Ok(());
        }
        self.charge()?;
        push_join_with_half(&mut self.pb, at, directions, self.half, look);
        Ok(())
    }
}

fn push_arc(pb: &mut PathBuilder, centre: Point, from: Vec2, angle: f64) {
    let count = (angle.abs() / FRAC_PI_2 - SMOOTH).ceil().max(1.0);
    let step = angle / count;
    let handle = 4.0 / 3.0 * (step / 4.0).tan();
    let mut at = from;
    for _ in 0..count as u32 {
        let next = kurbo::Affine::rotate(step) * at.to_point();
        let next = next.to_vec2();
        let [a, b, p] = [
            centre + at + side_of(at) * handle,
            centre + next - side_of(next) * handle,
            centre + next,
        ]
        .map(|pt| [pt.x as f32, pt.y as f32]);
        pb.cubic_to(a[0], a[1], b[0], b[1], p[0], p[1]);
        at = next;
    }
}

pub(super) fn push_cap_with_half(
    pb: &mut PathBuilder,
    tip: Point,
    outward: Vec2,
    half: f64,
    cap: LineCap,
) {
    if cap == LineCap::Butt || half <= 0.0 {
        return;
    }
    let side = side_of(outward) * half;
    let start = tip - side;
    pb.move_to(start.x as f32, start.y as f32);
    if cap == LineCap::Round {
        push_arc(pb, tip, -side, PI);
    } else {
        let ahead = outward * half;
        for pt in [tip - side + ahead, tip + side + ahead, tip + side] {
            pb.line_to(pt.x as f32, pt.y as f32);
        }
    }
    pb.line_to(tip.x as f32, tip.y as f32);
    pb.close();
}

pub(super) fn push_join_with_half(
    pb: &mut PathBuilder,
    at: Point,
    [before, after]: [Vec2; 2],
    half: f64,
    (join, miter_limit): (LineJoin, f32),
) {
    let (turn, cos) = (before.cross(after), before.dot(after));
    if half <= 0.0 || (turn.abs() < SMOOTH && cos > 0.0) {
        return;
    }
    // The outer side lies away from the turn; both kinds of corner end up wound alike.
    let sides = [before, after].map(|direction| side_of(direction) * half);
    let [from, to] = if turn >= 0.0 {
        sides.map(|side| -side)
    } else {
        [sides[1], sides[0]]
    };
    pb.move_to(at.x as f32, at.y as f32);
    let first = at + from;
    pb.line_to(first.x as f32, first.y as f32);
    // The length of a miter in widths is 1 / cos of half the turn.
    let has_miter = 2.0 <= f64::from(miter_limit).powi(2) * (1.0 + cos);
    match join {
        LineJoin::Round => push_arc(pb, at, from, turn.abs().atan2(cos)),
        LineJoin::Miter | LineJoin::MiterClip if has_miter && cos > -1.0 + SMOOTH => {
            let tip = at + (from + to) / (1.0 + cos);
            let last = at + to;
            pb.line_to(tip.x as f32, tip.y as f32);
            pb.line_to(last.x as f32, last.y as f32);
        }
        _ => {
            let last = at + to;
            pb.line_to(last.x as f32, last.y as f32);
        }
    }
    pb.close();
}

/// Where each subpath starts that has more than its first point.
fn starts(path: &Path) -> Vec<Option<Point>> {
    let mut out: Vec<Option<Point>> = Vec::new();
    let mut at = Point::ZERO;
    for segment in path.segments() {
        if let PathSegment::MoveTo(p) = segment {
            at = Point::new(f64::from(p.x), f64::from(p.y));
            out.push(None);
        } else if let Some(last) = out.last_mut() {
            *last = Some(at);
        }
    }
    out
}

/// The area that a solid stroke covers, to be filled by the non-zero rule; `None` without any.
pub(crate) fn stroke_outline(
    path: &Path,
    stroke: &SkiaStroke,
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<(Path, MemoryReservation)>> {
    let mut outline = Outline {
        pb: PathBuilder::new(),
        parts: 0,
        reserved: budget.try_reserve(path.verbs().len().saturating_mul(PART_BYTES))?,
        budget,
        half: f64::from(stroke.width) / 2.0,
    };
    let look = (stroke.line_join, stroke.miter_limit);
    for ((sides, is_closed), dot) in contours(path).iter().zip(starts(path)) {
        let curves: Vec<_> = (sides.iter())
            .map(|side| side.segment().to_cubic())
            .filter_map(|curve| Some((curve, ends_of(&curve)?)))
            .collect();
        let (Some((first, [start, _])), Some((last, [_, end]))) = (curves.first(), curves.last())
        else {
            // A line without a length has caps all the same, along the first axis.
            if let Some(dot) = dot {
                let axis = Vec2::new(1.0, 0.0);
                for outward in [-axis, axis] {
                    outline.cap(dot, outward, stroke.line_cap)?;
                }
            }
            continue;
        };
        for (curve, _) in &curves {
            outline.body(*curve)?;
        }
        for pair in curves.windows(2) {
            outline.join(pair[1].0.p0, [pair[0].1[1], pair[1].1[0]], look)?;
        }
        if *is_closed {
            outline.join(first.p0, [*end, *start], look)?;
        } else {
            outline.cap(first.p0, -*start, stroke.line_cap)?;
            outline.cap(last.p3, *end, stroke.line_cap)?;
        }
    }
    let Outline { pb, reserved, .. } = outline;
    Ok(pb.finish().map(|path| (path, reserved)))
}

/// Adds the join of a corner between two lines.
pub(crate) fn push_join(
    out: &mut PathBuilder,
    corner: [tiny_skia::Point; 3],
    stroke: &SkiaStroke,
    budget: &RequestMemoryBudget,
) -> DesignResult<()> {
    let [before, at, after] = corner.map(|p| Point::new(f64::from(p.x), f64::from(p.y)));
    let (arriving, leaving) = (at - before, after - at);
    if arriving.hypot() == 0.0 || leaving.hypot() == 0.0 {
        return Ok(());
    }
    let mut outline = Outline {
        pb: PathBuilder::new(),
        parts: 0,
        reserved: budget.try_reserve(PART_BYTES)?,
        budget,
        half: f64::from(stroke.width) / 2.0,
    };
    let directions = [arriving.normalize(), leaving.normalize()];
    outline.join(at, directions, (stroke.line_join, stroke.miter_limit))?;
    if let Some(wedge) = outline.pb.finish() {
        out.push_path(&wedge);
    }
    Ok(())
}

#[cfg(test)]
#[path = "offset_tests.rs"]
mod tests;
