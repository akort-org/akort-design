//! Outlines of regular polygons and stars, with rounded corners as Figma stores them.

use std::f64::consts::{PI, TAU};

use tiny_skia::{Path, PathBuilder};

use crate::error::{DesignError, DesignResult};
use crate::limits::MAX_POLYGON_SIDES;

type Point = [f64; 2];

/// `corners` points on the ellipse in `w` x `h`, the first at its top; `reach` scales the distance of each from the centre.
fn points_around(w: f32, h: f32, corners: u32, reach: impl Fn(u32) -> f64) -> Vec<Point> {
    let [rx, ry] = [w, h].map(|side| f64::from(side) / 2.0);
    let at = |i: u32| {
        let (sin, cos) = (TAU * f64::from(i) / f64::from(corners)).sin_cos();
        [rx + rx * reach(i) * sin, ry - ry * reach(i) * cos]
    };
    (0..corners).map(at).collect()
}

fn check_sides(sides: u32) -> DesignResult<u32> {
    if sides > MAX_POLYGON_SIDES {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_POLYGON_SIDES",
            actual: u64::from(sides),
            max: u64::from(MAX_POLYGON_SIDES),
        });
    }
    Ok(sides.max(3))
}

pub(super) fn build_polygon_path(
    w: f32,
    h: f32,
    sides: u32,
    radius: f32,
) -> DesignResult<Option<Path>> {
    let sides = check_sides(sides)?;
    if w <= 0.0 || h <= 0.0 {
        return Ok(None);
    }
    Ok(outline(&points_around(w, h, sides, |_| 1.0), radius))
}

pub(super) fn build_star_path(
    w: f32,
    h: f32,
    points: u32,
    inner_ratio: f32,
    radius: f32,
) -> DesignResult<Option<Path>> {
    let points = check_sides(points)?;
    if w <= 0.0 || h <= 0.0 {
        return Ok(None);
    }
    let inner = f64::from(inner_ratio.clamp(0.01, 1.0));
    let reach = |i: u32| if i.is_multiple_of(2) { 1.0 } else { inner };
    Ok(outline(&points_around(w, h, points * 2, reach), radius))
}

fn outline(points: &[Point], radius: f32) -> Option<Path> {
    if radius.is_finite() && radius > 0.0 {
        return rounded(points, f64::from(radius));
    }
    let mut pb = PathBuilder::new();
    for (i, [x, y]) in points.iter().map(|p| p.map(|v| v as f32)).enumerate() {
        if i == 0 {
            pb.move_to(x, y);
        } else {
            pb.line_to(x, y);
        }
    }
    pb.close();
    pb.finish()
}

/// A corner between two edges, given by their directions away from it.
struct Corner {
    at: Point,
    back: Point,
    ahead: Point,
    /// How far along both edges its arc begins at the full radius.
    cut: f64,
    /// The part of `cut` between an end of the arc and its control point.
    handle: f64,
}

impl Corner {
    fn new(before: Point, at: Point, after: Point, radius: f64) -> Option<Self> {
        let (back, ahead) = (direction(at, before)?, direction(at, after)?);
        let cos = back[0] * ahead[0] + back[1] * ahead[1];
        let angle = cos.clamp(-1.0, 1.0).acos();
        Some(Self {
            at,
            back,
            ahead,
            cut: radius / (angle / 2.0).tan(),
            handle: 4.0 / 3.0 * ((PI - angle) / 4.0).tan() * radius,
        })
    }

    fn along(&self, edge: Point, distance: f64) -> [f32; 2] {
        [0, 1].map(|i| (self.at[i] + edge[i] * distance) as f32)
    }
}

fn direction(from: Point, to: Point) -> Option<Point> {
    let length = distance(from, to);
    (length > 0.0).then(|| [0, 1].map(|i| (to[i] - from[i]) / length))
}

fn distance(a: Point, b: Point) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

