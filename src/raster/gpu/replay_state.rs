//! Shared state of one GPU replay: target frames, lazy depth clips, work charges, uploads and submission.

use std::collections::HashMap;
use std::sync::Arc;

use super::device::{
    BudgetedBuffer, GpuContext, GpuVramBudget, PoolTextureFormat, PooledTexture, TextureKey,
    TexturePool,
};
use super::flatten::{
    FlattenedPath, FrameFlattenTracker, RG16_FLOAT_CHUNK_TRIANGLES, WindingRoute, flatten_path,
};
use super::images::{GpuImage, GpuImageCache};
use super::pack::{COMPOSITE_MODE_PRESENT, CompositeUniform};
use super::pipelines::{GpuPipelines, MSAA_SAMPLES};
use super::readback::ensure_healthy;
pub use super::replay_upload::{UPLOAD_CHUNK_BYTES, UploadKind, UploadSlice};
use super::replay_upload::{UploadArenas, new_encoder};
use super::{GpuWorkTracker, replay_draw};
use crate::error::{DesignError, DesignResult};
use crate::ir::{BlendMode, CapabilityDiagnostic, Transform2D};
use crate::limits::{MemoryReservation, RequestMemoryBudget};
use crate::raster::display_list::{
    ExpandedStroke, PathData, PathFillRule, StrokeAlignClip, StrokeSpec,
    expand_stroke_path_for_scale,
};
use crate::raster::transform2d_to_skia;
use crate::raster::transforms::skia_to_transform2d;
use crate::traits::AssetLookup;

const STROKE_CACHE_CAP_BYTES: usize = 8 * 1024 * 1024;

/// Work of some passes; saturates so that an overflowing sum is still rejected by the caps.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GpuCost {
    pub draws: u64,
    pub texels: u64,
}

impl GpuCost {
    pub const fn new(draws: u64, texels: u64) -> Self {
        Self { draws, texels }
    }

    pub const fn plus(self, other: Self) -> Self {
        Self {
            draws: self.draws.saturating_add(other.draws),
            texels: self.texels.saturating_add(other.texels),
        }
    }
}

fn msaa_samples([width, height]: [u32; 2]) -> u64 {
    (u64::from(width) * u64::from(height)).saturating_mul(u64::from(MSAA_SAMPLES))
}

/// Cost of accumulating winding outside the stencil, on top of the single fan draw.
pub fn high_winding_overhead(route: WindingRoute, triangles: usize, size: [u32; 2]) -> GpuCost {
    let samples = msaa_samples(size);
    match route {
        WindingRoute::Stencil8 => GpuCost::default(),
        WindingRoute::HighWindingR16Float => GpuCost::new(0, samples),
        WindingRoute::HighWindingRg16FloatChunked => {
            let chunks = triangles.div_ceil(RG16_FLOAT_CHUNK_TRIANGLES).max(1) as u64;
            let doubled = chunks.saturating_mul(2);
            // Each chunk clears `single` (1) and its carry pass reads `single` + previous `total` (2),
            // plus the initial `total` clear (1).
            let passes = chunks.saturating_mul(3).saturating_add(1);
            GpuCost::new(doubled - 1, passes.saturating_mul(samples))
        }
    }
}

/// Cost of one fan plus its high-winding overhead; nothing for an empty path.
pub fn fan_cost(flat: &FlattenedPath, size: [u32; 2]) -> GpuCost {
    if flat.is_empty() {
        return GpuCost::default();
    }
    GpuCost::new(1, flat.estimated_msaa_sample_ops).plus(high_winding_overhead(
        flat.route,
        flat.fan_triangles(),
        size,
    ))
}

/// Cost of marking `pending` clips, after clearing the depth buffer when `rebuild` is set.
pub fn clip_sync_cost<'c>(
    rebuild: bool,
    pending: impl IntoIterator<Item = &'c FlattenedPath>,
    size: [u32; 2],
) -> GpuCost {
    let fullscreen = GpuCost::new(1, msaa_samples(size));
    let clear = if rebuild {
        fullscreen
    } else {
        GpuCost::default()
    };
    pending.into_iter().fold(clear, |cost, flat| {
        cost.plus(fullscreen).plus(fan_cost(flat, size))
    })
}

/// Bit-exact twin of the CPU's `ReplayView::canvas_ts`; `origin` is in root target pixels.
pub fn canvas_transform(
    viewport: Transform2D,
    scene: Transform2D,
    origin: [i32; 2],
) -> Transform2D {
    let ts = transform2d_to_skia(viewport).pre_concat(transform2d_to_skia(scene));
    skia_to_transform2d(match origin {
        [0, 0] => ts,
        [x, y] => ts.post_translate(-(x as f32), -(y as f32)),
    })
}

