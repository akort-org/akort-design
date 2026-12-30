//! How a picture is drawn, whether its display list is recorded, decoded or cut out of another one.

use std::cell::OnceCell;

use sha2::{Digest, Sha256};

use super::display_list::{
    DisplayList, NodeNotes, record_node_display_list, record_node_frame, record_page_display_list,
    record_page_frame,
};
use super::halo::compute_supersample_halo_pad_seeded;
use super::supersample::draw_on_cpu;
use super::surface::{PixelLimit, PngCompression, encode_rgba_png_reported};
use super::transforms::{StandaloneTarget, compute_page_crop_bounds, resolve_standalone_target};
use super::{ArtboardRender, RasterOptions, RasterOutput, Rasterizer};
use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, CapabilityDiagnostic, ColorRgba, NodeCrumb, NodeId, NodeKind, OccurrenceId,
    PageMeta, RenderBackend, ResolvedRenderBackend, RgbaImage, Transform2D, gpu_fallback_diag,
};
use crate::layout::{ResolvedOccurrence, resolve_root_occurrence};
use crate::limits::{RequestMemoryBudget, ReservationHandle};
use crate::traits::AssetLookup;
use crate::variables::resolve::page_background;

const GPU_UNAVAILABLE: Option<&str> = if cfg!(not(feature = "gpu")) {
    Some("GPU backend requires the `gpu` crate feature")
} else if cfg!(target_arch = "wasm32") {
    Some("blocking GPU rendering is unavailable on wasm32; use `WasmGpuRenderer`")
} else {
    None
};

/// What a picture for `backend` must keep to, before it is known whether a GPU fails.
pub(crate) fn pixel_limit(backend: RenderBackend) -> PixelLimit {
    if backend == RenderBackend::Cpu || GPU_UNAVAILABLE.is_some() {
        PixelLimit::CPU
    } else {
        PixelLimit::GPU
    }
}

/// Whether the CPU may draw a picture that the GPU failed to draw; the error names both limits.
#[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
fn ensure_cpu_can_replace_gpu(size: [u32; 2], failed: &DesignError) -> DesignResult<()> {
    if PixelLimit::CPU.check(size).is_ok() {
        return Ok(());
    }
    let ([width, height], [cpu, gpu]) = (size, [PixelLimit::CPU, PixelLimit::GPU]);
    Err(DesignError::Render(format!(
        "the GPU failed to draw {width}x{height} px ({failed}), and that is too large for the CPU: {} is {}, {} is {}",
        cpu.name, cpu.max, gpu.name, gpu.max
    )))
}

fn ensure_backend_available(backend: RenderBackend) -> DesignResult<()> {
    match GPU_UNAVAILABLE {
        Some(reason) if backend == RenderBackend::Gpu => {
            Err(DesignError::UnsupportedFeature(reason.to_owned()))
        }
        _ => Ok(()),
    }
}

/// What is known about a picture before its list.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct FrameHead {
    /// Of the crop, in units of the scene; a side below 1 is drawn as 1.
    pub(crate) size: [f32; 2],
    pub(crate) background: Option<ColorRgba>,
}

impl FrameHead {
    /// Width and height in pixels, and the scale after `max_edge`.
    pub(crate) fn surface_size(&self, opts: &RasterOptions) -> DesignResult<(u32, u32, f32)> {
        let [width, height] = self.size.map(|side| side.max(1.0));
        opts.surface_size(width, height)
    }
}

/// A picture before it is encoded. Its list is dropped already.
#[derive(Debug)]
pub(crate) struct DrawnFrame {
    pub(crate) image: RgbaImage,
    pub(crate) scale: f32,
    pub(crate) diagnostics: Vec<CapabilityDiagnostic>,
    pub(crate) backend_used: ResolvedRenderBackend,
    /// Whether free memory decided how it was drawn.
    pub(crate) is_budget_bound: bool,
}

impl DrawnFrame {
    pub(crate) fn into_output(
        mut self,
        budget: &RequestMemoryBudget,
        compression: PngCompression,
    ) -> DesignResult<RasterOutput> {
        let (png_bytes, png_res) =
            encode_rgba_png_reported(&self.image, budget, compression, &mut self.diagnostics)?;
        let png_sha256 = hex::encode(Sha256::digest(&png_bytes));
        crate::perf::count(
            crate::perf::Counter::PeakRequestBytes,
            budget.peak_bytes() as u64,
        );
        Ok(RasterOutput {
            image: self.image,
            png_bytes,
            png_sha256,
            scale_applied: self.scale,
            diagnostics: self.diagnostics,
            backend_used: self.backend_used,
            budget_guard: ReservationHandle::from_reservation(png_res),
        })
    }
}

