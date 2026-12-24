//! How many samples of a 4x target the triangles, rows and covers of a path touch at most.

use kurbo::Point;

use crate::raster::exact::curve::CurveRow;

pub(super) const MSAA_SAMPLES: u64 = 4;

fn to_point([x, y]: [f32; 2]) -> Point {
    Point::new(f64::from(x), f64::from(y))
}

/// Texels that a row shades, from the first covered one to the last.
pub(super) fn row_span(row: &CurveRow) -> [u32; 2] {
    let covered = || row.start.iter().zip(&row.end).filter(|(_, end)| **end > 0);
    let start = covered().map(|(start, _)| *start).min().unwrap_or(0);
    let end = covered().map(|(_, end)| *end).max().unwrap_or(0);
    [start, end].map(u32::from)
}

pub(super) fn row_sample_ops(row: &CurveRow) -> u64 {
    let [start, end] = row_span(row);
    MSAA_SAMPLES * u64::from(end - start)
}

/// [`row_sample_ops`] of the part between the pixels `min` and `max`.
pub(super) fn clipped_row_sample_ops(row: &CurveRow, [min, max]: [[u32; 2]; 2]) -> u64 {
    if !(min[1]..max[1]).contains(&u32::from(row.row)) {
        return 0;
    }
    let [start, end] = row_span(row);
    MSAA_SAMPLES * u64::from(end.min(max[0]).saturating_sub(start.max(min[0])))
}

/// Bounds covered samples by the pixels a convex shape can touch: area + perimeter + 4.
pub(super) fn triangle_sample_ops(corners: [[f32; 2]; 3], target_samples: u64) -> u64 {
    let [a, b, c] = corners.map(to_point);
    let area = 0.5 * (b - a).cross(c - a).abs();
    let perimeter = a.distance(b) + b.distance(c) + c.distance(a);
    let pixels = (area.ceil() + perimeter.ceil() + 4.0) as u64;
    MSAA_SAMPLES.saturating_mul(pixels).min(target_samples)
}

/// [`triangle_sample_ops`] of the part between the pixels `min` and `max`.
pub(super) fn clipped_triangle_sample_ops(
    corners: [[f32; 2]; 3],
    [min, max]: [[u32; 2]; 2],
) -> u64 {
    // Rasterizers snap vertices to a grid much finer than this.
    const SNAP_PX: f64 = 1.0 / 16.0;
    let [min, max] = [
        min.map(|v| f64::from(v) - SNAP_PX),
        max.map(|v| f64::from(v) + SNAP_PX),
    ];
    let corners = corners.map(|corner| corner.map(f64::from));
    let within = |axis: usize| {
        corners
            .iter()
            .all(|p| (min[axis]..=max[axis]).contains(&p[axis]))
    };
    // Every cut grows the polygon by half at most, whatever rounding does to its convexity.
    let mut polygon = [[0.0; 2]; 16];
    polygon[..3].copy_from_slice(&corners);
    let mut count = 3;
    if !(within(0) && within(1)) {
        for (axis, limit, sign) in [
            (0, min[0], 1.0),
            (0, max[0], -1.0),
            (1, min[1], 1.0),
            (1, max[1], -1.0),
        ] {
            let source = polygon;
            let mut kept = 0;
            for i in 0..count {
                let (from, to) = (source[i], source[(i + 1) % count]);
                let [a, b] = [from, to].map(|p| sign * (p[axis] - limit));
                if a >= 0.0 {
                    polygon[kept] = from;
                    kept += 1;
                }
                if (a >= 0.0) != (b >= 0.0) {
                    let t = a / (a - b);
                    polygon[kept] = [0, 1].map(|i: usize| from[i] + t * (to[i] - from[i]));
                    kept += 1;
                }
            }
            count = kept;
        }
    }
    if count == 0 {
        return 0;
    }
    let (mut doubled_area, mut perimeter) = (0.0, 0.0);
    for i in 0..count {
        let ([ax, ay], [bx, by]) = (polygon[i], polygon[(i + 1) % count]);
        let [ox, oy] = polygon[0];
        doubled_area += (ax - ox) * (by - oy) - (bx - ox) * (ay - oy);
        perimeter += (bx - ax).hypot(by - ay);
    }
    let pixels = (0.5 * f64::abs(doubled_area)).ceil() + f64::ceil(perimeter) + 4.0;
    MSAA_SAMPLES.saturating_mul(pixels as u64)
}

pub(super) fn cover_sample_ops([min_x, min_y, max_x, max_y]: [f32; 4]) -> u64 {
    let width = (max_x.ceil() - min_x.floor()) as u64;
    let height = (max_y.ceil() - min_y.floor()) as u64;
    MSAA_SAMPLES.saturating_mul(width).saturating_mul(height)
}