/// Every corner, those that point inwards too, becomes one cubic; two arcs that do not fit on their edge both shrink.
fn rounded(points: &[Point], radius: f64) -> Option<Path> {
    let count = points.len();
    let around = |i: usize, by: usize| points[(i + by) % count];
    let corners: Vec<Corner> = (0..count)
        .map(|i| Corner::new(around(i, count - 1), points[i], around(i, 1), radius))
        .collect::<Option<_>>()?;
    // How much of the arcs at both its ends the edge from corner `i` to the next one can hold.
    let fit = |i: usize| {
        let cuts = corners[i % count].cut + corners[(i + 1) % count].cut;
        (distance(around(i, 0), around(i, 1)) / cuts).min(1.0)
    };
    let mut pb = PathBuilder::new();
    for (i, corner) in corners.iter().enumerate() {
        let scale = fit(i).min(fit(i + count - 1));
        let (cut, handle) = (corner.cut * scale, corner.handle * scale);
        let [x0, y0] = corner.along(corner.back, cut);
        if i == 0 {
            pb.move_to(x0, y0);
        } else {
            pb.line_to(x0, y0);
        }
        let [x1, y1] = corner.along(corner.back, cut - handle);
        let [x2, y2] = corner.along(corner.ahead, cut - handle);
        let [x, y] = corner.along(corner.ahead, cut);
        pb.cubic_to(x1, y1, x2, y2, x, y);
    }
    pb.close();
    pb.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tiny_skia::PathSegment;

    fn points(path: &Path) -> Vec<[f32; 2]> {
        path.points().iter().map(|p| [p.x, p.y]).collect()
    }

    #[test]
    fn a_rounded_star_has_the_outline_that_figma_stores() {
        // carbon 122858:5181: 83 px, five points, radius 4; the tip and the first inner corner.
        let stored = [
            [37.6958, 11.7082],
            [38.8932, 8.0230],
            [44.1068, 8.0230],
            [45.3042, 11.7082],
            [49.9193, 25.9119],
            [50.4548, 27.5600],
            [51.9906, 28.6758],
            [53.7235, 28.6758],
        ];
        let star = build_star_path(83.0, 83.0, 5, 0.381_966_02, 4.0);
        let star = star.unwrap().unwrap();
        let found = points(&star);
        assert_eq!(found.len(), 40);
        for (found, stored) in found.iter().zip(stored) {
            let off = [0, 1].map(|i| (found[i] - stored[i]).abs());
            assert!(off.iter().all(|v| *v < 2e-3), "{found:?} != {stored:?}");
        }
    }

    #[test]
    fn arcs_that_do_not_fit_meet_on_their_edge() {
        let hexagon = build_polygon_path(40.0, 40.0, 6, 1000.0).unwrap().unwrap();
        let mut end = None;
        for segment in hexagon.segments() {
            match segment {
                PathSegment::LineTo(p) => {
                    let end: tiny_skia::Point = end.unwrap();
                    assert!((p.x - end.x).hypot(p.y - end.y) < 1e-4);
                }
                PathSegment::CubicTo(_, _, p) => end = Some(p),
                _ => {}
            }
        }
        let bounds = hexagon.compute_tight_bounds().unwrap();
        assert!((bounds.height() - 2.0 * 20.0 * (PI as f32 / 6.0).cos()).abs() < 0.02);
    }

    #[test]
    fn without_a_radius_only_the_corners_are_left() {
        for radius in [0.0, -1.0, f32::NAN] {
            let polygon = build_polygon_path(20.0, 20.0, 4, radius).unwrap().unwrap();
            let want = [[10.0, 0.0], [20.0, 10.0], [10.0, 20.0], [0.0, 10.0]];
            for (found, want) in points(&polygon).iter().zip(want) {
                assert!((0..2).all(|i| (found[i] - want[i]).abs() < 1e-5));
            }
        }
        assert!(build_star_path(0.0, 9.0, 5, 0.5, 1.0).unwrap().is_none());
        assert!(build_polygon_path(9.0, 9.0, MAX_POLYGON_SIDES + 1, 0.0).is_err());
    }
}
