//! Hard samples of a closed shape along a row, by the top-left rule.

use std::ops::Range;

use super::SampleLine;
use crate::ir::BooleanOp;
use crate::raster::exact::curve::GridPoint;

/// A shape on the canvas: lines between grid points that close by themselves, or a Boolean of such shapes.
#[derive(Debug, Clone)]
pub enum Silhouette {
    Outline {
        /// Upwards or downwards, never level; sorted by the upper end.
        lines: Vec<Line>,
        even_odd: bool,
    },
    /// Folded from the first to the last.
    Combined { op: BooleanOp, parts: Vec<Self> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Line {
    top: [i64; 2],
    bottom: [i64; 2],
    winding: i32,
}

impl Silhouette {
    pub fn outline(lines: &[[GridPoint; 2]], even_odd: bool) -> Self {
        let slanted = lines.iter().filter(|[from, to]| from[1] != to[1]);
        let mut lines: Vec<Line> = slanted
            .map(|line| {
                let [from, to] = line.map(|point| point.map(i64::from));
                let (top, bottom, winding) = if from[1] < to[1] {
                    (from, to, 1)
                } else {
                    (to, from, -1)
                };
                Line {
                    top,
                    bottom,
                    winding,
                }
            })
            .collect();
        lines.sort_unstable_by_key(|line| line.top[1]);
        Self::Outline { lines, even_odd }
    }
}

/// Walks down the rows of samples of a shape.
pub(super) struct RowScan<'s> {
    across: SampleLine,
    /// Rows are given in these parts of a grid unit.
    parts: i64,
    shape: ScanShape<'s>,
}

enum ScanShape<'s> {
    Outline {
        lines: &'s [Line],
        even_odd: bool,
        /// Lines that ended above the last row may still be here.
        open: Vec<Line>,
        next: usize,
    },
    Combined {
        op: BooleanOp,
        parts: Vec<Self>,
    },
}

type Spans = Vec<Range<i64>>;

impl<'s> RowScan<'s> {
    pub(super) fn new(shape: &'s Silhouette, across: SampleLine, parts: i64) -> Self {
        Self {
            across,
            parts,
            shape: ScanShape::of(shape),
        }
    }

    /// Samples inside the shape in the row at `row / parts` grid units, which must not lie above the one before.
    pub(super) fn spans(&mut self, row: i64) -> Spans {
        self.shape.spans(row, self.parts, self.across)
    }
}

impl<'s> ScanShape<'s> {
    fn of(shape: &'s Silhouette) -> Self {
        match shape {
            Silhouette::Outline { lines, even_odd } => Self::Outline {
                lines,
                even_odd: *even_odd,
                open: Vec::new(),
                next: 0,
            },
            Silhouette::Combined { op, parts } => Self::Combined {
                op: *op,
                parts: parts.iter().map(Self::of).collect(),
            },
        }
    }

    fn spans(&mut self, row: i64, parts: i64, across: SampleLine) -> Spans {
        match self {
            Self::Outline {
                lines,
                even_odd,
                open,
                next,
            } => {
                while let Some(line) = lines.get(*next).filter(|line| line.top[1] * parts <= row) {
                    open.push(*line);
                    *next += 1;
                }
                open.retain(|line| row < line.bottom[1] * parts);
                let mut crossings: Vec<(i64, i32)> = open
                    .iter()
                    .map(|line| (first_right_of(line, row, parts, across), line.winding))
                    .collect();
                crossings.sort_unstable();
                let is_even_odd = *even_odd;
                insides(&crossings, |winding| {
                    if is_even_odd {
                        winding % 2 != 0
                    } else {
                        winding != 0
                    }
                })
            }
            Self::Combined { op, parts: shapes } => {
                let op = *op;
                let mut shapes = shapes.iter_mut();
                let first = shapes.next().map(|shape| shape.spans(row, parts, across));
                shapes.fold(first.unwrap_or_default(), |found, shape| {
                    combined(op, &found, &shape.spans(row, parts, across))
                })
            }
        }
    }
}

/// The first sample that does not lie to the left of the line.
fn first_right_of(line: &Line, row: i64, parts: i64, across: SampleLine) -> i64 {
    let wide = i128::from;
    let height = line.bottom[1] - line.top[1];
    // The crossing in parts of a unit: `at / (height * parts)`.
    let down = wide(row) - wide(line.top[1]) * wide(parts);
    let at =
        wide(line.top[0]) * wide(height) * wide(parts) + down * wide(line.bottom[0] - line.top[0]);
    let whole = wide(height) * wide(parts);
    let past = at * wide(across.parts) - wide(across.first) * whole;
    let step = wide(across.step) * whole;
    (-(-past).div_euclid(step)) as i64
}

/// Ranges between sorted `steps` in which `is_inside` holds for their sum.
fn insides(steps: &[(i64, i32)], is_inside: impl Fn(i32) -> bool) -> Spans {
    let mut spans: Spans = Vec::new();
    let (mut sum, mut start) = (0, 0);
    for (at, step) in steps {
        let was_inside = is_inside(sum);
        sum += step;
        match (was_inside, is_inside(sum)) {
            (false, true) => match spans.last_mut() {
                // Nothing lies between them.
                Some(last) if last.end == *at => {
                    start = last.start;
                    spans.pop();
                }
                _ => start = *at,
            },
            (true, false) if start < *at => spans.push(start..*at),
            _ => {}
        }
    }
    spans
}

fn combined(op: BooleanOp, a: &Spans, b: &Spans) -> Spans {
    const IN_A: i32 = 1;
    const IN_B: i32 = 2;
    if b.is_empty() {
        return match op {
            BooleanOp::Intersect => Vec::new(),
            BooleanOp::Union | BooleanOp::Subtract | BooleanOp::Exclude => a.clone(),
        };
    }
    let ends = |spans: &Spans, part: i32| -> Vec<(i64, i32)> {
        let ends = spans.iter();
        ends.flat_map(|span| [(span.start, part), (span.end, -part)])
            .collect()
    };
    let mut steps = ends(a, IN_A);
    steps.extend(ends(b, IN_B));
    steps.sort_unstable();
    insides(&steps, |sum| {
        let (in_a, in_b) = (sum & IN_A != 0, sum & IN_B != 0);
        match op {
            BooleanOp::Union => in_a || in_b,
            BooleanOp::Intersect => in_a && in_b,
            BooleanOp::Subtract => in_a && !in_b,
            BooleanOp::Exclude => in_a != in_b,
        }
    })
}
