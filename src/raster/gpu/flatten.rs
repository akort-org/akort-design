//! Flattens paths into target-space triangle fans, bounding all work before kurbo runs.

use std::cmp::Ordering;

use kurbo::{Affine, PathEl, Point};

use super::pack::PosVertex;
use super::{
    MAX_FLATTEN_TRIANGLES_PER_PATH, MAX_FLATTEN_VERTICES_PER_FRAME, MAX_FLATTEN_VERTICES_PER_PATH,
};
use crate::error::{DesignError, DesignResult};
use crate::ir::Transform2D;
use crate::limits::{MemoryReservation, RequestMemoryBudget};
use crate::raster::display_list::{PathData, PathFillRule, PathVerb};

/// Flattening tolerance in target pixels.
pub const TARGET_FLATTEN_TOL_PX: f64 = 0.0025;
/// Ceiling on the path-local tolerance, so zoomed-out paths stay accurate.
pub const MAX_LOCAL_FLATTEN_TOL: f64 = 0.01;
/// Transforms whose largest stretch is at or below this collapse every path to nothing.
pub const MIN_FLATTEN_SCALE: f64 = 1e-12;
/// Winding bounds below this always fit the 8-bit wrapping stencil.
pub const STENCIL8_WINDING_LIMIT: u32 = 128;
/// Largest fan whose accumulated winding stays an exact integer in `R16Float`.
pub const MAX_R16_FLOAT_FAN_TRIANGLES: usize = 2048;
/// Triangles per accumulation chunk on the base-1024 `Rg16Float` route.
pub const RG16_FLOAT_CHUNK_TRIANGLES: usize = 1024;

/// Keeps the squared tolerance representable.
const MIN_LOCAL_FLATTEN_TOL: f64 = 1e-60;
/// kurbo's `TO_QUAD_TOL`: the share of the tolerance spent on cubic-to-quad conversion.
const KURBO_TO_QUAD_TOL: f64 = 0.1;
/// Size of one `(QuadBez, FlattenParams)` entry in kurbo's scratch buffer.
const KURBO_QUAD_SCRATCH_BYTES: usize = 88;
const VERTICES_PER_TRIANGLE: usize = 3;
const MSAA_SAMPLES: u64 = 4;

// Equal caps let one vertex check enforce both.
const _: () = assert!(
    MAX_FLATTEN_VERTICES_PER_PATH / VERTICES_PER_TRIANGLE == MAX_FLATTEN_TRIANGLES_PER_PATH
);

/// Winding accumulator a flattened path must be rendered through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindingRoute {
    Stencil8,
    HighWindingR16Float,
    /// Needs chunks of at most [`RG16_FLOAT_CHUNK_TRIANGLES`] triangles.
    HighWindingRg16FloatChunked,
}

impl WindingRoute {
    pub fn select(rule: PathFillRule, max_winding_bound: u32, fan_triangles: usize) -> Self {
        // Even-odd reads only the lowest stencil bit, which survives wrapping.
        if rule == PathFillRule::EvenOdd || max_winding_bound < STENCIL8_WINDING_LIMIT {
            Self::Stencil8
        } else if fan_triangles <= MAX_R16_FLOAT_FAN_TRIANGLES {
            Self::HighWindingR16Float
        } else {
            Self::HighWindingRg16FloatChunked
        }
    }
}

/// Counts flattened vertices across one frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameFlattenTracker {
    vertices: usize,
    max_vertices: usize,
}

impl Default for FrameFlattenTracker {
    fn default() -> Self {
        Self::with_cap(MAX_FLATTEN_VERTICES_PER_FRAME)
    }
}

impl FrameFlattenTracker {
    pub fn with_cap(max_vertices: usize) -> Self {
        Self {
            vertices: 0,
            max_vertices,
        }
    }

    pub fn vertices(&self) -> usize {
        self.vertices
    }

    /// Returns the total `vertices` more would reach, or fails when it exceeds the cap.
    pub fn check(&self, vertices: usize) -> DesignResult<usize> {
        let total = self.vertices.saturating_add(vertices);
        check_limit(
            "MAX_FLATTEN_VERTICES_PER_FRAME",
            total as u64,
            self.max_vertices as u64,
        )?;
        Ok(total)
    }

    /// Charges `vertices`; a rejection leaves the tracker unchanged.
    pub fn charge(&mut self, vertices: usize) -> DesignResult<()> {
        self.vertices = self.check(vertices)?;
        Ok(())
    }
}

/// Target-space triangle fans of one path; the vertex buffer stays charged until drop.
#[derive(Debug)]
pub struct FlattenedPath {
    /// Tight `[min_x, min_y, max_x, max_y]` of the fans, clamped to the target.
    pub cover_bbox: [f32; 4],
    /// Rule the fans must be resolved with; `route` alone cannot tell the two apart.
    pub fill_rule: PathFillRule,
    /// Upper bound on the absolute winding number anywhere in the plane.
    pub max_winding_bound: u32,
    pub route: WindingRoute,
    /// Upper bound on 4x MSAA samples touched by the fans and the cover quad.
    pub estimated_msaa_sample_ops: u64,
    vertices: Vec<PosVertex>,
    reservation: MemoryReservation,
}