/// Sees a list between recording and replay.
pub(crate) trait FrameTap {
    fn notes(&self) -> NodeNotes<'_>;
    fn metadata(&self) -> &RequestMemoryBudget;
    /// Keeps its own errors; the render goes on whatever happens here.
    ///
    /// `outside` names what is around the recorded nodes: their page, then the ancestors of the target from the outermost.
    fn recorded(
        &mut self,
        head: FrameHead,
        list: &DisplayList,
        halo_pad: u32,
        outside: Vec<NodeCrumb>,
    );
}

/// Draws the list that `record` returns, on the backend of `opts`.
///
/// `record` runs once, after the size check and, on the CPU, after the surface is reserved. Only the CPU calls `halo_pad`.
pub(crate) fn render_frame(
    head: FrameHead,
    opts: &RasterOptions,
    assets: &dyn AssetLookup,
    record: impl FnOnce() -> DesignResult<DisplayList>,
    halo_pad: &dyn Fn() -> u32,
) -> DesignResult<DrawnFrame> {
    ensure_backend_available(opts.backend)?;
    #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
    if opts.backend != RenderBackend::Cpu {
        return draw_on_gpu(head, opts, assets, record, halo_pad);
    }
    let fallback = GPU_UNAVAILABLE
        .filter(|_| opts.backend != RenderBackend::Cpu)
        .map(gpu_fallback_diag);
    draw_on_cpu(head, opts, assets, fallback, record, halo_pad)
}

#[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
fn draw_on_gpu(
    head: FrameHead,
    opts: &RasterOptions,
    assets: &dyn AssetLookup,
    record: impl FnOnce() -> DesignResult<DisplayList>,
    halo_pad: &dyn Fn() -> u32,
) -> DesignResult<DrawnFrame> {
    use super::gpu::{self, GpuOutcome};

    let (width, height, scale) = head.surface_size(opts)?;
    // Refuses what cannot fit before anything is recorded.
    let pixels = PixelLimit::GPU.check([width, height])?;
    drop(opts.budget.try_reserve(pixels.saturating_mul(4))?);
    let mut list = record()?;
    // The list may be recorded relative to another origin than the crop of the frame.
    let [crop_x, crop_y, ..] = list.crop_bounds;

    let target = gpu::replay::GpuReplayTarget {
        viewport_ts: Transform2D {
            m00: scale,
            m01: 0.0,
            m02: -crop_x * scale,
            m10: 0.0,
            m11: scale,
            m12: -crop_y * scale,
        },
        eff_scale: scale,
        target_size: [width, height],
        background: head.background,
        rounding: opts.rounding,
        look: opts.look,
    };
    let (mut replayed, mut outcome) = (Vec::new(), GpuOutcome::default());
    let rendered = gpu::render_display_list_reported_blocking(
        &list,
        target,
        assets,
        &opts.budget,
        &mut replayed,
        &mut outcome,
    );
    let (pixels, pixels_res) = match rendered {
        Ok(rendered) => rendered,
        Err(err) if opts.backend == RenderBackend::Auto => {
            ensure_cpu_can_replace_gpu([width, height], &err)?;
            let fallback = Some(gpu_fallback_diag(&err.to_string()));
            let mut frame = draw_on_cpu(head, opts, assets, fallback, || Ok(list), halo_pad)?;
            // A device that failed once may draw the same list the next time.
            frame.is_budget_bound |= outcome != GpuOutcome::NoDevice;
            return Ok(frame);
        }
        Err(err) => return Err(err),
    };
    let mut diagnostics = std::mem::take(&mut list.diagnostics);
    // Release the IR reservation before PNG encoding charges the same budget.
    drop(list);
    crate::ir::extend_diagnostics_dedup(&mut diagnostics, replayed);
    Ok(DrawnFrame {
        image: RgbaImage {
            width,
            height,
            pixels,
            budget_guard: ReservationHandle::from_reservation(pixels_res),
        },
        scale,
        diagnostics,
        backend_used: ResolvedRenderBackend::Gpu,
        is_budget_bound: outcome == GpuOutcome::MemoryLimited,
    })
}

/// The page that holds `top`, an occurrence that no other encloses.
fn page_around<'a>(
    doc: &'a AkDesignDocument,
    top: &ResolvedOccurrence<'_>,
) -> Option<&'a PageMeta> {
    let holds_top = |id: &NodeId| *id == top.source_id || *id == top.node.id;
    let mut pages = doc.pages.iter();
    pages.find(|page| page.root_children.iter().any(holds_top))
}

fn page_crumb(page: &PageMeta) -> NodeCrumb {
    NodeCrumb {
        node_id: page.id.clone(),
        occurrence_id: None,
        name: page.name.clone(),
        kind: NodeKind::Canvas,
    }
}

