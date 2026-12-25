use super::prepare::{
    Axis, CurveArea, FIRST_LINE, LINE_SPACING, LINES_PER_TEXEL, MAX_PIECES, Piece, Shape,
};
use super::{CurveRow, GridPoint, MAX_ROWS_PER_TEXEL_ROW, TexelWindow, UNITS_PER_TEXEL};
use crate::raster::exact::{PASS_COUNT, SAMPLE_OFFSETS_SIXTEENTHS};

const UNITS_PER_SIXTEENTH: i32 = UNITS_PER_TEXEL / 16;
/// Newton doubles the digits; the worst flat curves of the tests need 12 steps.
const MAX_ROOT_STEPS: usize = 100;
const MAX_NEAREST_STEPS: usize = 8;
/// Beyond half a unit, no rounding hides that a sample is on the curve.
const NEAR_UNITS: f64 = 0.5;

const _: () = {
    let mut pass = 0;
    while pass < PASS_COUNT {
        let y = SAMPLE_OFFSETS_SIXTEENTHS[pass][1] as i32 * UNITS_PER_SIXTEENTH;
        assert!(y == FIRST_LINE + pass as i32 * LINE_SPACING);
        pass += 1;
    }
    assert!(LINES_PER_TEXEL as usize == PASS_COUNT);
};

/// Where the outline crosses a line of samples: `2n` just before the sample of texel `n`, `2n + 1` on it.
#[derive(Debug, Clone, Copy, Default)]
struct Crossing {
    place: i64,
    winding: i32,
}

impl Crossing {
    fn before(texel: i64, winding: i32) -> Self {
        Self {
            place: 2 * texel,
            winding,
        }
    }
}

/// The last point found on a piece.
#[derive(Debug, Clone, Copy, Default)]
struct Walk {
    t: f64,
    y: f64,
}

pub(super) fn sample_x(pass: usize) -> i32 {
    i32::from(SAMPLE_OFFSETS_SIXTEENTHS[pass][0]) * UNITS_PER_SIXTEENTH
}

/// The first texel whose sample lies on or right of the line, whether it is on it, and the line's winding.
fn cross_line([from, to]: [GridPoint; 2], y: i64, pass: usize) -> Option<(i64, bool, i32)> {
    let ([low, high], winding) = if from[1] < to[1] {
        ([from, to], 1)
    } else {
        ([to, from], -1)
    };
    let ([x0, y0], [x1, y1]) = (low.map(i64::from), high.map(i64::from));
    if y < y0 || y >= y1 {
        return None;
    }
    let units = (x0 - i64::from(sample_x(pass))) * (y1 - y0) + (y - y0) * (x1 - x0);
    let per_texel = i64::from(UNITS_PER_TEXEL) * (y1 - y0);
    let (whole, rest) = (units / per_texel, units % per_texel);
    Some((whole + i64::from(rest > 0), rest == 0, winding))
}

/// The most spans of one winding on a line of samples: every span has two of the crossings with the pieces and the chord.
const MAX_SPANS: usize = MAX_ROWS_PER_TEXEL_ROW / 2;

const _: () = assert!(MAX_SPANS == MAX_PIECES.div_ceil(2));

/// Collects the spans of one texel row, first those of winding 1.
#[derive(Default)]
struct RowSpans {
    spans: [[[u16; 2]; PASS_COUNT]; MAX_ROWS_PER_TEXEL_ROW],
    used: [bool; MAX_ROWS_PER_TEXEL_ROW],
}

impl RowSpans {
    fn add(&mut self, pass: usize, winding: i32, span: [u16; 2]) {
        let first = if winding > 0 { 0 } else { MAX_SPANS };
        let earlier = self.spans[first..first + MAX_SPANS].iter();
        let slot = first + earlier.filter(|spans| spans[pass] != [0; 2]).count();
        self.spans[slot][pass] = span;
        self.used[slot] = true;
    }

    fn append(self, row: u16, rows: &mut Vec<CurveRow>) {
        for (slot, spans) in self.spans.iter().enumerate() {
            if self.used[slot] {
                rows.push(CurveRow {
                    row,
                    winding: if slot < MAX_SPANS { 1 } else { -1 },
                    start: spans.map(|[start, _]| start),
                    end: spans.map(|[_, end]| end),
                });
            }
        }
    }
}

/// Where a line crosses the samples `pass` of a texel row: the first texel on or right of it, and its winding.
pub fn line_crossing(line: [GridPoint; 2], row: i32, pass: usize) -> Option<(i64, i32)> {
    let y = i64::from(row) * i64::from(UNITS_PER_TEXEL)
        + i64::from(FIRST_LINE + pass as i32 * LINE_SPACING);
    let (texel, _, winding) = cross_line(line, y, pass)?;
    Some((texel, winding))
}