/// Resolution scale at which the CPU expands a stroke drawn through `canvas_ts`.
pub fn stroke_res_scale(canvas_ts: Transform2D) -> f32 {
    let (sx, sy) = transform2d_to_skia(canvas_ts).get_scale();
    sx.max(sy).max(1.0)
}

/// One clip of the current frame; `vertices` is `None` for an empty path, whose mark is still needed.
#[derive(Debug, Clone)]
pub struct ActiveClip {
    pub flat: Arc<FlattenedPath>,
    pub inverted: bool,
    pub vertices: Option<UploadSlice>,
}

/// One 4x MSAA surface with its own clip stack; depth 0.0 is inside every clip and 1.0 outside.
#[derive(Debug)]
pub struct TargetFrame {
    pub color_msaa: PooledTexture,
    pub resolve_1x: PooledTexture,
    pub depth_stencil: PooledTexture,
    pub color_view: wgpu::TextureView,
    pub resolve_view: wgpu::TextureView,
    pub depth_stencil_view: wgpu::TextureView,
    pub size: [u32; 2],
    /// Top-left pixel in root target coordinates, not relative to the parent frame.
    pub origin: [i32; 2],
    pub clip_stack: Vec<ActiveClip>,
    /// The depth buffer still holds the mark of a popped clip.
    pub clip_dirty: bool,
    /// Length of the `clip_stack` prefix already marked in the depth buffer.
    pub marked_clips: usize,
}

impl TargetFrame {
    /// Loads and stores the color contents.
    pub fn color_attachment(&self) -> wgpu::RenderPassColorAttachment<'_> {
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
    /// Any allocating method may submit and replace it, so never cache it across calls.
    pub encoder: wgpu::CommandEncoder,
    pub target_stack: Vec<TargetFrame>,
    pub(super) retained_buffers: Vec<Arc<BudgetedBuffer>>,
    pub(super) retained_host_res: Vec<MemoryReservation>,
    pub(super) retained_images: Vec<Arc<GpuImage>>,
    pub(super) stroke_cache: StrokeCache,
    pub(super) arenas: UploadArenas,
}

impl<'a> GpuReplaySession<'a> {
    /// Starts without a target frame; the dispatcher pushes the root one.
    pub fn new(inputs: GpuReplayInputs<'a>) -> DesignResult<Self> {
        ensure_healthy(inputs.ctx)?;
        inputs.pool.begin_recording();
        Ok(Self {
            encoder: new_encoder(inputs.ctx),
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
            target_stack: Vec::new(),
            retained_buffers: Vec::new(),
            retained_host_res: Vec::new(),
            retained_images: Vec::new(),
            stroke_cache: StrokeCache::default(),
            arenas: UploadArenas::default(),
        })
    }

    pub fn current_frame(&self) -> DesignResult<&TargetFrame> {
        self.target_stack.last().ok_or_else(no_open_frame)
    }

    pub fn current_frame_mut(&mut self) -> DesignResult<&mut TargetFrame> {
        self.target_stack.last_mut().ok_or_else(no_open_frame)
    }

