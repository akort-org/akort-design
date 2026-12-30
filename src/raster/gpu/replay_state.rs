//! Shared state of one GPU replay: target frames, lazy depth clips, work charges, uploads and submission.

use std::collections::HashMap;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use self::backdrop::Backdrop;
use self::clips::DepthMarks;
pub use self::clips::{
    ActiveClip, ClipMark, FrameArea, clip_sync_cost, fan_cost, fills_area, largest_filled_core,
    scissored_fan_cost,
};
use super::GpuWorkTracker;
use super::device::{
    BudgetedBuffer, GpuContext, GpuVramBudget, PoolTextureFormat, PooledTexture, TextureKey,
    TexturePool,
};
use super::flatten::{
    CanvasTransform, FlattenedPath, FrameFlattenTracker, Outline, WindingRoute, flatten_path,
};
use super::images::{GpuImage, GpuImageCache};
use super::pack::CompositeUniform;
use super::pipelines::{GpuPipelines, MSAA_SAMPLES};
use super::readback::ensure_healthy;
use super::replay_effects::Region;
#[cfg(not(target_arch = "wasm32"))]
use super::replay_upload::InFlight;
use super::replay_upload::{GradientTables, UploadArenas, new_encoder};
pub use super::replay_upload::{UPLOAD_CHUNK_BYTES, UploadKind, UploadSlice};
use crate::error::{DesignError, DesignResult};
use crate::ir::{BlurLook, CapabilityDiagnostic, FigmaRounding, Transform2D};
use crate::limits::{MemoryReservation, RequestMemoryBudget};
use crate::raster::display_list::{
    ExpandedStroke, PathData, PathFillRule, StrokeAlignClip, StrokeSpec,
    expand_stroke_path_for_scale,
};
use crate::raster::exact::image_levels::ImageSampling;
use crate::traits::AssetLookup;

mod backdrop;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod backdrop_tests;
mod boxes;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod clip_tests;
mod clips;

const STROKE_CACHE_CAP_BYTES: usize = 8 * 1024 * 1024;

/// Work of some passes; saturates so that an overflowing sum is still rejected by the caps.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GpuCost {
    pub draws: u64,
    pub texels: u64,
    /// Shader-weighted ops (`>= texels`) used to split Vulkan submissions and heavy single draws.
    pub submit_ops: u64,
}

impl GpuCost {
    pub const fn new(draws: u64, texels: u64) -> Self {
        Self {
            draws,
            texels,
            submit_ops: texels,
        }
    }

    pub const fn weighted(draws: u64, texels: u64, submit_ops: u64) -> Self {
        let submit_ops = if submit_ops > texels {
            submit_ops
        } else {
            texels
        };
        Self {
            draws,
            texels,
            submit_ops,
        }
    }

    pub const fn plus(self, other: Self) -> Self {
        Self {
            draws: self.draws.saturating_add(other.draws),
            texels: self.texels.saturating_add(other.texels),
            submit_ops: self.submit_ops.saturating_add(other.submit_ops),
        }
    }

    /// Cost of a hardware `LoadOp::Clear` on an MSAA frame: charges MSAA samples to work and 1x pixels to submission ops.
    pub(super) const fn clear(size: [u32; 2]) -> Self {
        let pixels = (size[0] as u64).saturating_mul(size[1] as u64);
        Self {
            draws: 1,
            texels: pixels.saturating_mul(MSAA_SAMPLES as u64),
            submit_ops: pixels,
        }
    }
}

fn msaa_samples([width, height]: [u32; 2]) -> u64 {
    (u64::from(width) * u64::from(height)).saturating_mul(u64::from(MSAA_SAMPLES))
}

