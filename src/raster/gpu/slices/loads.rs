//! What a display list costs before it is drawn: the memory of the frames that are open together, and the work of its large blurs.

use super::super::device::PoolTextureFormat;
use super::super::layer_bounds::LayerBounds;
use super::super::pipelines::MSAA_SAMPLES;
use super::super::replay_effects::blur_reach;
use super::super::replay_state::FrameArea;
use super::SlicePlan;
use super::canvas::{Canvas, clip_box, grown, overlap, texels};
use crate::error::DesignResult;
use crate::ir::{BlendMode, MaskKind, Transform2D};
use crate::limits::{MemoryReservation, RequestMemoryBudget};
use crate::raster::display_list::{BgBlurSpec, DisplayList, PaintCmd};
use crate::raster::effects::clamp_effect_sigma;

fn blends(mode: BlendMode) -> bool {
    !matches!(mode, BlendMode::Normal | BlendMode::PassThrough)
}

/// How many large blurs `cmd` may draw, or the command that closes its layer.
fn most_blurs(cmd: &PaintCmd) -> usize {
    match cmd {
        PaintCmd::PushIsolatedLayer { bg_blurs, .. } => 1 + bg_blurs.len(),
        PaintCmd::BackgroundBlur { .. }
        | PaintCmd::DropShadow { .. }
        | PaintCmd::InnerShadow { .. } => 1,
        _ => 0,
    }
}

/// Whether `cmd` copies the samples of its frame before it draws.
fn reads_backdrop(cmd: &PaintCmd) -> bool {
    match cmd {
        PaintCmd::FillPath { blend_mode, .. }
        | PaintCmd::StrokePath { blend_mode, .. }
        | PaintCmd::FillBoolean { blend_mode, .. }
        | PaintCmd::StrokeBoolean { blend_mode, .. }
        | PaintCmd::DrawInlineImage { blend_mode, .. }
        | PaintCmd::DropShadow { blend_mode, .. }
        | PaintCmd::InnerShadow { blend_mode, .. } => blends(*blend_mode),
        PaintCmd::BackgroundBlur { .. } => true,
        _ => false,
    }
}

/// Bytes per texel of the samples and the depth-stencil of a frame, and of its copy when a draw reads it.
fn frame_bytes(reads: bool) -> u64 {
    let color = PoolTextureFormat::Rgba8Unorm.bytes_per_sample();
    let depth = PoolTextureFormat::Depth24PlusStencil8.bytes_per_sample();
    let copy = if reads { color } else { 0 };
    (color + depth + copy) * u64::from(MSAA_SAMPLES)
}

/// Bytes of the finished pixels behind so many canvas texels of a 2x frame.
pub(super) fn output_bytes(canvas_texels: u64) -> u64 {
    canvas_texels / 4 * PoolTextureFormat::Rgba8Unorm.bytes_per_sample()
}

/// Bytes of a whole 2x frame without layers, which every way of drawing it at once needs.
pub(in crate::raster::gpu) fn bare_frame_bytes(size: [u32; 2]) -> u64 {
    let texels = texels(FrameArea::full(size));
    texels
        .saturating_mul(frame_bytes(false))
        .saturating_add(output_bytes(texels))
}

/// An upper bound of [`FrameLoads::peak`] over the whole canvas that needs nothing but the nesting of the layers.
pub(in crate::raster::gpu) fn whole_frame_bound(dl: &DisplayList, size: [u32; 2]) -> u64 {
    let (mut open, mut deepest) = (1_u64, 1_u64);
    for cmd in &dl.commands {
        if opens_layer(cmd) {
            open += 1;
            deepest = deepest.max(open);
        } else if closes_layer(cmd) {
            open = open.saturating_sub(1);
        }
    }
    let texels = texels(FrameArea::full(size));
    texels
        .saturating_mul(frame_bytes(true).saturating_mul(deepest))
        .saturating_add(output_bytes(texels))
}

fn opens_layer(cmd: &PaintCmd) -> bool {
    matches!(
        cmd,
        PaintCmd::PushIsolatedLayer { .. }
            | PaintCmd::PushPassThroughLayer { .. }
            | PaintCmd::PushMaskGroup { .. }
    )
}

fn closes_layer(cmd: &PaintCmd) -> bool {
    matches!(
        cmd,
        PaintCmd::PopIsolatedLayer | PaintCmd::PopPassThroughLayer | PaintCmd::PopMaskGroup
    )
}

