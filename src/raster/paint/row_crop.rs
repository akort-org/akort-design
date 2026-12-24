use std::ops::Range;

use tiny_skia::{Path, PathBuilder, PathSegment, Point, Transform};

use super::placed;
use crate::raster::display_list::Placement;

const MAX_COORD: f32 = 1_000_000.0;
const MIN_SAVED_ROWS: f32 = 8.0;
const MAX_SIDES: usize = 8;

/// Device-space path that covers the pixels of `rows` exactly as `path` under `ts` does.
///
/// Only vertical sides may cross the rows: tiny-skia gives such a side the same x on every row.
pub(crate) fn crop_to_rows(
    path: &Path,
    ts: Transform,
    placement: Placement,
    rows: Range<u32>,
) -> Option<Path> {
    let (top, bottom) = (rows.start as f32, rows.end as f32);
    let b = path.bounds();
    let mut corners = [
        Point::from_xy(b.left(), b.top()),
        Point::from_xy(b.right(), b.top()),
        Point::from_xy(b.left(), b.bottom()),
        Point::from_xy(b.right(), b.bottom()),
    ];
    ts.map_points(&mut corners);
    if !corners
        .iter()
        .all(|p| p.x.abs() < MAX_COORD && p.y.abs() < MAX_COORD)
    {
        return None;
    }
    let min_y = corners.iter().map(|p| p.y).fold(f32::INFINITY, f32::min);
    let max_y = corners
        .iter()
        .map(|p| p.y)
        .fold(f32::NEG_INFINITY, f32::max);
    if min_y > top - 1.0
        || max_y < bottom + 1.0
        || (max_y - min_y) - (bottom - top) < MIN_SAVED_ROWS
    {
        return None;
    }

    let device = placed(path, ts, placement)?;
    let (mut ups, mut downs): (Vec<f32>, Vec<f32>) = (Vec::new(), Vec::new());
    let mut add = |points: &[Point]| -> bool {
        let (mut lo, mut hi) = (f32::INFINITY, f32::NEG_INFINITY);
        for p in points {
            lo = lo.min(p.y);
            hi = hi.max(p.y);
        }
        let is_line = points.len() == 2;
        if hi <= top - 1.0 || lo >= bottom + 1.0 || (is_line && lo == hi) {
            return true;
        }
        let spans = lo <= top - 1.0 && hi >= bottom + 1.0;
        if !is_line || !spans || points[0].x != points[1].x || ups.len() + downs.len() >= MAX_SIDES
        {
            return false;
        }
        if points[0].y > points[1].y {
            ups.push(points[0].x);
        } else {
            downs.push(points[0].x);
        }
        true
    };
    let (mut start, mut last) = (Point::zero(), Point::zero());
    for segment in device.segments() {
        let kept = match segment {
            PathSegment::MoveTo(p) => {
                let closed = add(&[last, start]);
                start = p;
                last = p;
                closed
            }
            PathSegment::LineTo(p) => {
                let from = std::mem::replace(&mut last, p);
                add(&[from, p])
            }
            PathSegment::QuadTo(c, p) => {
                let from = std::mem::replace(&mut last, p);
                add(&[from, c, p])
            }
            PathSegment::CubicTo(c0, c1, p) => {
                let from = std::mem::replace(&mut last, p);
                add(&[from, c0, c1, p])
            }
            PathSegment::Close => {
                let from = std::mem::replace(&mut last, start);
                add(&[from, start])
            }
        };
        if !kept {
            return None;
        }
    }
    if !add(&[last, start]) {
        return None;
    }
    if ups.is_empty() || ups.len() != downs.len() {
        return None;
    }
    let mut pb = PathBuilder::new();
    for (&up, &down) in ups.iter().zip(&downs) {
        pb.move_to(up, bottom);
        pb.line_to(up, top);
        pb.line_to(down, top);
        pb.line_to(down, bottom);
        pb.close();
    }
    pb.finish()
        .filter(|cropped| cropped.bounds().width() > 0.01)
}

#[cfg(test)]
#[path = "row_crop_tests.rs"]
mod tests;
