//! Clip stack of a frame: its scissor, what marking clips costs, and the lazy depth marks themselves.

use std::sync::Arc;

use super::boxes::DirtyBoxes;
use super::{GpuCost, GpuReplaySession, high_winding_overhead, internal, msaa_samples};
use crate::error::DesignResult;
use crate::raster::gpu::curve_rows::Mesh;
use crate::raster::gpu::flatten::{FlattenedPath, doubled_area};
use crate::raster::gpu::replay_draw;

/// Cost of one fan plus its high-winding overhead; nothing for an empty path.
pub fn fan_cost(flat: &FlattenedPath, size: [u32; 2]) -> GpuCost {
    scissored_fan_cost(flat, FrameArea::full(size), size)
}

/// [`fan_cost`] of a fan and its cover drawn under a scissor of `area` in a `frame`.
pub fn scissored_fan_cost(flat: &FlattenedPath, area: FrameArea, frame: [u32; 2]) -> GpuCost {
    if flat.is_empty() {
        return GpuCost::default();
    }
    let samples = flat.scissored_sample_ops(area.min, area.max);
    // Winding textures are as large as the frame, whatever the scissor.
    GpuCost::new(flat.draws(), samples).plus(high_winding_overhead(
        flat.route,
        flat.winding_chunks(),
        frame,
    ))
}

/// Cost of resetting the depth of `clears` and then marking each clip in its own boxes.
pub fn clip_sync_cost<'c>(
    clears: &[FrameArea],
    marks: impl IntoIterator<Item = (&'c FlattenedPath, &'c [FrameArea])>,
    frame: [u32; 2],
) -> GpuCost {
    let cover = |area: &FrameArea| GpuCost::new(1, msaa_samples(area.size()));
    let clear = clears
        .iter()
        .map(cover)
        .fold(GpuCost::default(), GpuCost::plus);
    marks.into_iter().fold(clear, |cost, (flat, boxes)| {
        boxes.iter().fold(cost, |cost, area| {
            cost.plus(cover(area))
                .plus(scissored_fan_cost(flat, *area, frame))
        })
    })
}

/// Half-open rectangle of whole pixels that never leaves its frame, so it is always a valid scissor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameArea {
    pub min: [u32; 2],
    pub max: [u32; 2],
}

impl FrameArea {
    pub fn full(size: [u32; 2]) -> Self {
        Self {
            min: [0; 2],
            max: size,
        }
    }

    /// Every pixel that a non-negative `[x0, y0, x1, y1]` touches.
    pub(in crate::raster::gpu) fn touching([x0, y0, x1, y1]: [f32; 4]) -> Self {
        Self {
            min: [x0, y0].map(|v| v.floor() as u32),
            max: [x1, y1].map(|v| v.ceil() as u32),
        }
    }

    pub fn is_empty(self) -> bool {
        self.size().contains(&0)
    }

    pub fn size(self) -> [u32; 2] {
        [0, 1].map(|axis: usize| self.max[axis].saturating_sub(self.min[axis]))
    }

    /// Whether the two have no pixel in common.
    pub(in crate::raster::gpu) fn misses(self, other: Self) -> bool {
        self.intersect(other).is_empty()
    }

    pub(in crate::raster::gpu) fn intersect(self, other: Self) -> Self {
        Self {
            min: [0, 1].map(|axis: usize| self.min[axis].max(other.min[axis])),
            max: [0, 1].map(|axis: usize| self.max[axis].min(other.max[axis])),
        }
    }

    pub(super) fn union(self, other: Self) -> Self {
        Self {
            min: [0, 1].map(|axis: usize| self.min[axis].min(other.min[axis])),
            max: [0, 1].map(|axis: usize| self.max[axis].max(other.max[axis])),
        }
    }

    pub(super) fn contains(self, other: Self) -> bool {
        self.intersect(other) == other
    }

    /// Its parts in blocks of `side` canvas texels, row by row, if the frame begins at the canvas texel `origin`.
    pub(in crate::raster::gpu) fn blocks(
        self,
        origin: [i32; 2],
        side: i32,
    ) -> impl Iterator<Item = Self> {
        let block = i64::from(side);
        let cuts = [0, 1].map(|axis: usize| {
            let start = i64::from(origin[axis]);
            let (from, to) = (self.min[axis], self.max[axis]);
            let first = (start + i64::from(from)).div_euclid(block);
            (first..)
                .map(move |index| {
                    let edge = |index: i64| {
                        (index * block - start).clamp(i64::from(from), i64::from(to)) as u32
                    };
                    [edge(index), edge(index + 1)]
                })
                .take_while(move |[from, _]| *from < to)
        });
        let [columns, rows] = cuts;
        rows.flat_map(move |[top, bottom]| {
            columns.clone().map(move |[left, right]| Self {
                min: [left, top],
                max: [right, bottom],
            })
        })
    }

