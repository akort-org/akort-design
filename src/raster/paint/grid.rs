//! Where the CPU puts the points of a shape: on the grid that Figma and the GPU path use.
use kurbo::{Affine, Point};
use tiny_skia::{FillRule, Mask, Path, PathBuilder, PathSegment, Transform};

use crate::raster::display_list::Placement;
use crate::raster::exact::curve::{UNITS_PER_TEXEL, nearest_unit};

/// `path` under `ts` with every point on the grid of 1/256 pixel, placed in double precision.
///
/// tiny-skia would place it in single precision and cut the rest of a step off, so that the same shape could get
/// another edge a few thousand pixels further on.
fn on_grid(path: &Path, ts: Transform) -> Option<Path> {
    let to_device = Affine::new([ts.sx, ts.ky, ts.kx, ts.sy, ts.tx, ts.ty].map(f64::from));
    let place = |p: tiny_skia::Point| {
        let p = to_device * Point::new(f64::from(p.x), f64::from(p.y));
        let [x, y] = [p.x, p.y].map(|v| (nearest_unit(v) / f64::from(UNITS_PER_TEXEL)) as f32);
        (x, y)
    };
    let mut pb = PathBuilder::with_capacity(path.verbs().len(), path.points().len());
    for segment in path.segments() {
        match segment {
            PathSegment::MoveTo(p) => {
                let (x, y) = place(p);
                pb.move_to(x, y);
            }
            PathSegment::LineTo(p) => {
                let (x, y) = place(p);
                pb.line_to(x, y);
            }
            PathSegment::QuadTo(a, p) => {
                let ((ax, ay), (x, y)) = (place(a), place(p));
                pb.quad_to(ax, ay, x, y);
            }
            PathSegment::CubicTo(a, b, p) => {
                let ((ax, ay), (bx, by), (x, y)) = (place(a), place(b), place(p));
                pb.cubic_to(ax, ay, bx, by, x, y);
            }
            PathSegment::Close => pb.close(),
        }
    }
    pb.finish()
}

/// `path` in pixels, for tiny-skia with the identity transform.
pub(crate) fn placed(path: &Path, ts: Transform, placement: Placement) -> Option<Path> {
    match placement {
        Placement::Grid => on_grid(path, ts),
        Placement::Resvg => path.clone().transform(ts),
    }
}

/// Fills coverage like the paints do, so that a mask and the shape it cuts have the same edges.
pub(crate) fn fill_mask(
    mask: &mut Mask,
    path: &Path,
    fill_rule: FillRule,
    ts: Transform,
    placement: Placement,
) {
    if let Some(path) = placed(path, ts, placement) {
        mask.fill_path(&path, fill_rule, true, Transform::identity());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shape_has_the_same_points_everywhere_on_the_canvas() {
        // The handle at 6.9852815 px, scaled by 4, lies 0.93 steps of the grid beyond a step.
        let oval = crate::raster::geometry::build_oval_path(9.0, 11.0).unwrap();
        let points = |origin: f32| -> Vec<[f32; 2]> {
            let placed = on_grid(
                &oval,
                Transform::from_row(4.0, 0.0, 0.0, 4.0, origin + 44.0, 36.0),
            );
            let placed = placed.unwrap();
            placed
                .points()
                .iter()
                .map(|p| [p.x - origin, p.y])
                .collect()
        };
        for origin in [512.0, 8192.0, 16_000.0, 30_000.0] {
            assert_eq!(points(origin), points(0.0), "{origin}");
        }
    }

    #[test]
    fn points_go_to_the_nearest_step() {
        let mut pb = PathBuilder::new();
        pb.move_to(0.0, 0.0);
        pb.line_to(1.0029, 1.0);
        pb.line_to(0.0009, 1.0);
        let placed = on_grid(&pb.finish().unwrap(), Transform::identity()).unwrap();
        let x: Vec<f32> = placed.points().iter().map(|p| p.x * 256.0).collect();
        assert_eq!(x, [0.0, 257.0, 0.0]);
    }
}