impl CurveArea {
    /// Where the chord from start to end crosses the samples `pass` of a texel row: the first texel on or right of it, and its winding.
    pub fn chord_crossing(&self, row: i32, pass: usize) -> Option<(i32, i32)> {
        let (texel, winding) = line_crossing([self.start, self.end], row, pass)?;
        Some((texel as i32, winding))
    }

    /// Adds the rows of the loop, cut to the window, from top to bottom; [`Self::max_rows`] bounds their number.
    pub fn append_rows(&self, window: &TexelWindow, rows: &mut Vec<CurveRow>) {
        let lines = self.visible_lines(window);
        if lines.is_empty() {
            return;
        }
        let mut walks = self.pieces.each_ref().map(|piece| Walk {
            t: piece.t[0],
            y: piece.y[0],
        });
        let [left, right] = [window.columns.start, window.columns.end].map(i64::from);
        let first = lines.start.div_euclid(LINES_PER_TEXEL);
        let last = (lines.end - 1).div_euclid(LINES_PER_TEXEL);
        for row in first..=last {
            let mut spans = RowSpans::default();
            for pass in 0..PASS_COUNT {
                let line = row * LINES_PER_TEXEL + pass as i32;
                let mut crossings = [Crossing::default(); MAX_PIECES + 1];
                let count = self.cross(line, pass, &mut walks, &mut crossings);
                emit_spans(&mut crossings[..count], |winding, start, end| {
                    let (start, end) = (start.max(left), end.min(right));
                    if start < end {
                        // The window is at most `u16::MAX` wide.
                        spans.add(pass, winding, [start, end].map(|x| (x - left) as u16));
                    }
                });
            }
            spans.append((row - window.rows.start) as u16, rows);
        }
    }

    /// Finds where curve and chord cross one line of samples; returns the number of crossings.
    fn cross(
        &self,
        line: i32,
        pass: usize,
        walks: &mut [Walk; MAX_PIECES],
        crossings: &mut [Crossing; MAX_PIECES + 1],
    ) -> usize {
        let y = FIRST_LINE + line * LINE_SPACING;
        let from_start = f64::from(y - self.start[1]);
        let mut count = 0;
        for (piece, walk) in self.pieces.iter().zip(walks) {
            if !piece.lines.contains(&line) {
                continue;
            }
            crossings[count] = if let Shape::Arc(arc) = self.shape {
                Crossing::before(arc.first_texel(y, pass), piece.winding)
            } else {
                let t = self.parameter(piece, walk, from_start);
                *walk = Walk { t, y: from_start };
                Crossing {
                    place: self.place(self.axes[piece.part], t, pass, from_start),
                    winding: piece.winding,
                }
            };
            count += 1;
        }
        let chord = [self.end, self.start];
        if let Some((texel, is_on, winding)) = cross_line(chord, i64::from(y), pass) {
            let mut crossing = Crossing::before(texel, winding);
            // Where chord and curve share a sample, it is on the curve; at an arc the chord decides.
            let shared = |other: &Crossing| other.place == crossing.place + 1;
            let is_end = y == self.start[1].min(self.end[1]);
            let is_arc = matches!(self.shape, Shape::Arc(_));
            if is_on && !is_arc && (is_end || crossings[..count].iter().any(shared)) {
                crossing.place += 1;
            }
            crossings[count] = crossing;
            count += 1;
        }
        count
    }

    /// The parameter at which `piece` reaches `y`.
    fn parameter(&self, piece: &Piece, walk: &Walk, y: f64) -> f64 {
        if y <= piece.y[0] {
            return piece.t[0];
        }
        if y >= piece.y[1] {
            return piece.t[1];
        }
        match self.shape {
            Shape::Quadratic(slope) => solve_quadratic(slope, piece.winding, y),
            Shape::Cubic | Shape::Arc(_) => self.solve_cubic(piece, walk, y),
        }
    }