/// The page and the ancestors of `target`, from the outermost; without the page if none holds it.
fn crumbs_around(doc: &AkDesignDocument, target: &StandaloneTarget<'_>) -> Vec<NodeCrumb> {
    let ancestors = || target.ancestors.iter().map(|placed| &placed.occ);
    let page = page_around(doc, ancestors().next().unwrap_or(&target.occ));
    let crumb = |occ: &ResolvedOccurrence<'_>| NodeCrumb {
        node_id: occ.source_id.clone(),
        occurrence_id: Some(occ.occ_id.clone()),
        name: occ.node.name.clone(),
        kind: occ.node.kind,
    };
    let page = page.map(page_crumb).into_iter();
    page.chain(ancestors().map(crumb)).collect()
}

/// Where the walk for the halo of a frame starts.
struct HaloRoots<'r> {
    roots: &'r [(OccurrenceId, NodeId)],
    /// World transform and parent origin of a single root.
    seed: Option<(Transform2D, Option<(f32, f32)>)>,
}

impl Rasterizer<'_> {
    /// Renders a page or standalone node to RGBA and deterministic PNG under `opts`.
    ///
    /// Under [`RenderBackend::Auto`], falls back to CPU with a `"GpuFallbackToCpu"` diagnostic if
    /// GPU is unavailable or fails and the surface fits [`crate::limits::MAX_CPU_RENDER_PIXELS`].
    ///
    /// # Errors
    /// Returns [`DesignError::NotFound`] if `node_id` is absent, [`DesignError::UnsupportedFeature`]
    /// if [`RenderBackend::Gpu`] is requested without GPU support, [`DesignError::InvalidParams`]
    /// on invalid scale/bounds, [`DesignError::LimitExceeded`] on pixel/edge/budget caps, or
    /// [`DesignError::Render`] if GPU fails on a surface too large for CPU fallback.
    pub fn render_node(
        &self,
        node_id: &NodeId,
        opts: &RasterOptions,
    ) -> DesignResult<RasterOutput> {
        self.draw(node_id, opts, None)?
            .into_output(&opts.budget, PngCompression::default())
    }

    /// Draws a page or a node as [`Self::render_node`] does. `tap` sees the list, and what it notes changes nothing in the picture.
    pub(crate) fn draw(
        &self,
        node_id: &NodeId,
        opts: &RasterOptions,
        tap: Option<&mut dyn FrameTap>,
    ) -> DesignResult<DrawnFrame> {
        ensure_backend_available(opts.backend)?;
        if let Some(page) = self.doc.pages.iter().find(|page| &page.id == node_id) {
            return self.draw_page(page, opts, tap);
        }
        let target = self.standalone_target(node_id)?;
        let (_, _, width, height) = target.crop_bounds;
        let head = FrameHead {
            size: [width, height],
            background: opts.background,
        };
        let halo = HaloRoots {
            roots: &[(target.occ.occ_id.clone(), target.occ.source_id.clone())],
            seed: Some((target.root_world_ts, target.parent_origin)),
        };
        self.draw_recorded(
            head,
            opts,
            halo,
            tap,
            |tap| self.record_target(&target, opts, tap),
            || crumbs_around(self.doc, &target),
        )
    }

    fn draw_page(
        &self,
        page: &PageMeta,
        opts: &RasterOptions,
        tap: Option<&mut dyn FrameTap>,
    ) -> DesignResult<DrawnFrame> {
        let crop: [f32; 4] = compute_page_crop_bounds(self.doc, self.resolved, page).into();
        let roots: Vec<(OccurrenceId, NodeId)> = (page.root_children.iter())
            .filter_map(|child| resolve_root_occurrence(self.doc, self.resolved, child))
            .map(|occ| (occ.occ_id, occ.source_id))
            .collect();
        let background = match opts.background {
            Some(asked) => Some(asked),
            None => page_background(self.doc, &self.resolved.tokens, page)?,
        };
        let head = FrameHead {
            size: [crop[2], crop[3]],
            background,
        };
        let halo = HaloRoots {
            roots: &roots,
            seed: None,
        };
        let record = |tap: Option<&dyn FrameTap>| {
            let inputs = self.record_inputs_for(opts);
            match tap {
                None => record_page_display_list(inputs, &roots, crop, background),
                Some(tap) => {
                    let (notes, metadata) = (tap.notes(), tap.metadata());
                    record_page_frame(inputs, &roots, crop, background, notes, metadata)
                }
            }
        };
        self.draw_recorded(head, opts, halo, tap, record, || vec![page_crumb(page)])
    }

    fn draw_recorded(
        &self,
        head: FrameHead,
        opts: &RasterOptions,
        halo: HaloRoots<'_>,
        tap: Option<&mut dyn FrameTap>,
        record: impl FnOnce(
            Option<&dyn FrameTap>,
        ) -> DesignResult<(DisplayList, Vec<CapabilityDiagnostic>)>,
        outside: impl FnOnce() -> Vec<NodeCrumb>,
    ) -> DesignResult<DrawnFrame> {
        let (_, _, scale) = head.surface_size(opts)?;
        let found_pad = OnceCell::new();
        let halo_pad = || {
            *found_pad.get_or_init(|| {
                compute_supersample_halo_pad_seeded(
                    self.doc,
                    self.resolved,
                    Some(halo.roots),
                    halo.seed,
                    (scale, opts.look.kernel),
                )
            })
        };
        let record_and_show = || {
            let _span = crate::perf::span(crate::perf::Stage::DisplayListRecord);
            let list = match tap {
                None => record(None)?.0,
                Some(tap) => {
                    let (list, _) = record(Some(&*tap))?;
                    tap.recorded(head, &list, halo_pad(), outside());
                    list
                }
            };
            crate::perf::count(
                crate::perf::Counter::DisplayListCommands,
                list.commands.len() as u64,
            );
            Ok(list)
        };
        render_frame(head, opts, self.assets, record_and_show, &halo_pad)
    }

    /// Records the commands that [`Self::render_node`] replays for a node other than a page.
    pub fn record_node(
        &self,
        node_id: &NodeId,
        opts: &RasterOptions,
    ) -> DesignResult<(DisplayList, Vec<CapabilityDiagnostic>)> {
        self.record_target(&self.standalone_target(node_id)?, opts, None)
    }

    fn standalone_target(&self, node_id: &NodeId) -> DesignResult<StandaloneTarget<'_>> {
        resolve_standalone_target(self.doc, self.resolved, node_id)
            .ok_or_else(|| DesignError::NotFound(format!("node `{node_id}` not found")))
    }

    fn page(&self, page_id: &NodeId) -> DesignResult<&PageMeta> {
        let mut pages = self.doc.pages.iter();
        pages
            .find(|page| &page.id == page_id)
            .ok_or_else(|| DesignError::NotFound(format!("page `{page_id}` not found")))
    }

    fn record_target(
        &self,
        target: &StandaloneTarget<'_>,
        opts: &RasterOptions,
        tap: Option<&dyn FrameTap>,
    ) -> DesignResult<(DisplayList, Vec<CapabilityDiagnostic>)> {
        let (_, _, base_w, base_h) = target.crop_bounds;
        let export_scale = opts
            .surface_size(base_w.max(1.0), base_h.max(1.0))
            .ok()
            .map(|(_, _, scale)| scale);
        let inputs = self.record_inputs_for(opts);
        let background = opts.background;
        let Some(tap) = tap else {
            return record_node_display_list(inputs, target, background, export_scale);
        };
        let (notes, metadata) = (tap.notes(), tap.metadata());
        record_node_frame(inputs, target, background, export_scale, notes, metadata)
    }

    /// Renders an entire page cropped to its root children under `opts`.
    ///
    /// # Errors
    /// Returns [`DesignError::NotFound`] if `page_id` is absent, or the same backend, limit, and
    /// render errors as [`Self::render_node`].
    pub fn render_page(
        &self,
        page_id: &NodeId,
        opts: &RasterOptions,
    ) -> DesignResult<RasterOutput> {
        ensure_backend_available(opts.backend)?;
        self.page(page_id)?;
        self.render_node(page_id, opts)
    }

    /// Renders each root child of `page_id` in order, invoking `on_artboard` per item so callers can drop outputs as they stream.
    ///
    /// # Errors
    /// Returns [`DesignError::NotFound`] if `page_id` is missing, any render error from [`Self::render_node`], or the first error from `on_artboard`.
    pub fn render_artboards_streaming<F>(
        &self,
        page_id: &NodeId,
        opts: &RasterOptions,
        mut on_artboard: F,
    ) -> DesignResult<()>
    where
        F: FnMut(ArtboardRender) -> DesignResult<()>,
    {
        ensure_backend_available(opts.backend)?;
        let page = self.page(page_id)?;
        for child_id in &page.root_children {
            let output = self.render_node(child_id, opts)?;
            on_artboard(ArtboardRender {
                node_id: child_id.clone(),
                output,
            })?;
        }
        Ok(())
    }

    /// Renders all root children of `page_id` and collects them into a `Vec`.
    ///
    /// # Errors
    /// Returns the same errors as [`Self::render_artboards_streaming`].
    pub fn render_artboards(
        &self,
        page_id: &NodeId,
        opts: &RasterOptions,
    ) -> DesignResult<Vec<(NodeId, RasterOutput)>> {
        let mut results = Vec::new();
        self.render_artboards_streaming(page_id, opts, |artboard| {
            results.push(artboard.into_parts());
            Ok(())
        })?;
        Ok(results)
    }
}

#[cfg(test)]
#[path = "frame_tests.rs"]
mod tests;
