use std::ops::Range;

use super::{PASS_COUNT, SAMPLE_OFFSETS_SIXTEENTHS, dithered, dithered_rest};

/// Points at which the kernel is sampled along one axis.
pub const TENT_POINTS: usize = 4;

/// What rounding leaves in the axis of a shape after a quarter turn.
const AXIS_SLACK: f64 = 1e-6;

/// The offset shape before spread, in canvas texels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TentCaster {
    pub x: [f64; 2],
    pub y: [f64; 2],
    /// At most half the short side.
    pub corner_radius: f64,
}

impl TentCaster {
    pub fn half_short_side(&self) -> f64 {
        let half = |[low, high]: [f64; 2]| Span { low, high }.half();
        half(self.x).min(half(self.y))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TentKind {
    Drop,
    Inner,
}

/// S10: a shadow of a rounded rect under a tent kernel, for blur radii above 0.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TentShadow {
    kind: TentKind,
    x: Span,
    y: Span,
    corner_radius: f64,
    blur_radius: f64,
    turn: Option<Turn>,
    is_circle: bool,
}

/// A shape whose spans count from its own middle, along sides that are not those of the canvas.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Turn {
    /// Of the shape, on the canvas.
    middle: [f64; 2],
    /// Unit vector of its x axis; mirrored shapes have the same shadow.
    axis: [f64; 2],
}

impl Turn {
    /// Whether the sides still run along the canvas.
    fn is_quarter(&self) -> bool {
        self.axis.iter().any(|part| part.abs() < AXIS_SLACK)
    }
}

/// A turned shape as the shader gets it: `middle` in texels from the first one, all else in blur radii.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TurnedTent {
    /// The texel of the canvas from which `middle` counts, the same for every window.
    pub texel: [i32; 2],
    pub middle: [f32; 2],
    pub axis: [f32; 2],
    pub half: [f32; 2],
    pub corner_radius: f32,
}

/// One sample row or column; every length but `centre_distance` is in blur radii.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TentLine<T = f32> {
    /// Distance to the centre in texels; the line that is farther from it supplies `gain`, `weights` and `reach`.
    pub centre_distance: T,
    /// Signed distance to the nearer edge: positive inside for `Drop`, positive outside for `Inner`.
    pub near_edge: T,
    /// Distance to the farther edge.
    pub far_edge: T,
    /// Tent integral across this axis for `Drop`, one minus it for `Inner`.
    pub gain: T,
    /// Sums to 1, or all 0 where the kernel misses the rect.
    pub weights: [T; TENT_POINTS],
    /// Per kernel point 1 - inset for `Drop` and 1 + inset for `Inner`; half-width = half side - inset.
    pub reach: [T; TENT_POINTS],
}

/// Lines indexed by position in the requested range, then by pass.
#[derive(Debug, Clone, PartialEq)]
pub struct TentTables {
    pub kind: TentKind,
    pub first_column: i32,
    pub first_row: i32,
    pub columns: Vec<[TentLine; PASS_COUNT]>,
    pub rows: Vec<[TentLine; PASS_COUNT]>,
    /// Of a turned shape, for which every column and row is empty.
    pub turned: Option<TurnedTent>,
    /// See `dithered_rest`: so in the inner shadows of circles and of shapes whose sides do not run along the canvas.
    pub is_noise_on_light: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Span {
    low: f64,
    high: f64,
}

impl Span {
    fn centre(self) -> f64 {
        f64::midpoint(self.low, self.high)
    }

    fn half(self) -> f64 {
        (self.high - self.low) / 2.0
    }

