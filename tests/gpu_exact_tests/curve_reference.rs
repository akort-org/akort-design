//! Outlines tested sample by sample against the exact curves of `raster::exact::curve`, without rows or fans.

use akort_design::ir::Transform2D;
use akort_design::raster::display_list::{PathData, PathFillRule, PathVerb, RoundedOutline};
use akort_design::raster::exact::curve::reference::{outline_winding, sample_point};
use akort_design::raster::exact::curve::{GridPoint, RectUse, RoundedRect, Segment, snap_point};

/// A scene transform followed by whole canvas texels per scene unit, applied in f64.
#[derive(Debug, Clone, Copy)]
pub struct Placed {
    pub transform: Transform2D,
    pub per_px: u32,
}

impl Placed {
    fn grid(self, [x, y]: [f64; 2]) -> GridPoint {
        let ts = self.transform;
        let row = |a: f32, b: f32, c: f32| {
            (f64::from(a) * x + f64::from(b) * y + f64::from(c)) * f64::from(self.per_px)
        };
        snap_point([row(ts.m00, ts.m01, ts.m02), row(ts.m10, ts.m11, ts.m12)]).unwrap()
    }
}

/// Contours on the canvas grid and the rule that fills them.
#[derive(Debug, Clone)]
pub struct Region {
    contours: Vec<Vec<Segment>>,
    rule: PathFillRule,
}

impl Region {
    pub fn of_path(path: &PathData, rule: PathFillRule, placed: Placed) -> Self {
        let mut points = path.points.iter().map(|point| point.map(f64::from));
        let mut next = || points.next().unwrap();
        let mut contours: Vec<Vec<Segment>> = Vec::new();
        let mut from = [0.0; 2];
        for verb in &path.verbs {
            let points = match verb {
                PathVerb::MoveTo => {
                    from = next();
                    contours.push(Vec::new());
                    continue;
                }
                PathVerb::Close => continue,
                PathVerb::LineTo => vec![from, next()],
                PathVerb::QuadTo => {
                    let [handle, to] = [next(), next()];
                    let raised = |end: [f64; 2]| {
                        [0, 1].map(|axis: usize| (end[axis] + 2.0 * handle[axis]) / 3.0)
                    };
                    vec![from, raised(from), raised(to), to]
                }
                PathVerb::CubicTo => vec![from, next(), next(), next()],
            };
            from = points[points.len() - 1];
            let grid: Vec<_> = points.into_iter().map(|point| placed.grid(point)).collect();
            let segment = match grid[..] {
                [a, b] => Segment::Line([a, b]),
                [a, b, c, d] => Segment::Cubic([a, b, c, d]),
                _ => unreachable!("lines have two points and curves four"),
            };
            contours.last_mut().unwrap().push(segment);
        }
        contours.retain(|contour| !contour.is_empty());
        Self { contours, rule }
    }

    /// `placed` must be upright and scale both axes alike.
    pub fn of_rect(outline: RoundedOutline, placed: Placed) -> Self {
        let (ts, [x0, y0, x1, y1]) = (placed.transform, outline.rect);
        let per_px = f64::from(placed.per_px);
        let edge = |v: f32, scale: f32, shift: f32| {
            (f64::from(v) * f64::from(scale) + f64::from(shift)) * per_px
        };
        let rect = RoundedRect {
            edges: [
                edge(x0, ts.m00, ts.m02),
                edge(y0, ts.m11, ts.m12),
                edge(x1, ts.m00, ts.m02),
                edge(y1, ts.m11, ts.m12),
            ],
            radii: outline
                .radii
                .map(|radius| f64::from(radius) * f64::from(ts.m00.abs()) * per_px),
            radii_down: outline
                .radii_down
                .map(|radius| f64::from(radius) * f64::from(ts.m00.abs()) * per_px),
            is_smoothed: outline.has_cubic_corners,
            used_as: RectUse::Area,
        };
        Self {
            contours: vec![rect.outline().unwrap().to_vec()],
            rule: PathFillRule::NonZero,
        }
    }

    pub fn contains(&self, [column, row]: [i32; 2], pass: usize) -> bool {
        let point = sample_point(column, row, pass);
        let near = |contour: &&Vec<Segment>| {
            let points = || contour.iter().flat_map(|segment| segment.points());
            [0, 1].into_iter().all(|axis: usize| {
                let least = points().map(|p| i64::from(p[axis])).min().unwrap();
                let most = points().map(|p| i64::from(p[axis])).max().unwrap();
                (least..=most).contains(&point[axis])
            })
        };
        let near: Vec<_> = self.contours.iter().filter(near).collect();
        let winding = outline_winding(&near, point).unwrap();
        match self.rule {
            PathFillRule::NonZero => winding != 0,
            PathFillRule::EvenOdd => winding % 2 != 0,
        }
    }
}
