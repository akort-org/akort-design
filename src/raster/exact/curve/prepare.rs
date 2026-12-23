use std::ops::Range;

use super::{Arc, GridPoint, Segment, TexelWindow, UNITS_PER_TEXEL, check_points};
use crate::error::DesignResult;

/// Share of the summed coefficients that covers the f64 rounding of one evaluation, about ten times over.
const ROUNDING: f64 = 32.0 * f64::EPSILON;

/// Lines of samples in one texel row, one per pass.
pub(super) const LINES_PER_TEXEL: i32 = 4;
pub(super) const LINE_SPACING: i32 = UNITS_PER_TEXEL / LINES_PER_TEXEL;
pub(super) const FIRST_LINE: i32 = LINE_SPACING / 2;

/// One coordinate as an offset from the curve's start, `((c3 t + c2) t + c1) t`; the coefficients are exact.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Axis {
    c1: f64,
    c2: f64,
    c3: f64,
}

impl Axis {
    fn new([c1, c2, c3]: [i64; 3]) -> Self {
        let [c1, c2, c3] = [c1, c2, c3].map(|c| c as f64);
        Self { c1, c2, c3 }
    }

    pub(super) fn at(self, t: f64) -> f64 {
        ((self.c3 * t + self.c2) * t + self.c1) * t
    }

    pub(super) fn slope(self, t: f64) -> f64 {
        (3.0 * self.c3 * t + 2.0 * self.c2) * t + self.c1
    }

    /// Half the second derivative.
    pub(super) fn half_bend(self, t: f64) -> f64 {
        3.0 * self.c3 * t + self.c2
    }

    fn size(self) -> f64 {
        self.c1.abs() + self.c2.abs() + self.c3.abs()
    }
}

/// A part of the curve on which y only rises or only falls.
#[derive(Debug, Clone, Default)]
pub(super) struct Piece {
    /// Parameters at the smaller and the larger y.
    pub(super) t: [f64; 2],
    pub(super) y: [f64; 2],
    /// 1 where y grows with the parameter, else -1.
    pub(super) winding: i32,
    /// The sample lines that cross this piece.
    pub(super) lines: Range<i32>,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum Shape {
    /// `c1 / 2` and `c2` of y.
    Quadratic([i64; 2]),
    Cubic,
    Arc(Arc),
}

/// The loop of one curve and its chord.
#[derive(Debug, Clone)]
pub struct CurveArea {
    pub(super) start: GridPoint,
    pub(super) end: GridPoint,
    pub(super) x: Axis,
    pub(super) y: Axis,
    pub(super) shape: Shape,
    /// Everything that f64 rounding can move the curve by.
    pub(super) slack: f64,
    pub(super) pieces: [Piece; 3],
    columns: Range<i32>,
    lines: Range<i32>,
    rows_per_texel_row: usize,
}

impl CurveArea {
    /// Fails for coordinates beyond [`super::MAX_COORDINATE_TEXELS`]; a line encloses nothing.
    pub fn new(segment: &Segment) -> DesignResult<Self> {
        let points = segment.points();
        check_points(points)?;
        let (start, end) = (segment.start(), segment.end());
        let [x, y] = [0, 1].map(|axis| coefficients(segment, axis));
        let shape = match segment {
            Segment::Quad(_) => Shape::Quadratic([y[0] / 2, y[1]]),
            Segment::Line(_) | Segment::Cubic(_) => Shape::Cubic,
            Segment::Arc(arc) => Shape::Arc(*arc),
        };
        let is_shortened = matches!(segment, Segment::Arc(arc) if arc.is_shortened());
        let turns = turning_points(y);
        let [x, y] = [x, y].map(Axis::new);
        let slack = ROUNDING * x.size().max(y.size());
        let mut pieces: [Piece; 3] = Default::default();
        let count = match segment {
            Segment::Line(_) => 0,
            Segment::Arc(_) => usize::from(cover_arc(&mut pieces[0], start[1], end[1])),
            Segment::Quad(_) | Segment::Cubic(_) => split(&mut pieces, start, end, y, turns, slack),
        };
        let lines = pieces[..count]
            .iter()
            .map(|piece| piece.lines.clone())
            .reduce(|a, b| a.start.min(b.start)..a.end.max(b.end))
            .unwrap_or_default();
        let [left, right] = points.iter().fold([start[0]; 2], |[left, right], point| {
            [left.min(point[0]), right.max(point[0])]
        });
        Ok(Self {
            start,
            end,
            x,
            y,
            shape,
            slack,
            columns: left.div_euclid(UNITS_PER_TEXEL)..right.div_euclid(UNITS_PER_TEXEL) + 1,
            lines,
            rows_per_texel_row: if is_convex(points) && !is_shortened {
                1
            } else if count < 3 {
                // At most one crossing beside another curve crossing or the chord, of either sign.
                2
            } else {
                super::MAX_ROWS_PER_TEXEL_ROW
            },
            pieces,
        })
    }