impl FlattenedPath {
    /// Triangle list in target pixels, three vertices per fan triangle.
    pub fn vertices(&self) -> &[PosVertex] {
        &self.vertices
    }

    pub fn is_empty(&self) -> bool {
        self.vertices.is_empty()
    }

    pub fn fan_triangles(&self) -> usize {
        self.vertices.len() / VERTICES_PER_TRIANGLE
    }

    pub fn reserved_bytes(&self) -> usize {
        self.reservation.bytes()
    }
}

/// Flattens `path` through `target_ts`, rejecting oversized work before kurbo allocates anything.
pub fn flatten_path(
    path: &PathData,
    fill_rule: PathFillRule,
    target_ts: &Transform2D,
    target_size: [u32; 2],
    budget: &RequestMemoryBudget,
    frame: &mut FrameFlattenTracker,
) -> DesignResult<FlattenedPath> {
    validate_path(path)?;
    let ts = *target_ts;
    reject_non_finite([ts.m00, ts.m01, ts.m02, ts.m10, ts.m11, ts.m12])?;
    let scale = max_singular_value(&ts);
    let tolerance = local_tolerance(scale);
    let estimate = if scale > MIN_FLATTEN_SCALE {
        preflight(path, tolerance)?
    } else {
        FlattenEstimate::default()
    };
    let max_vertices = estimate.triangles * VERTICES_PER_TRIANGLE;
    frame.check(max_vertices)?;

    let (buffer, mut reservation) = allocate_vertices(max_vertices, budget)?;
    let mut fan = FanBuilder::new(&ts, target_size, buffer, max_vertices);
    if max_vertices > 0 {
        // kurbo's scratch doubles as it grows, and its old and new buffers briefly coexist.
        let scratch = 3 * (estimate.max_quads + 4) * KURBO_QUAD_SCRATCH_BYTES;
        let _kurbo_scratch = budget.try_reserve(scratch)?;
        let mut outcome = Ok(());
        kurbo::flatten(PathElements::new(path), tolerance, |el| {
            if outcome.is_ok() {
                outcome = fan.accept(el);
            }
        });
        outcome?;
        fan.close_contour();
    }

    let cover_bbox = fan.cover_bbox(target_size);
    let max_winding_bound = fan.up_chains.max(fan.down_chains);
    let estimated_msaa_sample_ops = fan.sample_ops.saturating_add(cover_sample_ops(cover_bbox));
    let mut vertices = fan.vertices;
    let fan_triangles = vertices.len() / VERTICES_PER_TRIANGLE;
    check_path_triangles(fan_triangles as u64)?;
    if vertices.len() < vertices.capacity() {
        let (mut exact, exact_reservation) = allocate_vertices(vertices.len(), budget)?;
        exact.extend_from_slice(&vertices);
        vertices = exact;
        reservation = exact_reservation;
    }
    frame.charge(vertices.len())?;
    Ok(FlattenedPath {
        cover_bbox,
        fill_rule,
        max_winding_bound,
        route: WindingRoute::select(fill_rule, max_winding_bound, fan_triangles),
        estimated_msaa_sample_ops,
        vertices,
        reservation,
    })
}

/// Largest singular value of the linear part: the most any local length can stretch.
pub fn max_singular_value(ts: &Transform2D) -> f64 {
    let [m00, m01, m10, m11] = [ts.m00, ts.m01, ts.m10, ts.m11].map(f64::from);
    let a = m00 * m00 + m10 * m10;
    let b = m01 * m01 + m11 * m11;
    let c = m00 * m01 + m10 * m11;
    let spread = ((a - b) * (a - b) + 4.0 * c * c).sqrt();
    (0.5 * (a + b + spread)).sqrt()
}

fn local_tolerance(scale: f64) -> f64 {
    (TARGET_FLATTEN_TOL_PX / scale).clamp(MIN_LOCAL_FLATTEN_TOL, MAX_LOCAL_FLATTEN_TOL)
}

fn check_limit(limit: &'static str, actual: u64, max: u64) -> DesignResult<()> {
    if actual > max {
        return Err(DesignError::LimitExceeded { limit, actual, max });
    }
    Ok(())
}

fn check_path_triangles(triangles: u64) -> DesignResult<()> {
    let vertices = triangles.saturating_mul(VERTICES_PER_TRIANGLE as u64);
    let max = MAX_FLATTEN_VERTICES_PER_PATH as u64;
    check_limit("MAX_FLATTEN_VERTICES_PER_PATH", vertices, max)
}

fn reject_non_finite(values: impl IntoIterator<Item = f32>) -> DesignResult<()> {
    let count = values.into_iter().filter(|v| !v.is_finite()).count();
    check_limit("MAX_FLATTEN_NON_FINITE_COORDINATES", count as u64, 0)
}