/// Cost of accumulating winding outside the stencil, on top of one fan draw; `chunks` is [`FlattenedPath::winding_chunks`].
pub fn high_winding_overhead(route: WindingRoute, chunks: usize, size: [u32; 2]) -> GpuCost {
    let samples = msaa_samples(size);
    match route {
        WindingRoute::Stencil8 => GpuCost::default(),
        WindingRoute::HighWindingR16Float => GpuCost::new(0, samples),
        WindingRoute::HighWindingRg16FloatChunked => {
            let chunks = chunks.max(1) as u64;
            let doubled = chunks.saturating_mul(2);
            // Each chunk clears `single` (1) and its carry pass reads `single` + previous `total` (2),
            // plus the initial `total` clear (1).
            let passes = chunks.saturating_mul(3).saturating_add(1);
            GpuCost::new(doubled - 1, passes.saturating_mul(samples))
        }
    }
}

/// Resolution scale at which the CPU expands a stroke drawn through `canvas_ts`.
pub fn stroke_res_scale(canvas_ts: &CanvasTransform) -> f32 {
    let (sx, sy) = canvas_ts.to_skia().get_scale();
    sx.max(sy).max(1.0)
}

/// One 4x MSAA surface with its own clip stack.
#[derive(Debug)]
pub struct TargetFrame {
    color_msaa: PooledTexture,
    /// Only [`GpuReplaySession::frame_pass`] may draw here, because it alone tells the backdrop.
    color_view: wgpu::TextureView,
    /// Reads the color; wgpu refuses it as an attachment.
    samples: wgpu::TextureView,
    backdrop: Backdrop,
    pub depth_stencil: PooledTexture,
    pub depth_stencil_view: wgpu::TextureView,
    pub size: [u32; 2],
    /// Top-left pixel in root target coordinates, not relative to the parent frame.
    pub origin: [i32; 2],
    pub clip_stack: Vec<ActiveClip>,
    pub marks: DepthMarks,
    /// What it would hold if nothing cropped it, in its own pixels; effects end there and not where the frame does.
    pub(super) whole: Region,
    /// Its pixels that something still reads or shows; the others may have any value.
    pub(super) needed: FrameArea,
}

impl TargetFrame {
    /// The part of the canvas `area` that lies in the frame, in its own pixels.
    pub(super) fn own(&self, area: FrameArea) -> FrameArea {
        let at = |corner: [u32; 2]| {
            [0, 1].map(|axis: usize| {
                let at = i64::from(corner[axis]) - i64::from(self.origin[axis]);
                at.clamp(0, i64::from(self.size[axis])) as u32
            })
        };
        FrameArea {
            min: at(area.min),
            max: at(area.max),
        }
    }

    /// Drops everything but the MSAA color.
    pub(super) fn into_color(self) -> (PooledTexture, wgpu::TextureView) {
        (self.color_msaa, self.samples)
    }

    /// The MSAA color, for reading alone.
    pub(super) fn samples(&self) -> &wgpu::TextureView {
        &self.samples
    }

    fn color_attachment(&self) -> wgpu::RenderPassColorAttachment<'_> {
        color_attachment(&self.color_view, wgpu::LoadOp::Load)
    }

    /// Loads and stores both depth and stencil.
    pub fn depth_stencil_attachment(&self) -> wgpu::RenderPassDepthStencilAttachment<'_> {
        self.depth_stencil_with(wgpu::LoadOp::Load, wgpu::LoadOp::Load)
    }

    fn depth_stencil_with(
        &self,
        depth: wgpu::LoadOp<f32>,
        stencil: wgpu::LoadOp<u32>,
    ) -> wgpu::RenderPassDepthStencilAttachment<'_> {
        wgpu::RenderPassDepthStencilAttachment {
            view: &self.depth_stencil_view,
            depth_ops: Some(stored(depth)),
            stencil_ops: Some(stored(stencil)),
        }
    }
}

fn stored<V>(load: wgpu::LoadOp<V>) -> wgpu::Operations<V> {
    wgpu::Operations {
        load,
        store: wgpu::StoreOp::Store,
    }
}

fn color_attachment(
    view: &wgpu::TextureView,
    load: wgpu::LoadOp<wgpu::Color>,
) -> wgpu::RenderPassColorAttachment<'_> {
    wgpu::RenderPassColorAttachment {
        view,
        depth_slice: None,
        resolve_target: None,
        ops: stored(load),
    }
}