    /// Opens a frame cleared to the premultiplied `clear_color`, with no clips and zero stencil.
    pub fn push_target_frame(
        &mut self,
        size: [u32; 2],
        origin: [i32; 2],
        clear_color: wgpu::Color,
    ) -> DesignResult<()> {
        use wgpu::TextureUsages as Usage;

        self.charge(GpuCost::new(1, msaa_samples(size)))?;
        let sampled = Usage::RENDER_ATTACHMENT | Usage::TEXTURE_BINDING | Usage::COPY_SRC;
        let mut acquire = |format, sample_count, usage| {
            self.acquire_texture(TextureKey {
                width: size[0],
                height: size[1],
                format,
                sample_count,
                usage,
            })
        };
        let rgba = PoolTextureFormat::Rgba8Unorm;
        let color_msaa = acquire(rgba, MSAA_SAMPLES, sampled)?;
        let resolve_1x = acquire(rgba, 1, sampled | Usage::COPY_DST)?;
        let depth_stencil = acquire(
            PoolTextureFormat::Depth24PlusStencil8,
            MSAA_SAMPLES,
            Usage::RENDER_ATTACHMENT,
        )?;
        let view = |target: &PooledTexture| target.texture().create_view(&Default::default());
        let frame = TargetFrame {
            color_view: view(&color_msaa),
            resolve_view: view(&resolve_1x),
            depth_stencil_view: view(&depth_stencil),
            color_msaa,
            resolve_1x,
            depth_stencil,
            size,
            origin,
            clip_stack: Vec::new(),
            clip_dirty: false,
            marked_clips: 0,
        };
        let clear = wgpu::LoadOp::Clear(clear_color);
        self.encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("frame-clear"),
            color_attachments: &[Some(color_attachment(&frame.color_view, clear))],
            depth_stencil_attachment: Some(
                frame.depth_stencil_with(wgpu::LoadOp::Clear(0.0), wgpu::LoadOp::Clear(0)),
            ),
            ..Default::default()
        });
        self.target_stack.push(frame);
        Ok(())
    }

    /// Closes the current frame; its textures return to the pool once the caller drops it.
    pub fn pop_target_frame(&mut self) -> DesignResult<TargetFrame> {
        let open_clips = self.current_frame()?.clip_stack.len();
        if open_clips > 0 {
            return Err(internal(format!(
                "unbalanced display list: frame closed with {open_clips} open clips"
            )));
        }
        self.target_stack.pop().ok_or_else(no_open_frame)
    }

    /// Starts a pass over the current frame that loads and stores color, depth and stencil.
    pub fn begin_frame_pass(&mut self, label: &str) -> DesignResult<wgpu::RenderPass<'_>> {
        let frame = self.target_stack.last().ok_or_else(no_open_frame)?;
        Ok(self.encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some(label),
            color_attachments: &[Some(frame.color_attachment())],
            depth_stencil_attachment: Some(frame.depth_stencil_attachment()),
            ..Default::default()
        }))
    }

    /// Averages the MSAA color into `resolve_1x` by shader, because hardware rounding varies.
    pub fn resolve_current_frame(&mut self) -> DesignResult<()> {
        let size = self.current_frame()?.size;
        self.charge(GpuCost::new(1, msaa_samples(size)))?;
        let extent = size.map(|side| side as f32);
        let uniform = CompositeUniform {
            color: [0.0; 4],
            opacity: 1.0,
            offset: [0.0; 2],
            src_size: extent,
            dst_size: extent,
            mode: COMPOSITE_MODE_PRESENT,
            blend_mode: BlendMode::Normal,
            flags: 0,
        };
        let align = self.default_alignment(UploadKind::Uniform);
        let uniform = self.upload_records(
            UploadKind::Uniform,
            align,
            CompositeUniform::SIZE,
            |writer| uniform.write(writer),
        )?;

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
            self.ctx
                .device
                .create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("frame-resolve"),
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
                wgpu::BindingResource::TextureView(&frame.color_view),
                wgpu::BindingResource::Sampler(&self.pipes.linear_clamp_sampler),
            ],
        );
        let clear = wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT);
        let mut pass = self.encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("frame-resolve"),
            color_attachments: &[Some(color_attachment(&frame.resolve_view, clear))],
            ..Default::default()
        });
        pass.set_pipeline(&self.pipes.resolve_msaa_rgba_1x);
        pass.set_bind_group(0, &params, &[]);
        pass.set_bind_group(1, &inputs, &[]);
        pass.draw(0..3, 0..1);
        Ok(())
    }

    /// Maps `scene_ts` into the pixels of the current frame.
    pub fn canvas_ts(&self, scene_ts: Transform2D) -> DesignResult<Transform2D> {
        let origin = self.current_frame()?.origin;
        Ok(canvas_transform(self.viewport_ts, scene_ts, origin))
    }

    /// Flattens `path` for the current frame, charging the host budget and the vertex caps.
    pub fn flatten(
        &mut self,
        path: &PathData,
        rule: PathFillRule,
        canvas_ts: &Transform2D,
    ) -> DesignResult<FlattenedPath> {
        let size = self.current_frame()?.size;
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

    pub fn has_active_clip(&self) -> bool {
        self.target_stack
            .last()
            .is_some_and(|frame| !frame.clip_stack.is_empty())
    }

    /// Uploads the clip only; [`Self::ensure_clips_synced`] marks it before the first draw.
    pub fn push_clip(&mut self, flat: Arc<FlattenedPath>, inverted: bool) -> DesignResult<()> {
        self.current_frame()?;
        let vertices = if flat.is_empty() {
            None
        } else {
            Some(self.upload_vertices(flat.vertices())?)
        };
        self.current_frame_mut()?.clip_stack.push(ActiveClip {
            flat,
            inverted,
            vertices,
        });
        Ok(())
    }

    pub fn pop_clip(&mut self) -> DesignResult<()> {
        let frame = self.current_frame_mut()?;
        if frame.clip_stack.pop().is_none() {
            return Err(internal("unbalanced display list: no open clip to pop"));
        }
        if frame.clip_stack.len() < frame.marked_clips {
            frame.clip_dirty = true;
            frame.marked_clips = 0;
        }
        Ok(())
    }

    /// Brings the depth buffer up to date with the clip stack; call it before every clipped cover.
    pub fn ensure_clips_synced(&mut self) -> DesignResult<()> {
        let frame = self.current_frame()?;
        let (rebuild, clips) = (frame.clip_dirty, frame.clip_stack.len());
        let first = if rebuild { 0 } else { frame.marked_clips };
        if first >= clips {
            return Ok(());
        }
        let pending = frame.clip_stack.iter().skip(first);
        let cost = clip_sync_cost(rebuild, pending.map(|clip| &*clip.flat), frame.size);
        self.charge(cost)?;
        if rebuild {
            self.clear_depth_for_rebuild()?;
        }
        for index in first..clips {
            let clip = self.current_frame()?.clip_stack.get(index).cloned();
            let clip = clip.ok_or_else(|| internal("clip stack changed while marking"))?;
            replay_draw::encode_clip_mark(self, &clip)?;
            self.current_frame_mut()?.marked_clips = index + 1;
        }
        Ok(())
    }

    fn clear_depth_for_rebuild(&mut self) -> DesignResult<()> {
        let frame = self.target_stack.last_mut().ok_or_else(no_open_frame)?;
        self.encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("clip-rebuild"),
            depth_stencil_attachment: Some(
                frame.depth_stencil_with(wgpu::LoadOp::Clear(0.0), wgpu::LoadOp::Load),
            ),
            ..Default::default()
        });
        frame.clip_dirty = false;
        frame.marked_clips = 0;
        Ok(())
    }

    /// Charges both counters or neither; must run before the work is encoded.
    pub fn charge(&mut self, cost: GpuCost) -> DesignResult<()> {
        self.work.charge(cost.draws, cost.texels)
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

    /// Copies the current MSAA color so that a blend can read it while drawing over it.
    pub fn copy_backdrop_msaa(&mut self) -> DesignResult<PooledTexture> {
        let size = self.current_frame()?.size;
        self.charge(GpuCost::new(0, msaa_samples(size)))?;
        let backdrop =
            self.acquire_msaa(PoolTextureFormat::Rgba8Unorm, wgpu::TextureUsages::COPY_DST)?;
        let frame = self.target_stack.last().ok_or_else(no_open_frame)?;
        self.encoder.copy_texture_to_texture(
            frame.color_msaa.texture().as_image_copy(),
            backdrop.texture().as_image_copy(),
            backdrop.texture().size(),
        );
        Ok(backdrop)
    }

    pub fn acquire_high_winding_r16f(&mut self) -> DesignResult<PooledTexture> {
        self.acquire_msaa(PoolTextureFormat::R16Float, wgpu::TextureUsages::empty())
    }

    pub fn acquire_high_winding_rg16f_pair(&mut self) -> DesignResult<[PooledTexture; 2]> {
        let none = wgpu::TextureUsages::empty();
        Ok([
            self.acquire_msaa(PoolTextureFormat::Rg16Float, none)?,
            self.acquire_msaa(PoolTextureFormat::Rg16Float, none)?,
        ])
    }

    fn acquire_msaa(
        &mut self,
        format: PoolTextureFormat,
        extra_usage: wgpu::TextureUsages,
    ) -> DesignResult<PooledTexture> {
        let [width, height] = self.current_frame()?.size;
        self.acquire_texture(TextureKey {
            width,
            height,
            format,
            sample_count: MSAA_SAMPLES,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | extra_usage,
        })
    }

    /// The texture holds stale contents, so its first pass must clear or overwrite all of it.
    pub fn acquire_texture(&mut self, key: TextureKey) -> DesignResult<PooledTexture> {
        let needed = key.byte_size().unwrap_or(u64::MAX);
        let total = self.vram.current_bytes().saturating_add(needed);
        // The pool evicts only what the GPU is done with, so what this frame returned must retire first.
        if total > self.vram.limit_bytes() && self.pool.idle_count() > 0 {
            self.settle()?;
        }
        self.with_reclaim(|s| s.pool.acquire(key))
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
