//! The winding of single samples by subdivision in integers: slow, and independent of the rows.

use super::arc::RADIUS_ONE;
use super::crossings::sample_x;
use super::prepare::{FIRST_LINE, LINE_SPACING};
use super::{Arc, GridPoint, Segment, UNITS_PER_TEXEL, Warped, check_points, part_of};
use crate::error::DesignResult;

/// A point this close to the curve, in units, counts as on it.
const TOUCH_UNITS: f64 = 1.0 / (1_u64 << 30) as f64;
/// A curve that bends by less than `2^-FLAT_BITS` units is a line.
const FLAT_BITS: u32 = 36;
/// Coordinates grow by 3 bits per level and the curve shrinks by 1, so 40 levels stay in i128.
const MAX_LEVELS: u32 = 40;
/// The bits that this adds still fit into i128, because so fine a curve is flat after fewer levels.
const WARPED_UNIT: i128 = 1 << 16;

/// The canvas position of a sample in units.
pub fn sample_point(column: i32, row: i32, pass: usize) -> [i64; 2] {
    let y = FIRST_LINE + pass as i32 * LINE_SPACING;
    [(column, sample_x(pass)), (row, y)]
        .map(|(texel, offset)| i64::from(texel) * i64::from(UNITS_PER_TEXEL) + i64::from(offset))
}

/// The winding of closed contours around a point; a contour whose segments leave gaps is closed by lines.
pub fn outline_winding(contours: &[impl AsRef<[Segment]>], point: [i64; 2]) -> DesignResult<i32> {
    let mut winding = 0;
    for contour in contours {
        let segments = contour.as_ref();
        for (index, segment) in segments.iter().enumerate() {
            let next = &segments[(index + 1) % segments.len()];
            winding += loop_winding(segment, point)?;
            winding += line_winding([segment.start(), segment.end()], point);
            winding += line_winding([segment.end(), next.start()], point);
        }
    }
    Ok(winding)
}

/// 1 or -1 where a line from left of or through `point` crosses its height, by the top-left rule.
pub fn line_winding(line: [GridPoint; 2], point: [i64; 2]) -> i32 {
    crossing(line, point, true)
}

fn crossing([from, to]: [GridPoint; 2], [x, y]: [i64; 2], includes_line: bool) -> i32 {
    let ([low, high], winding) = if from[1] < to[1] {
        ([from, to], 1)
    } else {
        ([to, from], -1)
    };
    let ([x0, y0], [x1, y1]) = (low.map(i128::from), high.map(i128::from));
    let (x, y) = (i128::from(x), i128::from(y));
    let beyond = (x - x0) * (y1 - y0) - (y - y0) * (x1 - x0);
    let counts = beyond > 0 || (beyond == 0 && includes_line);
    if y0 <= y && y < y1 && counts {
        winding
    } else {
        0
    }
}

/// The winding of the loop of curve and chord. On a quadratic or cubic it is the smaller of the windings left and right of `point`, or 0 if their signs differ.
pub fn loop_winding(segment: &Segment, point: [i64; 2]) -> DesignResult<i32> {
    check_points(segment.points())?;
    let offset =
        |p: &GridPoint| [0, 1].map(|axis: usize| i128::from(p[axis]) - i128::from(point[axis]));
    let (cubic, unit) = match segment {
        Segment::Line(_) => return Ok(0),
        Segment::Arc(arc) => return Ok(sector_winding(arc, point)),
        Segment::Quad(points) => {
            let [a, b, c] = points.each_ref().map(offset);
            let mix = |f: fn(i128, i128, i128) -> i128| [0, 1].map(|i: usize| f(a[i], b[i], c[i]));
            let cubic = [
                mix(|a, _, _| 3 * a),
                mix(|a, b, _| a + 2 * b),
                mix(|_, b, c| 2 * b + c),
                mix(|_, _, c| 3 * c),
            ];
            (cubic, 3)
        }
        Segment::Cubic(points) => (points.each_ref().map(offset), 1),
        Segment::Warped(warped) => return Ok(warped_winding(warped, point)),
    };
    let mut around = Around::chord([segment.end(), segment.start()], point);
    around.add(cubic, unit, 0);
    Ok(around.winding())
}

/// The parts of the curve in steps of `1 / WARPED_UNIT` unit, a little coarser than the rows are.
fn warped_winding(warped: &Warped, point: [i64; 2]) -> i32 {
    let [start, .., end] = warped.points;
    let mut around = Around::chord([end, start], point);
    let ranges = [[0.0, warped.joint], [warped.joint, 1.0]];
    for (part, range) in warped.parts.iter().zip(ranges) {
        if range[0] < range[1] {
            let cubic = part_of(part, range).map(|p| {
                [0, 1].map(|axis: usize| {
                    let from_point = i128::from(start[axis]) - i128::from(point[axis]);
                    from_point * WARPED_UNIT + (p[axis] * WARPED_UNIT as f64).round() as i128
                })
            });
            around.add(cubic, WARPED_UNIT, 0);
        }
    }
    around.winding()
}

