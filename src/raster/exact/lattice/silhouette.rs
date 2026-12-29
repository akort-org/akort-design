//! Hard samples of a closed shape along a row, by the top-left rule.

use std::ops::Range;

use super::super::FigmaRounding;
use super::fading::{PlacedMask, SilhouetteMask};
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
    Rounded(RoundedBox),
    /// Folded from the first to the last.
    Combined {
        op: BooleanOp,
        parts: Vec<Self>,
    },
    /// A shape whose silhouette texels cast only where `mask` has non-zero alpha.
    Masked {
        inner: Box<Self>,
        mask: SilhouetteMask,
    },
}

/// An upright box with true arcs for corners, which a shader cuts from it sample by sample.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RoundedBox {
    /// In canvas texels, like all lengths here.
    pub rect: [f64; 4],
    /// Across and down, in the order TL, TR, BR, BL; `None` for the ellipse in the box.
    pub radii: Option<[[f64; 2]; 4]>,
    /// Whether the box is drawn, so that a rasteriser rounds its corners to its grid, or only computed with, like a clip. If it is halfway between two places of the grid, that is the even one for the arcs, but a straight side moves inwards (material3 54061:36963 and 52350:28281).
    pub snaps: bool,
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

#[cfg(test)]
impl Silhouette {
    /// The texels inside in each of some rows of a picture, for `places` as in [`RowScan::new`].
    pub(in crate::raster) fn rows(
        &self,
        places: [[f64; 2]; 2],
        rows: Range<i64>,
    ) -> Vec<Vec<Range<i64>>> {
        let mut scan = RowScan::new(
            self,
            places,
            rows.clone(),
            i64::MIN / 2..i64::MAX / 2,
            FigmaRounding::Export,
        );
        rows.map(|row| scan.spans(row)).collect()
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
pub(super) struct RowScan<'s>(ScanShape<'s>);

enum ScanShape<'s> {
    Outline {
        /// Sorted by the upper end.
        lines: Vec<SnappedLine>,
        even_odd: bool,
        /// Lines that ended above the last row may still be here.
        open: Vec<SnappedLine>,
        next: usize,
    },
    Rounded {
        rect: [f64; 4],
        radii: [[f64; 2]; 4],
        /// What the straight sides leave.
        sides: [f64; 4],
    },
    Combined {
        op: BooleanOp,
        parts: Vec<Self>,
    },
    Masked {
        inner: Box<Self>,
        mask: Option<PlacedMask<'s>>,
        columns: Range<i64>,
    },
}

type Spans = Vec<Range<i64>>;

impl<'s> RowScan<'s> {
    /// `places` holds scale and shift from the canvas to the picture along both axes; only `rows` and `columns` will be asked for.
    pub(super) fn new(
        shape: &'s Silhouette,
        places: [[f64; 2]; 2],
        rows: Range<i64>,
        columns: Range<i64>,
        rounding: FigmaRounding,
    ) -> Self {
        Self(ScanShape::of(shape, places, &rows, &columns, rounding))
    }

    /// Texels inside the shape in this row, which must not lie above the one before.
    pub(super) fn spans(&mut self, row: i64) -> Spans {
        self.0.spans(row, row * UNITS + UNITS / 2)
    }
}

