//! Builds the triangle fans of an outline over its line and curve ends, and collects the areas between curves and their chords.

use std::cmp::Ordering;

use super::cost::{MSAA_SAMPLES, triangle_sample_ops};
use super::overlap::ContourBox;
use super::{CanvasTransform, VERTICES_PER_TRIANGLE, internal};
use crate::error::DesignResult;
use crate::raster::exact::curve::{CurveArea, Segment};
use crate::raster::gpu::pack::PosVertex;
use crate::raster::outline::Step;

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
    has_area: bool,
    /// Box of all control points, which holds the curves too.
    min: [f32; 2],
    max: [f32; 2],
}

impl Contour {
    fn include(&mut self, [x, y]: [f32; 2]) {
        self.min = [self.min[0].min(x), self.min[1].min(y)];
        self.max = [self.max[0].max(x), self.max[1].max(y)];
    }
}

/// Turns outline steps into fans while tracking winding, bounds and sample cost.
pub(super) struct FanBuilder {
    canvas_ts: CanvasTransform,
    pub(super) vertices: Vec<PosVertex>,
    max_vertices: usize,
    /// One per curve that is no line.
    pub(super) areas: Vec<CurveArea>,
    contour: Option<Contour>,
    /// Contours that enclose anything.
    pub(super) contours: usize,
    up_chains: u32,
    down_chains: u32,
    min: [f32; 2],
    max: [f32; 2],
    pub(super) sample_ops: u64,
    target_samples: u64,
    /// One per contour with an area, or empty when `max_boxes` is zero.
    pub(super) boxes: Vec<ContourBox>,
    max_boxes: usize,
}

impl FanBuilder {
    /// `vertices` and `areas` must have room for all that the outline can need.
    pub(super) fn new(
        canvas_ts: CanvasTransform,
        [width, height]: [u32; 2],
        (vertices, max_vertices): (Vec<PosVertex>, usize),
        areas: Vec<CurveArea>,
        max_boxes: usize,
    ) -> Self {
        let target_samples = MSAA_SAMPLES.saturating_mul(u64::from(width));
        Self {
            canvas_ts,
            vertices,
            max_vertices,
            areas,
            contour: None,
            contours: 0,
            up_chains: 0,
            down_chains: 0,
            min: [f32::INFINITY; 2],
            max: [f32::NEG_INFINITY; 2],
            sample_ops: 0,
            target_samples: target_samples.saturating_mul(u64::from(height)),
            boxes: Vec::with_capacity(max_boxes),
            max_boxes,
        }
    }

    pub(super) fn accept(&mut self, step: Step) -> DesignResult<()> {
        match step {
            Step::Start(start) => {
                self.close_contour()?;
                self.contour = Some(Contour {
                    anchor: start,
                    last: start,
                    chains: YChains::default(),
                    has_area: false,
                    min: start,
                    max: start,
                });
                Ok(())
            }
            Step::Line(to) => {
                let contour = self.contour()?;
                contour.chains.step(contour.last[1], to[1]);
                contour.include(to);
                self.chord_to(to)
            }
            Step::Curve(segment) => self.curve(&segment),
            Step::Close => self.close_contour(),
        }
    }

    fn contour(&mut self) -> DesignResult<&mut Contour> {
        let contour = self.contour.as_mut();
        contour.ok_or_else(|| internal("a path draws without a start".to_owned()))
    }

    fn curve(&mut self, segment: &Segment) -> DesignResult<()> {
        let canvas_ts = self.canvas_ts;
        let contour = self.contour()?;
        let mut last = contour.last;
        // A curve never turns more often than its control polygon.
        for point in segment.points() {
            let point = canvas_ts.in_frame_texels(*point);
            contour.chains.step(last[1], point[1]);
            contour.include(point);
            last = point;
        }
        let points = segment.points();
        if points.iter().any(|point| *point != points[0]) {
            contour.has_area = true;
            self.areas.push(CurveArea::new(segment)?);
        }
        self.chord_to(last)
    }

    /// Adds the triangle over the straight line from the last point.
    fn chord_to(&mut self, to: [f32; 2]) -> DesignResult<()> {
        let contour = self.contour()?;
        let (anchor, from) = (contour.anchor, contour.last);
        contour.last = to;
        // Only repeated vertices are skipped: thin triangles must stay for watertight fans.
        if from == to || from == anchor || to == anchor {
            return Ok(());
        }
        contour.has_area = true;
        let max = self.max_vertices;
        if self.vertices.len() + VERTICES_PER_TRIANGLE > max {
            let message = format!("a fan exceeds its bound of {max} vertices");
            return Err(internal(message));
        }
        let corners = [anchor, from, to];
        self.vertices.extend(corners.map(|pos| PosVertex { pos }));
        let ops = triangle_sample_ops(corners, self.target_samples);
        self.sample_ops = self.sample_ops.saturating_add(ops);
        Ok(())
    }

    /// Ends the open contour with its implicit closing edge, which adds no fan triangle.
    pub(super) fn close_contour(&mut self) -> DesignResult<()> {
        let Some(mut contour) = self.contour.take() else {
            return Ok(());
        };
        contour.chains.step(contour.last[1], contour.anchor[1]);
        if !contour.has_area {
            return Ok(());
        }
        let (min, max) = (contour.min, contour.max);
        self.contours += 1;
        self.min = [0, 1].map(|axis: usize| self.min[axis].min(min[axis]));
        self.max = [0, 1].map(|axis: usize| self.max[axis].max(max[axis]));
        let (up, down) = contour.chains.totals();
        self.up_chains += up;
        self.down_chains += down;
        if self.max_boxes > 0 {
            if self.boxes.len() == self.max_boxes {
                let message = "a path has more contours than its verbs".to_owned();
                return Err(internal(message));
            }
            self.boxes.push(ContourBox {
                min,
                max,
                winding: up.max(down),
            });
        }
        Ok(())
    }

    pub(super) fn max_winding(&self) -> u32 {
        self.up_chains.max(self.down_chains)
    }

    pub(super) fn cover_bbox(&self, size: [u32; 2]) -> [f32; 4] {
        if self.contours == 0 {
            return [0.0; 4];
        }
        let [w, h] = size.map(|side| side as f32);
        let ([x0, y0], [x1, y1]) = (self.min, self.max);
        let [x0, x1] = [x0, x1].map(|x| x.clamp(0.0, w));
        let [y0, y1] = [y0, y1].map(|y| y.clamp(0.0, h));
        [x0, y0, x1, y1]
    }
}
