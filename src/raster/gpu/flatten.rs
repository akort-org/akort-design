//! Turns outlines into triangle fans over their line and curve ends, plus rows of samples between curves and chords; bounds all work first.

use super::pack::PosVertex;
use super::{
    MAX_FLATTEN_TRIANGLES_PER_PATH, MAX_FLATTEN_VERTICES_PER_FRAME, MAX_FLATTEN_VERTICES_PER_PATH,
};
use crate::error::{DesignError, DesignResult};
use crate::limits::{MemoryReservation, RequestMemoryBudget};
use crate::raster::display_list::{PathData, PathFillRule, PathVerb};
use crate::raster::exact::curve::{CurveArea, CurveRow, TexelWindow};

pub use self::canvas_transform::CanvasTransform;
use self::canvas_transform::to_frame;
use self::cost::{
    MSAA_SAMPLES, clipped_row_sample_ops, clipped_triangle_sample_ops, cover_sample_ops,
    row_sample_ops,
};
use self::fan::FanBuilder;
pub(super) use self::inscribed::doubled_area;
use self::inscribed::{PIECES, inscribed};
pub use self::outline::Outline;
pub(super) use self::overlap::SNAP_PX;
use self::overlap::{ContourBox, max_overlap};

mod canvas_transform;
mod cost;
mod fan;
mod inscribed;
mod outline;
mod overlap;
#[cfg(test)]
mod tests;

/// Transforms whose largest stretch is at or below this collapse every path to nothing.
pub const MIN_FLATTEN_SCALE: f64 = 1e-12;
/// Winding bounds below this always fit the 8-bit wrapping stencil.
pub const STENCIL8_WINDING_LIMIT: u32 = 128;
/// Most triangles and rows whose accumulated winding stays an exact integer in `R16Float`.
pub const MAX_R16_FLOAT_FAN_TRIANGLES: usize = 2048;
/// Triangles or rows per accumulation chunk on the base-1024 `Rg16Float` route.
pub const RG16_FLOAT_CHUNK_TRIANGLES: usize = 1024;

const NON_FINITE_LIMIT: &str = "MAX_FLATTEN_NON_FINITE_COORDINATES";
const VERTICES_PER_TRIANGLE: usize = 3;
/// What a row counts toward the vertex caps.
const VERTICES_PER_ROW: usize = 3;

// Equal caps let one vertex check enforce both.
const _: () = assert!(
    MAX_FLATTEN_VERTICES_PER_PATH / VERTICES_PER_TRIANGLE == MAX_FLATTEN_TRIANGLES_PER_PATH
);

/// Winding accumulator a flattened path must be rendered through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindingRoute {
    Stencil8,
    HighWindingR16Float,
    /// Needs chunks of at most [`RG16_FLOAT_CHUNK_TRIANGLES`] triangles or rows.
    HighWindingRg16FloatChunked,
}

impl WindingRoute {
    pub fn select(rule: PathFillRule, max_winding_bound: u32, primitives: usize) -> Self {
        // Even-odd reads only the lowest stencil bit, which survives wrapping.
        if rule == PathFillRule::EvenOdd || max_winding_bound < STENCIL8_WINDING_LIMIT {
            Self::Stencil8
        } else if primitives <= MAX_R16_FLOAT_FAN_TRIANGLES {
            Self::HighWindingR16Float
        } else {
            Self::HighWindingRg16FloatChunked
        }
    }
}

/// Counts flattened vertices across one frame, rows as [`VERTICES_PER_ROW`].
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

/// Target-space triangle fans of one path and the rows that its curves add; both stay charged until drop.
#[derive(Debug)]
pub struct FlattenedPath {
    /// `[min_x, min_y, max_x, max_y]` around all control points, clamped to the target.
    pub cover_bbox: [f32; 4],
    /// Rule the fans must be resolved with; `route` alone cannot tell the two apart.
    pub fill_rule: PathFillRule,
    /// Upper bound on the absolute winding number anywhere in the plane.
    pub max_winding_bound: u32,
    pub route: WindingRoute,
    /// Upper bound on 4x MSAA samples touched by the fans, the rows and the cover quad.
    pub estimated_msaa_sample_ops: u64,
    vertices: Vec<PosVertex>,
    rows: Vec<CurveRow>,
    /// Corners on the outline if it is one contour that winds at most once and has no curve that bulges inwards.
    inscribed: Vec<[f32; 2]>,
    reservation: MemoryReservation,
}

impl FlattenedPath {
    /// Triangle list in target pixels, three vertices per fan triangle.
    pub fn vertices(&self) -> &[PosVertex] {
        &self.vertices
    }