/// A blur that can be exact or a pyramid.
#[derive(Debug, Clone, Copy)]
struct LargeBlur {
    /// The command that draws it.
    command: usize,
    area: FrameArea,
    /// Texels by which its region may leave the frame it is drawn in.
    beyond: u32,
    taps: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Load {
    Open { area: FrameArea, reads: bool },
    Close,
}

/// A frame that is open at some point of the walk over a list.
struct OpenFrame {
    area: FrameArea,
    /// Its `Load::Open`; the root has none.
    load: Option<usize>,
    /// What each open clip leaves of `area`, innermost last.
    scissors: Vec<FrameArea>,
    /// Whether closing it reads what is below.
    reads_below: bool,
    /// Whether it is under a vector mask, which is a clip of the frame below.
    masked_by_clip: bool,
    /// What closing it blurs, still without the command that does.
    blurs: Vec<LargeBlur>,
}

impl OpenFrame {
    fn over(area: FrameArea) -> Self {
        Self {
            area,
            load: None,
            scissors: Vec::new(),
            reads_below: false,
            masked_by_clip: false,
            blurs: Vec::new(),
        }
    }

    fn visible(&self) -> FrameArea {
        self.scissors.last().copied().unwrap_or(self.area)
    }

    /// The part of `region` that a layer in this frame keeps, as `crop_to_visible` finds it during the replay.
    fn cropped(&self, region: FrameArea, reach: Option<u32>) -> FrameArea {
        let region = overlap(region, self.area);
        let Some(reach) = reach else {
            return region;
        };
        let seen = overlap(region, self.visible());
        if seen.is_empty() {
            return seen;
        }
        overlap(region, grown(seen, reach))
    }
}

/// Where on the canvas the frames of a list lie, in the order in which they open and close; stays charged until drop.
#[derive(Debug)]
pub(in crate::raster::gpu) struct FrameLoads {
    root_reads: bool,
    loads: Vec<Load>,
    /// In the order of their commands.
    blurs: Vec<LargeBlur>,
    _reservation: MemoryReservation,
}

impl FrameLoads {
    pub(in crate::raster::gpu) fn derive(
        dl: &DisplayList,
        canvas: &Canvas,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<Self> {
        let (viewport, eff_scale) = (canvas.viewport_ts, canvas.eff_scale);
        let bounds = LayerBounds::derive(dl, viewport, eff_scale, canvas.size, budget)?;
        let layers = dl.commands.iter().filter(|cmd| opens_layer(cmd)).count();
        let (count, blurs) = (
            2 * layers,
            dl.commands.iter().map(most_blurs).sum::<usize>(),
        );
        let blur_bytes = size_of::<LargeBlur>() + size_of::<usize>();
        let bytes = count * size_of::<Load>() + blurs * blur_bytes;
        let reservation = budget.try_reserve(bytes)?;
        let mut found = Self {
            root_reads: false,
            loads: Vec::with_capacity(count),
            blurs: Vec::with_capacity(blurs),
            _reservation: reservation,
        };
        let mut frames = vec![OpenFrame::over(FrameArea::full(canvas.size))];
        for (command, cmd) in dl.commands.iter().enumerate() {
            found.step(dl, canvas, &bounds, &mut frames, (command, cmd));
        }
        Ok(found)
    }

    /// Unbalanced lists are left for the replay to reject.
    fn step(
        &mut self,
        dl: &DisplayList,
        canvas: &Canvas,
        bounds: &LayerBounds,
        frames: &mut Vec<OpenFrame>,
        (command, cmd): (usize, &PaintCmd),
    ) {
        let Some(frame) = frames.last_mut() else {
            return;
        };
        if closes_layer(cmd) {
            if frames.len() > 1
                && let Some(closed) = frames.pop()
            {
                self.loads.push(Load::Close);
                let blurs = closed.blurs.into_iter();
                self.blurs
                    .extend(blurs.map(|blur| LargeBlur { command, ..blur }));
                if closed.reads_below {
                    self.mark_reading(frames);
                }
                if let Some(parent) = frames.last_mut().filter(|_| closed.masked_by_clip) {
                    parent.scissors.pop();
                }
            }
            return;
        }
        let sigma_reach = |radius| blur_reach(clamp_effect_sigma(radius, canvas.eff_scale));
        let identity = Transform2D::identity();
        let whole = FrameArea::full(canvas.size);
        let mut opened = OpenFrame::over(whole);
        let large = |radius, area, beyond| {
            canvas.large_blur(radius).map(|taps| LargeBlur {
                command,
                area,
                beyond,
                taps,
            })
        };
        let glass = |frame: &OpenFrame, spec: &BgBlurSpec| {
            let shape = clip_box(dl, canvas, Some((spec.path, spec.transform)));
            large(spec.radius, overlap(shape, frame.area), 0)
        };
        match cmd {
            PaintCmd::PushClip {
                path,
                transform,
                inverted,
                ..
            } => {
                let clip = clip_box(dl, canvas, Some((*path, *transform)));
                let clip = if *inverted { whole } else { clip };
                frame.scissors.push(overlap(frame.visible(), clip));
                return;
            }
            PaintCmd::PopClip => {
                frame.scissors.pop();
                return;
            }
            PaintCmd::PushIsolatedLayer {
                blend_mode,
                layer_blur_radius,
                bg_blurs,
                bounds_hint,
                ..
            } => {
                opened.reads_below = blends(*blend_mode) || !bg_blurs.is_empty();
                // A layer over background blurs takes the whole frame.
                opened.area = if bg_blurs.is_empty() {
                    let pad = 2 + sigma_reach(layer_blur_radius.unwrap_or(0.0));
                    let hint = bounds_hint.or_else(|| bounds.get(command));
                    let region = hint.map_or(whole, |hint| canvas.touched(identity, hint, pad));
                    frame.cropped(region, bounds.reach(command))
                } else {
                    frame.area
                };
                opened
                    .blurs
                    .extend(large(layer_blur_radius.unwrap_or(0.0), opened.area, 0));
                opened
                    .blurs
                    .extend(bg_blurs.iter().filter_map(|spec| glass(frame, spec)));
            }
            PaintCmd::PushPassThroughLayer {
                layer_blur_radius,
                max_bg_blur_radius,
                roi_scene_bounds,
                ..
            } => {
                let own = sigma_reach(layer_blur_radius.unwrap_or(0.0));
                let pad = 4 + own.max(sigma_reach(*max_bg_blur_radius));
                let region =
                    roi_scene_bounds.map_or(whole, |roi| canvas.touched(identity, roi, pad));
                opened.area = frame.cropped(region, bounds.reach(command));
            }
            PaintCmd::PushMaskGroup { kind, vector_mask } => {
                if *kind == MaskKind::Vector {
                    let mask = vector_mask.map(|(path, _, transform)| (path, transform));
                    let clip = clip_box(dl, canvas, mask);
                    frame.scissors.push(overlap(frame.visible(), clip));
                    opened.masked_by_clip = true;
                }
                opened.area = frame.cropped(whole, bounds.reach(command));
            }
            _ => {
                if let PaintCmd::BackgroundBlur { spec, .. } = cmd {
                    self.blurs.extend(glass(frame, spec));
                } else if let Some((radius, area)) = canvas.raster_shadow(dl, cmd) {
                    let sees_outside = matches!(cmd, PaintCmd::InnerShadow { .. });
                    let beyond = if sees_outside {
                        sigma_reach(radius) + 1
                    } else {
                        0
                    };
                    let area = overlap(area, frame.area);
                    self.blurs.extend(large(radius, area, beyond));
                }
                if reads_backdrop(cmd) {
                    self.mark_reading(frames);
                }
                return;
            }
        }
        opened.load = Some(self.loads.len());
        self.loads.push(Load::Open {
            area: opened.area,
            reads: false,
        });
        frames.push(opened);
    }

    fn mark_reading(&mut self, frames: &[OpenFrame]) {
        let Some(load) = frames.last().and_then(|frame| frame.load) else {
            self.root_reads = true;
            return;
        };
        if let Some(Load::Open { reads, .. }) = self.loads.get_mut(load) {
            *reads = true;
        }
    }

    /// The commands, earlier ones being served first, whose large blurs no longer fit into `usable` texel operations over all slices of `plan`.
    pub(in crate::raster::gpu) fn pyramids(&self, plan: &SlicePlan, usable: u64) -> Vec<usize> {
        let cost = |blur: &LargeBlur| {
            let areas = plan.windows().map(|window| {
                let seen = grown(window, blur.beyond);
                texels(overlap(blur.area, seen))
            });
            areas.sum::<u64>().saturating_mul(2 * blur.taps)
        };
        let (mut spent, mut pyramids) = (0_u64, Vec::new());
        for blurs in self.blurs.chunk_by(|a, b| a.command == b.command) {
            let with = blurs.iter().map(cost).fold(spent, u64::saturating_add);
            if with <= usable {
                spent = with;
            } else {
                pyramids.extend(blurs.first().map(|blur| blur.command));
            }
        }
        pyramids
    }

    /// Bytes of all frames that are open at the same time, at most, when only `window` of the canvas is drawn.
    pub(in crate::raster::gpu) fn peak(&self, window: FrameArea) -> u64 {
        let mut total = texels(window).saturating_mul(frame_bytes(self.root_reads));
        let (mut most, mut open) = (total, Vec::new());
        for load in &self.loads {
            match *load {
                Load::Open { area, reads } => {
                    let bytes = texels(overlap(area, window)).saturating_mul(frame_bytes(reads));
                    total = total.saturating_add(bytes);
                    most = most.max(total);
                    open.push(bytes);
                }
                Load::Close => total = total.saturating_sub(open.pop().unwrap_or(0)),
            }
        }
        most
    }
}
