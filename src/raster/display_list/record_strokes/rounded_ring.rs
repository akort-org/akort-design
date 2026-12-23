use std::f32::consts::SQRT_2;

use tiny_skia::{Path, PathBuilder, Rect};

use crate::ir::{CornerRadii, StrokeAlign, StrokeJoin, StrokeWeights};
use crate::raster::corner_radii::{
    MIN_RADIUS, OutlineStart, RoundedBox, clamp_corner_radii, corner_fit_factors, fit_smoothing,
    radii_arr,
};
use crate::raster::display_list::{PathFillRule, StrokeSpec};

pub(super) fn has_distinct_per_side_weights(sw: StrokeWeights, base: f32) -> bool {
    [sw.top, sw.right, sw.bottom, sw.left]
        .into_iter()
        .any(|v| (v - base).abs() > 1e-4)
}

/// An undashed stroke of one weight around a box with round corners.
#[derive(Debug, Clone, Copy)]
pub(super) struct SolidRing {
    pub(super) size: [f32; 2],
    pub(super) radii: CornerRadii,
    pub(super) smoothing: f32,
    pub(super) weight: f32,
    pub(super) align: StrokeAlign,
    /// Whether the stroke has a miter join that reaches the tip of a right angle.
    pub(super) mitred: bool,
}

impl SolidRing {
    /// `None` if `spec` has dashes or is not the stroke of a round box.
    pub(super) fn of(spec: &StrokeSpec, size: [f32; 2]) -> Option<Self> {
        let is_solid = spec.dash_pattern.is_empty() && !spec.open_shape;
        let (radii, smoothing) = spec.dashed_rrect.filter(|_| is_solid)?;
        Some(Self {
            size,
            radii,
            smoothing,
            weight: spec.weight,
            align: spec.align,
            mitred: spec.join == StrokeJoin::Miter && spec.miter_limit >= SQRT_2,
        })
    }

    /// The outline that Figma draws, or `None` where the stroker has to draw it.
    pub(super) fn exact_outline(&self) -> Option<(Path, PathFillRule)> {
        // Without an arc the stroker is exact already.
        if !is_round(self.size, self.radii) || self.obstacle().is_some() {
            return None;
        }
        // Figma's stored outlines equal this ring: 1,398 centred and outside, 6,771 inside, at most 5e-4 px apart.
        let ([w, h], weight) = (self.size, self.weight);
        let sides = StrokeWeights {
            top: weight,
            right: weight,
            bottom: weight,
            left: weight,
        };
        build_per_side_stroke_path(w, h, self.radii, 0.0, sides, self.align)
    }

    /// Why the offset of this round box is not a ring of plain arcs.
    pub(super) fn obstacle(&self) -> Option<&'static str> {
        let [w, h] = self.size;
        if stays_smooth(self.size, self.radii, self.smoothing) {
            return Some("its corners are smoothed");
        }
        let radii = radii_arr(clamp_corner_radii(w, h, self.radii));
        let is_sharp = |r: &f32| *r <= MIN_RADIUS;
        if self.align != StrokeAlign::Inside && !self.mitred && radii.iter().any(is_sharp) {
            return Some("a square corner of it has no miter join");
        }
        let inset = match self.align {
            StrokeAlign::Inside => self.weight,
            StrokeAlign::Center => self.weight * 0.5,
            StrokeAlign::Outside => 0.0,
        };
        let (iw, ih) = (w - 2.0 * inset, h - 2.0 * inset);
        let [tl, tr, br, bl] = radii.map(|r| (r - inset).max(0.0));
        let fits = |a: f32, b: f32, side: f32| a + b <= side + 1e-3;
        let all_fit = fits(tl, tr, iw) && fits(bl, br, iw) && fits(tl, bl, ih) && fits(tr, br, ih);
        // Beside a corner that lost its radius, an inner arc can outgrow its side; scaled down it is no offset.
        (iw > 0.0 && ih > 0.0 && !all_fit).then_some("an inner arc of it is longer than its side")
    }
}

pub(super) fn is_round([w, h]: [f32; 2], radii: CornerRadii) -> bool {
    let radii = radii_arr(clamp_corner_radii(w, h, radii));
    radii.iter().any(|&r| r > MIN_RADIUS)
}