    /// The sample lines of the curve inside the window.
    pub(super) fn visible_lines(&self, window: &TexelWindow) -> Range<i32> {
        let beside = self.columns.end <= window.columns.start
            || self.columns.start >= window.columns.end
            || window.columns.is_empty();
        let start = self.lines.start.max(window.rows.start * LINES_PER_TEXEL);
        let end = self.lines.end.min(window.rows.end * LINES_PER_TEXEL);
        if beside || start >= end {
            return 0..0;
        }
        start..end
    }

    /// An upper bound on the rows that [`Self::append_rows`] adds: once the texel rows of a convex curve, at most four times.
    pub fn max_rows(&self, window: &TexelWindow) -> usize {
        let lines = self.visible_lines(window);
        if lines.is_empty() {
            return 0;
        }
        let first = lines.start.div_euclid(LINES_PER_TEXEL);
        let last = (lines.end - 1).div_euclid(LINES_PER_TEXEL);
        (last - first + 1) as usize * self.rows_per_texel_row
    }
}

fn coefficients(segment: &Segment, axis: usize) -> [i64; 3] {
    let at = |point: &GridPoint| i64::from(point[axis]);
    match segment {
        Segment::Line(_) | Segment::Arc(_) => [0; 3],
        Segment::Quad([p0, p1, p2]) => [2 * (at(p1) - at(p0)), at(p0) - 2 * at(p1) + at(p2), 0],
        Segment::Cubic([p0, p1, p2, p3]) => [
            3 * (at(p1) - at(p0)),
            3 * (at(p0) - 2 * at(p1) + at(p2)),
            at(p3) - at(p0) + 3 * (at(p1) - at(p2)),
        ],
    }
}

/// The parameters where the slope `3 c3 t^2 + 2 c2 t + c1` is 0, in any order; NaN or infinite where there is none.
fn turning_points([c1, c2, c3]: [i64; 3]) -> [f64; 2] {
    let discriminant = i128::from(c2) * i128::from(c2) - 3 * i128::from(c3) * i128::from(c1);
    if discriminant < 0 {
        return [f64::NAN; 2];
    }
    let root = (discriminant as f64).sqrt();
    let b = c2 as f64;
    let sum = -(if c2 < 0 { b - root } else { b + root });
    [sum / (3 * c3) as f64, c1 as f64 / sum]
}

/// Cuts the curve where y turns; returns the number of pieces, without those of no height.
fn split(
    pieces: &mut [Piece; 3],
    start: GridPoint,
    end: GridPoint,
    y: Axis,
    turns: [f64; 2],
    slack: f64,
) -> usize {
    let [first, second] = turns;
    let ordered = if second < first {
        [second, first]
    } else {
        turns
    };
    let inner = ordered
        .into_iter()
        .filter(|t| *t > 0.0 && *t < 1.0)
        .map(|t| (t, near_integer(y.at(t), slack)));
    let last = (1.0, f64::from(end[1] - start[1]));
    let mut from = (0.0, 0.0);
    let mut count = 0;
    for to in inner.chain([last]) {
        if from.1 != to.1 {
            let rises = from.1 < to.1;
            let [low, high] = if rises { [from, to] } else { [to, from] };
            pieces[count] = Piece {
                t: [low.0, high.0],
                y: [low.1, high.1],
                winding: if rises { 1 } else { -1 },
                lines: 0..0,
            };
            count += 1;
        }
        from = to;
    }
    for index in 0..count {
        // Both sides of a maximum include it: they cancel out, but the sample there is on the curve.
        let neighbour = if pieces[index].winding > 0 {
            index + 1
        } else {
            index.wrapping_sub(1)
        };
        let is_maximum = neighbour < count && pieces[neighbour].winding == -pieces[index].winding;
        let [low, high] = pieces[index].y;
        let above = if is_maximum {
            high.floor() + 1.0
        } else {
            high.ceil()
        };
        pieces[index].lines =
            first_line_from(start[1] + low.ceil() as i32)..first_line_from(start[1] + above as i32);
    }
    count
}

/// The sample lines of an arc, whose y never turns; false if there is no height.
fn cover_arc(piece: &mut Piece, start: i32, end: i32) -> bool {
    piece.winding = if start < end { 1 } else { -1 };
    piece.lines = first_line_from(start.min(end))..first_line_from(start.max(end));
    start != end
}

fn near_integer(value: f64, slack: f64) -> f64 {
    let nearest = (value + 0.5).floor();
    if (value - nearest).abs() <= slack {
        nearest
    } else {
        value
    }
}

/// The first sample line at or below `y`.
fn first_line_from(y: i32) -> i32 {
    (y - FIRST_LINE + LINE_SPACING - 1).div_euclid(LINE_SPACING)
}

/// Whether the control polygon turns one way only, so that the loop winds once around one area.
fn is_convex(points: &[GridPoint]) -> bool {
    let corner = |index: usize| points[index % points.len()].map(i64::from);
    let turns = (0..points.len()).map(|index| {
        let [a, b, c] = [corner(index), corner(index + 1), corner(index + 2)];
        ((b[0] - a[0]) * (c[1] - b[1]) - (b[1] - a[1]) * (c[0] - b[0])).signum()
    });
    turns.clone().all(|turn| turn >= 0) || turns.clone().all(|turn| turn <= 0)
}