/// Bind groups of a fullscreen pass that reads the MSAA color of a frame.
struct MsaaReadGroups {
    params: wgpu::BindGroup,
    inputs: wgpu::BindGroup,
    _uniform: UploadSlice,
}

impl MsaaReadGroups {
    fn draw(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        pipeline: &wgpu::RenderPipeline,
        area: FrameArea,
    ) {
        let ([x, y], [width, height]) = (area.min, area.size());
        pass.set_scissor_rect(x, y, width, height);
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &self.params, &[]);
        pass.set_bind_group(1, &self.inputs, &[]);
        pass.draw(0..3, 0..1);
    }
}

/// The driver and wgpu keep the memory of every recording for the next one, about 90 KiB for each pass, so none may grow without bound.
pub(super) const MAX_RECORDED_PASSES: u32 = 512;
/// The same for draws, about 12 KiB for each, because thousands of them can share one pass.
const MAX_RECORDED_DRAWS: u64 = 4096;
/// Most weighted texel ops recorded in one GPU submission, keeping every job far below the kernel ring timeout on integrated GPUs.
pub(in crate::raster::gpu) const MAX_SUBMIT_TEXEL_OPS: u64 = 200_000_000;
/// Recorded passes worth handing to an otherwise idle GPU, because `finish` encodes them on the CPU and would delay the whole frame.
#[cfg(not(target_arch = "wasm32"))]
pub(super) const EARLY_SUBMIT_PASSES: u32 = 24;
/// Browsers encode in their GPU process, so only the caps split a recording there.
#[cfg(target_arch = "wasm32")]
pub(super) const EARLY_SUBMIT_PASSES: u32 = MAX_RECORDED_PASSES;
/// Most weighted texel ops encoded in a single draw before splitting it into disjoint scissored strips.
pub(in crate::raster::gpu) const MAX_DRAW_TEXEL_OPS: u64 = MAX_SUBMIT_TEXEL_OPS / 2;

/// Splits `area` into horizontal strips of height a multiple of `row_step` (`>= 1`) so each strip stays within `max_ops`.
pub(in crate::raster::gpu) fn strip_areas(
    area: FrameArea,
    ops_per_row: u64,
    max_ops: u64,
    row_step: u32,
) -> impl Iterator<Item = FrameArea> {
    let height = area.size()[1];
    let step = row_step.max(1);
    let strip_h = if ops_per_row == 0 || height == 0 {
        height.max(1)
    } else {
        let raw = (max_ops / ops_per_row).clamp(1, u64::from(height)) as u32;
        if raw >= height {
            height
        } else {
            (raw / step).max(1).saturating_mul(step).min(height)
        }
    };
    (area.min[1]..area.max[1])
        .step_by(strip_h as usize)
        .map(move |y0| FrameArea {
            min: [area.min[0], y0],
            max: [area.max[0], y0.saturating_add(strip_h).min(area.max[1])],
        })
}

/// What a recording or some submissions hold, in the units of the caps on one submission.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct RecordedLoad {
    /// Passes and copies, or a few more.
    pub(super) passes: u32,
    pub(super) draws: u64,
    /// Weighted texel ops.
    pub(super) texels: u64,
}

impl RecordedLoad {
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn plus(self, other: Self) -> Self {
        Self {
            passes: self.passes.saturating_add(other.passes),
            draws: self.draws.saturating_add(other.draws),
            texels: self.texels.saturating_add(other.texels),
        }
    }

    /// Whether one submission has reached the most it may hold.
    pub(super) fn is_full(self) -> bool {
        self.passes >= MAX_RECORDED_PASSES
            || self.draws >= MAX_RECORDED_DRAWS
            || self.texels >= MAX_SUBMIT_TEXEL_OPS
    }
}

/// Encoder that keeps one render pass open for successive draws into the current frame.
///
/// Any other use goes through `DerefMut`, which ends that pass, so commands stay in order.
#[derive(Debug)]
pub struct FrameEncoder {
    // Declared first, because a pass must end before its encoder is dropped.
    frame_pass: Option<wgpu::RenderPass<'static>>,
    commands: wgpu::CommandEncoder,
    /// Recorded or charged since the last submission.
    load: RecordedLoad,
}

