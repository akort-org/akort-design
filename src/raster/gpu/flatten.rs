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

use self::overlap::{ContourBox, max_overlap};

mod overlap;
#[cfg(test)]
mod tests;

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
/// Subpixel steps per target pixel to which GPU rasterizers snap vertices.
const RASTER_STEPS_PER_PX: f64 = 256.0;
/// Quanta per raster step; coordinates that round to the same quantum as a tie are ties.
const TIE_QUANTA_PER_STEP: f64 = 1024.0;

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

    /// [`Self::estimated_msaa_sample_ops`] under a scissor from pixel `min` to pixel `max`.
    pub fn scissored_sample_ops(&self, min: [u32; 2], max: [u32; 2]) -> u64 {
        let ([x0, y0], [x1, y1]) = (min.map(|v| v as f32), max.map(|v| v as f32));
        let [left, top, right, bottom] = self.cover_bbox;
        let [width, height] = [0, 1].map(|i: usize| u64::from(max[i].saturating_sub(min[i])));
        let area_samples = MSAA_SAMPLES.saturating_mul(width.saturating_mul(height));
        if x0 <= left && y0 <= top && right <= x1 && bottom <= y1 {
            // No triangle writes more than the scissor lets through, and the cover is one more layer.
            let layers = self.fan_triangles() as u64 + 1;
            return self
                .estimated_msaa_sample_ops
                .min(area_samples.saturating_mul(layers));
        }
        let cover = [left.max(x0), top.max(y0), right.min(x1), bottom.min(y1)];
        let cover = if cover[0] < cover[2] && cover[1] < cover[3] {
            cover_sample_ops(cover)
        } else {
            0
        };
        let triangles = self.vertices.as_chunks::<VERTICES_PER_TRIANGLE>().0;
        let fans = triangles.iter().map(|corners| {
            let corners = corners.map(|vertex| vertex.pos);
            clipped_triangle_sample_ops(corners, [min, max]).min(area_samples)
        });
        fans.fold(cover, u64::saturating_add)
            .min(self.estimated_msaa_sample_ops)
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
    // Only many contours can add up to a winding that needs their boxes.
    let boxes = match fill_rule {
        PathFillRule::NonZero if estimate.edges_reach_limit() => estimate.contours,
        _ => 0,
    };
    let _box_reservation = budget.try_reserve(boxes * size_of::<ContourBox>())?;
    let mut fan = FanBuilder::new(&ts, target_size, buffer, max_vertices);
    fan.boxes.reserve_exact(boxes);
    fan.max_boxes = boxes;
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
        fan.close_contour()?;
    }

    let cover_bbox = fan.cover_bbox(target_size);
    let mut max_winding_bound = fan.up_chains.max(fan.down_chains);
    if max_winding_bound >= STENCIL8_WINDING_LIMIT && !fan.boxes.is_empty() {
        max_winding_bound = max_winding_bound.min(max_overlap(&fan.boxes, budget)?);
    }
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
    /// Upper bound on the contours that get a fan.
    contours: usize,
}

impl FlattenEstimate {
    /// Whether several contours could wind beyond the stencil, which takes two edges per turn.
    fn edges_reach_limit(&self) -> bool {
        self.contours > 1 && self.triangles / 2 >= STENCIL8_WINDING_LIMIT as usize
    }
}

