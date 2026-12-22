use crate::assets::WorkspaceAssetStore;
use crate::assets::png_budget::{
    decode_png_rgba_budgeted_precharged, enforce_budget_ceiling, read_and_decode_png_budgeted,
};
use crate::error::{DesignError, DesignResult};
use crate::fs::FileSection;
use crate::ir::{
    AkDesignDocument, AssetStore, CapabilityDiagnostic, CompiledFigArtifact, DiffOptions,
    ParityReport, ParityTarget, ParseMode, RenderBackend, RgbaImage, ThemeOverlay,
};
use crate::kiwi::convert::{
    FigImportSource, import_fig_source_with_budget_and_limits, import_fig_with_budget_and_limits,
};
use crate::limits::{DesignLimits, RequestMemoryBudget};
use crate::linker::sha256_hex;
use crate::raster::{RasterOptions, RasterOutput, Rasterizer};
use crate::traits::RenderAndCompare;

use super::filter::{
    build_parity_overlay, format_capability_diagnostics, render_target_from_rasterizer,
    validate_render_request,
};
use super::load::is_fig_path;
use super::{
    CompileFigOptions, CompiledFig, CompiledFigBytes, DesignEngine, DiffPixelInputs, RenderRequest,
    RenderResult, RenderedPngPayload, SSIM_CHECK_DISABLED, diff_rgba_normalized,
    enforce_render_limits_before_raster, extend_diagnostics_dedup, into_png_payload,
};

impl DesignEngine {
    pub fn render(
        &self,
        file: &str,
        node_id: Option<&str>,
        req: &RenderRequest,
    ) -> DesignResult<RenderResult> {
        self.render_inner(file, node_id, req, None)
    }