    /// Up to four disjoint boxes that cover this area except `core`, which lies inside it.
    pub(in crate::raster::gpu) fn around(self, core: Self) -> Vec<Self> {
        let ([x0, y0], [x1, y1]) = (self.min, self.max);
        let ([left, top], [right, bottom]) = (core.min, core.max);
        let bands = [
            [x0, y0, x1, top],
            [x0, bottom, x1, y1],
            [x0, top, left, bottom],
            [right, top, x1, bottom],
        ];
        let bands = bands.map(|[x0, y0, x1, y1]| Self {
            min: [x0, y0],
            max: [x1, y1],
        });
        bands.into_iter().filter(|band| !band.is_empty()).collect()
    }
}

/// Whether `visit` accepts all edges of the polygon known inside `flat`, one contour that winds at most once.
fn every_edge(flat: &FlattenedPath, mut visit: impl FnMut([f64; 2], [f64; 2]) -> bool) -> bool {
    let polygon = flat.inscribed();
    let nexts = polygon.iter().cycle().skip(1);
    !polygon.is_empty()
        && polygon
            .iter()
            .zip(nexts)
            .all(|(from, to)| visit(from.map(f64::from), to.map(f64::from)))
}

/// Whether `flat` certainly fills all of `area`, which holds for the inside of convex outlines.
pub fn fills_area(flat: &FlattenedPath, area: FrameArea) -> bool {
    // One contour that winds at most once fills every point on the same side of all its edges.
    let ([x0, y0], [x1, y1]) = (area.min.map(f64::from), area.max.map(f64::from));
    let (mut left, mut right) = (true, true);
    every_edge(flat, |[ax, ay], [bx, by]| {
        let side = |x: f64, y: f64| (bx - ax) * (y - ay) - (by - ay) * (x - ax);
        for corner in [side(x0, y0), side(x1, y0), side(x0, y1), side(x1, y1)] {
            left &= corner >= 0.0;
            right &= corner <= 0.0;
        }
        left || right
    })
}

/// Part of `area` that `flat` fills over the whole extent of `area` across `axis`, less `inset` pixels at both ends.
pub(super) fn filled_core(
    flat: &FlattenedPath,
    area: FrameArea,
    axis: usize,
    inset: u32,
) -> Option<FrameArea> {
    let across = 1 - axis;
    let mut core = area;
    core.min[across] = area.min[across].checked_add(inset)?;
    core.max[across] = area.max[across].checked_sub(inset)?;
    if core.is_empty() {
        return None;
    }
    let ends = [core.min[across], core.max[across]].map(f64::from);
    let turn = doubled_area(flat.inscribed());
    let (mut low, mut high) = (f64::from(area.min[axis]), f64::from(area.max[axis]));
    let single = every_edge(flat, |a, b| {
        // Points inside satisfy `along * (v - a[axis]) + rest >= 0` at both ends.
        let [dx, dy] = [b[0] - a[0], b[1] - a[1]].map(|d| d * turn.signum());
        let (along, slope) = if axis == 1 { (dx, -dy) } else { (-dy, dx) };
        let rest = ends.map(|end| slope * (end - a[across]));
        let rest = rest[0].min(rest[1]);
        if along > 0.0 {
            low = low.max(a[axis] - rest / along);
        } else if along < 0.0 {
            high = high.min(a[axis] - rest / along);
        } else if rest < 0.0 {
            return false;
        }
        low < high
    });
    if !single {
        return None;
    }
    core.min[axis] = low.ceil() as u32;
    core.max[axis] = high.floor() as u32;
    // Rounding above may be off by an ulp, so only the exact test decides.
    (!core.is_empty() && fills_area(flat, core)).then_some(core)
}

/// The four [`filled_core`]s of `area`; a pixel of inset leaves out edges that lie between pixels.
fn filled_cores(flat: &FlattenedPath, area: FrameArea) -> impl Iterator<Item = FrameArea> {
    let shapes = [(1, 0), (0, 0), (1, 1), (0, 1)];
    let cores = shapes.into_iter();
    cores.filter_map(move |(axis, inset)| filled_core(flat, area, axis, inset))
}

/// Largest known part of `area` in which `flat` covers every sample.
pub fn largest_filled_core(flat: &FlattenedPath, area: FrameArea) -> Option<FrameArea> {
    filled_cores(flat, area).max_by_key(|core| msaa_samples(core.size()))
}

