//! What a path is filled with: its lines and exact curves on the canvas grid, or the circles of the rounded rect it was built from.

use std::ops::Deref;

use kurbo::{PathEl, Point};

use crate::error::{DesignError, DesignResult};
use crate::raster::display_list::{PathData, PathVerb, RoundedOutline};
use crate::raster::exact::curve::{Segment, double_points, part_of};

pub use self::canvas_transform::CanvasTransform;
#[cfg(feature = "gpu")]
pub(in crate::raster) use self::canvas_transform::to_frame;

mod canvas_transform;

pub(in crate::raster) const NON_FINITE_LIMIT: &str = "MAX_FLATTEN_NON_FINITE_COORDINATES";

/// A path to fill or to clip with; Figma draws the corners of its rounded rect, if there is one, as true circles.
#[derive(Debug, Clone, Copy)]
pub struct Outline<'p> {
    path: &'p PathData,
    rounded: Option<RoundedOutline>,
}

impl<'p> Outline<'p> {
    pub fn new(path: &'p PathData, rounded: Option<RoundedOutline>) -> Self {
        Self { path, rounded }
    }

    /// The path alone, whose corners are the cubics of a stroke.
    #[cfg(feature = "gpu")]
    pub fn cubic(self) -> &'p PathData {
        self.path
    }

    /// Upper bound on the edges of the fan, closing edges included.
    #[cfg(feature = "gpu")]
    pub(in crate::raster) fn edges(&self) -> u64 {
        // A rounded rect has as many corners and sides as its path or more.
        let drawn = self.path.verbs.iter().filter(|verb| draws(**verb)).count();
        (drawn + self.cuts() + self.contours()).max(self.rounded.map_or(0, |_| 9)) as u64
    }

    /// Upper bound on the edges of all control polygons.
    #[cfg(feature = "gpu")]
    pub(in crate::raster) fn control_edges(&self) -> usize {
        self.path.points.len() + 3 * self.cuts() + self.contours()
    }

    #[cfg(feature = "gpu")]
    pub(in crate::raster) fn curves(&self) -> usize {
        let is_curve = |verb: &&PathVerb| matches!(verb, PathVerb::QuadTo | PathVerb::CubicTo);
        let curves = self.path.verbs.iter().filter(is_curve).count() + self.cuts();
        curves.max(self.rounded.map_or(0, |_| 4))
    }

    /// Where [`Self::walk`] cuts cubics that meet themselves.
    #[cfg(feature = "gpu")]
    fn cuts(&self) -> usize {
        let mut last = Point::ZERO;
        let mut cuts = 0;
        for element in PathElements::new(self.path) {
            if let PathEl::CurveTo(a, b, p) = element {
                cuts += double_points(&coordinates([last, a, b, p])).count();
            }
            last = element.end_point().unwrap_or(last);
        }
        cuts
    }

    /// Upper bound on the contours that get a fan.
    #[cfg(feature = "gpu")]
    pub(in crate::raster) fn contours(&self) -> usize {
        let (mut contours, mut starts) = (0, true);
        for verb in &self.path.verbs {
            contours += usize::from(starts && draws(*verb));
            starts = !draws(*verb);
        }
        contours
    }

    /// Visits the outline as the frame of `canvas_ts` sees it; curves stay in units of the canvas.
    pub(in crate::raster) fn walk(
        &self,
        canvas_ts: &CanvasTransform,
        visit: &mut impl FnMut(Step) -> DesignResult<()>,
    ) -> DesignResult<()> {
        if let Some(rect) = self.rounded.and_then(|rounded| canvas_ts.rounded(&rounded)) {
            let sides = rect.outline()?;
            visit(Step::Start(canvas_ts.in_frame_texels(sides[0].start())))?;
            for side in sides {
                visit(match side {
                    Segment::Line([_, to]) => Step::Line(canvas_ts.in_frame_texels(to)),
                    curve => Step::Curve(curve),
                })?;
            }
            return visit(Step::Close);
        }
        let vertex = |point: Point| {
            let vertex = canvas_ts.vertex(point);
            reject_non_finite(vertex).map(|()| vertex)
        };
        let curve = |points: [[f64; 2]; 4]| -> DesignResult<Step> {
            for [x, y] in points {
                vertex(Point::new(x, y))?;
            }
            canvas_ts.cubic(points).map(Step::Curve)
        };
        let mut last = Point::ZERO;
        for element in PathElements::new(self.path) {
            let (step, end) = match element {
                PathEl::MoveTo(p) => (Step::Start(vertex(p)?), p),
                PathEl::LineTo(p) => (Step::Line(vertex(p)?), p),
                PathEl::QuadTo(a, p) => {
                    // Figma makes every quadratic a cubic, in the f32 coordinates of its node, before it places the points.
                    let [b, c] = [last, p].map(|end| {
                        let Point { x, y } = end.lerp(a, 2.0 / 3.0);
                        Point::new(f64::from(x as f32), f64::from(y as f32))
                    });
                    (curve(coordinates([last, b, c, p]))?, p)
                }
                PathEl::CurveTo(a, b, p) => {
                    let whole = coordinates([last, a, b, p]);
                    let mut from = 0.0;
                    for to in double_points(&whole) {
                        visit(curve(part_of(&whole, [from, to]))?)?;
                        from = to;
                    }
                    let rest = if from > 0.0 {
                        part_of(&whole, [from, 1.0])
                    } else {
                        whole
                    };
                    (curve(rest)?, p)
                }
                PathEl::ClosePath => (Step::Close, last),
            };
            visit(step)?;
            last = end;
        }
        Ok(())
    }
}