    /// Moves both edges out by `outset`; a span that would turn inside out becomes its centre.
    fn grown(self, outset: f64) -> Self {
        let (low, high) = (self.low - outset, self.high + outset);
        if low > high {
            let centre = self.centre();
            return Self {
                low: centre,
                high: centre,
            };
        }
        Self { low, high }
    }
}

/// The kernel points along one axis that fall on the rect.
struct Quadrature {
    integral: f64,
    weights: [f64; TENT_POINTS],
    /// Width of the corner arc at each point; the full corner radius between the corners.
    arcs: [f64; TENT_POINTS],
}

impl Quadrature {
    fn total(&self) -> f64 {
        self.weights.iter().sum()
    }
}

/// Integral of the unit tent from minus infinity to `t` blur radii.
fn tent_integral(t: f64) -> f64 {
    let t = t.clamp(-1.0, 1.0);
    if t < 0.0 {
        0.5 * ((1.0 + t) * (1.0 + t))
    } else {
        1.0 - 0.5 * ((1.0 - t) * (1.0 - t))
    }
}

fn sample_position(index: i32, pass: usize, axis: usize) -> f64 {
    f64::from(index) + f64::from(SAMPLE_OFFSETS_SIXTEENTHS[pass][axis]) / 16.0
}

impl TentShadow {
    /// `spread` grows a drop shadow and shrinks the opening of an inner one; all lengths are in canvas texels. The error says what is wrong.
    pub fn new(
        kind: TentKind,
        caster: TentCaster,
        spread: f64,
        blur_radius: f64,
    ) -> Result<Self, &'static str> {
        let [x, y] = [caster.x, caster.y].map(|[low, high]| Span { low, high });
        let edges = [x.low, x.high, y.low, y.high];
        if !edges.iter().all(|edge| edge.is_finite()) || !spread.is_finite() {
            return Err("its edges or its spread are not finite");
        }
        if x.low > x.high || y.low > y.high {
            return Err("its edges are out of order");
        }
        if !blur_radius.is_finite() || blur_radius <= 0.0 {
            return Err("its blur radius is not above 0");
        }
        if !(0.0..=caster.half_short_side()).contains(&caster.corner_radius) {
            return Err("its corner radius is not between 0 and half the short side");
        }
        let outset = match kind {
            TentKind::Drop => spread,
            TentKind::Inner => -spread,
        };
        Ok(Self {
            kind,
            x: x.grown(outset),
            y: y.grown(outset),
            corner_radius: (caster.corner_radius + outset).max(0.0),
            blur_radius,
            turn: None,
            is_circle: false,
        })
    }

    /// For the outline of an ellipse node; a rounded rect of the same form gets another noise in its inner shadow.
    pub fn of_circle(self, is_circle: bool) -> Self {
        Self { is_circle, ..self }
    }

    /// The shadow of the shape after a turn about its middle, which takes the x axis to `axis`.
    pub fn turned(self, axis: [f64; 2]) -> Self {
        let around = |span: Span| Span {
            low: -span.half(),
            high: span.half(),
        };
        Self {
            x: around(self.x),
            y: around(self.y),
            turn: Some(Turn {
                middle: [self.x.centre(), self.y.centre()],
                axis,
            }),
            ..self
        }
    }

    /// The strength of the shadow at one sample, straight from the formula in f64.
    pub fn reference(&self, column: i32, row: i32, pass: usize) -> f64 {
        self.strength_at(
            sample_position(column, pass, 0),
            sample_position(row, pass, 1),
        )
    }

    fn strength_at(&self, x: f64, y: f64) -> f64 {
        let (x, y) = match self.turn {
            None => (x, y),
            Some(Turn {
                middle,
                axis: [cos, sin],
            }) => {
                let (dx, dy) = (x - middle[0], y - middle[1]);
                (dx * cos + dy * sin, dy * cos - dx * sin)
            }
        };
        let is_beside = (x - self.x.centre()).abs() > (y - self.y.centre()).abs();
        // Without corners both axes give the same product.
        let coverage = if self.corner_radius == 0.0 || is_beside {
            self.coverage_along(self.y, y, self.x, x)
        } else {
            self.coverage_along(self.x, x, self.y, y)
        };
        match self.kind {
            TentKind::Drop => coverage,
            TentKind::Inner => 1.0 - coverage,
        }
    }

    /// Samples the kernel along `along` and integrates it exactly across `across`.
    fn coverage_along(
        &self,
        along: Span,
        position: f64,
        across: Span,
        across_position: f64,
    ) -> f64 {
        let points = self.quadrature(along, position);
        let total = points.total();
        if total == 0.0 {
            return 0.0;
        }
        let offset = across_position - across.centre();
        let mut sum = 0.0;
        for (weight, arc) in points.weights.iter().zip(points.arcs) {
            let half = across.half() - self.corner_radius + arc;
            let covered = tent_integral((offset + half) / self.blur_radius)
                - tent_integral((offset - half) / self.blur_radius);
            sum += weight * covered;
        }
        sum * (points.integral / total)
    }