/// One clip of the current frame.
#[derive(Debug, Clone)]
pub struct ActiveClip {
    pub flat: Arc<FlattenedPath>,
    pub inverted: bool,
    /// Uploaded by the first mark; most clips only ever move the scissor.
    pub mesh: Option<Mesh>,
    /// Pixels that the boxes of this clip and of those below it leave; nothing is drawn elsewhere.
    scissor: FrameArea,
    /// Whether the depth in the frame's `marked_area` holds a mark of this clip.
    marked: bool,
}

impl ActiveClip {
    /// Whether the clip may reject a sample of `area`, which lies in its scissor.
    fn cuts(&self, area: FrameArea) -> bool {
        if self.inverted {
            !self.touched(area).is_empty()
        } else {
            !fills_area(&self.flat, area)
        }
    }

    fn touched(&self, area: FrameArea) -> FrameArea {
        FrameArea::touching(self.flat.cover_bbox).intersect(area)
    }

    /// Boxes that hold every sample of `area` the clip rejects; it must cut `area`.
    fn cut_boxes(&self, area: FrameArea, frame: [u32; 2]) -> Vec<FrameArea> {
        if self.inverted {
            return vec![self.touched(area)];
        }
        let texels = |boxes: &[FrameArea]| {
            let mark = [(&*self.flat, boxes)];
            clip_sync_cost(&[], mark, frame).texels
        };
        let bands = filled_cores(&self.flat, area).map(|core| area.around(core));
        let whole = vec![area];
        // Each box takes draws of its own, which only a large saving pays for.
        let worthwhile = texels(&whole) / 2;
        let cheapest = bands.min_by_key(|boxes| texels(boxes));
        cheapest
            .filter(|boxes| texels(boxes) <= worthwhile)
            .unwrap_or(whole)
    }
}

/// A clip to mark in the depth of `boxes`; one that needs float winding has a single box.
#[derive(Debug)]
pub struct ClipMark {
    pub clip: ActiveClip,
    pub boxes: Vec<FrameArea>,
}

/// What the depth buffer of a frame holds: 0.0 passes a sample and 1.0 rejects it.
#[derive(Debug)]
pub struct DepthMarks {
    /// Length of the clip stack prefix that `area` reflects.
    pub clips: usize,
    /// Where the depth is that of `clips`; `None` when that holds nowhere.
    pub area: Option<FrameArea>,
    /// The depth is 0.0 outside of these boxes.
    dirty: DirtyBoxes,
}

impl DepthMarks {
    /// State right after the whole depth was cleared to 0.0.
    pub(super) fn cleared(size: [u32; 2]) -> Self {
        Self {
            clips: 0,
            area: Some(FrameArea::full(size)),
            dirty: DirtyBoxes::default(),
        }
    }
}