    /// Samples between the curves and their chords, counted from the first texel of the target.
    pub fn rows(&self) -> &[CurveRow] {
        &self.rows
    }

    /// Whether there is nothing to draw in the target.
    pub fn is_empty(&self) -> bool {
        self.vertices.is_empty() && self.rows.is_empty()
    }

    pub fn fan_triangles(&self) -> usize {
        self.vertices.len() / VERTICES_PER_TRIANGLE
    }

    /// One for the fans and one for the rows, as far as there are any.
    pub fn draws(&self) -> u64 {
        u64::from(!self.vertices.is_empty()) + u64::from(!self.rows.is_empty())
    }

    /// Chunks that [`WindingRoute::HighWindingRg16FloatChunked`] takes.
    pub fn winding_chunks(&self) -> usize {
        let chunks = |count: usize| count.div_ceil(RG16_FLOAT_CHUNK_TRIANGLES);
        chunks(self.fan_triangles()) + chunks(self.rows.len())
    }

    /// See [`fills_area`](super::replay_state::fills_area); empty when nothing is known.
    pub(super) fn inscribed(&self) -> &[[f32; 2]] {
        &self.inscribed
    }

    /// [`Self::estimated_msaa_sample_ops`] under a scissor from pixel `min` to pixel `max`.
    pub fn scissored_sample_ops(&self, min: [u32; 2], max: [u32; 2]) -> u64 {
        let ([x0, y0], [x1, y1]) = (min.map(|v| v as f32), max.map(|v| v as f32));
        let [left, top, right, bottom] = self.cover_bbox;
        let [width, height] = [0, 1].map(|i: usize| u64::from(max[i].saturating_sub(min[i])));
        let area_samples = MSAA_SAMPLES.saturating_mul(width.saturating_mul(height));
        if x0 <= left && y0 <= top && right <= x1 && bottom <= y1 {
            // Nothing writes more than the scissor lets through, and the cover is one more layer.
            let layers = (self.fan_triangles() + self.rows.len()) as u64 + 1;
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
        let rows = self.rows.iter();
        let rows = rows.map(|row| clipped_row_sample_ops(row, [min, max]));
        fans.chain(rows)
            .fold(cover, u64::saturating_add)
            .min(self.estimated_msaa_sample_ops)
    }

    pub fn reserved_bytes(&self) -> usize {
        self.reservation.bytes()
    }
}

/// Flattens `outline` into the frame of `canvas_ts`, rejecting oversized work before it allocates anything for it.
pub fn flatten_path<'p>(
    outline: impl Into<Outline<'p>>,
    fill_rule: PathFillRule,
    canvas_ts: &CanvasTransform,
    target_size: [u32; 2],
    budget: &RequestMemoryBudget,
    frame: &mut FrameFlattenTracker,
) -> DesignResult<FlattenedPath> {
    let outline = outline.into();
    validate_path(&outline)?;
    check_limit(NON_FINITE_LIMIT, u64::from(!canvas_ts.is_finite()), 0)?;
    let is_visible = canvas_ts.max_stretch() > MIN_FLATTEN_SCALE && !outline.verbs.is_empty();
    let edges = if is_visible { outline.edges() } else { 0 };
    check_path_vertices(edges.saturating_mul(VERTICES_PER_TRIANGLE as u64))?;
    let max_vertices = edges as usize * VERTICES_PER_TRIANGLE;
    frame.check(max_vertices)?;

    let (vertices, mut vertex_res) = allocate(max_vertices, budget)?;
    let curves = if is_visible { outline.curves() } else { 0 };
    let (areas, area_res) = allocate::<CurveArea>(curves, budget)?;
    // Only many contours can add up to a winding that needs their boxes, and that takes two edges per turn.
    let contours = outline.contours();
    let reaches_limit = outline.control_edges() / 2 >= STENCIL8_WINDING_LIMIT as usize;
    let boxes = match fill_rule {
        PathFillRule::NonZero if contours > 1 && reaches_limit => contours,
        _ => 0,
    };
    let _box_reservation = budget.try_reserve(boxes * size_of::<ContourBox>())?;
    let mut fan = FanBuilder::new(
        *canvas_ts,
        target_size,
        (vertices, max_vertices),
        areas,
        boxes,
    );
    if is_visible {
        outline.walk(canvas_ts, &mut |step| fan.accept(step))?;
        fan.close_contour()?;
    }

    let cover_bbox = fan.cover_bbox(target_size);
    let mut max_winding_bound = fan.max_winding();
    if max_winding_bound >= STENCIL8_WINDING_LIMIT && !fan.boxes.is_empty() {
        max_winding_bound = max_winding_bound.min(max_overlap(&fan.boxes, budget)?);
    }
    let cover_is_empty = fan.contours == 0;
    let polygon_corners = if contours == 1 && !cover_is_empty && max_winding_bound == 1 {
        fan.vertices.len() / VERTICES_PER_TRIANGLE + 3 + PIECES * fan.areas.len()
    } else {
        0
    };
    let (rows, row_res) = curve_rows(&fan, canvas_ts, target_size, budget, frame)?;
    drop((std::mem::take(&mut fan.areas), area_res));

    let row_ops = rows.iter().map(row_sample_ops);
    let sample_ops = row_ops.fold(fan.sample_ops, u64::saturating_add);
    let estimated_msaa_sample_ops = sample_ops.saturating_add(cover_sample_ops(cover_bbox));
    let mut vertices = fan.vertices;
    if vertices.len() < vertices.capacity() {
        let (mut exact, exact_res) = allocate(vertices.len(), budget)?;
        exact.extend_from_slice(&vertices);
        vertices = exact;
        vertex_res = exact_res;
    }
    let inscribed_res = budget.try_reserve(polygon_corners * size_of::<[f32; 2]>())?;
    let inscribed = if polygon_corners > 0 {
        inscribed(&outline, canvas_ts, polygon_corners)?
    } else {
        Vec::new()
    };
    let bytes = vertex_res.bytes() + row_res.bytes() + inscribed_res.bytes();
    drop((row_res, inscribed_res));
    vertex_res.resize(bytes)?;
    frame.charge(vertices.len() + VERTICES_PER_ROW * rows.len())?;
    let primitives = vertices.len() / VERTICES_PER_TRIANGLE + rows.len();
    Ok(FlattenedPath {
        cover_bbox,
        fill_rule,
        max_winding_bound,
        route: WindingRoute::select(fill_rule, max_winding_bound, primitives),
        estimated_msaa_sample_ops,
        vertices,
        rows,
        inscribed,
        reservation: vertex_res,
    })
}