impl<'p> From<&'p PathData> for Outline<'p> {
    fn from(path: &'p PathData) -> Self {
        Self::new(path, None)
    }
}

impl Deref for Outline<'_> {
    type Target = PathData;

    fn deref(&self) -> &PathData {
        self.path
    }
}

/// Lines in texels of the frame, curves in units of the canvas; every step starts where the last one ended.
#[derive(Debug, Clone, Copy)]
pub(in crate::raster) enum Step {
    Start([f32; 2]),
    Line([f32; 2]),
    Curve(Segment),
    Close,
}

fn coordinates(points: [Point; 4]) -> [[f64; 2]; 4] {
    points.map(|point| [point.x, point.y])
}

fn draws(verb: PathVerb) -> bool {
    !matches!(verb, PathVerb::MoveTo | PathVerb::Close)
}

/// Yields a validated path as kurbo elements in which every contour starts with `MoveTo`.
pub(in crate::raster) struct PathElements<'a> {
    verbs: std::slice::Iter<'a, PathVerb>,
    points: std::slice::Iter<'a, [f32; 2]>,
    contour_start: Point,
    contour_open: bool,
}

impl<'a> PathElements<'a> {
    pub(in crate::raster) fn new(path: &'a PathData) -> Self {
        Self {
            verbs: path.verbs.iter(),
            points: path.points.iter(),
            contour_start: Point::ZERO,
            contour_open: false,
        }
    }

    fn point(&mut self) -> Option<Point> {
        let [x, y] = *self.points.next()?;
        Some(Point::new(f64::from(x), f64::from(y)))
    }
}

impl Iterator for PathElements<'_> {
    type Item = PathEl;

    fn next(&mut self) -> Option<PathEl> {
        loop {
            let verb = *self.verbs.as_slice().first()?;
            if draws(verb) && !self.contour_open {
                // What follows a `Close` without a `MoveTo` starts where the last contour did.
                self.contour_open = true;
                return Some(PathEl::MoveTo(self.contour_start));
            }
            self.verbs.next();
            let element = match verb {
                PathVerb::MoveTo => {
                    self.contour_start = self.point()?;
                    self.contour_open = true;
                    PathEl::MoveTo(self.contour_start)
                }
                PathVerb::LineTo => PathEl::LineTo(self.point()?),
                PathVerb::QuadTo => PathEl::QuadTo(self.point()?, self.point()?),
                PathVerb::CubicTo => PathEl::CurveTo(self.point()?, self.point()?, self.point()?),
                PathVerb::Close if self.contour_open => {
                    self.contour_open = false;
                    PathEl::ClosePath
                }
                PathVerb::Close => continue,
            };
            return Some(element);
        }
    }
}

pub(in crate::raster) fn check_limit(
    limit: &'static str,
    actual: u64,
    max: u64,
) -> DesignResult<()> {
    if actual > max {
        return Err(DesignError::LimitExceeded { limit, actual, max });
    }
    Ok(())
}

pub(in crate::raster) fn reject_non_finite(
    values: impl IntoIterator<Item = f32>,
) -> DesignResult<()> {
    let count = values.into_iter().filter(|v| !v.is_finite()).count();
    check_limit(NON_FINITE_LIMIT, count as u64, 0)
}
