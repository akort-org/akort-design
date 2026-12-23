use tiny_skia::{Path, PathBuilder, Rect};

use crate::ir::{CornerRadii, StrokeAlign, StrokeWeights};
use crate::raster::corner_radii::{
    MIN_RADIUS, OutlineStart, RoundedBox, clamp_corner_radii, corner_fit_factors, fit_smoothing,
    radii_arr,
};
use crate::raster::display_list::PathFillRule;

pub(super) fn has_distinct_per_side_weights(sw: StrokeWeights, base: f32) -> bool {
    [sw.top, sw.right, sw.bottom, sw.left]
        .into_iter()
        .any(|v| (v - base).abs() > 1e-4)
}

/// The exact outline of an undashed inside stroke, or `None` where the stroker has to draw it.
pub(super) fn exact_inside_ring(
    w: f32,
    h: f32,
    radii: CornerRadii,
    smoothing: f32,
    weight: f32,
) -> Option<(Path, PathFillRule)> {
    // The offset of a squircle is not a squircle.
    if smoothing > 0.0 {
        return None;
    }
    let outer = radii_arr(clamp_corner_radii(w, h, radii));
    // Without an arc the stroker is exact already.
    if outer.iter().all(|&r| r <= 1e-4) {
        return None;
    }
    let (iw, ih) = (w - 2.0 * weight, h - 2.0 * weight);
    let [tl, tr, br, bl] = outer.map(|r| (r - weight).max(0.0));
    let fits = |a: f32, b: f32, side: f32| a + b <= side + 1e-3;
    let all_fit = fits(tl, tr, iw) && fits(bl, br, iw) && fits(tl, bl, ih) && fits(tr, br, ih);
    // Beside a corner that lost its radius, an inner arc can outgrow its side; scaled down it is no offset.
    if iw > 0.0 && ih > 0.0 && !all_fit {
        return None;
    }
    let sides = StrokeWeights {
        top: weight,
        right: weight,
        bottom: weight,
        left: weight,
    };
    build_per_side_stroke_path(w, h, radii, smoothing, sides, StrokeAlign::Inside)
}

pub(super) fn build_per_side_stroke_path(
    w: f32,
    h: f32,
    radii: CornerRadii,
    smoothing: f32,
    sw: StrokeWeights,
    align: StrokeAlign,
) -> Option<(Path, PathFillRule)> {
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return None;
    }
    let sides = [sw.top, sw.right, sw.bottom, sw.left].map(clean_non_neg);
    if sides.iter().all(|&v| v <= 0.0) {
        return None;
    }
    let cr = radii_arr(clamp_corner_radii(w, h, radii)).map(clean_non_neg);
    let half = sides.map(|v| v * 0.5);
    let ([ot, or_, ob, ol], [it, ir, ib, il]) = match align {
        StrokeAlign::Inside => ([0.0; 4], sides),
        StrokeAlign::Center => (half, half),
        StrokeAlign::Outside => (sides, [0.0; 4]),
    };
    let (ow, oh) = (w + ol + or_, h + ot + ob);
    if ow <= 0.0 || oh <= 0.0 {
        return None;
    }
    let add = |off: [f32; 4]| [0, 1, 2, 3].map(|i| if cr[i] > 1e-4 { cr[i] + off[i] } else { 0.0 });
    // Taken from the shape, so that a corner without room for smoothing stays plain on both edges.
    let smoothing = fit_smoothing([w, h], cr, cr, [smoothing; 4]);
    let mut pb = PathBuilder::new();
    let (ox, oy) = (add([ol, or_, or_, ol]), add([ot, ot, ob, ob]));
    push_elliptical_rounded_rect(&mut pb, [-ol, -ot, ow, oh], ox, oy, smoothing);

    let (iw, ih) = ((w - il - ir).max(0.0), (h - it - ib).max(0.0));
    if iw > 0.0 && ih > 0.0 {
        let sub = |off: [f32; 4]| [0, 1, 2, 3].map(|i| (cr[i] - off[i]).max(0.0));
        let (ix, iy) = (sub([il, ir, ir, il]), sub([it, it, ib, ib]));
        push_elliptical_rounded_rect(&mut pb, [il, it, iw, ih], ix, iy, smoothing);
        pb.finish().map(|p| (p, PathFillRule::EvenOdd))
    } else {
        pb.finish().map(|p| (p, PathFillRule::NonZero))
    }
}