    fn quadrature(&self, span: Span, position: f64) -> Quadrature {
        let (radius, corner) = (self.blur_radius, self.corner_radius);
        let (first, last) = (span.low - position, span.high - position);
        let low = (-radius).clamp(first, last);
        let high = radius.clamp(first, last);
        let step = (high - low) / TENT_POINTS as f64;
        let mut points = Quadrature {
            integral: tent_integral(-low / radius) - tent_integral(-high / radius),
            weights: [0.0; TENT_POINTS],
            arcs: [0.0; TENT_POINTS],
        };
        for point in 0..TENT_POINTS {
            let start = low + point as f64 * step;
            let middle = f64::midpoint(start, start + step);
            let height = (1.0 - middle.abs() / radius).max(0.0) / radius;
            let from_centre = (position + middle - span.centre()).abs();
            let into_corner = (span.half() - corner - from_centre).min(0.0);
            points.weights[point] = height * step;
            points.arcs[point] = (corner * corner - into_corner * into_corner)
                .max(0.0)
                .sqrt();
        }
        points
    }

    fn line(&self, span: Span, position: f64) -> TentLine<f64> {
        let points = self.quadrature(span, position);
        let total = points.total();
        let outside = (span.low - position).max(position - span.high) / self.blur_radius;
        let far_edge = (position - span.low).max(span.high - position) / self.blur_radius;
        let inset = |arc: f64| (self.corner_radius - arc) / self.blur_radius;
        let (near_edge, gain, reach) = match self.kind {
            TentKind::Drop => (
                -outside,
                points.integral,
                points.arcs.map(|arc| 1.0 - inset(arc)),
            ),
            TentKind::Inner => (
                outside,
                1.0 - points.integral,
                points.arcs.map(|arc| 1.0 + inset(arc)),
            ),
        };
        TentLine {
            centre_distance: (position - span.centre()).abs(),
            near_edge,
            far_edge,
            gain,
            weights: points
                .weights
                .map(|weight| if total == 0.0 { 0.0 } else { weight / total }),
            reach,
        }
    }

    /// The lines for the visible texels; both ranges are absolute canvas positions.
    pub fn tables(&self, columns: Range<i32>, rows: Range<i32>) -> TentTables {
        if let Some(turn) = self.turn {
            let texel = turn.middle.map(|v| v.floor() as i32);
            let unit = |v: f64| (v / self.blur_radius) as f32;
            return TentTables {
                kind: self.kind,
                first_column: columns.start,
                first_row: rows.start,
                columns: vec![[EMPTY_LINE; PASS_COUNT]; columns.len()],
                rows: vec![[EMPTY_LINE; PASS_COUNT]; rows.len()],
                turned: Some(TurnedTent {
                    texel,
                    middle: [0, 1].map(|at: usize| (turn.middle[at] - f64::from(texel[at])) as f32),
                    axis: turn.axis.map(unit),
                    half: [self.x.half(), self.y.half()].map(unit),
                    corner_radius: unit(self.corner_radius),
                }),
                is_noise_on_light: self.kind == TentKind::Inner
                    && (self.is_circle || !turn.is_quarter()),
            };
        }
        let lines = |span: Span, axis: usize, range: Range<i32>| {
            range
                .map(|index| {
                    std::array::from_fn(|pass| {
                        rounded(self.line(span, sample_position(index, pass, axis)))
                    })
                })
                .collect()
        };
        TentTables {
            kind: self.kind,
            first_column: columns.start,
            first_row: rows.start,
            columns: lines(self.x, 0, columns),
            rows: lines(self.y, 1, rows),
            turned: None,
            is_noise_on_light: self.kind == TentKind::Inner && self.is_circle,
        }
    }
}

const EMPTY_LINE: TentLine = TentLine {
    centre_distance: 0.0,
    near_edge: 0.0,
    far_edge: 0.0,
    gain: 0.0,
    weights: [0.0; TENT_POINTS],
    reach: [0.0; TENT_POINTS],
};

/// The only step from f64 to f32 for an upright shape.
fn rounded(line: TentLine<f64>) -> TentLine {
    let round = |value: f64| value as f32;
    TentLine {
        centre_distance: round(line.centre_distance),
        near_edge: round(line.near_edge),
        far_edge: round(line.far_edge),
        gain: round(line.gain),
        weights: line.weights.map(round),
        reach: line.reach.map(round),
    }
}

impl TentTables {
    /// What a sample adds to the canvas before the store (S9).
    pub fn dithered(&self, ink: [f32; 4], strength: f32, offset: f32) -> [f32; 4] {
        if self.is_noise_on_light {
            dithered_rest(ink, strength, offset)
        } else {
            dithered(ink.map(|channel| channel * strength), offset)
        }
    }