    pub fn render_with_budget(
        &self,
        file: &str,
        node_id: Option<&str>,
        req: &RenderRequest,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<RenderResult> {
        enforce_budget_ceiling(budget)?;
        self.render_inner(file, node_id, req, Some(budget))
    }

    fn render_inner(
        &self,
        file: &str,
        node_id: Option<&str>,
        req: &RenderRequest,
        budget: Option<&RequestMemoryBudget>,
    ) -> DesignResult<RenderResult> {
        if is_fig_path(file) {
            return self.render_direct_inner(file, node_id, req, budget);
        }
        let (compiled, section, effective_limits, effective_budget) =
            self.tx.with_read_lock(|| {
                let peeked = self.peek_manifest_under_fence()?;
                let effective_budget = Self::effective_budget(budget, &peeked.effective_limits);
                validate_render_request(req)?;
                let compiled = self.compile_fig_artifact_with_peeked(
                    file,
                    req.overlay.as_ref(),
                    req.viewport.as_ref(),
                    &effective_budget,
                    &peeked,
                )?;
                let section =
                    self.open_compiled_fig_section(&compiled.artifact, &peeked.effective_limits)?;
                Ok((compiled, section, peeked.effective_limits, effective_budget))
            })?;
        self.render_from_compiled_fig_section_with_limits(
            compiled,
            &section,
            node_id,
            req,
            &effective_budget,
            &effective_limits,
        )
    }

    pub fn render_direct(
        &self,
        file: &str,
        node_id: Option<&str>,
        req: &RenderRequest,
    ) -> DesignResult<RenderResult> {
        self.render_direct_inner(file, node_id, req, None)
    }

    pub fn render_direct_with_budget(
        &self,
        file: &str,
        node_id: Option<&str>,
        req: &RenderRequest,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<RenderResult> {
        enforce_budget_ceiling(budget)?;
        self.render_direct_inner(file, node_id, req, Some(budget))
    }

    fn render_direct_inner(
        &self,
        file: &str,
        node_id: Option<&str>,
        req: &RenderRequest,
        budget: Option<&RequestMemoryBudget>,
    ) -> DesignResult<RenderResult> {
        let inputs =
            self.load_doc_assets_for_direct_render(file, req.overlay.as_ref(), budget, Some(req))?;
        let output = self.render_doc_to_raster_output_with_limits(
            &inputs.doc,
            inputs.assets,
            inputs.overlay.as_ref(),
            node_id,
            req,
            &inputs.budget,
            &inputs.limits,
        )?;
        Ok(RenderResult {
            artifact: inputs.artifact,
            output,
        })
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
        let effective_limits = limits.clamped_to_hard_ceilings();
        let effective_budget = Self::effective_budget(Some(budget), &effective_limits);
        let resolved = self.resolve_linked_view_with_limits(
            doc,
            overlay,
            req.viewport.as_ref(),
            &effective_limits,
        )?;
        enforce_render_limits_before_raster(
            doc,
            &resolved,
            &assets,
            node_id,
            req,
            &effective_limits,
        )?;
        let streamed_sources: Vec<_> = assets.lazy_sources.values().cloned().collect();
        let asset_store = WorkspaceAssetStore::from_asset_store(assets);
        let rasterizer = Rasterizer::new_with_cosmic_shaper(
            doc,
            &resolved,
            &asset_store,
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
        };
        let output = render_target_from_rasterizer(doc, &resolved, &rasterizer, node_id, &opts)?;
        // Reopening re-checks each file identity, in case a decoder hid a mid-render change.
        for source in streamed_sources {
            source.open()?;
        }
        Ok(output)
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
        let imported = import_fig_with_budget_and_limits(&fig_bytes, budget, limits)?;
        drop((fig_bytes, guard));
        let compiled = CompiledFig {
            artifact,
            diagnostics,
        };
        self.render_imported_fig_with_limits(compiled, imported, node_id, req, budget, limits)
    }

    /// Pins the cached file behind `artifact`; call it under the read lock that covered the compile.
    fn open_compiled_fig_section(
        &self,
        artifact: &CompiledFigArtifact,
        limits: &DesignLimits,
    ) -> DesignResult<FileSection> {
        let section = self.open_fig_section(&artifact.path, limits)?;
        if section.digest()?.sha256 != artifact.sha256 {
            return Err(DesignError::Merge(format!(
                "compiled file `{}` changed concurrently before it was rendered",
                artifact.path
            )));
        }
        Ok(section)
    }

    fn render_from_compiled_fig_section_with_limits(
        &self,
        compiled: CompiledFig,
        section: &FileSection,
        node_id: Option<&str>,
        req: &RenderRequest,
        budget: &RequestMemoryBudget,
        limits: &DesignLimits,
    ) -> DesignResult<RenderResult> {
        let source = FigImportSource::File(section);
        let imported = import_fig_source_with_budget_and_limits(source, budget, limits)?;
        self.render_imported_fig_with_limits(compiled, imported, node_id, req, budget, limits)
    }

    fn render_imported_fig_with_limits(
        &self,
        compiled: CompiledFig,
        (doc, assets): (AkDesignDocument, AssetStore),
        node_id: Option<&str>,
        req: &RenderRequest,
        budget: &RequestMemoryBudget,
        limits: &DesignLimits,
    ) -> DesignResult<RenderResult> {
        let mut output = self.render_doc_to_raster_output_with_limits(
            &doc, assets, None, node_id, req, budget, limits,
        )?;
        extend_diagnostics_dedup(&mut output.diagnostics, compiled.diagnostics);
        Ok(RenderResult {
            artifact: compiled.artifact,
            output,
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
        let compiled = self.compile_fig_bytes_with_peeked(
            file,
            None,
            None,
            &effective_budget,
            &peeked,
            false,
        )?;
        let (artifact, rendered) = self.render_compiled_fig_to_png_payload_with_limits(
            compiled,
            node_id,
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

impl RenderAndCompare for DesignEngine {
    fn render_and_compare(&self, target: &ParityTarget) -> DesignResult<ParityReport> {
        self.render_and_compare_with_backend(target, RenderBackend::Cpu)
    }

    fn render_and_compare_with_backend(
        &self,
        target: &ParityTarget,
        backend: RenderBackend,
    ) -> DesignResult<ParityReport> {
        let (
            compiled_fig_path,
            compiled_fig_sha256,
            diagnostics,
            backend_used,
            rgba_a,
            rgba_b,
            effective_budget,
        ) = self.tx.with_read_lock(|| {
            let peeked = self.peek_manifest_under_fence()?;
            drop(self.collect_and_verify_workspace_digests(&peeked)?);
            let effective_budget =
                RequestMemoryBudget::new(peeked.effective_limits.max_peak_request_bytes);
            let fs = self.fs_for_limits(&peeked.effective_limits)?;
            let target_png_rel = target
                .target_png
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| {
                    DesignError::InvalidParams(format!(
                        "parity target `{}` requires `target_png`",
                        target.name
                    ))
                })?;
            if !target.scale.is_finite() || target.scale <= 0.0 {
                return Err(DesignError::InvalidParams(format!(
                    "parity target `{}`: invalid scale {}",
                    target.name, target.scale
                )));
            }
            if !target.color_threshold.is_finite() || !(0.0..=1.0).contains(&target.color_threshold)
            {
                return Err(DesignError::InvalidParams(format!(
                    "parity target `{}`: invalid color_threshold {}",
                    target.name, target.color_threshold
                )));
            }

            let req = RenderRequest {
                viewport: target.viewport.clone(),
                scale: target.scale,
                backend,
                ..RenderRequest::default()
            };

            // Drop compiled doc, asset store, and raster surface before decoding PNGs for diffing.
            let (compiled_fig_path, compiled_fig_sha256, rendered) = if is_fig_path(&target.source)
            {
                let (fig_bytes, fig_guard) = self.read_bytes_budgeted_with_limits(
                    &target.source,
                    peeked.effective_limits.max_fig_input_bytes,
                    &peeked.effective_limits,
                    &effective_budget,
                )?;
                let fig_sha = sha256_hex(&fig_bytes);
                let (doc, assets) = import_fig_with_budget_and_limits(
                    &fig_bytes,
                    &effective_budget,
                    &peeked.effective_limits,
                )?;
                drop((fig_bytes, fig_guard));
                let raw_overlay =
                    build_parity_overlay(&doc, target.mode.as_deref(), target.theme.as_deref())?;
                let (eff_overlay, _) = self.resolve_effective_overlay_with_limits(
                    &doc,
                    raw_overlay.as_ref(),
                    &peeked.effective_limits,
                )?;
                let payload = self.render_doc_to_png_payload_with_limits(
                    &doc,
                    assets,
                    eff_overlay.as_ref(),
                    target.node_id.as_deref(),
                    &req,
                    &effective_budget,
                    &peeked.effective_limits,
                )?;
                (Some(target.source.clone()), Some(fig_sha), payload)
            } else {
                let compiled = {
                    let linked = self.load_and_link_with_peeked(
                        &target.source,
                        ParseMode::LosslessImport,
                        Some(&effective_budget),
                        &peeked,
                    )?;
                    let raw_overlay = build_parity_overlay(
                        &linked.document,
                        target.mode.as_deref(),
                        target.theme.as_deref(),
                    )?;
                    let (eff_overlay, theme_sha256) = self.resolve_effective_overlay_with_limits(
                        &linked.document,
                        raw_overlay.as_ref(),
                        &peeked.effective_limits,
                    )?;
                    self.compile_linked_to_fig_artifact_with_limits(
                        &linked,
                        CompileFigOptions {
                            eff_overlay: eff_overlay.as_ref(),
                            theme_sha256: theme_sha256.as_deref(),
                            viewport: target.viewport.as_ref(),
                            precomputed_resolved: None,
                            persist_cache: true,
                        },
                        &effective_budget,
                        &peeked.effective_limits,
                    )?
                };
                let section =
                    self.open_compiled_fig_section(&compiled.artifact, &peeked.effective_limits)?;
                let RenderResult { artifact, output } = self
                    .render_from_compiled_fig_section_with_limits(
                        compiled,
                        &section,
                        target.node_id.as_deref(),
                        &req,
                        &effective_budget,
                        &peeked.effective_limits,
                    )?;
                (
                    Some(artifact.path),
                    Some(artifact.sha256),
                    into_png_payload(output),
                )
            };

            let backend_used = rendered.backend_used;
            let (rgba_a, rendered_diags) = self.decode_rendered_png_with_limits(
                rendered,
                &peeked.effective_limits,
                &effective_budget,
            )?;
            let diagnostics = format_capability_diagnostics(&rendered_diags);

            let rgba_b = read_and_decode_png_budgeted(
                &fs,
                target_png_rel,
                &peeked.effective_limits,
                &effective_budget,
            )?;

            Ok((
                compiled_fig_path,
                compiled_fig_sha256,
                diagnostics,
                backend_used,
                rgba_a,
                rgba_b,
                effective_budget,
            ))
        })?;

        let diff_opts = DiffOptions {
            threshold: target.color_threshold,
            ignore_aa: target.ignore_aa,
            include_diff_image: false,
        };
        let report = diff_rgba_normalized(&rgba_a, &rgba_b, diff_opts, &effective_budget)?;

        let ssim_ok = target.min_ssim <= SSIM_CHECK_DISABLED || report.ssim >= target.min_ssim;
        let passed = report.diff_pct <= target.max_diff_pct && ssim_ok;

        Ok(ParityReport {
            target_name: target.name.clone(),
            passed,
            diff: Some(report),
            compiled_fig_path,
            compiled_fig_sha256,
            diagnostics,
            backend_used: Some(backend_used),
        })
    }
}