impl FrameEncoder {
    fn new(commands: wgpu::CommandEncoder) -> Self {
        Self {
            frame_pass: None,
            commands,
            load: RecordedLoad::default(),
        }
    }

    fn end_frame_pass(&mut self) {
        self.frame_pass = None;
    }

    /// Hands out what was recorded and its load, and starts over with `next`.
    pub(super) fn replaced(
        &mut self,
        next: wgpu::CommandEncoder,
    ) -> (wgpu::CommandEncoder, RecordedLoad) {
        self.end_frame_pass();
        let commands = std::mem::replace(&mut self.commands, next);
        (commands, std::mem::take(&mut self.load))
    }

    /// Whether so much is recorded that it had better be submitted.
    pub(super) fn is_worth_submitting(&self) -> bool {
        self.load.is_full() || self.load.passes >= EARLY_SUBMIT_PASSES
    }

    /// Whether adding `incoming_texels` would push a non-empty recording past the per-submission bound.
    pub(super) fn would_overflow(&self, incoming_texels: u64) -> bool {
        self.load.is_full()
            || (self.load.texels > 0
                && self.load.texels.saturating_add(incoming_texels) > MAX_SUBMIT_TEXEL_OPS)
    }

    fn frame_pass(&mut self, frame: &TargetFrame) -> &mut wgpu::RenderPass<'static> {
        self.frame_pass.get_or_insert_with(|| {
            self.load.passes += 1;
            let ts = super::pass_timer::next("frame");
            let pass = self
                .commands
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("frame"),
                    color_attachments: &[Some(frame.color_attachment())],
                    depth_stencil_attachment: Some(frame.depth_stencil_attachment()),
                    timestamp_writes: ts.writes(),
                    ..Default::default()
                });
            pass.forget_lifetime()
        })
    }
}

impl Deref for FrameEncoder {
    type Target = wgpu::CommandEncoder;

    fn deref(&self) -> &Self::Target {
        &self.commands
    }
}

impl DerefMut for FrameEncoder {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.end_frame_pass();
        self.load.passes += 1;
        &mut self.commands
    }
}

/// Budget-charged outline of one stroke, still in node-local coordinates.
#[derive(Debug)]
pub struct CachedStroke {
    pub stroke_path: PathData,
    pub fill_rule: PathFillRule,
    /// Clip against the base path: `Some(false)` keeps its inside, `Some(true)` its outside.
    pub align_clip_inverted: Option<bool>,
    /// Always filled non-zero and never subject to the align clip.
    pub arrow_caps_path: Option<PathData>,
    _res: MemoryReservation,
}

#[derive(Debug, Default)]
pub(super) struct StrokeCache {
    pub(super) entries: HashMap<(usize, u32), Option<Arc<CachedStroke>>>,
    bytes: usize,
}

pub(super) fn internal(message: impl Into<String>) -> DesignError {
    DesignError::Internal(format!("GPU replay: {}", message.into()))
}

/// A clear value that every adapter stores as these premultiplied bytes.
pub(super) fn clear_color(bytes: [u8; 4]) -> wgpu::Color {
    let [r, g, b, a] = bytes.map(|byte| f64::from(byte) / 255.0);
    wgpu::Color { r, g, b, a }
}

fn no_open_frame() -> DesignError {
    internal("no target frame is open")
}

pub struct GpuReplayInputs<'a> {
    pub ctx: &'a GpuContext,
    pub pipes: &'a GpuPipelines,
    /// The budget `ctx`, `pool` and `images` charge, that is `ctx.vram_budget()`.
    pub vram: &'a GpuVramBudget,
    pub pool: &'a mut TexturePool,
    pub images: &'a mut GpuImageCache,
    pub assets: &'a dyn AssetLookup,
    pub budget: &'a RequestMemoryBudget,
    pub diagnostics: &'a mut Vec<CapabilityDiagnostic>,
    pub viewport_ts: Transform2D,
    pub eff_scale: f32,
    pub target_size: [u32; 2],
    pub rounding: FigmaRounding,
}