    /// Newton's method from the last point of the piece, kept between two bounds.
    fn solve_cubic(&self, piece: &Piece, walk: &Walk, y: f64) -> f64 {
        let direction = f64::from(piece.winding);
        let y_axis = self.axes[piece.part][1];
        let (mut below, mut above) = (walk.t, piece.t[1]);
        let guarded = |t: f64, below: f64, above: f64| {
            if (t > below && t < above) || (t < below && t > above) {
                t
            } else {
                f64::midpoint(below, above)
            }
        };
        // The parabola that touches the curve at the last point.
        let slope = y_axis.slope(walk.t);
        let rise = y - walk.y;
        let square = slope * slope + 4.0 * y_axis.half_bend(walk.t) * rise;
        let step = 2.0 * rise / (slope + direction * square.max(0.0).sqrt());
        let mut t = guarded(walk.t + step, below, above);
        for _ in 0..MAX_ROOT_STEPS {
            let error = y_axis.at(t) - y;
            if error == 0.0 {
                break;
            }
            if error < 0.0 {
                below = t;
            } else {
                above = t;
            }
            let step = -error / y_axis.slope(t);
            // What Taylor's formula leaves of the error after this step.
            let rest = step
                * step
                * y_axis
                    .half_bend(t)
                    .abs()
                    .max(y_axis.half_bend(t + step).abs());
            if error.abs() <= self.slack || rest <= self.slack {
                // The step can be too small to leave the bound that `t` has just become.
                let [low, high] = piece.t;
                return if step.is_finite() {
                    (t + step).clamp(low.min(high), low.max(high))
                } else {
                    t
                };
            }
            t = guarded(t + step, below, above);
        }
        t
    }

    /// Where the curve's point at `t` lies among the samples of `pass`.
    fn place(&self, axes: [Axis; 2], t: f64, pass: usize, y: f64) -> i64 {
        let per_texel = i64::from(UNITS_PER_TEXEL);
        let offset = i64::from(self.start[0] - sample_x(pass));
        let x = axes[0].at(t);
        // Halfway between two samples either one will do.
        let nearest = (x as i64 + offset + per_texel / 2).div_euclid(per_texel);
        let sample = (nearest * per_texel - offset) as f64;
        let place = 2 * nearest;
        if (x - sample).abs() <= NEAR_UNITS && self.touches(axes, t, [sample, y]) {
            place + 1
        } else if x > sample {
            place + 2
        } else {
            place
        }
    }

    /// Whether the curve near `t` passes through `point`, up to f64 rounding.
    fn touches(&self, [along_x, along_y]: [Axis; 2], mut t: f64, point: [f64; 2]) -> bool {
        for _ in 0..MAX_NEAREST_STEPS {
            let [x, y] = [point[0] - along_x.at(t), point[1] - along_y.at(t)];
            if x.abs() <= self.slack && y.abs() <= self.slack {
                return true;
            }
            let [dx, dy] = [along_x.slope(t), along_y.slope(t)];
            let length = dx * dx + dy * dy;
            if length == 0.0 {
                return false;
            }
            t = (t + (x * dx + y * dy) / length).clamp(0.0, 1.0);
        }
        false
    }
}

/// Solves `c2 t^2 + 2 b t = y` on the side where y moves in the direction `winding`.
fn solve_quadratic([b, c2]: [i64; 2], winding: i32, y: f64) -> f64 {
    let square = b * b + c2 * y as i64;
    let root = (square.max(0) as f64).sqrt() * f64::from(winding);
    let half_slope = b as f64;
    // Adding numbers of one sign loses no digits.
    let t = if b * i64::from(winding) >= 0 {
        y / (half_slope + root)
    } else {
        (root - half_slope) / c2 as f64
    };
    t.clamp(0.0, 1.0)
}

/// Splits the winding along one line of samples into spans of winding 1 and -1.
fn emit_spans(crossings: &mut [Crossing], mut emit: impl FnMut(i32, i64, i64)) {
    let mut span = |winding: i32, from: i64, to: i64| {
        // A sample on the curve is in no span that ends there.
        let (start, end) = ((from + 1).div_euclid(2), to.div_euclid(2));
        if start < end {
            emit(winding, start, end);
        }
    };
    if let [a, b] = crossings {
        let (first, last) = if a.place <= b.place { (a, b) } else { (b, a) };
        span(first.winding, first.place, last.place);
        return;
    }
    crossings.sort_unstable_by_key(|crossing| crossing.place);
    for level in [1, 2, 3, -1, -2, -3_i32] {
        let is_inside = |winding: i32| winding * level.signum() >= level.abs();
        let (mut winding, mut opened) = (0, None);
        for group in crossings.chunk_by(|a, b| a.place == b.place) {
            winding += group.iter().map(|crossing| crossing.winding).sum::<i32>();
            let place = group[0].place;
            match opened {
                None if is_inside(winding) => opened = Some(place),
                Some(from) if !is_inside(winding) => {
                    span(level.signum(), from, place);
                    opened = None;
                }
                _ => {}
            }
        }
    }
}