impl GpuReplaySession<'_> {
    /// Part of the pixels from `min` to `max` that are still needed and that the clips' boxes leave; `None` when nothing is left.
    pub fn visible_area(&self, min: [i64; 2], max: [i64; 2]) -> DesignResult<Option<FrameArea>> {
        let (needed, scissor) = (self.needed_area(min, max)?, self.scissor()?);
        let visible = needed.map(|needed| needed.intersect(scissor));
        Ok(visible.filter(|visible| !visible.is_empty()))
    }

    /// Whether anything of `area`, which lies on the canvas, is a [`Self::visible_area`]; an unknown one may be.
    pub(in crate::raster::gpu) fn shows(&self, area: Option<FrameArea>) -> DesignResult<bool> {
        let Some(area) = area else {
            return Ok(true);
        };
        let frame = self.current_frame()?;
        let origin = frame.origin.map(i64::from);
        let ends_on_canvas = |axis: usize| {
            let end = origin[axis] + i64::from(frame.size[axis]);
            origin[axis] >= 0 && end <= i64::from(self.target_size[axis])
        };
        // Boxes are cut at the canvas, so they tell nothing of a frame that reaches beyond it.
        if !(ends_on_canvas(0) && ends_on_canvas(1)) {
            return Ok(true);
        }
        let [min, max] = [area.min, area.max]
            .map(|corner| [0, 1].map(|axis: usize| i64::from(corner[axis]) - origin[axis]));
        Ok(self.visible_area(min, max)?.is_some())
    }

    /// [`Self::visible_area`] that disregards the clips.
    pub(in crate::raster::gpu) fn needed_area(
        &self,
        min: [i64; 2],
        max: [i64; 2],
    ) -> DesignResult<Option<FrameArea>> {
        let frame = self.current_frame()?;
        let clamped = |corner: [i64; 2]| {
            [0, 1].map(|axis: usize| corner[axis].clamp(0, i64::from(frame.size[axis])) as u32)
        };
        let area = FrameArea {
            min: clamped(min),
            max: clamped(max),
        };
        let needed = area.intersect(frame.needed);
        Ok((!needed.is_empty()).then_some(needed))
    }

    fn scissor(&self) -> DesignResult<FrameArea> {
        let frame = self.current_frame()?;
        let innermost = frame.clip_stack.last();
        Ok(innermost.map_or(FrameArea::full(frame.size), |clip| clip.scissor))
    }

    /// Records the clip only; [`Self::sync_clips`] marks it if a draw ever crosses its outline.
    pub fn push_clip(&mut self, flat: Arc<FlattenedPath>, inverted: bool) -> DesignResult<()> {
        let outer = self.scissor()?;
        let scissor = if inverted {
            outer
        } else {
            outer.intersect(FrameArea::touching(flat.cover_bbox))
        };
        self.current_frame_mut()?.clip_stack.push(ActiveClip {
            flat,
            inverted,
            mesh: None,
            scissor,
            marked: false,
        });
        Ok(())
    }

    pub fn pop_clip(&mut self) -> DesignResult<()> {
        let frame = self.current_frame_mut()?;
        let Some(popped) = frame.clip_stack.pop() else {
            return Err(internal("unbalanced display list: no open clip to pop"));
        };
        let left = frame.clip_stack.len();
        if popped.marked {
            frame.marks.clips = 0;
            frame.marks.area = None;
        } else {
            // It rejects nothing in the marked area, whose depth is therefore still right.
            frame.marks.clips = frame.marks.clips.min(left);
        }
        Ok(())
    }

    /// Makes the depth in a [`Self::visible_area`] reject what the clips reject there.
    ///
    /// Returns `false` when no clip cuts the area, so that draws scissored to it need no depth test.
    pub fn sync_clips(&mut self, area: FrameArea) -> DesignResult<bool> {
        let frame = self.current_frame()?;
        let clips = frame.clip_stack.iter().enumerate();
        let cutting = clips.filter(|(_, clip)| clip.cuts(area));
        let mut pending: Vec<_> = cutting.map(|(index, _)| index).collect();
        if pending.is_empty() {
            return Ok(false);
        }
        let rebuild = !frame.marks.area.is_some_and(|valid| valid.contains(area));
        if !rebuild {
            pending.retain(|&index| index >= frame.marks.clips);
        }
        if pending.is_empty() {
            return Ok(true);
        }
        let clears = if rebuild {
            frame.marks.dirty.within(area)
        } else {
            Vec::new()
        };
        let boxes = pending.iter().map(|&index| {
            let clip = &frame.clip_stack[index];
            clip.cut_boxes(area, frame.size)
        });
        let boxes: Vec<_> = boxes.collect();
        let flats = pending
            .iter()
            .map(|&index| &*frame.clip_stack[index].flat)
            .zip(boxes.iter().map(Vec::as_slice));
        let cost = clip_sync_cost(&clears, flats, frame.size);
        // Check total work cap atomically before mutating clip state; `encode_clip_marks` charges per bounded draw.
        let mut dry = self.work.clone();
        dry.charge(cost.draws, cost.texels)?;
        for &index in &pending {
            self.upload_clip(index)?;
        }
        let frame = self.current_frame()?;
        let marks = pending.iter().zip(boxes).map(|(&index, boxes)| ClipMark {
            clip: frame.clip_stack[index].clone(),
            boxes,
        });
        let marks: Vec<_> = marks.collect();
        replay_draw::encode_clip_marks(self, &clears, &marks)?;

        let frame = self.current_frame_mut()?;
        if rebuild {
            frame.marks.dirty.drop_inside(area);
            for clip in &mut frame.clip_stack {
                clip.marked = false;
            }
        }
        for &index in &pending {
            frame.clip_stack[index].marked = true;
        }
        for area in marks.iter().flat_map(|mark| &mark.boxes) {
            frame.marks.dirty.add(*area);
        }
        frame.marks.clips = frame.clip_stack.len();
        frame.marks.area = Some(area);
        Ok(true)
    }

    fn upload_clip(&mut self, index: usize) -> DesignResult<()> {
        let clip = &self.current_frame()?.clip_stack[index];
        if clip.mesh.is_none() && !clip.flat.is_empty() {
            let flat = Arc::clone(&clip.flat);
            let mesh = self.upload_mesh(&flat)?;
            self.current_frame_mut()?.clip_stack[index].mesh = Some(mesh);
        }
        Ok(())
    }
}