/// State shared by every replay lane; dropping it without [`Self::finish`] discards the open commands.
pub struct GpuReplaySession<'a> {
    pub ctx: &'a GpuContext,
    pub pipes: &'a GpuPipelines,
    pub vram: &'a GpuVramBudget,
    pub pool: &'a mut TexturePool,
    pub images: &'a mut GpuImageCache,
    pub assets: &'a dyn AssetLookup,
    pub budget: &'a RequestMemoryBudget,
    pub work: GpuWorkTracker,
    pub flatten_tracker: FrameFlattenTracker,
    pub diagnostics: &'a mut Vec<CapabilityDiagnostic>,
    pub viewport_ts: Transform2D,
    pub eff_scale: f32,
    pub target_size: [u32; 2],
    /// Bytes above which idle textures leave the pool before it gets a new one.
    pub(super) pool_limit: u64,
    pub(super) rounding: FigmaRounding,
    pub(super) look: BlurLook,
    pub(super) sampling: ImageSampling,
    /// Supersampling factor of the active canvas (`2` for 2x2 supersampling, `1` for 1x).
    pub(super) supersample: u32,
    /// Current nesting depth of active `TEXTURE` (`GRAIN`) source renders.
    pub(super) texture_depth: usize,
    /// Where the origin of the scene lies on the page; `None` in a picture of its own.
    pub(super) page_origin: Option<[f32; 2]>,
    /// Any allocating method may submit and replace it, so never cache it across calls.
    pub encoder: FrameEncoder,
    pub target_stack: Vec<TargetFrame>,
    pub(super) retained_buffers: Vec<Arc<BudgetedBuffer>>,
    pub(super) retained_host_res: Vec<MemoryReservation>,
    pub(super) retained_images: Vec<Arc<GpuImage>>,
    pub(super) stroke_cache: StrokeCache,
    pub(super) gradient_tables: GradientTables,
    pub(super) arenas: UploadArenas,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) in_flight: InFlight,
}

impl<'a> GpuReplaySession<'a> {
    /// Starts without a target frame; the dispatcher pushes the root one.
    pub fn new(inputs: GpuReplayInputs<'a>) -> DesignResult<Self> {
        ensure_healthy(inputs.ctx)?;
        inputs.pool.begin_recording();
        Ok(Self {
            encoder: FrameEncoder::new(new_encoder(inputs.ctx)),
            ctx: inputs.ctx,
            pipes: inputs.pipes,
            vram: inputs.vram,
            pool: inputs.pool,
            images: inputs.images,
            assets: inputs.assets,
            budget: inputs.budget,
            work: GpuWorkTracker::default(),
            flatten_tracker: FrameFlattenTracker::default(),
            diagnostics: inputs.diagnostics,
            viewport_ts: inputs.viewport_ts,
            eff_scale: inputs.eff_scale,
            target_size: inputs.target_size,
            pool_limit: inputs.vram.limit_bytes(),
            rounding: inputs.rounding,
            look: BlurLook::DEFAULT,
            sampling: ImageSampling::Nearest,
            supersample: 1,
            texture_depth: 0,
            page_origin: None,
            target_stack: Vec::new(),
            retained_buffers: Vec::new(),
            retained_host_res: Vec::new(),
            retained_images: Vec::new(),
            stroke_cache: StrokeCache::default(),
            gradient_tables: GradientTables::default(),
            arenas: UploadArenas::default(),
            #[cfg(not(target_arch = "wasm32"))]
            in_flight: InFlight::default(),
        })
    }

    pub fn current_frame(&self) -> DesignResult<&TargetFrame> {
        self.target_stack.last().ok_or_else(no_open_frame)
    }

    pub fn current_frame_mut(&mut self) -> DesignResult<&mut TargetFrame> {
        self.target_stack.last_mut().ok_or_else(no_open_frame)
    }