    /// The strength at one sample inside the table's ranges, in the shader's f32 steps.
    pub fn evaluate(&self, column: i32, row: i32, pass: usize) -> f32 {
        if let Some(turned) = &self.turned {
            let coverage = turned.coverage([column, row], SAMPLE_OFFSETS_SIXTEENTHS[pass]);
            return match self.kind {
                TentKind::Drop => coverage,
                TentKind::Inner => 1.0 - coverage,
            };
        }
        let column = &self.columns[(column - self.first_column) as usize][pass];
        let row = &self.rows[(row - self.first_row) as usize][pass];
        evaluate_lines(self.kind, column, row)
    }
}

/// Only add, multiply, clamp and select, no product fused; `Inner` averages 1 - coverage because 1 - `Drop` loses strengths below 2^-25.
fn evaluate_lines(kind: TentKind, column: &TentLine, row: &TentLine) -> f32 {
    let (along, across) = if column.centre_distance > row.centre_distance {
        (row, column)
    } else {
        (column, row)
    };
    let mut sum = 0.0;
    for (weight, reach) in along.weights.iter().zip(along.reach) {
        let near = (reach + across.near_edge).clamp(0.0, 2.0);
        let rest = 2.0 - near;
        let area = if near < 1.0 {
            0.5 * (near * near)
        } else {
            1.0 - 0.5 * (rest * rest)
        };
        let far_reach = match kind {
            TentKind::Drop => 2.0 - reach,
            TentKind::Inner => reach,
        };
        let far = (far_reach - across.far_edge).max(0.0);
        let beyond = 0.5 * (far * far);
        let value = match kind {
            TentKind::Drop => (area - beyond).max(0.0),
            TentKind::Inner => area + beyond,
        };
        sum += weight * value;
    }
    match kind {
        TentKind::Drop => along.gain * sum,
        TentKind::Inner => along.gain + (1.0 - along.gain) * sum,
    }
}

impl TurnedTent {
    /// The formula of [`TentShadow::reference`] for a sample of a texel, in the steps of `turned_coverage` in tent.wgsl; an inner shadow is what it leaves.
    fn coverage(&self, texel: [i32; 2], sixteenths: [u8; 2]) -> f32 {
        let [dx, dy] = [0, 1].map(|at: usize| {
            let from = (texel[at] - self.texel[at]) as f32;
            from + f32::from(sixteenths[at]) / 16.0 - self.middle[at]
        });
        let [cos, sin] = self.axis;
        let across = dx * cos + dy * sin;
        let down = dy * cos - dx * sin;
        let [width, height] = self.half;
        if self.corner_radius == 0.0 || across.abs() > down.abs() {
            self.along([down, height], [across, width])
        } else {
            self.along([across, width], [down, height])
        }
    }

    /// Samples the kernel along one axis and integrates it across the other; each gives a position and half a side.
    fn along(&self, [position, half]: [f32; 2], [offset, half_across]: [f32; 2]) -> f32 {
        let (first, last) = (-half - position, half - position);
        let low = (-1.0_f32).max(first).min(last);
        let high = 1.0_f32.max(first).min(last);
        let step = (high - low) * 0.25;
        let corner = self.corner_radius;
        let (mut sum, mut total) = (0.0, 0.0);
        for point in 0..TENT_POINTS {
            let middle = low + (point as f32 + 0.5) * step;
            let weight = (1.0 - middle.abs()).max(0.0) * step;
            let into_corner = (half - corner - (position + middle).abs()).min(0.0);
            let arc = (corner * corner - into_corner * into_corner)
                .max(0.0)
                .sqrt();
            let reach = half_across - corner + arc;
            sum += weight * (unit_integral(offset + reach) - unit_integral(offset - reach));
            total += weight;
        }
        if total <= 0.0 {
            return 0.0;
        }
        sum / total * (unit_integral(-low) - unit_integral(-high))
    }
}

/// [`tent_integral`] in f32.
fn unit_integral(t: f32) -> f32 {
    let t = t.clamp(-1.0, 1.0);
    let rest = 1.0 - t.abs();
    let tail = 0.5 * (rest * rest);
    if t < 0.0 { tail } else { 1.0 - tail }
}

#[cfg(test)]
mod tests;
