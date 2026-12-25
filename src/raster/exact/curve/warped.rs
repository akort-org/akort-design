//! A cubic as Figma's triangles show it: only their corners are rounded to the grid, and the curve inside follows them.

use super::{GridPoint, QUANTA_PER_UNIT, Segment, UNITS_PER_TEXEL, snap_point};
use crate::error::DesignResult;

/// Control points in units, from the first grid point of the curve.
pub(super) type FreeCubic = [[f64; 2]; 4];

/// How far from its chord a control point of an S must lie for the cut, in units of the node.
///
/// A guess between two curves of an export: one of 0.004 stays whole, one of 0.68 is cut.
const LEAST_S_HEIGHT: f32 = 0.05;

/// Every triangle over the control points moves its part of the curve by the affine map that rounds its corners.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Warped {
    pub(super) points: [GridPoint; 4],
    /// The whole cubic under the map of the first and of the last triangle.
    pub(super) parts: [FreeCubic; 2],
    /// Where the curve passes from one triangle to the other; 1 if there is only one.
    pub(super) joint: f64,
}

fn minus([ax, ay]: [f64; 2], [bx, by]: [f64; 2]) -> [f64; 2] {
    [ax - bx, ay - by]
}

/// Twice the area of a triangle, positive if it turns clockwise on the screen.
fn turn(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> f64 {
    let ([ux, uy], [vx, vy]) = (minus(b, a), minus(c, a));
    ux * vy - uy * vx
}

/// The control point that each part leaves out of its triangle, and where the parts meet; `None` for points on a line.
///
/// The diagonals of a quarter circle are equal but for rounding, so which one is shorter hangs on `own`,
/// the points as the node has them in f32.
fn triangles(points: &FreeCubic, own: &[[f32; 2]; 4]) -> Option<([usize; 2], f64)> {
    let area = |a: usize, b: usize, c: usize| turn(points[a], points[b], points[c]);
    let crosses = |[a, b]: [usize; 2], [c, d]: [usize; 2]| {
        area(a, b, c) * area(a, b, d) < 0.0 && area(c, d, a) * area(c, d, b) < 0.0
    };
    let length = |[a, b]: [usize; 2]| {
        let [x, y] = [0, 1].map(|axis: usize| own[a][axis] - own[b][axis]);
        x * x + y * y
    };
    let sides = area(0, 3, 1) * area(0, 3, 2);
    let (diagonal, [first, last]) = if sides < 0.0 {
        // The curve fills both sides of its chord, which only one next to it does after [`drawn_parts`].
        ([0, 3], [1, 2])
    } else if let Some((one, other)) = [([0, 2], [1, 3]), ([0, 1], [2, 3])]
        .into_iter()
        .find(|(one, other)| crosses(*one, *other))
    {
        if length(one) < length(other) {
            (one, other)
        } else {
            (other, one)
        }
    } else {
        // One of the points lies in the triangle of the chord and the other one.
        let inner = [1, 2].into_iter().find(|&point| {
            let outer = 3 - point;
            let sides = [
                area(0, outer, point),
                area(outer, 3, point),
                area(3, 0, point),
            ];
            area(0, outer, 3) != 0.0
                && (sides.iter().all(|side| *side >= 0.0) || sides.iter().all(|side| *side <= 0.0))
        })?;
        return Some(([inner; 2], 1.0));
    };
    // On the diagonal the shares of the two other points cancel out: `r = t / (1 - t)` is a root of their ratio.
    let share = |point: usize| [1.0, 3.0, 3.0, 1.0][point] * area(diagonal[0], diagonal[1], point);
    let ratio = -share(first) / share(last);
    let root = if last - first == 1 {
        ratio
    } else {
        ratio.sqrt()
    };
    Some(([last, first], root / (1.0 + root)))
}

fn others(point: usize) -> [usize; 3] {
    [0, 1, 2].map(|index| index + usize::from(index >= point))
}

/// The cubic after the map that takes the triangle without `free` to the grid; `None` if rounding turns the triangle over.
fn warp(points: &FreeCubic, grid: &FreeCubic, free: usize) -> Option<FreeCubic> {
    let [a, b, c] = others(free);
    let area = turn(points[a], points[b], points[c]);
    if area * turn(grid[a], grid[b], grid[c]) <= 0.0 {
        return None;
    }
    let along_b = turn(points[a], points[free], points[c]) / area;
    let along_c = turn(points[a], points[b], points[free]) / area;
    let mut warped = *grid;
    warped[free] = [0, 1].map(|axis: usize| {
        let from = |corner: usize| grid[corner][axis] - grid[a][axis];
        grid[a][axis] + along_b * from(b) + along_c * from(c)
    });
    Some(warped)
}

impl Segment {
    /// The cubic through control points in canvas texels, as Figma draws it; `own` are the same points in the space of their node.
    pub fn of_cubic(texels: [[f64; 2]; 4], own: [[f32; 2]; 4]) -> DesignResult<Self> {
        let [a, b, c, d] = texels;
        let points = [
            snap_point(a)?,
            snap_point(b)?,
            snap_point(c)?,
            snap_point(d)?,
        ];
        let origin = points[0].map(f64::from);
        let grid = points.map(|point| minus(point.map(f64::from), origin));
        let exact = texels.map(|p| minus(p.map(|v| v * f64::from(UNITS_PER_TEXEL)), origin));
        let is_on_grid = || {
            let shifts = exact.iter().flatten().zip(grid.iter().flatten());
            shifts
                .map(|(exact, grid)| (exact - grid).abs())
                .all(|shift| shift * QUANTA_PER_UNIT < 1.0)
        };
        if is_on_grid() {
            return Ok(Self::Cubic(points));
        }
        // Points on a line and triangles that rounding turns over have no such map.
        let warped = triangles(&exact, &own).and_then(|([first, last], joint)| {
            let parts = [warp(&exact, &grid, first)?, warp(&exact, &grid, last)?];
            Some((parts, joint))
        });
        Ok(match warped {
            Some((parts, joint)) => Self::Warped(Warped {
                points,
                parts,
                joint,
            }),
            None => Self::Cubic(points),
        })
    }
}

/// The parts of a cubic that Figma draws one by one: it cuts one that meets itself there, and an S where it crosses its chord.
pub fn drawn_parts(points: [[f64; 2]; 4]) -> impl Iterator<Item = [[f64; 2]; 4]> + use<> {
    let mut cuts = double_points(&points);
    let part = |ends: [f64; 2]| Some(part_of(&points, ends));
    let parts = match (cuts.next(), cuts.next()) {
        (None, _) => match halves_of_s(points.map(|point| point.map(|v| v as f32))) {
            Some([first, last]) => [Some(first), Some(last), None],
            None => [Some(points), None, None],
        },
        (Some(cut), None) => [part([0.0, cut]), part([cut, 1.0]), None],
        (Some(a), Some(b)) => [part([0.0, a]), part([a, b]), part([b, 1.0])],
    };
    parts.into_iter().flatten()
}

/// An S cut where it crosses its chord, in the f32 coordinates of its node; `None` if it is no S or all but straight.
fn halves_of_s([a, b, c, d]: [[f32; 2]; 4]) -> Option<[[[f64; 2]; 4]; 2]> {
    let [along, down] = [d[0] - a[0], d[1] - a[1]];
    let side = |point: [f32; 2]| along * (point[1] - a[1]) - down * (point[0] - a[0]);
    let [first, second] = [side(b), side(c)];
    let is_high = first.abs().max(second.abs()) > LEAST_S_HEIGHT * along.hypot(down);
    if !is_high || first * second >= 0.0 {
        return None;
    }
    let t = first / (first - second);
    let mix =
        |a: [f32; 2], b: [f32; 2]| [0, 1].map(|axis: usize| a[axis] + (b[axis] - a[axis]) * t);
    let [ab, bc, cd] = [mix(a, b), mix(b, c), mix(c, d)];
    let [abc, bcd] = [mix(ab, bc), mix(bc, cd)];
    let middle = mix(abc, bcd);
    let halves = [[a, ab, abc, middle], [middle, bcd, cd, d]];
    Some(halves.map(|half| half.map(|point| point.map(f64::from))))
}

/// Where a cubic meets itself, in order; one that would do so only beyond its ends has no such place.
pub(super) fn double_points(points: &[[f64; 2]; 4]) -> impl Iterator<Item = f64> + use<> {
    let area = |a: usize, b: usize, c: usize| turn(points[a], points[b], points[c]);
    // The determinants of Loop and Blinn.
    let [a1, a2, a3] = [area(0, 3, 2), area(1, 0, 3), area(2, 1, 0)];
    let (d1, d2, d3) = (a1 - 2.0 * a2 + 3.0 * a3, 3.0 * a3 - a2, 3.0 * a3);
    // Negative or not a number without a loop.
    let root = (4.0 * d1 * d3 - 3.0 * d2 * d2).sqrt();
    let [a, b] = [d2 - root, d2 + root].map(|top| top / (2.0 * d1));
    [a.min(b), a.max(b)]
        .into_iter()
        .filter(|t| *t > 0.0 && *t < 1.0)
}

/// The part of a cubic from `from` to `to`.
pub fn part_of(points: &[[f64; 2]; 4], [from, to]: [f64; 2]) -> [[f64; 2]; 4] {
    let at = |places: [f64; 3]| {
        let mut row = *points;
        for (level, t) in places.into_iter().enumerate() {
            for index in 0..3 - level {
                row[index] = [0, 1]
                    .map(|axis: usize| row[index][axis] * (1.0 - t) + row[index + 1][axis] * t);
            }
        }
        row[0]
    };
    [
        at([from; 3]),
        at([from, from, to]),
        at([from, to, to]),
        at([to; 3]),
    ]
}