    /// Opens a frame cleared to the premultiplied `clear`, with no clips and zero stencil.
    pub fn push_target_frame(
        &mut self,
        size: [u32; 2],
        origin: [i32; 2],
        clear: wgpu::Color,
    ) -> DesignResult<()> {
        use wgpu::TextureUsages as Usage;

        self.charge(GpuCost::clear(size))?;
        let color_msaa = self.acquire_frame_color(size)?;
        let depth_stencil = self.acquire_texture(TextureKey {
            width: size[0],
            height: size[1],
            format: PoolTextureFormat::Depth24PlusStencil8,
            sample_count: MSAA_SAMPLES,
            usage: Usage::RENDER_ATTACHMENT,
        })?;
        let view = |target: &PooledTexture| target.texture().create_view(&Default::default());
        let samples = wgpu::TextureViewDescriptor {
            usage: Some(Usage::TEXTURE_BINDING),
            ..Default::default()
        };
        let frame = TargetFrame {
            color_view: view(&color_msaa),
            samples: color_msaa.texture().create_view(&samples),
            backdrop: Backdrop::cleared(clear),
            depth_stencil_view: view(&depth_stencil),
            color_msaa,
            depth_stencil,
            size,
            origin,
            clip_stack: Vec::new(),
            marks: DepthMarks::cleared(size),
            whole: Region::full(size),
            needed: FrameArea::full(size),
        };
        let clear = wgpu::LoadOp::Clear(clear);
        let ts = super::pass_timer::next("frame-clear");
        self.encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("frame-clear"),
            color_attachments: &[Some(color_attachment(&frame.color_view, clear))],
            depth_stencil_attachment: Some(
                frame.depth_stencil_with(wgpu::LoadOp::Clear(0.0), wgpu::LoadOp::Clear(0)),
            ),
            timestamp_writes: ts.writes(),
            ..Default::default()
        });
        self.target_stack.push(frame);
        Ok(())
    }

    /// The kind of texture that holds the samples of a frame, so that the pool can exchange them.
    pub(super) fn acquire_frame_color(
        &mut self,
        [width, height]: [u32; 2],
    ) -> DesignResult<PooledTexture> {
        use wgpu::TextureUsages as Usage;

        self.acquire_texture(TextureKey {
            width,
            height,
            format: PoolTextureFormat::Rgba8Unorm,
            sample_count: MSAA_SAMPLES,
            usage: Usage::RENDER_ATTACHMENT | Usage::TEXTURE_BINDING | Usage::COPY_SRC,
        })
    }

    /// Closes the current frame; its textures return to the pool once the caller drops it.
    pub fn pop_target_frame(&mut self) -> DesignResult<TargetFrame> {
        let open_clips = self.current_frame()?.clip_stack.len();
        if open_clips > 0 {
            return Err(internal(format!(
                "unbalanced display list: frame closed with {open_clips} open clips"
            )));
        }
        // The next draw belongs to the frame below.
        self.encoder.end_frame_pass();
        self.target_stack.pop().ok_or_else(no_open_frame)
    }

    /// Pass that changes only `area` of the current frame's color, depth and stencil.
    ///
    /// It may already hold earlier draws, so set every pipeline, bind group and buffer again.
    pub fn frame_pass(&mut self, area: FrameArea) -> DesignResult<&mut wgpu::RenderPass<'static>> {
        self.current_frame_mut()?.backdrop.drawn(area);
        self.colorless_pass(area)
    }

    /// [`Self::frame_pass`] for pipelines that write no color, whose draws leave the backdrop as it is.
    pub(super) fn colorless_pass(
        &mut self,
        area: FrameArea,
    ) -> DesignResult<&mut wgpu::RenderPass<'static>> {
        let frame = self.target_stack.last().ok_or_else(no_open_frame)?;
        let pass = self.encoder.frame_pass(frame);
        let ([x, y], [width, height]) = (area.min, area.size());
        pass.set_scissor_rect(x, y, width, height);
        Ok(pass)
    }

    /// Where `scene_ts` puts a shape on the canvas and in the current frame.
    pub fn canvas_ts(&self, scene_ts: Transform2D) -> DesignResult<CanvasTransform> {
        self.canvas_ts_anchored(scene_ts, None)
    }

    /// Like [`Self::canvas_ts`], anchoring f32 page rounding at `anchor` for Boolean operands.
    pub fn canvas_ts_anchored(
        &self,
        scene_ts: Transform2D,
        anchor: Option<[f32; 2]>,
    ) -> DesignResult<CanvasTransform> {
        let origin = self.current_frame()?.origin;
        let canvas_ts = CanvasTransform::new(self.viewport_ts, scene_ts, origin);
        Ok(canvas_ts.on_page_anchored(self.viewport_ts, self.page_origin, anchor))
    }

    /// Flattens `path` for the current frame, charging the host budget and the vertex caps.
    pub fn flatten<'p>(
        &mut self,
        path: impl Into<Outline<'p>>,
        rule: PathFillRule,
        canvas_ts: &CanvasTransform,
    ) -> DesignResult<FlattenedPath> {
        let size = self.current_frame()?.size;
        self.flatten_in(path, rule, canvas_ts, size)
    }

    /// [`Self::flatten`] for a frame of `size` that `canvas_ts` knows.
    pub(super) fn flatten_in<'p>(
        &mut self,
        path: impl Into<Outline<'p>>,
        rule: PathFillRule,
        canvas_ts: &CanvasTransform,
        size: [u32; 2],
    ) -> DesignResult<FlattenedPath> {
        let path = path.into();
        self.with_reclaim(|s| {
            flatten_path(
                path,
                rule,
                canvas_ts,
                size,
                s.budget,
                &mut s.flatten_tracker,
            )
        })
    }

    /// Charges both counters or neither; rejects any single charge above `MAX_SUBMIT_TEXEL_OPS` and submits earlier recorded work if adding `cost` would exceed the per-submission bound.
    pub fn charge(&mut self, cost: GpuCost) -> DesignResult<()> {
        if cost.submit_ops > MAX_SUBMIT_TEXEL_OPS {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_SUBMIT_TEXEL_OPS",
                actual: cost.submit_ops,
                max: MAX_SUBMIT_TEXEL_OPS,
            });
        }
        self.work.charge(cost.draws, cost.texels)?;
        self.submit_before(cost.submit_ops)?;
        let load = &mut self.encoder.load;
        load.draws = load.draws.saturating_add(cost.draws);
        load.texels = load.texels.saturating_add(cost.submit_ops);
        Ok(())
    }

    /// Charges a fan with `extra_draws` more draws over its cover; an empty path costs nothing.
    pub fn charge_flattened_draw(
        &mut self,
        flat: &FlattenedPath,
        extra_draws: u64,
    ) -> DesignResult<()> {
        if flat.is_empty() {
            return Ok(());
        }
        let size = self.current_frame()?.size;
        self.charge(fan_cost(flat, size).plus(GpuCost::new(extra_draws, 0)))
    }

    pub fn charge_post_pass(&mut self, roi_w: u32, roi_h: u32, taps: u32) -> DesignResult<()> {
        let texels = (u64::from(roi_w) * u64::from(roi_h)).saturating_mul(u64::from(taps));
        self.charge(GpuCost::new(1, texels))
    }

    /// Binds the current frame's MSAA color as the only real input of a `composite.wgsl` pass.
    fn msaa_read_groups(
        &mut self,
        label: &str,
        uniform: CompositeUniform,
    ) -> DesignResult<MsaaReadGroups> {
        let kind = UploadKind::Uniform;
        let align = self.default_alignment(kind);
        let uniform = self.upload_records(kind, align, CompositeUniform::SIZE, |writer| {
            uniform.write(writer)
        })?;
        let frame = self.target_stack.last().ok_or_else(no_open_frame)?;
        let (layouts, dummies) = (&self.pipes.layouts, &self.pipes.dummies);
        let unused = wgpu::BindingResource::TextureView(&dummies.dummy_rgba_1x);
        let bind = |layout, resources: &[wgpu::BindingResource<'_>]| {
            let entries: Vec<_> = (0..)
                .zip(resources)
                .map(|(binding, resource)| wgpu::BindGroupEntry {
                    binding,
                    resource: resource.clone(),
                })
                .collect();
            let device = &self.ctx.device;
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some(label),
                layout,
                entries: &entries,
            })
        };
        let params = bind(&layouts.composite_bg0_bgl, &[uniform.binding()]);
        let inputs = bind(
            &layouts.composite_bg1_bgl,
            &[
                unused.clone(),
                unused,
                wgpu::BindingResource::TextureView(&frame.samples),
                wgpu::BindingResource::Sampler(&self.pipes.linear_clamp_sampler),
            ],
        );
        Ok(MsaaReadGroups {
            params,
            inputs,
            _uniform: uniform,
        })
    }

    fn acquire_msaa(&mut self, format: PoolTextureFormat) -> DesignResult<PooledTexture> {
        let [width, height] = self.current_frame()?.size;
        self.acquire_texture(TextureKey {
            width,
            height,
            format,
            sample_count: MSAA_SAMPLES,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        })
    }

    /// The texture holds stale contents, so its first pass must clear or overwrite all of it.
    pub fn acquire_texture(&mut self, key: TextureKey) -> DesignResult<PooledTexture> {
        // The pool evicts only what the GPU is done with, so what this frame returned must retire first.
        if !self.pool.make_room(&key, self.pool_limit) {
            self.settle()?;
            self.pool.make_room(&key, self.pool_limit);
        }
        self.with_reclaim(|s| s.pool.acquire(key))
    }

    /// Every 1x target shares one usage, so that the pool can exchange them.
    pub fn acquire_1x(
        &mut self,
        format: PoolTextureFormat,
        [width, height]: [u32; 2],
    ) -> DesignResult<PooledTexture> {
        use wgpu::TextureUsages as Usage;

        let sampled = Usage::RENDER_ATTACHMENT | Usage::TEXTURE_BINDING;
        self.acquire_texture(TextureKey {
            width,
            height,
            format,
            sample_count: 1,
            usage: sampled | Usage::COPY_SRC | Usage::COPY_DST,
        })
    }

    /// Expands the stroke of command `cmd_idx`; `None` when it has no outline.
    pub fn expanded_stroke(
        &mut self,
        cmd_idx: usize,
        base: &PathData,
        node_size: [f32; 2],
        stroke: &StrokeSpec,
        res_scale: f32,
    ) -> DesignResult<Option<Arc<CachedStroke>>> {
        let key = (cmd_idx, res_scale.to_bits());
        if let Some(hit) = self.stroke_cache.entries.get(&key) {
            return Ok(hit.clone());
        }
        let (expanded, bytes, res) = self.with_reclaim(|s| {
            let expanded =
                expand_stroke_path_for_scale(base, node_size, stroke, res_scale, s.budget)?;
            let bytes = expanded.as_ref().map_or(0, ExpandedStroke::estimated_bytes);
            Ok((expanded, bytes, s.budget.try_reserve(bytes)?))
        })?;
        let entry = expanded.map(|expanded| {
            Arc::new(CachedStroke {
                stroke_path: expanded.stroke_path,
                fill_rule: expanded.fill_rule,
                align_clip_inverted: match expanded.align_clip {
                    StrokeAlignClip::None => None,
                    StrokeAlignClip::Inside => Some(false),
                    StrokeAlignClip::Outside => Some(true),
                },
                arrow_caps_path: expanded.arrow_caps_path,
                _res: res,
            })
        });
        if bytes <= STROKE_CACHE_CAP_BYTES {
            if self.stroke_cache.bytes.saturating_add(bytes) > STROKE_CACHE_CAP_BYTES {
                self.stroke_cache = StrokeCache::default();
            }
            self.stroke_cache.entries.insert(key, entry.clone());
            self.stroke_cache.bytes += bytes;
        }
        Ok(entry)
    }
}
