pub mod curve_rows;
pub mod device;
mod final_resolve;
pub mod flatten;
pub mod images;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod layer_bounds_tests;
mod lazy_pipeline;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod lazy_pipeline_tests;
mod noise;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod out_of_memory_tests;
pub mod pack;
pub(super) mod pass_timer;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod perf_tests;
pub mod pipelines;
pub mod readback;
pub mod replay;
pub mod replay_draw;
pub mod replay_effects;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod replay_retire_tests;
pub mod replay_state;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod replay_state_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod replay_submit_tests;
mod replay_supersample;
pub mod replay_upload;
pub mod shaders;
#[cfg(not(target_arch = "wasm32"))]
mod shutdown;
pub(in crate::raster) mod slices;
mod texture_pool;
#[cfg(all(target_arch = "wasm32", feature = "wasm"))]
pub mod wasm_canvas;

use crate::error::{DesignError, DesignResult};
#[cfg(not(target_arch = "wasm32"))]
pub use native::render_display_list_blocking;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use native::{GpuPrewarm, prewarm, render_display_list_reported_blocking};
#[cfg(not(target_arch = "wasm32"))]
pub use shutdown::shutdown_blocking;
pub use slices::ForcedSlices;

/// Hard cap on draw calls encoded for one frame, all its slices together: 50,000 curved shapes, which take three each.
pub const MAX_GPU_DRAW_CALLS: u64 = 150_000;
/// Hard cap on shaded or copied texels across every pass of one frame, all its slices together; one that exceeds it is cut into at most `MAX_WORK_SLICES` slices, each with the whole cap.
pub const MAX_GPU_TEXEL_OPS: u64 = 8_000_000_000;
/// Name of [`MAX_GPU_TEXEL_OPS`] in errors.
const WORK_LIMIT: &str = "MAX_GPU_TEXEL_OPS";
/// Most slices into which a frame is cut because of its texel work or its vertices alone.
const MAX_WORK_SLICES: usize = 16;
/// Hard cap on vertices produced by flattening one path.
pub const MAX_FLATTEN_VERTICES_PER_PATH: usize = 500_000;
/// Hard cap on triangles produced by flattening one path.
pub const MAX_FLATTEN_TRIANGLES_PER_PATH: usize = 166_666;
/// Hard cap on flattened vertices across one frame, or one slice of it; one that exceeds it is cut into at most `MAX_WORK_SLICES` slices.
pub const MAX_FLATTEN_VERTICES_PER_FRAME: usize = 8_000_000;
/// Name of [`MAX_FLATTEN_VERTICES_PER_FRAME`] in errors.
const FLATTEN_LIMIT: &str = "MAX_FLATTEN_VERTICES_PER_FRAME";
/// Default VRAM budget for native targets (4 GiB); an adapter with less free memory gets smaller slices when it refuses an allocation.
pub const NATIVE_VRAM_BUDGET_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// Most memory that the plan of a 2x frame gives to one slice (3.5 GiB), counting its frames and all that effects draw beside them; the rest of the native budget is for images and uploads.
const MAX_GPU_SLICE_BYTES: u64 = 7 * 512 * 1024 * 1024;
/// Default VRAM budget for wasm32 targets (256 MiB).
pub const WASM_VRAM_BUDGET_BYTES: u64 = 256 * 1024 * 1024;

/// Name of the request budget in errors.
const HOST_LIMIT: &str = "MAX_PEAK_REQUEST_BYTES";

/// How a frame came about. Written through an out parameter, so that an error leaves it too.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum GpuOutcome {
    #[default]
    NoDevice,
    /// Every step that was taken follows from the list and the size alone.
    Clean,
    /// Free memory of the host or the device decided at least one step.
    MemoryLimited,
}

impl GpuOutcome {
    /// Nothing takes a noted memory limit back; other limits compare constants with the list and the size.
    fn note_limit(&mut self, limit: &str) {
        if matches!(limit, HOST_LIMIT | device::VRAM_LIMIT) {
            *self = Self::MemoryLimited;
        }
    }
}

/// Per-frame GPU work counters; callers must charge strictly before encoding the work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuWorkTracker {
    draw_calls: u64,
    texel_ops: u64,
    max_draw_calls: u64,
    max_texel_ops: u64,
}

impl Default for GpuWorkTracker {
    fn default() -> Self {
        Self::with_caps(MAX_GPU_DRAW_CALLS, MAX_GPU_TEXEL_OPS)
    }
}

impl GpuWorkTracker {
    pub fn with_caps(max_draw_calls: u64, max_texel_ops: u64) -> Self {
        Self {
            draw_calls: 0,
            texel_ops: 0,
            max_draw_calls,
            max_texel_ops,
        }
    }