fn clean_non_neg(v: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

fn map_radii(r: CornerRadii, f: impl Fn(f32) -> f32) -> CornerRadii {
    CornerRadii {
        top_left: f(r.top_left),
        top_right: f(r.top_right),
        bottom_right: f(r.bottom_right),
        bottom_left: f(r.bottom_left),
    }
}

fn push_elliptical_rounded_rect(
    pb: &mut PathBuilder,
    [x, y, w, h]: [f32; 4],
    rx: [f32; 4],
    ry: [f32; 4],
    smoothing: [f32; 4],
) {
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return;
    }
    let (mut rx, mut ry) = (rx.map(clean_non_neg), ry.map(clean_non_neg));
    for (a, b) in rx.iter_mut().zip(ry.iter_mut()) {
        if *a <= 1e-4 || *b <= 1e-4 {
            (*a, *b) = (0.0, 0.0);
        }
    }
    if rx.iter().all(|&r| r <= 1e-4) {
        if let Some(r) = Rect::from_xywh(x, y, w, h) {
            pb.push_rect(r);
        }
        return;
    }
    let fit = corner_fit_factors(w, h, rx, ry);
    let [rx, ry] = [rx, ry].map(|r| [0, 1, 2, 3].map(|i| r[i] * fit[i]));
    let outline = RoundedBox {
        rect: [x, y, w, h],
        rx,
        ry,
        smoothing,
    };
    outline.push_to(pb, OutlineStart::Top);
}

/// The line the dashes of an aligned stroke run along: half a weight inside or outside the box.
pub(super) fn dashed_centerline(
    w: f32,
    h: f32,
    radii: CornerRadii,
    smoothing: f32,
    weight: f32,
    align: StrokeAlign,
) -> Option<Path> {
    let (half, fitted) = (weight * 0.5, clamp_corner_radii(w, h, radii));
    match align {
        StrokeAlign::Inside => {
            let inner = map_radii(fitted, |r| (r - half).max(0.0));
            build_skia_order_rrect([half, half, w - weight, h - weight], inner, smoothing)
        }
        StrokeAlign::Outside => {
            let outer = map_radii(fitted, |r| if r > 1e-4 { r + half } else { 0.0 });
            build_skia_order_rrect([-half, -half, w + weight, h + weight], outer, smoothing)
        }
        StrokeAlign::Center => None,
    }
}

fn build_skia_order_rrect(
    [x, y, w, h]: [f32; 4],
    radii: CornerRadii,
    smoothing: f32,
) -> Option<Path> {
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return None;
    }
    let radii = radii_arr(clamp_corner_radii(w, h, radii));
    if radii.iter().all(|&r| r <= MIN_RADIUS) {
        return Rect::from_xywh(x, y, w, h).map(PathBuilder::from_rect);
    }
    let outline = RoundedBox {
        rect: [x, y, w, h],
        rx: radii,
        ry: radii,
        smoothing: [smoothing; 4],
    };
    let mut pb = PathBuilder::new();
    outline.push_to(&mut pb, OutlineStart::Left);
    pb.finish()
}

#[cfg(test)]
mod tests {
    use tiny_skia::{PathSegment, Point};

    use super::*;

    fn radii([top_left, top_right, bottom_right, bottom_left]: [f32; 4]) -> CornerRadii {
        CornerRadii {
            top_left,
            top_right,
            bottom_right,
            bottom_left,
        }
    }

