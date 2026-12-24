//! Hard samples of a closed shape along a row, by the top-left rule.

use std::ops::Range;

use crate::ir::BooleanOp;

/// Parts of a texel to which a rasteriser rounds the ends of a line, halves to the even one.
const SNAP_PARTS: i64 = 256;
/// Parts of a texel in which lines are kept.
const UNITS: i64 = 65_536;

/// A shape on the canvas: lines that close by themselves, or a Boolean of such shapes.
#[derive(Debug, Clone)]
pub enum Silhouette {
    Outline {
        /// Never level, sorted by the upper end.
        lines: Vec<Line>,
        even_odd: bool,
        /// See [`Silhouette::exact`].
        is_exact: bool,
    },
    /// Folded from the first to the last.
    Combined { op: BooleanOp, parts: Vec<Self> },
}

/// In canvas texels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Line {
    top: [f64; 2],
    bottom: [f64; 2],
    winding: i32,
}

impl Silhouette {
    /// The same outline where a shader decides which samples lie inside, for which nothing is rounded.
    pub fn exact(self) -> Self {
        match self {
            Self::Outline {
                lines, even_odd, ..
            } => Self::Outline {
                lines,
                even_odd,
                is_exact: true,
            },
            other => other,
        }
    }

    /// The ends of `lines` are finite.
    pub fn outline(lines: &[[[f64; 2]; 2]], even_odd: bool) -> Self {
        let slanted = lines.iter().filter(|[from, to]| from[1] != to[1]);
        let mut lines: Vec<Line> = slanted
            .map(|&[from, to]| {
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
        lines.sort_unstable_by(|a, b| a.top[1].total_cmp(&b.top[1]));
        Self::Outline {
            lines,
            even_odd,
            is_exact: false,
        }
    }
}

/// A line on the picture that is sampled, in [`UNITS`].
#[derive(Debug, Clone, Copy)]
struct SnappedLine {
    top: [i64; 2],
    bottom: [i64; 2],
    winding: i32,
}

/// Walks down the rows of texels of a picture of a shape, which has one sample in the middle of each.
pub(super) struct RowScan(ScanShape);

enum ScanShape {
    Outline {
        /// Sorted by the upper end.
        lines: Vec<SnappedLine>,
        even_odd: bool,
        /// Lines that ended above the last row may still be here.
        open: Vec<SnappedLine>,
        next: usize,
    },
    Combined {
        op: BooleanOp,
        parts: Vec<Self>,
    },
}

type Spans = Vec<Range<i64>>;

impl RowScan {
    /// `places` holds scale and shift from the canvas to the picture along both axes; only `rows` will be asked for.
    pub(super) fn new(shape: &Silhouette, places: [[f64; 2]; 2], rows: Range<i64>) -> Self {
        Self(ScanShape::of(shape, places, &rows))
    }

    /// Texels inside the shape in this row, which must not lie above the one before.
    pub(super) fn spans(&mut self, row: i64) -> Spans {
        self.0.spans(row * UNITS + UNITS / 2)
    }
}

impl ScanShape {
    fn of(shape: &Silhouette, places: [[f64; 2]; 2], rows: &Range<i64>) -> Self {
        match shape {
            Silhouette::Outline {
                lines,
                even_odd,
                is_exact,
            } => {
                let snap = |at: [f64; 2]| {
                    [0, 1].map(|axis: usize| {
                        let [scale, shift] = places[axis];
                        let texels = at[axis] * scale + shift;
                        let units = if *is_exact {
                            (texels * UNITS as f64).round()
                        } else {
                            (texels * SNAP_PARTS as f64).round_ties_even()
                                * (UNITS / SNAP_PARTS) as f64
                        };
                        // No outline within the limits of a canvas comes near.
                        units.clamp(-1e14, 1e14) as i64
                    })
                };
                let snapped = lines.iter().map(|line| SnappedLine {
                    top: snap(line.top),
                    bottom: snap(line.bottom),
                    winding: line.winding,
                });
                let (first, end) = (rows.start * UNITS, rows.end * UNITS);
                Self::Outline {
                    lines: snapped
                        .take_while(|line| line.top[1] <= end)
                        .filter(|line| line.bottom[1] >= first)
                        .collect(),
                    even_odd: *even_odd,
                    open: Vec::new(),
                    next: 0,
                }
            }
            Silhouette::Combined { op, parts } => Self::Combined {
                op: *op,
                parts: parts
                    .iter()
                    .map(|part| Self::of(part, places, rows))
                    .collect(),
            },
        }
    }

    fn spans(&mut self, row: i64) -> Spans {
        match self {
            Self::Outline {
                lines,
                even_odd,
                open,
                next,
            } => {
                while let Some(line) = lines.get(*next).filter(|line| line.top[1] <= row) {
                    open.push(*line);
                    *next += 1;
                }
                open.retain(|line| row < line.bottom[1]);
                let mut crossings: Vec<(i64, i32)> = open
                    .iter()
                    .map(|line| (first_right_of(line, row), line.winding))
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
            Self::Combined { op, parts } => {
                let op = *op;
                let mut parts = parts.iter_mut();
                let first = parts.next().map(|part| part.spans(row));
                parts.fold(first.unwrap_or_default(), |found, part| {
                    combined(op, &found, &part.spans(row))
                })
            }
        }
    }
}

/// The first texel whose middle does not lie to the left of the line.
fn first_right_of(line: &SnappedLine, row: i64) -> i64 {
    let wide = i128::from;
    let height = wide(line.bottom[1] - line.top[1]);
    let across = wide(row - line.top[1]) * wide(line.bottom[0] - line.top[0]);
    let past = wide(line.top[0] - UNITS / 2) * height + across;
    (-(-past).div_euclid(height * wide(UNITS))) as i64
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