    pub fn draw_calls(&self) -> u64 {
        self.draw_calls
    }

    pub fn texel_ops(&self) -> u64 {
        self.texel_ops
    }

    pub fn max_draw_calls(&self) -> u64 {
        self.max_draw_calls
    }

    pub fn max_texel_ops(&self) -> u64 {
        self.max_texel_ops
    }

    /// Gives the next slice the whole texel cap; the draw calls of a frame keep counting.
    fn restart_texel_ops(&mut self) {
        self.texel_ops = 0;
    }

    pub fn charge_draw_calls(&mut self, n: u64) -> DesignResult<()> {
        self.charge(n, 0)
    }

    pub fn charge_texel_ops(&mut self, n: u64) -> DesignResult<()> {
        self.charge(0, n)
    }

    /// Charges both counters or neither: any rejection leaves the tracker unchanged.
    pub fn charge(&mut self, draws: u64, texels: u64) -> DesignResult<()> {
        let draw_calls = checked_total(
            self.draw_calls,
            draws,
            self.max_draw_calls,
            "MAX_GPU_DRAW_CALLS",
        )?;
        let texel_ops = checked_total(self.texel_ops, texels, self.max_texel_ops, WORK_LIMIT)?;
        self.draw_calls = draw_calls;
        self.texel_ops = texel_ops;
        Ok(())
    }
}

fn checked_total(current: u64, added: u64, max: u64, limit: &'static str) -> DesignResult<u64> {
    match current.checked_add(added) {
        Some(total) if total <= max => Ok(total),
        attempted => Err(DesignError::LimitExceeded {
            limit,
            actual: attempted.unwrap_or(u64::MAX),
            max,
        }),
    }
}

