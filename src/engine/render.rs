use crate::assets::WorkspaceAssetStore;
use crate::assets::png_budget::{
    decode_png_rgba_budgeted_precharged, enforce_budget_ceiling, read_and_decode_png_budgeted,
};
use crate::error::{DesignError, DesignResult};
use crate::fs::FileSection;
use crate::ir::{
    AkDesignDocument, AssetStore, CapabilityDiagnostic, CompiledFigArtifact, ParityReport,
    ParityTarget, RenderSettings, ResolvedView, RgbaImage, ThemeOverlay, extend_diagnostics_dedup,
    without_file_only,
};
use crate::kiwi::convert::{FigImportSource, RenderOnlyDocument, import_fig_for_render};
use crate::kiwi::render_scan::RenderScope;
use crate::limits::{DesignLimits, RequestMemoryBudget};
use crate::raster::frame::FrameTap;
use crate::raster::{RasterOptions, RasterOutput, Rasterizer};
use crate::traits::{ParitySession, RenderAndCompare};

use super::filter::{draw_target_from_rasterizer, resolve_authored_target_input};
use super::profiling::record_list_cache_outcome;
use super::render_session::validate_compared_target;
use super::{
    CompiledFig, CompiledFigBytes, DesignEngine, DiffPixelInputs, ListCacheStatus, RenderRequest,
    RenderResult, RenderedPngPayload, enforce_render_limits_before_raster, into_png_payload,
};

pub(super) struct RasterizedFrame {
    pub(super) output: RasterOutput,
    pub(super) is_budget_bound: bool,
}

impl DesignEngine {
    /// Renders `file` (or `node_id`, defaulting to the first page) under `req`.
    ///
    /// Uses the display-list cache when `req.list_cache` is [`crate::engine::ListCacheMode::ReadWrite`],
    /// replaying a verified hit without parsing, decoding, layout, shaping, or recording, and storing
    /// a safe cold render. For `.akd` inputs, cold runs compile to the `.fig` cache first and
    /// re-import for rasterization. Under [`crate::ir::RenderBackend::Auto`], falls back to CPU with
    /// a `"GpuFallbackToCpu"` diagnostic if GPU is unavailable or fails on a CPU-sized surface.
    ///
    /// If `.akort/design-cache` cannot take the compiled `.fig`, it is written to a file without a name in
    /// [`std::env::temp_dir`], or to memory charged to the request if that fails too, and the artifact has
    /// an empty `path`. Limits and result stay the same. With the display-list cache on, the status is
    /// [`ListCacheStatus::Unavailable`] and a `"DisplayListCacheUnavailable"` diagnostic says why; with the
    /// cache off, it stays [`ListCacheStatus::Off`] and a `"CompiledFigCacheUnavailable"` diagnostic does.
    ///
    /// # Errors
    /// Returns [`DesignError::InvalidParams`] for non-positive/non-finite `scale` or `max_edge == Some(0)`,
    /// [`DesignError::NotFound`] if the file, page, or `node_id` is missing, [`DesignError::LimitExceeded`]
    /// on edge/pixel/image/memory caps, [`DesignError::UnsupportedFeature`] for unavailable GPU,
    /// [`DesignError::Merge`] on concurrent cache/source mutation, or compile/render errors.
    pub fn render(
        &self,
        file: &str,
        node_id: Option<&str>,
        req: &RenderRequest,
    ) -> DesignResult<RenderResult> {
        self.profiled("render", || {
            let result = self.draw(file, node_id, req, None, false)?.result;
            record_list_cache_outcome(result.list_cache);
            Ok(result)
        })
    }