    /// Points on every cubic of `path`, one list per subpath.
    fn arc_points(path: &Path) -> Vec<Vec<Point>> {
        let (mut subpaths, mut from) = (Vec::<Vec<Point>>::new(), Point::zero());
        for segment in path.segments() {
            match segment {
                PathSegment::MoveTo(to) => {
                    subpaths.push(Vec::new());
                    from = to;
                }
                PathSegment::LineTo(to) => from = to,
                PathSegment::CubicTo(a, b, to) => {
                    let at = |t: f32| {
                        let u = 1.0 - t;
                        let k = [u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t];
                        Point::from_xy(
                            k[0] * from.x + k[1] * a.x + k[2] * b.x + k[3] * to.x,
                            k[0] * from.y + k[1] * a.y + k[2] * b.y + k[3] * to.y,
                        )
                    };
                    let samples = (0..=16).map(|step| at(step as f32 / 16.0));
                    subpaths.last_mut().unwrap().extend(samples);
                    from = to;
                }
                PathSegment::QuadTo(..) => panic!("a ring has no quads"),
                PathSegment::Close => {}
            }
        }
        subpaths
    }

    #[test]
    fn a_ring_has_exact_inner_arcs() {
        // Node 53923:36939.
        let given = radii([100.0, 0.0, 0.0, 100.0]);
        let (path, rule) = exact_inside_ring(108.0, 40.0, given, 0.0, 1.0).unwrap();
        assert_eq!(rule, PathFillRule::EvenOdd);
        let subpaths = arc_points(&path);
        assert_eq!(subpaths.len(), 2);
        for (points, radius) in subpaths.iter().zip([20.0_f32, 19.0]) {
            assert_eq!(points.len(), 34, "two corners of 17 points each");
            for point in points {
                let distance = (point.x - 20.0).hypot(point.y - 20.0);
                assert!((distance - radius).abs() < 0.01, "{radius}: {point:?}");
            }
        }
        let bounds = path.bounds();
        assert_eq!((bounds.width(), bounds.height()), (108.0, 40.0));
    }

    #[test]
    fn dashes_run_beside_the_fitted_box() {
        let given = radii([100.0, 0.0, 0.0, 100.0]);
        for (align, radius) in [(StrokeAlign::Inside, 18.0), (StrokeAlign::Outside, 22.0)] {
            let line = dashed_centerline(108.0, 40.0, given, 0.0, 4.0, align).unwrap();
            let points = arc_points(&line).concat();
            assert_eq!(points.len(), 34);
            for point in points {
                let distance = (point.x - 20.0).hypot(point.y - 20.0);
                assert!((distance - radius).abs() < 0.01, "{align:?}: {point:?}");
            }
        }
        assert!(dashed_centerline(108.0, 40.0, given, 0.0, 4.0, StrokeAlign::Center).is_none());
    }

    #[test]
    fn the_stroker_keeps_what_a_ring_cannot_offset() {
        let ring = |given, smoothing, weight| {
            exact_inside_ring(40.0, 40.0, radii(given), smoothing, weight)
        };
        assert!(ring([8.0; 4], 0.6, 1.0).is_none(), "squircle");
        assert!(ring([0.0; 4], 0.0, 1.0).is_none(), "no arc");
        // The inner radius of 28 is longer than the inner side of 24.
        assert!(ring([36.0, 4.0, 0.0, 4.0], 0.0, 8.0).is_none());
        assert!(ring([36.0, 4.0, 0.0, 4.0], 0.0, 2.0).is_some());
        assert!(ring([20.0; 4], 0.0, 2.0).is_some(), "circle");
    }

    #[test]
    fn a_weight_that_fills_the_box_gives_the_whole_outline() {
        for weight in [20.0, 50.0] {
            let given = radii([36.0, 4.0, 0.0, 4.0]);
            let (path, rule) = exact_inside_ring(40.0, 40.0, given, 0.0, weight).unwrap();
            assert_eq!(rule, PathFillRule::NonZero);
            assert_eq!(arc_points(&path).len(), 1);
            let bounds = path.bounds();
            assert_eq!((bounds.width(), bounds.height()), (40.0, 40.0));
        }
    }
}