fn validate_path(path: &PathData) -> DesignResult<()> {
    let arity = |verb: &PathVerb| match verb {
        PathVerb::MoveTo | PathVerb::LineTo => 1,
        PathVerb::QuadTo => 2,
        PathVerb::CubicTo => 3,
        PathVerb::Close => 0,
    };
    let expected: usize = path.verbs.iter().map(arity).sum();
    let actual = path.points.len();
    if expected != actual {
        return Err(DesignError::InvalidParams(format!(
            "path verbs need {expected} points but {actual} are present"
        )));
    }
    reject_non_finite(path.points.iter().flatten().copied())
}

/// Yields a validated path as kurbo elements in which every contour starts with `MoveTo`.
struct PathElements<'a> {
    verbs: std::slice::Iter<'a, PathVerb>,
    points: std::slice::Iter<'a, [f32; 2]>,
    contour_start: Point,
    contour_open: bool,
}

impl<'a> PathElements<'a> {
    fn new(path: &'a PathData) -> Self {
        Self {
            verbs: path.verbs.iter(),
            points: path.points.iter(),
            contour_start: Point::ZERO,
            contour_open: false,
        }
    }

    fn point(&mut self) -> Option<Point> {
        self.points.next().map(|p| to_point(*p))
    }
}

impl Iterator for PathElements<'_> {
    type Item = PathEl;

    fn next(&mut self) -> Option<PathEl> {
        loop {
            let verb = *self.verbs.as_slice().first()?;
            let draws = !matches!(verb, PathVerb::MoveTo | PathVerb::Close);
            if draws && !self.contour_open {
                // kurbo::flatten silently drops curves that follow ClosePath without a MoveTo.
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

/// Upper bounds on what `kurbo::flatten` will produce and allocate for one path.
#[derive(Debug, Default)]
struct FlattenEstimate {
    triangles: usize,
    max_quads: usize,
}

/// Bounds fan triangles by contour edges, closing edges included.
fn preflight(path: &PathData, tolerance: f64) -> DesignResult<FlattenEstimate> {
    let (mut edges, mut max_quads) = (0_u64, 0_u64);
    let mut last = Point::ZERO;
    let mut closing_edge = 1;
    for element in PathElements::new(path) {
        let (segments, end) = match element {
            PathEl::MoveTo(p) => {
                last = p;
                closing_edge = 1;
                continue;
            }
            PathEl::ClosePath => continue,
            PathEl::LineTo(p) => (1, p),
            PathEl::QuadTo(p1, p2) => (quad_segment_bound([last, p1, p2], tolerance), p2),
            PathEl::CurveTo(p1, p2, p3) => {
                let cubic = [last, p1, p2, p3];
                max_quads = max_quads.max(kurbo_quad_count(cubic, tolerance));
                (cubic_segment_bound(cubic, tolerance), p3)
            }
        };
        edges = edges.saturating_add(segments).saturating_add(closing_edge);
        closing_edge = 0;
        last = end;
        check_path_triangles(edges)?;
    }
    // max_quads <= edges <= MAX_FLATTEN_TRIANGLES_PER_PATH, so both casts are lossless.
    Ok(FlattenEstimate {
        triangles: edges as usize,
        max_quads: max_quads as usize,
    })
}

/// Exactly the quad count of kurbo 0.13.2 `CubicBez::to_quads` at the accuracy `flatten` uses.
fn kurbo_quad_count([p0, p1, p2, p3]: [Point; 4], tolerance: f64) -> u64 {
    let accuracy = tolerance * KURBO_TO_QUAD_TOL;
    let max_hypot2 = 432.0 * accuracy * accuracy;
    let p1x2 = 3.0 * p1.to_vec2() - p0.to_vec2();
    let p2x2 = 3.0 * p2.to_vec2() - p3.to_vec2();
    let err = (p2x2 - p1x2).hypot2();
    // The cast saturates, so an overflowing ratio is rejected by the vertex cap.
    ((err / max_hypot2).powf(1.0 / 6.0).ceil() as u64).max(1)
}

fn second_difference(p0: Point, p1: Point, p2: Point) -> f64 {
    ((p1 - p0) - (p2 - p1)).hypot()
}

/// Wang's bound for one quad, plus one segment of rounding slack.
fn quad_segment_bound([p0, p1, p2]: [Point; 3], tolerance: f64) -> u64 {
    let segments = (second_difference(p0, p1, p2) / (4.0 * tolerance)).sqrt();
    (segments.ceil() as u64).max(1).saturating_add(1)
}

/// Wang's bound per quad times the quad count, plus one segment of rounding slack.
fn cubic_segment_bound(cubic: [Point; 4], tolerance: f64) -> u64 {
    let quads = kurbo_quad_count(cubic, tolerance);
    let [p0, p1, p2, p3] = cubic;
    let bend = second_difference(p0, p1, p2).max(second_difference(p1, p2, p3));
    let remaining = tolerance * (1.0 - KURBO_TO_QUAD_TOL);
    // A quad spanning 1/quads of the cubic has second difference <= 3 * bend / quads^2.
    let per_quad = (3.0 * bend / (4.0 * remaining)).sqrt() / quads as f64;
    let per_quad = (per_quad.ceil() as u64).max(1);
    quads.saturating_mul(per_quad).saturating_add(1)
}

fn allocate_vertices(
    capacity: usize,
    budget: &RequestMemoryBudget,
) -> DesignResult<(Vec<PosVertex>, MemoryReservation)> {
    let mut reservation = budget.try_reserve(capacity * size_of::<PosVertex>())?;
    let mut vertices: Vec<PosVertex> = Vec::new();
    vertices
        .try_reserve_exact(capacity)
        .map_err(|error| internal(format!("allocating {capacity} vertices failed: {error}")))?;
    reservation.resize(vertices.capacity() * size_of::<PosVertex>())?;
    Ok((vertices, reservation))
}

fn internal(message: String) -> DesignError {
    DesignError::Internal(format!("GPU path flattening: {message}"))
}

/// Counts maximal rising and falling runs around one closed contour.
#[derive(Debug, Default)]
struct YChains {
    first_rises: Option<bool>,
    last_rises: Option<bool>,
    up: u32,
    down: u32,
}

impl YChains {
    fn step(&mut self, from_y: f32, to_y: f32) {
        let rises = match to_y.partial_cmp(&from_y) {
            Some(Ordering::Greater) => true,
            Some(Ordering::Less) => false,
            _ => return,
        };
        if self.last_rises != Some(rises) {
            self.first_rises.get_or_insert(rises);
            self.last_rises = Some(rises);
            self.up += u32::from(rises);
            self.down += u32::from(!rises);
        }
    }

    /// `(up, down)` after joining the run that wraps past the contour start.
    fn totals(&self) -> (u32, u32) {
        let wraps = self.up + self.down >= 2 && self.first_rises == self.last_rises;
        match self.first_rises {
            Some(true) if wraps => (self.up - 1, self.down),
            Some(false) if wraps => (self.up, self.down - 1),
            _ => (self.up, self.down),
        }
    }
}

struct Contour {
    anchor: [f32; 2],
    last: [f32; 2],
    chains: YChains,
    has_triangles: bool,
}

/// Turns kurbo's polylines into fans while tracking winding, bounds and sample cost.
struct FanBuilder {
    to_target: Affine,
    vertices: Vec<PosVertex>,
    max_vertices: usize,
    contour: Option<Contour>,
    up_chains: u32,
    down_chains: u32,
    min: [f32; 2],
    max: [f32; 2],
    sample_ops: u64,
    target_samples: u64,
}

impl FanBuilder {
    fn new(
        ts: &Transform2D,
        [width, height]: [u32; 2],
        vertices: Vec<PosVertex>,
        max_vertices: usize,
    ) -> Self {
        let target_samples = MSAA_SAMPLES.saturating_mul(u64::from(width));
        Self {
            to_target: Affine::new([ts.m00, ts.m10, ts.m01, ts.m11, ts.m02, ts.m12].map(f64::from)),
            vertices,
            max_vertices,
            contour: None,
            up_chains: 0,
            down_chains: 0,
            min: [f32::INFINITY; 2],
            max: [f32::NEG_INFINITY; 2],
            sample_ops: 0,
            target_samples: target_samples.saturating_mul(u64::from(height)),
        }
    }

    fn accept(&mut self, element: PathEl) -> DesignResult<()> {
        match element {
            PathEl::MoveTo(p) => {
                self.close_contour();
                let start = self.project(p)?;
                self.contour = Some(Contour {
                    anchor: start,
                    last: start,
                    chains: YChains::default(),
                    has_triangles: false,
                });
            }
            PathEl::LineTo(p) => {
                let to = self.project(p)?;
                self.line_to(to)?;
            }
            PathEl::ClosePath => self.close_contour(),
            PathEl::QuadTo(..) | PathEl::CurveTo(..) => {
                return Err(internal("kurbo emitted a curve".to_string()));
            }
        }
        Ok(())
    }

    fn project(&self, p: Point) -> DesignResult<[f32; 2]> {
        let p = self.to_target * p;
        let target = [p.x as f32, p.y as f32];
        reject_non_finite(target)?;
        Ok(target)
    }

    fn line_to(&mut self, to: [f32; 2]) -> DesignResult<()> {
        let Some(contour) = self.contour.as_mut() else {
            return Err(internal("kurbo emitted a line without a start".to_string()));
        };
        let (anchor, from) = (contour.anchor, contour.last);
        contour.chains.step(from[1], to[1]);
        contour.last = to;
        // Only repeated vertices are skipped: thin triangles must stay for watertight fans.
        if from == to || from == anchor || to == anchor {
            return Ok(());
        }
        contour.has_triangles = true;
        self.push_triangle([anchor, from, to])
    }

    fn push_triangle(&mut self, corners: [[f32; 2]; 3]) -> DesignResult<()> {
        let max = self.max_vertices;
        if self.vertices.len() + VERTICES_PER_TRIANGLE > max {
            let message = format!("kurbo exceeded the preflight bound of {max} vertices");
            return Err(internal(message));
        }
        for [x, y] in corners {
            self.min = [self.min[0].min(x), self.min[1].min(y)];
            self.max = [self.max[0].max(x), self.max[1].max(y)];
        }
        self.vertices.extend(corners.map(|pos| PosVertex { pos }));
        let ops = triangle_sample_ops(corners, self.target_samples);
        self.sample_ops = self.sample_ops.saturating_add(ops);
        Ok(())
    }

    /// Ends the open contour with its implicit closing edge, which adds no fan triangle.
    fn close_contour(&mut self) {
        let Some(mut contour) = self.contour.take() else {
            return;
        };
        contour.chains.step(contour.last[1], contour.anchor[1]);
        if contour.has_triangles {
            let (up, down) = contour.chains.totals();
            self.up_chains += up;
            self.down_chains += down;
        }
    }

    fn cover_bbox(&self, size: [u32; 2]) -> [f32; 4] {
        if self.vertices.is_empty() {
            return [0.0; 4];
        }
        let [w, h] = size.map(|side| side as f32);
        let ([x0, y0], [x1, y1]) = (self.min, self.max);
        let [x0, x1] = [x0, x1].map(|x| x.clamp(0.0, w));
        let [y0, y1] = [y0, y1].map(|y| y.clamp(0.0, h));
        [x0, y0, x1, y1]
    }
}

fn to_point([x, y]: [f32; 2]) -> Point {
    Point::new(f64::from(x), f64::from(y))
}

/// Bounds covered samples by the pixels a convex shape can touch: area + perimeter + 4.
fn triangle_sample_ops(corners: [[f32; 2]; 3], target_samples: u64) -> u64 {
    let [a, b, c] = corners.map(to_point);
    let area = 0.5 * (b - a).cross(c - a).abs();
    let perimeter = a.distance(b) + b.distance(c) + c.distance(a);
    let pixels = (area.ceil() + perimeter.ceil() + 4.0) as u64;
    MSAA_SAMPLES.saturating_mul(pixels).min(target_samples)
}

fn cover_sample_ops([min_x, min_y, max_x, max_y]: [f32; 4]) -> u64 {
    let width = (max_x.ceil() - min_x.floor()) as u64;
    let height = (max_y.ceil() - min_y.floor()) as u64;
    MSAA_SAMPLES.saturating_mul(width).saturating_mul(height)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::CornerRadii;
    use crate::raster::geometry::build_rounded_rect_path;
    use PathVerb::{Close, CubicTo, LineTo, MoveTo, QuadTo};
    use tiny_skia::PathBuilder;

    const TARGET: [u32; 2] = [256, 256];

    fn path(verbs: &[PathVerb], points: &[[f32; 2]]) -> PathData {
        PathData {
            verbs: verbs.to_vec(),
            points: points.to_vec(),
            bounds: PathData::compute_bounds(points),
        }
    }

    fn polygons(contours: &[Vec<[f32; 2]>]) -> PathData {
        let mut verbs = Vec::new();
        for contour in contours {
            verbs.push(MoveTo);
            verbs.extend(contour.iter().skip(1).map(|_| LineTo));
            verbs.push(Close);
        }
        path(&verbs, &contours.concat())
    }

    fn square(min: f32, max: f32) -> Vec<[f32; 2]> {
        vec![[min, min], [max, min], [max, max], [min, max]]
    }

    fn circle() -> PathData {
        PathData::from_tiny_skia_path(&PathBuilder::from_circle(100.0, 100.0, 80.0).unwrap())
    }

    fn linear(m00: f32, m01: f32, m10: f32, m11: f32) -> Transform2D {
        let mut ts = Transform2D::identity();
        (ts.m00, ts.m01, ts.m10, ts.m11) = (m00, m01, m10, m11);
        ts
    }

    fn try_flatten(
        path: &PathData,
        ts: Transform2D,
        budget: &RequestMemoryBudget,
        frame: &mut FrameFlattenTracker,
    ) -> DesignResult<FlattenedPath> {
        flatten_path(path, PathFillRule::NonZero, &ts, TARGET, budget, frame)
    }

    fn flatten_with(path: &PathData, rule: PathFillRule, size: [u32; 2]) -> FlattenedPath {
        let budget = RequestMemoryBudget::default();
        let mut frame = FrameFlattenTracker::default();
        let ts = Transform2D::identity();
        flatten_path(path, rule, &ts, size, &budget, &mut frame).unwrap()
    }

    fn flatten(path: &PathData) -> FlattenedPath {
        flatten_with(path, PathFillRule::NonZero, TARGET)
    }

    fn limit_name(result: DesignResult<FlattenedPath>) -> &'static str {
        match result {
            Err(DesignError::LimitExceeded { limit, .. }) => limit,
            other => panic!("expected LimitExceeded, got {other:?}"),
        }
    }

    /// Winding the rendered fans accumulate at a point that lies on no triangle edge.
    fn fan_winding(flat: &FlattenedPath, x: f64, y: f64) -> i32 {
        let p = Point::new(x, y);
        let mut winding = 0;
        for triangle in flat.vertices().as_chunks::<VERTICES_PER_TRIANGLE>().0 {
            let [a, b, c] = [0, 1, 2].map(|i: usize| to_point(triangle[i].pos));
            let sides = [(a, b), (b, c), (c, a)].map(|(s, e)| (e - s).cross(p - s));
            winding += i32::from(sides.iter().all(|side| *side > 0.0));
            winding -= i32::from(sides.iter().all(|side| *side < 0.0));
        }
        winding
    }

    /// Growing spiral with one implicit closing edge.
    fn spiral(turns: usize, points_per_turn: usize) -> PathData {
        let points = (0..turns * points_per_turn).map(|i| {
            let turn = i as f64 / points_per_turn as f64;
            let (sin, cos) = (std::f64::consts::TAU * turn).sin_cos();
            let radius = 5.0 + 0.4 * turn;
            [(128.0 + radius * cos) as f32, (128.0 + radius * sin) as f32]
        });
        polygons(&[points.collect()])
    }

    #[test]
    fn drawing_after_close_without_move_to_matches_skia() {
        let verbs = [
            Close, MoveTo, LineTo, LineTo, Close, Close, CubicTo, Close, QuadTo, Close,
        ];
        let points: [[f32; 2]; 8] = [
            [50.0, 50.0],
            [60.0, 50.0],
            [50.0, 60.0],
            [50.0, 10.0],
            [90.0, 10.0],
            [90.0, 50.0],
            [90.0, 90.0],
            [20.0, 90.0],
        ];
        let implicit = path(&verbs, &points);
        let start = PathEl::MoveTo(Point::new(50.0, 50.0));
        let starts = PathElements::new(&implicit).filter(|el| *el == start);
        assert_eq!(starts.count(), 3);

        let explicit = PathData::from_tiny_skia_path(&implicit.to_tiny_skia_path().unwrap());
        let flat = flatten(&implicit);
        assert!(flat.fan_triangles() > 50);
        assert_eq!(flat.vertices(), flatten(&explicit).vertices());
        assert_eq!(flat.cover_bbox[2], 90.0);
    }

    #[test]
    fn tolerance_uses_the_exact_largest_stretch() {
        let (sin, cos) = 30.0_f32.to_radians().sin_cos();
        let golden = (1.0 + 5.0_f64.sqrt()) / 2.0;
        for (ts, expected) in [
            (linear(4.0, 0.0, 0.0, 0.5), 4.0),
            (linear(0.5, 0.0, 0.0, -4.0), 4.0),
            (linear(1.0, 1.0, 0.0, 1.0), golden),
            (linear(3.0 * cos, -3.0 * sin, 3.0 * sin, 3.0 * cos), 3.0),
            (linear(1.0, 2.0, 2.0, 4.0), 5.0),
        ] {
            let scale = max_singular_value(&ts);
            assert!((scale - expected).abs() < 1e-5, "{scale} != {expected}");
            let target_tolerance = local_tolerance(scale) * expected;
            assert!((target_tolerance - TARGET_FLATTEN_TOL_PX).abs() < 1e-7);
        }
        assert_eq!(local_tolerance(0.01), MAX_LOCAL_FLATTEN_TOL);
        assert!(local_tolerance(f64::from(f32::MAX) * 2.0).powi(2) > 0.0);
    }

    #[test]
    fn preflight_bounds_every_kurbo_segment_count() {
        let segments = |start: Point, curve: PathEl, tolerance: f64| {
            let mut count = 0_u64;
            kurbo::flatten([PathEl::MoveTo(start), curve], tolerance, |el| {
                count += u64::from(matches!(el, PathEl::LineTo(_)));
            });
            count
        };
        let mut seed = 7_u64;
        let mut unit = || {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) as f64 / (1_u64 << 31) as f64 - 0.5
        };
        for round in 0..4000_usize {
            let span = [0.1, 1.0, 10.0, 100.0, 1000.0][round % 5];
            let tolerance = [0.0025, 0.01, 0.000_625][round % 3];
            let cubic: [Point; 4] =
                std::array::from_fn(|_| Point::new(unit() * span, unit() * span));
            let [p0, p1, p2, p3] = cubic;
            let quad_segments = segments(p0, PathEl::QuadTo(p1, p2), tolerance);
            assert!(quad_segments <= quad_segment_bound([p0, p1, p2], tolerance));
            let cubic_segments = segments(p0, PathEl::CurveTo(p1, p2, p3), tolerance);
            assert!(cubic_segments <= cubic_segment_bound(cubic, tolerance));
        }
        // A flat quad attains Wang's bound, so a smaller constant would under-count.
        let flat = [[0.0, 0.0], [100.0, 1.0], [200.0, 0.0]].map(to_point);
        let actual = segments(flat[0], PathEl::QuadTo(flat[1], flat[2]), 0.0025);
        assert_eq!((actual, quad_segment_bound(flat, 0.0025)), (15, 16));
    }

    #[test]
    fn oversized_paths_are_rejected_before_any_allocation() {
        let extreme = [[0.0, 0.0], [1e9, 0.0], [-1e9, 1e9], [1e9, 1e9]];
        let zigzag = |n: usize| {
            let points = (0..n).map(|i| [(i % 97) as f32, (i % 89) as f32]);
            polygons(&[points.collect()])
        };
        for rejected in [
            path(&[MoveTo, CubicTo], &extreme),
            path(&[MoveTo, CubicTo], &extreme.map(|p| p.map(|v| v * 3e29))),
            path(&[MoveTo, QuadTo], &extreme[..3]),
            zigzag(MAX_FLATTEN_TRIANGLES_PER_PATH + 1),
        ] {
            let budget = RequestMemoryBudget::default();
            let mut frame = FrameFlattenTracker::default();
            let result = try_flatten(&rejected, Transform2D::identity(), &budget, &mut frame);
            assert_eq!(limit_name(result), "MAX_FLATTEN_VERTICES_PER_PATH");
            assert_eq!((budget.peak_bytes(), frame.vertices()), (0, 0));
        }
        let at_cap = flatten(&zigzag(MAX_FLATTEN_TRIANGLES_PER_PATH)).fan_triangles();
        assert!((80_000..MAX_FLATTEN_TRIANGLES_PER_PATH).contains(&at_cap));
    }

    #[test]
    fn frame_cap_is_checked_with_the_estimate_and_charged_with_the_result() {
        let default_cap = FrameFlattenTracker::default().max_vertices;
        assert_eq!(default_cap, MAX_FLATTEN_VERTICES_PER_FRAME);
        let shape = polygons(&[square(0.0, 10.0)]);
        let budget = RequestMemoryBudget::default();
        let mut frame = FrameFlattenTracker::with_cap(18);
        for used in [6, 12] {
            try_flatten(&shape, Transform2D::identity(), &budget, &mut frame).unwrap();
            assert_eq!(frame.vertices(), used);
        }
        let peak = budget.peak_bytes();
        // 12 used plus an estimate of 12 exceeds 18, although only 6 would be produced.
        let result = try_flatten(&shape, Transform2D::identity(), &budget, &mut frame);
        assert_eq!(limit_name(result), "MAX_FLATTEN_VERTICES_PER_FRAME");
        assert_eq!((frame.vertices(), budget.peak_bytes()), (12, peak));
    }

    #[test]
    fn vertex_buffers_stay_charged_until_drop() {
        let budget = RequestMemoryBudget::default();
        let mut frame = FrameFlattenTracker::default();
        let flat = try_flatten(&circle(), Transform2D::identity(), &budget, &mut frame).unwrap();
        assert_eq!(frame.vertices(), flat.vertices().len());
        assert!(flat.reserved_bytes() >= flat.vertices().len() * PosVertex::SIZE);
        assert_eq!(budget.current_bytes(), flat.reserved_bytes());
        assert!(budget.peak_bytes() > flat.reserved_bytes());
        drop(flat);
        assert_eq!(budget.current_bytes(), 0);

        let tight = RequestMemoryBudget::new(64);
        let mut frame = FrameFlattenTracker::default();
        let result = try_flatten(&circle(), Transform2D::identity(), &tight, &mut frame);
        assert_eq!(limit_name(result), "MAX_PEAK_REQUEST_BYTES");
        assert_eq!((tight.current_bytes(), frame.vertices()), (0, 0));
    }

    #[test]
    fn simple_shapes_have_a_winding_bound_of_one() {
        let open = path(
            &[MoveTo, LineTo, LineTo],
            &[[0.0, 0.0], [9.0, 5.0], [0.0, 9.0]],
        );
        // Starts mid-edge, so its rising run wraps past the contour start.
        let mid_edge = vec![[0.0, 5.0], [0.0, 9.0], [9.0, 9.0], [9.0, 0.0], [0.0, 0.0]];
        let shapes = [square(0.0, 10.0), mid_edge].map(|contour| polygons(&[contour]));
        for shape in shapes.into_iter().chain([open, circle()]) {
            let flat = flatten(&shape);
            assert!(!flat.is_empty());
            assert_eq!(flat.max_winding_bound, 1);
            assert_eq!(flat.route, WindingRoute::Stencil8);
        }
    }

    #[test]
    fn fans_reproduce_winding_within_the_bound() {
        let star = (0..7_i32).map(|i| {
            let (sin, cos) = (std::f64::consts::TAU * f64::from(i * 3) / 7.0).sin_cos();
            [(50.0 + 40.0 * sin) as f32, (50.0 - 40.0 * cos) as f32]
        });
        let star = flatten(&polygons(&[star.collect()]));
        assert_eq!(fan_winding(&star, 50.0, 50.0).unsigned_abs(), 3);
        assert_eq!(star.max_winding_bound, 3);

        let mut hole = square(25.0, 75.0);
        hole.reverse();
        let ring = flatten(&polygons(&[square(0.0, 100.0), hole]));
        assert_eq!(fan_winding(&ring, 52.0, 47.0), 0);
        assert_eq!(fan_winding(&ring, 12.0, 47.0).unsigned_abs(), 1);
        assert_eq!(ring.max_winding_bound, 2);
    }

    #[test]
    fn winding_routes_switch_at_exact_thresholds() {
        use WindingRoute::{HighWindingR16Float, HighWindingRg16FloatChunked, Stencil8};
        for (copies, route) in [
            (127, Stencil8),
            (128, HighWindingR16Float),
            (1024, HighWindingR16Float),
            (1025, HighWindingRg16FloatChunked),
        ] {
            let flat = flatten(&polygons(&vec![square(0.0, 10.0); copies]));
            assert_eq!(flat.max_winding_bound as usize, copies);
            assert_eq!(flat.fan_triangles(), 2 * copies);
            assert_eq!(flat.route, route);
        }
        for (points_per_turn, route) in
            [(4, HighWindingR16Float), (16, HighWindingRg16FloatChunked)]
        {
            let shape = spiral(256, points_per_turn);
            let flat = flatten(&shape);
            assert!((255..=258).contains(&flat.max_winding_bound));
            assert_eq!(flat.route, route);
            let even_odd = flatten_with(&shape, PathFillRule::EvenOdd, TARGET);
            assert_eq!(even_odd.route, Stencil8);
        }
    }

    #[test]
    fn sample_cost_covers_skinny_triangles_and_is_clamped_to_the_target() {
        let skinny = polygons(&[vec![[0.0, 0.875], [2048.0, 0.875], [0.0, 1.125]]]);
        let flat = flatten_with(&skinny, PathFillRule::NonZero, [4096, 16]);
        assert_eq!(flat.cover_bbox, [0.0, 0.875, 2048.0, 1.125]);
        // Fan 4 * (256 + 4097 + 4) plus a 2048 x 2 px cover quad.
        assert_eq!(flat.estimated_msaa_sample_ops, 33_812);

        let oversized = polygons(&[square(-1e6, 1e6)]);
        let flat = flatten_with(&oversized, PathFillRule::NonZero, [10, 20]);
        assert_eq!(flat.cover_bbox, [0.0, 0.0, 10.0, 20.0]);
        assert_eq!(flat.estimated_msaa_sample_ops, 3 * 4 * 200);

        let outside = polygons(&[square(50.0, 60.0)]);
        let flat = flatten_with(&outside, PathFillRule::NonZero, [10, 20]);
        assert_eq!(flat.cover_bbox, [10.0, 20.0, 10.0, 20.0]);
    }

    #[test]
    fn large_rounded_rects_stay_far_below_the_texel_cap() {
        let radii = CornerRadii::uniform(32.0);
        let shape = build_rounded_rect_path(2560.0, 1600.0, radii, 0.0).unwrap();
        let shape = PathData::from_tiny_skia_path(&shape);
        let flat = flatten_with(&shape, PathFillRule::NonZero, [2560, 1600]);
        assert_eq!(flat.cover_bbox, [0.0, 0.0, 2560.0, 1600.0]);
        assert_eq!(flat.route, WindingRoute::Stencil8);
        let ops = flat.estimated_msaa_sample_ops;
        assert!((32_000_000..60_000_000).contains(&ops), "{ops}");
    }

    #[test]
    fn invalid_input_fails_loudly_and_degenerate_input_is_empty() {
        let run = |path: &PathData, ts: Transform2D| {
            let budget = RequestMemoryBudget::default();
            let mut frame = FrameFlattenTracker::default();
            let result = try_flatten(path, ts, &budget, &mut frame);
            if result.is_err() {
                assert_eq!((budget.current_bytes(), frame.vertices()), (0, 0));
            }
            result
        };
        let identity = Transform2D::identity();
        let shape = polygons(&[square(0.0, 10.0)]);
        let nan = polygons(&[vec![[0.0, 0.0], [f32::NAN, 1.0], [1.0, 1.0]]]);
        for result in [
            run(&nan, identity),
            run(&shape, linear(f32::INFINITY, 0.0, 0.0, 1.0)),
            run(&shape, linear(f32::MAX, 0.0, 0.0, 1.0)),
        ] {
            assert_eq!(limit_name(result), "MAX_FLATTEN_NON_FINITE_COORDINATES");
        }
        let truncated = run(&path(&[MoveTo, CubicTo], &[[0.0, 0.0]; 2]), identity);
        assert!(matches!(truncated, Err(DesignError::InvalidParams(_))));

        let segment = polygons(&[vec![[0.0, 0.0], [9.0, 9.0]]]);
        for flat in [
            run(&shape, linear(0.0, 0.0, 0.0, 0.0)).unwrap(),
            run(&PathData::empty(), identity).unwrap(),
            run(&segment, identity).unwrap(),
        ] {
            assert!(flat.is_empty());
            assert_eq!(flat.cover_bbox, [0.0; 4]);
            assert_eq!(flat.estimated_msaa_sample_ops, 0);
            assert_eq!(flat.route, WindingRoute::Stencil8);
        }
    }
}