/// Process-wide GPU state for blocking renders; one frame at a time uses it.
#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::collections::HashSet;
    use std::sync::{Mutex, OnceLock, PoisonError};
    use std::thread::{self, JoinHandle};

    use super::GpuOutcome;
    use super::device::{GpuContext, TexturePool};
    use super::images::GpuImageCache;
    use super::pass_timer;
    use super::pipelines::GpuPipelines;
    use super::readback::{ensure_healthy, wait_for_submission};
    use super::replay::{
        GpuReplayResources, GpuReplayTarget, render_display_list_to_rgba_reported_blocking,
    };
    use crate::assets::normalize_asset_hash;
    use crate::error::{DesignError, DesignResult};
    use crate::ir::{CapabilityDiagnostic, RenderBackend};
    use crate::limits::{MemoryReservation, RequestMemoryBudget};
    use crate::raster::display_list::{DisplayList, PaintCmd, ResolvedPaint};
    use crate::raster::push_diagnostic_dedup_into;
    use crate::traits::AssetLookup;

    /// Fields drop in order, so `ctx` outlives everything created from its device.
    #[derive(Debug)]
    pub(super) struct CachedGpuRuntime {
        images: GpuImageCache,
        pool: TexturePool,
        pub(super) pipes: GpuPipelines,
        pub(super) ctx: GpuContext,
    }

    impl CachedGpuRuntime {
        fn new() -> DesignResult<Self> {
            Self::from_context(GpuContext::new_headless_blocking()?)
        }

        fn new_with_timestamps() -> DesignResult<Self> {
            Self::from_context(GpuContext::new_headless_with_timestamps_blocking()?)
        }

        fn from_context(ctx: GpuContext) -> DesignResult<Self> {
            Ok(Self {
                images: GpuImageCache::new(&ctx),
                pool: TexturePool::new(&ctx),
                pipes: GpuPipelines::new(&ctx.device),
                ctx,
            })
        }
    }

    pub(super) type RuntimeSlot = Mutex<Option<CachedGpuRuntime>>;

    pub(super) static RUNTIME: OnceLock<RuntimeSlot> = OnceLock::new();

    /// A runtime being created in the background; dropping it waits, so the process never exits inside the driver.
    #[derive(Debug)]
    pub struct GpuPrewarm(Option<JoinHandle<()>>);

    impl Drop for GpuPrewarm {
        fn drop(&mut self) {
            if let Some(thread) = self.0.take() {
                let _wait = crate::perf::span(crate::perf::Stage::GpuInitWait);
                // A panic only leaves the slot empty; the render that follows meets the same failure itself.
                let _ = thread.join();
            }
        }
    }

    /// Starts creating the shared runtime while the caller still loads its document.
    ///
    /// A failure is not reported here: the slot stays empty and the first frame creates the runtime again,
    /// which reports the error exactly as without prewarming.
    pub fn prewarm(backend: RenderBackend) -> GpuPrewarm {
        if backend == RenderBackend::Cpu {
            return GpuPrewarm(None);
        }
        let slot = RUNTIME.get_or_init(RuntimeSlot::default);
        let perf = crate::perf::handle();
        let create = move || {
            let _perf = perf.enter();
            prewarm_slot(slot);
        };
        let spawned = thread::Builder::new()
            .name("gpu-prewarm".to_owned())
            .spawn(create)
            .ok();
        GpuPrewarm(spawned)
    }

    /// Whoever holds the slot already creates or uses a runtime, so a taken lock needs no second one.
    pub(super) fn prewarm_slot(slot: &RuntimeSlot) {
        let Ok(mut slot) = slot.try_lock() else {
            return;
        };
        if slot.is_none() {
            *slot = CachedGpuRuntime::new().ok();
        }
    }

    /// Renders into tight straight-alpha RGBA rows; an error leaves nothing charged to `budget` once the GPU is idle.
    pub fn render_display_list_blocking(
        dl: &DisplayList,
        target: GpuReplayTarget,
        assets: &dyn AssetLookup,
        budget: &RequestMemoryBudget,
        diagnostics: &mut Vec<CapabilityDiagnostic>,
    ) -> DesignResult<(Vec<u8>, MemoryReservation)> {
        let slot = RUNTIME.get_or_init(RuntimeSlot::default);
        render_in_slot(slot, dl, target, assets, budget, diagnostics)
    }

    /// [`render_display_list_blocking`] that also tells in `outcome` whether free memory decided how the frame was drawn.
    pub(crate) fn render_display_list_reported_blocking(
        dl: &DisplayList,
        target: GpuReplayTarget,
        assets: &dyn AssetLookup,
        budget: &RequestMemoryBudget,
        diagnostics: &mut Vec<CapabilityDiagnostic>,
        outcome: &mut GpuOutcome,
    ) -> DesignResult<(Vec<u8>, MemoryReservation)> {
        let slot = RUNTIME.get_or_init(RuntimeSlot::default);
        render_in_slot_reported(slot, dl, target, assets, budget, diagnostics, outcome)
    }

    pub(super) fn render_in_slot(
        slot: &RuntimeSlot,
        dl: &DisplayList,
        target: GpuReplayTarget,
        assets: &dyn AssetLookup,
        budget: &RequestMemoryBudget,
        diagnostics: &mut Vec<CapabilityDiagnostic>,
    ) -> DesignResult<(Vec<u8>, MemoryReservation)> {
        let outcome = &mut GpuOutcome::NoDevice;
        render_in_slot_reported(slot, dl, target, assets, budget, diagnostics, outcome)
    }

    pub(super) fn render_in_slot_reported(
        slot: &RuntimeSlot,
        dl: &DisplayList,
        target: GpuReplayTarget,
        assets: &dyn AssetLookup,
        budget: &RequestMemoryBudget,
        diagnostics: &mut Vec<CapabilityDiagnostic>,
        outcome: &mut GpuOutcome,
    ) -> DesignResult<(Vec<u8>, MemoryReservation)> {
        *outcome = GpuOutcome::NoDevice;
        let rendered = draw_in_slot(slot, dl, target, assets, budget, diagnostics, outcome);
        if let Err(DesignError::LimitExceeded { limit, .. }) = &rendered {
            outcome.note_limit(limit);
        }
        rendered
    }

    /// Takes the runtime out while rendering, so that a panic leaves an empty slot behind.
    fn draw_in_slot(
        slot: &RuntimeSlot,
        dl: &DisplayList,
        target: GpuReplayTarget,
        assets: &dyn AssetLookup,
        budget: &RequestMemoryBudget,
        diagnostics: &mut Vec<CapabilityDiagnostic>,
        outcome: &mut GpuOutcome,
    ) -> DesignResult<(Vec<u8>, MemoryReservation)> {
        // Before the runtime leaves its slot, because an unreadable asset says nothing against it.
        let keep_images = cached_images_are_valid(dl, assets)?;
        let mut slot = {
            let _wait = crate::perf::span(crate::perf::Stage::GpuInitWait);
            slot.lock().unwrap_or_else(PoisonError::into_inner)
        };
        let cached = slot.take();
        let healthy = cached.filter(|runtime| ensure_healthy(&runtime.ctx).is_ok());
        let mut runtime = match healthy {
            Some(mut cached_rt) => {
                if pass_timer::should_rebuild_for_timestamps(
                    crate::perf::is_active(),
                    cached_rt.ctx.device.features(),
                    cached_rt.ctx.adapter.features(),
                    cached_rt.ctx.timestamp_retry_blocked.is_some(),
                ) {
                    // Trim idle pool memory before keeping the cached runtime as fallback during replacement.
                    cached_rt.pool.trim();
                    match CachedGpuRuntime::new_with_timestamps() {
                        Ok(replacement) => {
                            let adapter = cached_rt.ctx.adapter_info.name.clone();
                            drop(cached_rt);
                            crate::perf::note(pass_timer::NOTE_RUNTIME_REBUILT, || {
                                format!(
                                    "rebuilt cached GPU runtime on `{adapter}` to enable TIMESTAMP_QUERY"
                                )
                            });
                            replacement
                        }
                        Err(error) => {
                            let reason = format!(
                                "failed to rebuild cached GPU runtime on `{}` ({:?}) with TIMESTAMP_QUERY ({error}); keeping cached runtime without GPU pass timestamps",
                                cached_rt.ctx.adapter_info.name, cached_rt.ctx.adapter_info.backend
                            );
                            cached_rt.ctx.timestamp_retry_blocked = Some(reason.clone());
                            crate::perf::note(pass_timer::NOTE_TIMESTAMPS_UNAVAILABLE, || reason);
                            cached_rt
                        }
                    }
                } else {
                    if crate::perf::is_active()
                        && let Some(reason) = cached_rt.ctx.timestamp_retry_blocked.as_deref()
                    {
                        crate::perf::note(pass_timer::NOTE_TIMESTAMPS_UNAVAILABLE, || {
                            reason.to_owned()
                        });
                    }
                    cached_rt
                }
            }
            None => CachedGpuRuntime::new()?,
        };
        let pass_timer = pass_timer::install_for_frame(&runtime.ctx);
        crate::perf::count(
            crate::perf::Counter::PeakVramBytes,
            runtime.ctx.vram_budget().current_bytes(),
        );
        crate::perf::count(
            crate::perf::Counter::PeakSurfaces,
            runtime.pool.live_count(),
        );
        *outcome = GpuOutcome::Clean;
        if let Some(software) = runtime.ctx.software_adapter_diagnostic() {
            push_diagnostic_dedup_into(diagnostics, software);
        }
        if !keep_images {
            runtime.images = GpuImageCache::new(&runtime.ctx);
        }
        runtime.images.begin_request();
        let resources = GpuReplayResources {
            ctx: &runtime.ctx,
            pipes: &mut runtime.pipes,
            pool: &mut runtime.pool,
            images: &mut runtime.images,
            assets,
            budget,
        };
        let rendered = render_display_list_to_rgba_reported_blocking(
            resources,
            dl,
            target,
            diagnostics,
            outcome,
        );
        if let Some(limit) = runtime.images.take_reuse_limit() {
            outcome.note_limit(limit);
        }
        let (rendered, reusable) = settle_frame(&runtime.ctx, rendered);
        if rendered.is_ok() && reusable {
            pass_timer.finish_and_record(&runtime.ctx);
        } else {
            drop(pass_timer);
        }
        if reusable {
            *slot = Some(runtime);
        } else if runtime.ctx.take_out_of_memory().is_some() {
            // No retry was left, so the replay passed the refused allocation on as a plain render error.
            *outcome = GpuOutcome::MemoryLimited;
        }
        rendered
    }

    /// Waits for what a failed frame left in flight, and tells whether the runtime may be reused.
    pub(super) fn settle_frame<T>(
        ctx: &GpuContext,
        rendered: DesignResult<T>,
    ) -> (DesignResult<T>, bool) {
        match rendered {
            Ok(frame) => match ensure_healthy(ctx) {
                Ok(()) => (Ok(frame), true),
                Err(unhealthy) => (Err(unhealthy), false),
            },
            Err(error) => match wait_for_submission(ctx, None) {
                Ok(()) => {
                    let reusable = matches!(error, DesignError::LimitExceeded { .. });
                    (Err(error), reusable)
                }
                Err(wait) => {
                    let both = format!("{error}; the GPU did not recover: {wait}");
                    (Err(DesignError::Render(both)), false)
                }
            },
        }
    }

    /// The cache knows only asset hashes, so another document's entry is safe only for a content hash that `assets` holds too.
    ///
    /// Lazy assets have no bytes in memory; one that fails to open is an error rather than a missing image.
    pub(super) fn cached_images_are_valid(
        dl: &DisplayList,
        assets: &dyn AssetLookup,
    ) -> DesignResult<bool> {
        let mut held = HashSet::new();
        for cmd in &dl.commands {
            let (PaintCmd::FillPath { paint, .. }
            | PaintCmd::StrokePath { paint, .. }
            | PaintCmd::FillBoolean { paint, .. }
            | PaintCmd::StrokeBoolean { paint, .. }) = cmd
            else {
                continue;
            };
            let ResolvedPaint::Image { asset_hash, .. } = paint else {
                continue;
            };
            if !held.insert(asset_hash.as_str()) {
                continue;
            }
            if normalize_asset_hash(asset_hash).is_none() {
                return Ok(false);
            }
            if assets.get_asset(asset_hash).is_none() && assets.open_asset(asset_hash)?.is_none() {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod native_tests {
    use std::io::Cursor;
    use std::sync::PoisonError;

    use tiny_skia::PathBuilder;

    use super::device::GpuContext;
    use super::native::{
        RuntimeSlot, cached_images_are_valid, prewarm_slot, render_in_slot,
        render_in_slot_reported, settle_frame,
    };
    use super::readback::{ensure_healthy, gpu_or_skip};
    use super::replay::GpuReplayTarget;
    use super::replay::tests::{MIB, NoAssets, SIZE, every_variant, fill, list, list_of};
    use super::*;
    use crate::ir::{
        AssetStream, BlurLook, FigmaRounding, ImageScaleMode, StrokeAlign, Transform2D,
    };
    use crate::limits::RequestMemoryBudget;
    use crate::raster::display_list::{
        BooleanId, DisplayList, DisplayListBuilder, PaintCmd, PathId, ResolvedPaint,
    };
    use crate::traits::AssetLookup;

    const TARGET: GpuReplayTarget = GpuReplayTarget {
        viewport_ts: Transform2D {
            m00: 1.0,
            m01: 0.0,
            m02: 0.0,
            m10: 0.0,
            m11: 1.0,
            m12: 0.0,
        },
        eff_scale: 1.0,
        target_size: SIZE,
        background: None,
        rounding: FigmaRounding::DEFAULT,
        look: BlurLook::DEFAULT,
    };

    struct OneAsset(String, Vec<u8>);

    impl AssetLookup for OneAsset {
        fn get_asset(&self, hash: &str) -> Option<&[u8]> {
            (hash == self.0).then_some(self.1.as_slice())
        }
    }

    /// Knows every hash but only as a stream, which opens unless `broken`.
    struct LazyAssets {
        broken: bool,
    }

    impl AssetLookup for LazyAssets {
        fn get_asset(&self, _: &str) -> Option<&[u8]> {
            None
        }

        fn open_asset(&self, _: &str) -> DesignResult<Option<AssetStream<'_>>> {
            if self.broken {
                return Err(DesignError::Render("unreadable source".to_owned()));
            }
            Ok(Some(AssetStream::from_slice(&[])))
        }
    }

    fn png(pixel: [u8; 4]) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(64, 64, image::Rgba(pixel))
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    fn image_paint(hash: &str) -> ResolvedPaint {
        ResolvedPaint::Image {
            asset_hash: hash.to_owned(),
            node_id: "n1".to_owned(),
            scale_mode: ImageScaleMode::Fill,
            image_transform: None,
            scaling_factor: 1.0,
            turns: Default::default(),
            filters: None,
            is_video_poster: false,
            is_direct: false,
        }
    }

    fn image_fill(hash: &str) -> PaintCmd {
        let mut cmd = fill(PathId(0));
        if let PaintCmd::FillPath { paint, .. } = &mut cmd {
            *paint = image_paint(hash);
        }
        cmd
    }

    fn device(slot: &RuntimeSlot) -> Option<wgpu::Device> {
        let slot = slot.lock().unwrap_or_else(PoisonError::into_inner);
        slot.as_ref().map(|runtime| runtime.ctx.device.clone())
    }

    /// Renders with a budget of its own, which must be free again afterwards.
    fn render(
        slot: &RuntimeSlot,
        dl: &DisplayList,
        assets: &dyn AssetLookup,
        budget_bytes: usize,
    ) -> DesignResult<(Vec<u8>, Vec<String>)> {
        let (budget, mut found) = (RequestMemoryBudget::new(budget_bytes), Vec::new());
        let rendered = render_in_slot(slot, dl, TARGET, assets, &budget, &mut found);
        let rendered = rendered.map(|(pixels, reservation)| {
            assert_eq!(budget.current_bytes(), reservation.bytes());
            pixels
        });
        assert_eq!(budget.current_bytes(), 0);
        let codes = found.into_iter().map(|diagnostic| diagnostic.code);
        // Present on every frame of a machine without a hardware GPU.
        let codes = codes.filter(|code| code != "GpuSoftwareAdapter");
        rendered.map(|pixels| (pixels, codes.collect()))
    }

    /// Reports a validation error outside every error scope, which marks the context unhealthy.
    fn break_device(device: &wgpu::Device) {
        let _ = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("invalid-usage"),
            size: 4,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::MAP_WRITE,
            mapped_at_creation: false,
        });
    }

    #[test]
    fn prewarming_fills_an_empty_slot_and_leaves_a_busy_one_alone() {
        if gpu_or_skip("prewarm").is_none() {
            return;
        }
        let slot = RuntimeSlot::default();
        {
            let _held = slot.lock().unwrap_or_else(PoisonError::into_inner);
            prewarm_slot(&slot);
        }
        assert!(
            slot.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_none()
        );
        prewarm_slot(&slot);
        assert!(
            slot.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_some()
        );
    }

    #[test]
    fn frames_reuse_a_healthy_runtime_and_replace_a_broken_one() {
        if gpu_or_skip("frames_reuse_a_healthy_runtime").is_none() {
            return;
        }
        let (slot, dl) = (RuntimeSlot::default(), every_variant());
        let first = render(&slot, &dl, &NoAssets, 8 * MIB).unwrap();
        let original = device(&slot).unwrap();
        let second = render(&slot, &dl, &NoAssets, 8 * MIB).unwrap();
        assert_eq!(first, second);
        assert_eq!(device(&slot).as_ref(), Some(&original));

        break_device(&original);
        assert_eq!(render(&slot, &dl, &NoAssets, 8 * MIB).unwrap(), first);
        let replacement = device(&slot).unwrap();
        assert_ne!(replacement, original);

        // The poisoned lock must neither propagate nor hand out what the panic interrupted.
        let poisoned = std::thread::scope(|scope| {
            let panicking = scope.spawn(|| {
                let mut slot = slot.lock().unwrap();
                let _runtime = slot.take();
                panic!("mid-frame");
            });
            panicking.join().is_err()
        });
        assert!(poisoned && slot.is_poisoned());
        assert_eq!(render(&slot, &dl, &NoAssets, 8 * MIB).unwrap(), first);
        assert_ne!(device(&slot).unwrap(), replacement);
    }

    #[test]
    fn failed_frames_release_the_budget_and_keep_the_runtime_only_after_a_limit() {
        if gpu_or_skip("failed_frames_release_the_budget").is_none() {
            return;
        }
        let slot = RuntimeSlot::default();
        let limited = render(&slot, &every_variant(), &NoAssets, 1024);
        assert!(
            matches!(limited, Err(DesignError::LimitExceeded { .. })),
            "{limited:?}"
        );
        assert!(device(&slot).is_some());

        // The image upload is submitted at once, so it is still in flight when the pop fails.
        let assets = OneAsset("a".repeat(64), png([200, 100, 50, 255]));
        let malformed = list_of(vec![image_fill(&assets.0), PaintCmd::PopClip]);
        let failed = render(&slot, &malformed, &assets, 8 * MIB);
        assert!(
            matches!(failed, Err(DesignError::Internal(_))),
            "{failed:?}"
        );
        assert!(device(&slot).is_none());
    }

    #[test]
    fn a_limit_error_waits_for_the_uploads_of_a_runtime_it_keeps() {
        if gpu_or_skip("a_limit_error_waits_for_the_uploads").is_none() {
            return;
        }
        let mut builder =
            DisplayListBuilder::new([0.0; 4], None, RequestMemoryBudget::new(8 * MIB)).unwrap();
        let rect = tiny_skia::Rect::from_xywh(0.0, 0.0, 4.0, 4.0).unwrap();
        let mut huge = PathBuilder::new();
        for i in 0..=MAX_FLATTEN_TRIANGLES_PER_PATH + 1 {
            huge.line_to((i % 30) as f32, (i % 17) as f32);
        }
        for path in [PathBuilder::from_rect(rect), huge.finish().unwrap()] {
            builder.push_tiny_skia_path(&path).unwrap();
        }
        let assets = OneAsset("a".repeat(64), png([200, 100, 50, 255]));
        builder.push_cmd(image_fill(&assets.0)).unwrap();
        builder.push_cmd(fill(PathId(1))).unwrap();
        let dl = builder.finish();

        let (slot, budget) = (RuntimeSlot::default(), RequestMemoryBudget::new(8 * MIB));
        prewarm_slot(&slot);
        if let Some(runtime) = slot.lock().unwrap().as_mut() {
            // The retry of a 2x attempt would already wait.
            runtime.ctx.single_texel = true;
        }
        let failed = render_in_slot(&slot, &dl, TARGET, &assets, &budget, &mut Vec::new());
        let limited = matches!(failed, Err(DesignError::LimitExceeded { limit, .. }) if limit.contains("FLATTEN"));
        assert!(limited, "{failed:?}");
        assert!(device(&slot).is_some());
        assert_eq!(budget.current_bytes(), 0);
    }

    #[test]
    fn an_unhealthy_context_fails_a_finished_frame_and_is_not_reused() {
        let Some(ctx) = gpu_or_skip("an_unhealthy_context_fails_a_finished_frame") else {
            return;
        };
        let limit = || DesignError::LimitExceeded {
            limit: "TEST",
            actual: 2,
            max: 1,
        };
        let settle = |ctx: &GpuContext, rendered| settle_frame::<()>(ctx, rendered);
        assert!(matches!(settle(&ctx, Ok(())), (Ok(()), true)));
        assert!(matches!(settle(&ctx, Err(limit())), (Err(_), true)));
        let render_error = DesignError::Render("lost".to_owned());
        assert!(matches!(settle(&ctx, Err(render_error)), (Err(_), false)));

        break_device(&ctx.device);
        assert!(ensure_healthy(&ctx).is_err());
        assert!(matches!(settle(&ctx, Ok(())), (Err(_), false)));
        let (error, reusable) = settle(&ctx, Err(limit()));
        let error = error.unwrap_err().to_string();
        assert!(!reusable && error.contains("TEST") && error.contains("validation"));
    }

    #[test]
    fn only_limits_of_free_memory_are_noted_and_a_frame_without_a_device_says_so() {
        for (limit, expected) in [
            (WORK_LIMIT, GpuOutcome::Clean),
            (FLATTEN_LIMIT, GpuOutcome::Clean),
            ("MAX_GPU_TEXTURE_DIMENSION", GpuOutcome::Clean),
            (device::VRAM_LIMIT, GpuOutcome::MemoryLimited),
        ] {
            let mut outcome = GpuOutcome::Clean;
            outcome.note_limit(limit);
            assert_eq!(outcome, expected, "{limit}");
        }
        // Names the limit that the budget itself reports.
        let host = RequestMemoryBudget::new(1).try_reserve(2);
        assert!(
            matches!(host, Err(DesignError::LimitExceeded { limit, .. }) if limit == HOST_LIMIT)
        );

        // The first look at the images fails, before any device is asked for.
        let (slot, mut outcome) = (RuntimeSlot::default(), GpuOutcome::Clean);
        let dl = list_of(vec![image_fill(&"0f".repeat(32))]);
        let assets = LazyAssets { broken: true };
        let budget = RequestMemoryBudget::new(MIB);
        let failed = render_in_slot_reported(
            &slot,
            &dl,
            TARGET,
            &assets,
            &budget,
            &mut Vec::new(),
            &mut outcome,
        );
        assert!(failed.is_err());
        assert_eq!(outcome, GpuOutcome::NoDevice);
    }

    #[test]
    fn images_are_shared_only_under_a_content_hash_the_document_has() {
        let hash = "0f".repeat(32);
        let assets = OneAsset(hash.clone(), Vec::new());
        let check =
            |cmds, assets: &dyn AssetLookup| cached_images_are_valid(&list_of(cmds), assets);
        let valid = |cmds, assets: &dyn AssetLookup| check(cmds, assets).unwrap();
        assert!(cached_images_are_valid(&every_variant(), &NoAssets).unwrap());
        assert!(valid(vec![image_fill(&hash)], &assets));
        assert!(!valid(vec![image_fill(&hash)], &NoAssets));
        let lazy = LazyAssets { broken: false };
        assert!(valid(vec![image_fill(&hash)], &lazy));
        assert!(!valid(vec![image_fill("logo")], &lazy));
        let unreadable = check(vec![image_fill(&hash)], &LazyAssets { broken: true });
        assert!(
            matches!(unreadable, Err(DesignError::Render(_))),
            "{unreadable:?}"
        );
        let named = OneAsset("logo".to_owned(), Vec::new());
        assert!(!valid(vec![image_fill("logo")], &named));

        let mut stroke = every_variant().commands;
        stroke.retain(|cmd| matches!(cmd, PaintCmd::StrokePath { .. }));
        for cmd in &mut stroke {
            if let PaintCmd::StrokePath { paint, .. } = cmd {
                *paint = image_paint("logo");
            }
        }
        assert_eq!(stroke.len(), 1);
        assert!(!valid(stroke, &named));
        let (bool_id, transform) = (BooleanId(0), Transform2D::identity());
        let (node_size, blend_mode) = ([1.0; 2], crate::ir::BlendMode::Normal);
        let boolean_fill = PaintCmd::FillBoolean {
            bool_id,
            transform,
            node_size,
            paint: image_paint("logo"),
            blend_mode,
            opacity: 1.0,
        };
        let boolean_stroke = PaintCmd::StrokeBoolean {
            bool_id,
            transform,
            node_size,
            weight: 1.0,
            align: StrokeAlign::Center,
            paint: image_paint("logo"),
            blend_mode,
            opacity: 1.0,
        };
        for cmd in [boolean_fill, boolean_stroke] {
            assert!(!valid(vec![fill(PathId(0)), cmd], &named));
        }
    }

    #[test]
    fn a_document_never_draws_an_image_cached_for_another_one() {
        if gpu_or_skip("a_document_never_draws_an_image_cached").is_none() {
            return;
        }
        let slot = RuntimeSlot::default();
        let dl = list_of(vec![image_fill("logo")]);
        let draw = |assets: &dyn AssetLookup| render(&slot, &dl, assets, 8 * MIB).unwrap();
        let red = draw(&OneAsset("logo".to_owned(), png([255, 0, 0, 255])));
        let blue = draw(&OneAsset("logo".to_owned(), png([0, 0, 255, 255])));
        assert_eq!(
            (&red.0[..4], &blue.0[..4]),
            (&[255, 0, 0, 255][..], &[0, 0, 255, 255][..])
        );

        let hash = "0f".repeat(32);
        let dl = list_of(vec![image_fill(&hash)]);
        let assets = OneAsset(hash, png([255, 0, 0, 255]));
        assert!(render(&slot, &dl, &assets, 8 * MIB).unwrap().1.is_empty());
        let (pixels, codes) = render(&slot, &dl, &NoAssets, 8 * MIB).unwrap();
        assert_eq!(codes, ["MissingImageAsset"]);
        let empty = render(&slot, &list(|_| ()), &NoAssets, 8 * MIB).unwrap();
        assert_eq!(pixels, empty.0);
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod reuse_outcome_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_limit(result: DesignResult<()>, name: &str, attempted: u64, cap: u64) {
        match result {
            Err(DesignError::LimitExceeded { limit, actual, max }) => {
                assert_eq!((limit, actual, max), (name, attempted, cap));
            }
            other => panic!("expected LimitExceeded for {name}, got {other:?}"),
        }
    }

    #[test]
    fn default_tracker_uses_the_published_caps() {
        let tracker = GpuWorkTracker::default();
        assert_eq!(tracker.max_draw_calls(), MAX_GPU_DRAW_CALLS);
        assert_eq!(tracker.max_texel_ops(), MAX_GPU_TEXEL_OPS);
        assert_eq!((tracker.draw_calls(), tracker.texel_ops()), (0, 0));
    }

    #[test]
    fn exact_cap_is_accepted_and_one_more_is_rejected_unchanged() {
        let mut tracker = GpuWorkTracker::with_caps(10, 100);
        tracker.charge_draw_calls(4).unwrap();
        tracker.charge_draw_calls(6).unwrap();
        tracker.charge_texel_ops(100).unwrap();
        let at_cap = tracker.clone();
        assert_eq!((at_cap.draw_calls(), at_cap.texel_ops()), (10, 100));

        assert_limit(tracker.charge_draw_calls(1), "MAX_GPU_DRAW_CALLS", 11, 10);
        assert_limit(tracker.charge_texel_ops(1), "MAX_GPU_TEXEL_OPS", 101, 100);
        assert_eq!(tracker, at_cap);
        tracker.charge(0, 0).unwrap();
    }

    #[test]
    fn overflow_is_rejected_unchanged_even_with_an_unbounded_cap() {
        let mut tracker = GpuWorkTracker::with_caps(u64::MAX, u64::MAX);
        tracker.charge(1, 1).unwrap();
        let before = tracker.clone();
        assert_limit(
            tracker.charge_draw_calls(u64::MAX),
            "MAX_GPU_DRAW_CALLS",
            u64::MAX,
            u64::MAX,
        );
        assert_limit(
            tracker.charge_texel_ops(u64::MAX),
            "MAX_GPU_TEXEL_OPS",
            u64::MAX,
            u64::MAX,
        );
        assert_eq!(tracker, before);
    }

    #[test]
    fn combined_charge_is_all_or_nothing() {
        let mut tracker = GpuWorkTracker::with_caps(10, 100);
        tracker.charge(3, 30).unwrap();
        let before = tracker.clone();
        assert_limit(tracker.charge(1, 71), "MAX_GPU_TEXEL_OPS", 101, 100);
        assert_eq!(tracker, before);
        assert_limit(tracker.charge(8, 1), "MAX_GPU_DRAW_CALLS", 11, 10);
        assert_eq!(tracker, before);
        tracker.charge(7, 70).unwrap();
        assert_eq!((tracker.draw_calls(), tracker.texel_ops()), (10, 100));
    }
}