impl<'s> ScanShape<'s> {
    fn of(
        shape: &'s Silhouette,
        places: [[f64; 2]; 2],
        rows: &Range<i64>,
        columns: &Range<i64>,
        rounding: FigmaRounding,
    ) -> Self {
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
            Silhouette::Rounded(shape) => {
                let grid = SNAP_PARTS as f64;
                let placed: [f64; 4] = std::array::from_fn(|at| {
                    let [scale, shift] = places[at % 2];
                    shape.rect[at] * scale + shift
                });
                let rect = if shape.snaps {
                    placed.map(|at| (at * grid).round_ties_even() / grid)
                } else {
                    placed
                };
                let sides = if shape.snaps && shape.radii.is_some() {
                    let [x0, y0, x1, y1] = placed.map(|at| at * grid);
                    let up = [x0, y0].map(|low| (low + 0.5).floor() / grid);
                    let down = [x1, y1].map(|high| (high - 0.5).ceil() / grid);
                    [up[0], up[1], down[0], down[1]]
                } else {
                    rect
                };
                let [x0, y0, x1, y1] = rect;
                let halves = [[(x1 - x0) / 2.0, (y1 - y0) / 2.0]; 4];
                let radii = shape.radii.map_or(halves, |radii| {
                    radii.map(|[across, down]| [across * places[0][0], down * places[1][0]])
                });
                Self::Rounded { rect, radii, sides }
            }
            Silhouette::Combined { op, parts } => Self::Combined {
                op: *op,
                parts: parts
                    .iter()
                    .map(|part| Self::of(part, places, rows, columns, rounding))
                    .collect(),
            },
            Silhouette::Masked { inner, mask } => Self::Masked {
                inner: Box::new(Self::of(inner, places, rows, columns, rounding)),
                mask: mask.placed(places, rounding),
                columns: columns.clone(),
            },
        }
    }

    fn spans(&mut self, row_idx: i64, row: i64) -> Spans {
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
            Self::Rounded { rect, radii, sides } => {
                rounded_span(*rect, *radii, *sides, row as f64 / UNITS as f64)
                    .into_iter()
                    .collect()
            }
            Self::Combined { op, parts } => {
                let op = *op;
                let mut parts = parts.iter_mut();
                let first = parts.next().map(|part| part.spans(row_idx, row));
                parts.fold(first.unwrap_or_default(), |found, part| {
                    combined(op, &found, &part.spans(row_idx, row))
                })
            }
            Self::Masked {
                inner,
                mask,
                columns,
            } => {
                let spans = inner.spans(row_idx, row);
                let Some(mask) = mask else {
                    return spans;
                };
                spans
                    .into_iter()
                    .map(|span| span.start.max(columns.start)..span.end.min(columns.end))
                    .filter(|span| !span.is_empty())
                    .flat_map(|span| mask.shown(row_idx, span))
                    .collect()
            }
        }
    }
}

/// The texels of the row with its middle at `y` whose middles lie in a rounded box and between its straight `sides`; those on an arc do.
fn rounded_span(
    [x0, y0, x1, y1]: [f64; 4],
    [tl, tr, br, bl]: [[f64; 2]; 4],
    [left_side, top, right_side, bottom]: [f64; 4],
    y: f64,
) -> Option<Range<i64>> {
    // No outline within the limits of a canvas comes near.
    let is_held = [x0, x1].iter().all(|x| x.abs() < 1e9) && y0.max(top) <= y && y < y1.min(bottom);
    if !is_held {
        return None;
    }
    let middle = |texel: i64| texel as f64 + 0.5;
    let side = |x: f64| (x - 0.5).ceil() as i64;
    // Texels that the arc of a corner takes from an end of the row, counted from `side`; `x` leads into the box.
    let past = |[across, down]: [f64; 2], above: f64, x: &dyn Fn(i64) -> f64| {
        let up = down - above;
        if across <= 0.0 || up <= 0.0 {
            return 0;
        }
        let is_cut = |texel: i64| {
            let left = across - x(texel);
            left > 0.0 && (left * down).powi(2) + (up * across).powi(2) > (across * down).powi(2)
        };
        let arc = across - across * (1.0 - (up / down).powi(2)).max(0.0).sqrt();
        // The root is only near, the inequality decides.
        let mut texel = ((arc - x(0)).ceil() as i64 - 1).max(0);
        while is_cut(texel) {
            texel += 1;
        }
        texel
    };
    let (start, end) = (side(x0), side(x1));
    let from_left = |texel: i64| middle(start + texel) - x0;
    let from_right = |texel: i64| x1 - middle(end - 1 - texel);
    let left = past(tl, y - y0, &from_left).max(past(bl, y1 - y, &from_left));
    let right = past(tr, y - y0, &from_right).max(past(br, y1 - y, &from_right));
    let start = (start + left).max(side(left_side));
    let end = (end - right).min(side(right_side));
    (start < end).then_some(start..end)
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