/// Bounds fan triangles by contour edges, closing edges included.
fn preflight(path: &PathData, tolerance: f64) -> DesignResult<FlattenEstimate> {
    let (mut edges, mut max_quads, mut contours) = (0_u64, 0_u64, 0_usize);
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
        contours += closing_edge as usize;
        closing_edge = 0;
        last = end;
        check_path_triangles(edges)?;
    }
    // max_quads <= edges <= MAX_FLATTEN_TRIANGLES_PER_PATH, so both casts are lossless.
    Ok(FlattenEstimate {
        triangles: edges as usize,
        max_quads: max_quads as usize,
        contours,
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
    min: [f32; 2],
    max: [f32; 2],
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
    /// One per contour with a fan, or empty when `max_boxes` is zero.
    boxes: Vec<ContourBox>,
    max_boxes: usize,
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
            boxes: Vec::new(),
            max_boxes: 0,
        }
    }

    fn accept(&mut self, element: PathEl) -> DesignResult<()> {
        match element {
            PathEl::MoveTo(p) => {
                self.close_contour()?;
                let start = self.project(p)?;
                self.contour = Some(Contour {
                    anchor: start,
                    last: start,
                    chains: YChains::default(),
                    has_triangles: false,
                    min: start,
                    max: start,
                });
            }
            PathEl::LineTo(p) => {
                let to = self.project(p)?;
                self.line_to(to)?;
            }
            PathEl::ClosePath => self.close_contour()?,
            PathEl::QuadTo(..) | PathEl::CurveTo(..) => {
                return Err(internal("kurbo emitted a curve".to_string()));
            }
        }
        Ok(())
    }

    fn project(&self, p: Point) -> DesignResult<[f32; 2]> {
        let p = self.to_target * p;
        let target = [snap_to_raster_grid(p.x), snap_to_raster_grid(p.y)];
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
        contour.min = [0, 1].map(|axis: usize| contour.min[axis].min(to[axis]));
        contour.max = [0, 1].map(|axis: usize| contour.max[axis].max(to[axis]));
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
    fn close_contour(&mut self) -> DesignResult<()> {
        let Some(mut contour) = self.contour.take() else {
            return Ok(());
        };
        contour.chains.step(contour.last[1], contour.anchor[1]);
        if contour.has_triangles {
            let (up, down) = contour.chains.totals();
            self.up_chains += up;
            self.down_chains += down;
            if self.max_boxes > 0 {
                if self.boxes.len() == self.max_boxes {
                    return Err(internal(
                        "a path has more contours than its verbs".to_string(),
                    ));
                }
                self.boxes.push(ContourBox {
                    min: contour.min,
                    max: contour.max,
                    winding: up.max(down),
                });
            }
        }
        Ok(())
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

/// Rounds to the raster grid with ties to even; quantizing first keeps f32 noise from breaking ties.
fn snap_to_raster_grid(v: f64) -> f32 {
    let steps = (v * RASTER_STEPS_PER_PX * TIE_QUANTA_PER_STEP).round() / TIE_QUANTA_PER_STEP;
    (steps.round_ties_even() / RASTER_STEPS_PER_PX) as f32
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

/// [`triangle_sample_ops`] of the part between the pixels `min` and `max`.
fn clipped_triangle_sample_ops(corners: [[f32; 2]; 3], [min, max]: [[u32; 2]; 2]) -> u64 {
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

fn cover_sample_ops([min_x, min_y, max_x, max_y]: [f32; 4]) -> u64 {
    let width = (max_x.ceil() - min_x.floor()) as u64;
    let height = (max_y.ceil() - min_y.floor()) as u64;
    MSAA_SAMPLES.saturating_mul(width).saturating_mul(height)
}

#[cfg(test)]
mod snap_tests {
    use super::*;

    fn snapped_steps(steps: f64) -> f64 {
        f64::from(snap_to_raster_grid(steps / RASTER_STEPS_PER_PX)) * RASTER_STEPS_PER_PX
    }

    #[test]
    fn ties_go_to_the_even_raster_step() {
        for (steps, expected) in [
            (0.0, 0.0),
            (0.5, 0.0),
            (1.0, 1.0),
            (1.5, 2.0),
            (2.5, 2.0),
            (3.5, 4.0),
            (-0.5, 0.0),
            (-1.5, -2.0),
            (-2.5, -2.0),
            (25_600.5, 25_600.0),
            (25_601.5, 25_602.0),
        ] {
            assert_eq!(snapped_steps(steps), expected, "{steps}");
        }
    }

    #[test]
    fn noise_around_a_tie_is_ignored_and_larger_offsets_round_to_nearest() {
        let noise = 0.4 / TIE_QUANTA_PER_STEP;
        let offset = 1.1 / TIE_QUANTA_PER_STEP;
        for (tie, even, below, above) in [
            (1.5, 2.0, 1.0, 2.0),
            (2.5, 2.0, 2.0, 3.0),
            (-1.5, -2.0, -2.0, -1.0),
            (-2.5, -2.0, -3.0, -2.0),
        ] {
            assert_eq!(snapped_steps(tie - noise), even, "{tie} - noise");
            assert_eq!(snapped_steps(tie + noise), even, "{tie} + noise");
            assert_eq!(snapped_steps(tie - offset), below, "{tie} - offset");
            assert_eq!(snapped_steps(tie + offset), above, "{tie} + offset");
        }
    }

    #[test]
    fn project_snaps_after_the_transform_and_still_rejects_overflow() {
        let mut ts = Transform2D::identity();
        (ts.m00, ts.m11, ts.m02) = (2.0, 2.0, 10.0);
        let fan = FanBuilder::new(&ts, [256, 256], Vec::new(), 0);
        let point = Point::new(2.5 / 512.0, 1.5 / 512.0);
        let expected = [10.0 + 2.0 / 256.0, 2.0 / 256.0];
        assert_eq!(fan.project(point).unwrap(), expected);
        assert!(fan.project(Point::new(f64::from(f32::MAX), 0.0)).is_err());
        assert!(fan.project(Point::new(0.0, f64::NAN)).is_err());
    }
}