/// What lies between the curves and their chords, counted against the caps before it is allocated.
fn curve_rows(
    fan: &FanBuilder,
    canvas_ts: &CanvasTransform,
    target_size: [u32; 2],
    budget: &RequestMemoryBudget,
    frame: &FrameFlattenTracker,
) -> DesignResult<(Vec<CurveRow>, MemoryReservation)> {
    if fan.areas.is_empty() {
        return allocate(0, budget);
    }
    let [columns, lines] = [0, 1].map(|axis: usize| {
        let start = canvas_ts.origin()[axis];
        start..start.saturating_add_unsigned(target_size[axis])
    });
    let window = TexelWindow::new(columns, lines)?;
    let count: usize = fan.areas.iter().map(|area| area.max_rows(&window)).sum();
    let vertices = fan.vertices.len() + VERTICES_PER_ROW * count;
    check_path_vertices(vertices as u64)?;
    frame.check(vertices)?;
    let (mut rows, mut reservation) = allocate(count, budget)?;
    for area in &fan.areas {
        area.append_rows(&window, &mut rows);
    }
    rows.shrink_to_fit();
    reservation.resize(rows.capacity() * size_of::<CurveRow>())?;
    Ok((rows, reservation))
}

fn check_limit(limit: &'static str, actual: u64, max: u64) -> DesignResult<()> {
    if actual > max {
        return Err(DesignError::LimitExceeded { limit, actual, max });
    }
    Ok(())
}

fn check_path_vertices(vertices: u64) -> DesignResult<()> {
    let max = MAX_FLATTEN_VERTICES_PER_PATH as u64;
    check_limit("MAX_FLATTEN_VERTICES_PER_PATH", vertices, max)
}

fn reject_non_finite(values: impl IntoIterator<Item = f32>) -> DesignResult<()> {
    let count = values.into_iter().filter(|v| !v.is_finite()).count();
    check_limit(NON_FINITE_LIMIT, count as u64, 0)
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

fn allocate<T>(
    capacity: usize,
    budget: &RequestMemoryBudget,
) -> DesignResult<(Vec<T>, MemoryReservation)> {
    let mut reservation = budget.try_reserve(capacity * size_of::<T>())?;
    let mut items: Vec<T> = Vec::new();
    items
        .try_reserve_exact(capacity)
        .map_err(|error| internal(format!("allocating {capacity} items failed: {error}")))?;
    reservation.resize(items.capacity() * size_of::<T>())?;
    Ok((items, reservation))
}

fn internal(message: String) -> DesignError {
    DesignError::Internal(format!("GPU path flattening: {message}"))
}