/// The triangle around the arc by the top-left rule, without what the circle cuts off its corner; arcs run clockwise.
fn sector_winding(arc: &Arc, point: [i64; 2]) -> i32 {
    let [start, corner, end] = arc.points;
    let triangle: i32 = [[start, corner], [corner, end], [end, start]]
        .into_iter()
        .map(|side| line_winding(side, point))
        .sum();
    let mut is_cut = true;
    let mut to_centers = [0; 2];
    for axis in 0..2 {
        // One of the ends has the corner's coordinate, the other is as far as the arc reaches.
        let [corner, far] = [corner[axis], start[axis] + end[axis] - corner[axis]].map(i64::from);
        is_cut &= (corner.min(far)..corner.max(far)).contains(&point[axis]);
        let from_side = i128::from((point[axis] - corner).abs());
        let to_center = i128::from(arc.radii[axis]) - from_side * i128::from(RADIUS_ONE);
        is_cut &= to_center > 0;
        to_centers[axis] = to_center;
    }
    let ([x, y], [across, down]) = (to_centers, arc.radii.map(i128::from));
    let is_outside = if across == down {
        x * x + y * y > across * across
    } else {
        // The integers would need 240 bits.
        let share = |v: i128, radius: i128| (v as f64 / radius as f64).powi(2);
        share(x, across) + share(y, down) > 1.0
    };
    triangle + i32::from(is_cut && is_outside)
}

/// The winding just left and just right of the origin.
struct Around {
    left: i32,
    right: i32,
    is_on: bool,
}

impl Around {
    fn chord(chord: [GridPoint; 2], point: [i64; 2]) -> Self {
        Self {
            left: crossing(chord, point, false),
            right: crossing(chord, point, true),
            is_on: false,
        }
    }

    fn winding(&self) -> i32 {
        let Self { left, right, is_on } = *self;
        if !is_on {
            right
        } else if left.signum() != right.signum() {
            0
        } else {
            left.signum() * left.abs().min(right.abs())
        }
    }

    /// Adds the crossings of a cubic whose coordinates count in `1 / unit`.
    fn add(&mut self, cubic: [[i128; 2]; 4], unit: i128, level: u32) {
        let [a, b, c, d] = cubic;
        let is_beside =
            |axis: usize| cubic.iter().all(|p| p[axis] > 0) || cubic.iter().all(|p| p[axis] < 0);
        let winding = i32::from(a[1] <= 0 && d[1] > 0) - i32::from(d[1] <= 0 && a[1] > 0);
        if is_beside(0) || is_beside(1) {
            // The hull is on one side, so the curve crosses there as its chord does.
            if a[0] < 0 {
                self.left += winding;
                self.right += winding;
            }
            return;
        }
        let bends = |axis: usize| {
            let first = (a[axis] - 2 * b[axis] + c[axis]).abs();
            let second = (b[axis] - 2 * c[axis] + d[axis]).abs();
            first.max(second) > unit >> FLAT_BITS
        };
        if level < MAX_LEVELS && (bends(0) || bends(1)) {
            let mix = |weights: [i128; 4]| {
                [0, 1].map(|axis: usize| (0..4).map(|i| weights[i] * cubic[i][axis]).sum())
            };
            let middle = mix([1, 3, 3, 1]);
            let first = [
                mix([8, 0, 0, 0]),
                mix([4, 4, 0, 0]),
                mix([2, 4, 2, 0]),
                middle,
            ];
            let second = [
                middle,
                mix([0, 2, 4, 2]),
                mix([0, 0, 4, 4]),
                mix([0, 0, 0, 8]),
            ];
            self.add(first, 8 * unit, level + 1);
            self.add(second, 8 * unit, level + 1);
            return;
        }
        let [[ax, ay], [dx, dy]] = [a, d].map(|p| p.map(|v| v as f64 / unit as f64));
        let (width, height) = (dx - ax, dy - ay);
        let area = ax * height - ay * width;
        let length = width.abs().max(height.abs());
        if area.abs() <= TOUCH_UNITS * length || ax.abs().max(ay.abs()) <= TOUCH_UNITS {
            self.is_on = true;
            self.right += winding;
        } else if (area < 0.0) == (height > 0.0) {
            self.left += winding;
            self.right += winding;
        }
    }
}