/// Whether a corner has room for its smoothing; the offset of such a corner is not one of the same form.
pub(super) fn stays_smooth([w, h]: [f32; 2], radii: CornerRadii, smoothing: f32) -> bool {
    let radii = radii_arr(clamp_corner_radii(w, h, radii));
    let fitted = fit_smoothing([w, h], radii, radii, [smoothing; 4]);
    fitted.iter().any(|&s| s > 0.0)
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

    fn ring_of(size: [f32; 2], given: [f32; 4], weight: f32, align: StrokeAlign) -> SolidRing {
        SolidRing {
            size,
            radii: radii(given),
            smoothing: 0.0,
            weight,
            align,
            mitred: true,
        }
    }

    #[test]
    fn a_ring_has_exact_arcs_on_both_edges() {
        // Node 53923:36939.
        let given = [100.0, 0.0, 0.0, 100.0];
        for (align, edges, size) in [
            (StrokeAlign::Inside, [20.0_f32, 16.0], [108.0, 40.0]),
            (StrokeAlign::Center, [22.0, 18.0], [112.0, 44.0]),
            (StrokeAlign::Outside, [24.0, 20.0], [116.0, 48.0]),
        ] {
            let ring = ring_of([108.0, 40.0], given, 4.0, align);
            let (path, rule) = ring.exact_outline().unwrap();
            assert_eq!(rule, PathFillRule::EvenOdd);
            let subpaths = arc_points(&path);
            assert_eq!(subpaths.len(), 2);
            for (points, radius) in subpaths.iter().zip(edges) {
                assert_eq!(points.len(), 34, "two corners of 17 points each");
                for point in points {
                    let distance = (point.x - 20.0).hypot(point.y - 20.0);
                    assert!((distance - radius).abs() < 0.01, "{radius}: {point:?}");
                }
            }
            let bounds = path.bounds();
            assert_eq!([bounds.width(), bounds.height()], size, "{align:?}");
        }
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
    fn a_ring_says_why_it_is_not_exact() {
        use StrokeAlign::{Center, Inside, Outside};
        let of = |given, weight, align| ring_of([40.0, 40.0], given, weight, align);
        let is_exact = |ring: SolidRing| {
            assert_eq!(ring.exact_outline().is_some(), ring.obstacle().is_none());
            ring.obstacle().is_none()
        };
        for align in [Inside, Center, Outside] {
            let smooth = |radius| SolidRing {
                smoothing: 0.6,
                ..of([radius; 4], 1.0, align)
            };
            assert!(!is_exact(smooth(8.0)), "{align:?}");
            assert!(is_exact(smooth(20.0)), "{align:?}: no room for smoothing");
            assert!(of([0.0; 4], 1.0, align).exact_outline().is_none(), "no arc");
        }
        // The inner radius of 28 is longer than the inner side of 24.
        let uneven = [36.0, 4.0, 0.0, 4.0];
        assert!(!is_exact(of(uneven, 8.0, Inside)));
        assert!(!is_exact(of(uneven, 16.0, Center)));
        assert!(is_exact(of(uneven, 8.0, Center)));
        assert!(is_exact(of(uneven, 16.0, Outside)));
        assert!(is_exact(of(uneven, 2.0, Inside)));
        // Only the outer edge beside a square corner shows the join.
        for (align, want) in [(Inside, true), (Center, false), (Outside, false)] {
            let mitred = of(uneven, 2.0, align);
            let ring = SolidRing {
                mitred: false,
                ..mitred
            };
            assert_eq!(is_exact(ring), want, "{align:?}");
        }
    }

    #[test]
    fn a_weight_that_fills_the_box_gives_the_whole_outline() {
        let given = [36.0, 4.0, 0.0, 4.0];
        for (align, weight, size) in [
            (StrokeAlign::Inside, 20.0, 40.0),
            (StrokeAlign::Inside, 50.0, 40.0),
            (StrokeAlign::Center, 40.0, 80.0),
        ] {
            let ring = ring_of([40.0, 40.0], given, weight, align);
            let (path, rule) = ring.exact_outline().unwrap();
            assert_eq!(rule, PathFillRule::NonZero);
            assert_eq!(arc_points(&path).len(), 1);
            let bounds = path.bounds();
            assert_eq!((bounds.width(), bounds.height()), (size, size));
        }
    }
}