    /// Same as [`Self::render`], charging allocations to caller-provided `budget`.
    ///
    /// Always keeps the display-list cache [`ListCacheStatus::Off`] regardless of `req.list_cache`,
    /// because another holder of `budget` can change available memory concurrently. A compiled `.fig` that
    /// `.akort/design-cache` cannot take is reported as `"CompiledFigCacheUnavailable"` only.
    ///
    /// # Errors
    /// Returns [`DesignError::LimitExceeded`] if `budget` exceeds [`crate::limits::MAX_PEAK_REQUEST_BYTES`]
    /// or runs out, plus all errors of [`Self::render`].
    pub fn render_with_budget(
        &self,
        file: &str,
        node_id: Option<&str>,
        req: &RenderRequest,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<RenderResult> {
        self.profiled("render_with_budget", || {
            enforce_budget_ceiling(budget)?;
            let result = self.draw(file, node_id, req, Some(budget), false)?.result;
            record_list_cache_outcome(result.list_cache);
            Ok(result)
        })
    }

    /// Renders `file` (or `node_id`) directly from linked `.akd` or streamed `.fig` without writing an intermediate compiled `.fig` cache entry.
    ///
    /// For `.akd` inputs, `RenderResult::artifact` has empty `path`/`sha256` and `bytes_len == 0`.
    ///
    /// # Errors
    /// Returns the same validation, lookup, limit, backend, and render errors as [`Self::render`].
    pub fn render_direct(
        &self,
        file: &str,
        node_id: Option<&str>,
        req: &RenderRequest,
    ) -> DesignResult<RenderResult> {
        self.profiled("render_direct", || {
            let result = self.render_direct_inner(file, node_id, req, None)?;
            record_list_cache_outcome(result.list_cache);
            Ok(result)
        })
    }

    /// Same as [`Self::render_direct`], charging allocations to caller-provided `budget`.
    ///
    /// # Errors
    /// Returns [`DesignError::LimitExceeded`] if `budget` exceeds [`crate::limits::MAX_PEAK_REQUEST_BYTES`]
    /// or runs out, plus all errors of [`Self::render_direct`].
    pub fn render_direct_with_budget(
        &self,
        file: &str,
        node_id: Option<&str>,
        req: &RenderRequest,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<RenderResult> {
        self.profiled("render_direct_with_budget", || {
            enforce_budget_ceiling(budget)?;
            let result = self.render_direct_inner(file, node_id, req, Some(budget))?;
            record_list_cache_outcome(result.list_cache);
            Ok(result)
        })
    }

    fn render_direct_inner(
        &self,
        file: &str,
        node_id: Option<&str>,
        req: &RenderRequest,
        budget: Option<&RequestMemoryBudget>,
    ) -> DesignResult<RenderResult> {
        let targets = node_id.as_ref().map(std::slice::from_ref);
        let scope = RenderScope::for_targets(targets, req.viewport.is_some(), req.known_scale());
        let inputs = self.load_doc_assets_for_direct_render(
            file,
            req.overlay.as_ref(),
            scope,
            budget,
            Some(req),
        )?;
        let mut output = self.render_doc_to_raster_output_with_limits(
            &inputs.doc,
            inputs.assets,
            inputs.overlay.as_ref(),
            node_id,
            req,
            &inputs.budget,
            &inputs.limits,
        )?;
        extend_diagnostics_dedup(&mut output.diagnostics, inputs.diagnostics);
        Ok(RenderResult {
            artifact: inputs.artifact,
            output,
            list_cache: ListCacheStatus::Off,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_doc_with_limits(
        &self,
        doc: &AkDesignDocument,
        assets: AssetStore,
        overlay: Option<&ThemeOverlay>,
        node_id: Option<&str>,
        req: &RenderRequest,
        budget: &RequestMemoryBudget,
        limits: &DesignLimits,
        tap: Option<&mut dyn FrameTap>,
    ) -> DesignResult<(RasterizedFrame, WorkspaceAssetStore)> {
        let limits = limits.clamped_to_hard_ceilings();
        let resolved_node = node_id
            .map(|raw| resolve_authored_target_input(doc, raw))
            .transpose()?;
        // Without a node the raster draws the first page.
        let target = resolved_node
            .as_deref()
            .or_else(|| doc.pages.first().map(|page| page.id.as_str()));
        let resolved = self.resolve_linked_view_scoped(
            doc,
            overlay,
            req.viewport.as_ref(),
            &limits,
            target.as_ref().map(std::slice::from_ref),
        )?;
        let assets = WorkspaceAssetStore::from_asset_store(assets);
        let frame = self.draw_resolved_with_limits(
            doc,
            &resolved,
            &assets,
            resolved_node.as_deref(),
            req,
            budget,
            &limits,
            tap,
        )?;
        Ok((frame, assets))
    }

    #[allow(clippy::too_many_arguments)]
    fn render_doc_to_raster_output_with_limits(
        &self,
        doc: &AkDesignDocument,
        assets: AssetStore,
        overlay: Option<&ThemeOverlay>,
        node_id: Option<&str>,
        req: &RenderRequest,
        budget: &RequestMemoryBudget,
        limits: &DesignLimits,
    ) -> DesignResult<RasterOutput> {
        Ok(self
            .draw_doc_with_limits(doc, assets, overlay, node_id, req, budget, limits, None)?
            .0
            .output)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_resolved_with_limits(
        &self,
        doc: &AkDesignDocument,
        resolved: &ResolvedView,
        asset_store: &WorkspaceAssetStore,
        node_id: Option<&str>,
        req: &RenderRequest,
        budget: &RequestMemoryBudget,
        limits: &DesignLimits,
        tap: Option<&mut dyn FrameTap>,
    ) -> DesignResult<RasterizedFrame> {
        let effective_limits = limits.clamped_to_hard_ceilings();
        let effective_budget = Self::effective_budget(Some(budget), &effective_limits);
        let assets = asset_store.as_asset_store();
        enforce_render_limits_before_raster(
            doc,
            resolved,
            assets,
            node_id,
            req,
            &effective_limits,
        )?;
        let rasterizer = Rasterizer::new_with_cosmic_shaper(
            doc,
            resolved,
            asset_store,
            &self.shaper,
            &self.icons,
        )
        .with_limits(effective_limits);
        let opts = RasterOptions {
            scale: req.scale,
            max_edge: req.max_edge,
            background: req.background,
            budget: effective_budget,
            backend: req.backend,
            rounding: req.rounding,
            look: req.look,
            emoji: self.emoji_source(req).clone(),
            font_dirs: self.config.font_dirs.clone(),
        };
        let drawn = draw_target_from_rasterizer(doc, resolved, &rasterizer, node_id, &opts, tap)?;
        let is_budget_bound = drawn.is_budget_bound;
        let mut output = drawn.into_output(&opts.budget, self.png_compression())?;
        let fonts = self.shaper.font_diagnostics().to_vec();
        extend_diagnostics_dedup(&mut output.diagnostics, fonts);
        // Reopening re-checks each file identity, in case a decoder hid a mid-render change.
        for source in assets.lazy_sources.values() {
            source.open()?;
        }
        Ok(RasterizedFrame {
            output,
            is_budget_bound,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn rasterize_resolved_with_limits(
        &self,
        doc: &AkDesignDocument,
        resolved: &ResolvedView,
        asset_store: &WorkspaceAssetStore,
        node_id: Option<&str>,
        req: &RenderRequest,
        budget: &RequestMemoryBudget,
        limits: &DesignLimits,
    ) -> DesignResult<RasterOutput> {
        Ok(self
            .draw_resolved_with_limits(
                doc,
                resolved,
                asset_store,
                node_id,
                req,
                budget,
                limits,
                None,
            )?
            .output)
    }

    pub(super) fn render_compiled_fig_to_png_payload_with_limits(
        &self,
        compiled: CompiledFigBytes,
        node_id: Option<&str>,
        req: &RenderRequest,
        budget: &RequestMemoryBudget,
        limits: &DesignLimits,
    ) -> DesignResult<(CompiledFigArtifact, RenderedPngPayload)> {
        let result = self
            .render_from_compiled_fig_payload_with_limits(compiled, node_id, req, budget, limits)?;
        Ok((result.artifact, into_png_payload(result.output)))
    }

    pub(super) fn decode_rendered_png_with_limits(
        &self,
        payload: RenderedPngPayload,
        limits: &DesignLimits,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<(RgbaImage, Vec<CapabilityDiagnostic>)> {
        let RenderedPngPayload {
            png_bytes,
            diagnostics,
            backend_used: _,
            png_guard: _guard,
        } = payload;
        let effective_limits = limits.clamped_to_hard_ceilings();
        let rgba =
            decode_png_rgba_budgeted_precharged(&png_bytes, &effective_limits, true, budget)?;
        Ok((rgba, diagnostics))
    }

    pub(super) fn render_from_compiled_fig_payload_with_limits(
        &self,
        compiled: CompiledFigBytes,
        node_id: Option<&str>,
        req: &RenderRequest,
        budget: &RequestMemoryBudget,
        limits: &DesignLimits,
    ) -> DesignResult<RenderResult> {
        let CompiledFigBytes {
            artifact,
            fig_bytes,
            guard,
            diagnostics,
        } = compiled;
        let targets = node_id.as_ref().map(std::slice::from_ref);
        let scope = RenderScope::for_targets(targets, req.viewport.is_some(), req.known_scale());
        let source = FigImportSource::Bytes(&fig_bytes);
        let mut imported = import_fig_for_render(source, scope, budget, limits)?;
        imported.0.mark_compiled_from_akdesign();
        drop((fig_bytes, guard));
        let compiled = CompiledFig {
            artifact,
            diagnostics,
        };
        self.render_imported_fig_with_limits(compiled, imported, node_id, req, budget, limits)
    }

    /// Pins the cached file behind `artifact`; call it under the read lock that covered the compile.
    pub(super) fn open_compiled_fig_section(
        &self,
        artifact: &CompiledFigArtifact,
        limits: &DesignLimits,
    ) -> DesignResult<FileSection> {
        let section = self.open_fig_section(&artifact.path, limits)?;
        check_compiled_fig(&section, artifact)?;
        Ok(section)
    }

    fn render_imported_fig_with_limits(
        &self,
        compiled: CompiledFig,
        (doc, assets): (RenderOnlyDocument, AssetStore),
        node_id: Option<&str>,
        req: &RenderRequest,
        budget: &RequestMemoryBudget,
        limits: &DesignLimits,
    ) -> DesignResult<RenderResult> {
        let mut output = self.render_doc_to_raster_output_with_limits(
            &doc, assets, None, node_id, req, budget, limits,
        )?;
        extend_diagnostics_dedup(
            &mut output.diagnostics,
            without_file_only(compiled.diagnostics),
        );
        Ok(RenderResult {
            artifact: compiled.artifact,
            output,
            list_cache: ListCacheStatus::Off,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_doc_to_png_payload_with_limits(
        &self,
        doc: &AkDesignDocument,
        assets: AssetStore,
        overlay: Option<&ThemeOverlay>,
        node_id: Option<&str>,
        req: &RenderRequest,
        budget: &RequestMemoryBudget,
        limits: &DesignLimits,
    ) -> DesignResult<RenderedPngPayload> {
        Ok(into_png_payload(
            self.render_doc_to_raster_output_with_limits(
                doc, assets, overlay, node_id, req, budget, limits,
            )?,
        ))
    }

    pub(super) fn render_and_load_diff_rgba(
        &self,
        file: &str,
        target: &str,
        node_id: Option<&str>,
        scale: f32,
    ) -> DesignResult<DiffPixelInputs> {
        let peeked = self.peek_manifest_under_fence()?;
        let effective_budget =
            RequestMemoryBudget::new(peeked.effective_limits.max_peak_request_bytes);
        let fs = self.fs_for_limits(&peeked.effective_limits)?;
        let req = RenderRequest {
            scale,
            ..RenderRequest::default()
        };
        // Drop compiled doc, asset blobs, and raster image before decoding PNGs for diffing.
        let (compiled, resolved_node) = self.compile_fig_bytes_for_target_with_peeked(
            file,
            node_id,
            None,
            None,
            &effective_budget,
            &peeked,
            false,
        )?;
        let (artifact, rendered) = self.render_compiled_fig_to_png_payload_with_limits(
            compiled,
            resolved_node.as_deref(),
            &req,
            &effective_budget,
            &peeked.effective_limits,
        )?;
        let (rgba_a, diagnostics) = self.decode_rendered_png_with_limits(
            rendered,
            &peeked.effective_limits,
            &effective_budget,
        )?;
        let rgba_b =
            read_and_decode_png_budgeted(&fs, target, &peeked.effective_limits, &effective_budget)?;
        Ok(DiffPixelInputs {
            artifact,
            rgba_a,
            rgba_b,
            diagnostics,
            effective_limits: peeked.effective_limits,
            effective_budget,
        })
    }
}

/// The importer must read the bytes that the compile wrote.
pub(super) fn check_compiled_fig(
    section: &FileSection,
    artifact: &CompiledFigArtifact,
) -> DesignResult<()> {
    if section.digest()?.sha256 == artifact.sha256 {
        return Ok(());
    }
    Err(DesignError::Merge(format!(
        "compiled file `{}` changed concurrently before it was rendered",
        section.label()
    )))
}

impl RenderAndCompare for DesignEngine {
    fn render_and_compare(&self, target: &ParityTarget) -> DesignResult<ParityReport> {
        self.render_and_compare_with(target, RenderSettings::default())
    }

    fn render_and_compare_with(
        &self,
        target: &ParityTarget,
        settings: RenderSettings,
    ) -> DesignResult<ParityReport> {
        validate_compared_target(target)?;
        self.open_target_session(&[target])?
            .render_and_compare(target, settings)
    }

    fn open_parity_session(
        &self,
        targets: &[&ParityTarget],
    ) -> DesignResult<Option<Box<dyn ParitySession + '_>>> {
        Ok(Some(Box::new(self.open_target_session(targets)?)))
    }
}

#[cfg(test)]
#[path = "render_backdrop_tests.rs"]
mod backdrop_tests;
