use std::borrow::Cow;

use crate::assets::WorkspaceAssetStore;
use crate::assets::png_budget::{
    decode_png_rgba_budgeted_precharged, enforce_budget_ceiling, read_and_decode_png_budgeted,
};
use crate::error::{DesignError, DesignResult};
use crate::fs::WorkspaceFs as _;
use crate::ir::{
    AkDesignDocument, AssetStore, CompiledFigArtifact, DiffOptions, ParityReport, ParityTarget,
    ParseMode, PixelDiffReport, RgbaImage, ThemeOverlay, ViewportSpec,
};
use crate::kiwi::{compile_fig_with_budget, import_fig_with_budget};
use crate::limits::{MAX_FIG_INPUT_BYTES, RequestMemoryBudget};
use crate::linker::{LinkedProject, sha256_hex};
use crate::raster::{
    RasterOptions, RasterOutput, Rasterizer, SvgExportOutput, diff_rgba_with_bounds_precharged,
    export_svg_with_budget,
};
use crate::traits::RenderAndCompare;
use crate::vcs::{diff_document_subtrees, diff_documents};

use super::cache::{
    build_prepared_render_data, cache_rel_path, compute_invalidation_closure,
    compute_project_cache_key, store_cached_fig,
};
use super::filter::{
    build_parity_overlay, format_capability_diagnostics, render_target_from_rasterizer,
    resolve_target_node_id, validate_render_request,
};
use super::load::{apply_effective_theme_to_doc, is_fig_path};
use super::{
    CompileFigOptions, CompiledFigBytes, DesignDiffResult, DesignEngine, RenderRequest,
    RenderResult, RenderedPngPayload, SSIM_CHECK_DISABLED,
};

pub(super) struct DiffPixelInputs {
    pub(super) artifact: CompiledFigArtifact,
    pub(super) rgba_a: RgbaImage,
    pub(super) rgba_b: RgbaImage,
}

impl DesignEngine {
    pub fn compile_to_fig(
        &self,
        file: &str,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
    ) -> DesignResult<CompiledFigArtifact> {
        let budget = RequestMemoryBudget::new(self.config.limits.max_peak_request_bytes);
        self.compile_to_fig_with_budget(file, overlay, viewport, &budget)
    }

    pub fn compile_to_fig_with_budget(
        &self,
        file: &str,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<CompiledFigArtifact> {
        enforce_budget_ceiling(budget)?;
        self.tx.with_read_lock(|| {
            let compiled =
                self.compile_fig_bytes_internal(file, overlay, viewport, budget, true)?;
            let CompiledFigBytes {
                artifact,
                fig_bytes,
                guard,
            } = compiled;
            drop((fig_bytes, guard));
            Ok(artifact)
        })
    }

    pub fn render(
        &self,
        file: &str,
        node_id: Option<&str>,
        req: &RenderRequest,
    ) -> DesignResult<RenderResult> {
        let budget = RequestMemoryBudget::new(self.config.limits.max_peak_request_bytes);
        self.render_with_budget(file, node_id, req, &budget)
    }

    pub fn render_with_budget(
        &self,
        file: &str,
        node_id: Option<&str>,
        req: &RenderRequest,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<RenderResult> {
        enforce_budget_ceiling(budget)?;
        let compiled = self.tx.with_read_lock(|| {
            validate_render_request(req)?;
            self.compile_fig_bytes_internal(
                file,
                req.overlay.as_ref(),
                req.viewport.as_ref(),
                budget,
                true,
            )
        })?;
        self.render_from_compiled_fig_payload(compiled, node_id, req, budget)
    }

    pub fn export_svg(
        &self,
        file: &str,
        node_id: Option<&str>,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
    ) -> DesignResult<SvgExportOutput> {
        let budget = RequestMemoryBudget::new(self.config.limits.max_peak_request_bytes);
        self.export_svg_with_budget(file, node_id, overlay, viewport, &budget)
    }

    pub fn export_svg_with_budget(
        &self,
        file: &str,
        node_id: Option<&str>,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<SvgExportOutput> {
        enforce_budget_ceiling(budget)?;
        let (linked, eff_overlay, asset_store) = self.tx.with_read_lock(|| {
            let linked =
                self.load_and_link_with_budget(file, ParseMode::LosslessImport, Some(budget))?;
            let (eff_overlay, _) = self.resolve_effective_overlay(&linked.document, overlay)?;
            let asset_store = WorkspaceAssetStore::load_referenced_from_fs(
                &self.fs,
                &linked.document,
                &self.config.limits,
                budget,
            )?;
            Ok((linked, eff_overlay, asset_store))
        })?;
        let resolved =
            self.resolve_linked_view(&linked.document, eff_overlay.as_ref(), viewport)?;
        let target_id = match node_id {
            Some(raw) => resolve_target_node_id(&linked.document, &resolved, raw)?,
            None => linked
                .document
                .pages
                .first()
                .map(|p| p.id.clone())
                .ok_or_else(|| {
                    DesignError::NotFound("document contains no pages to export".to_owned())
                })?,
        };
        export_svg_with_budget(
            &linked.document,
            &target_id,
            &resolved,
            &asset_store,
            &self.shaper,
            &self.icons,
            budget,
        )
    }

    pub fn diff(
        &self,
        base_file: &str,
        head_file: &str,
        node_id: Option<&str>,
        visual: bool,
        opts: DiffOptions,
    ) -> DesignResult<DesignDiffResult> {
        let budget = RequestMemoryBudget::new(self.config.limits.max_peak_request_bytes);
        let (base, head) = self.tx.with_read_lock(|| {
            let base = self.load_doc_and_optional_png(base_file, node_id, visual, &budget)?;
            let head = self.load_doc_and_optional_png(head_file, node_id, visual, &budget)?;
            Ok((base, head))
        })?;
        let semantic = if let Some(raw_node_id) = node_id {
            let base_root = self.resolve_diff_subtree_root(&base.doc, raw_node_id)?;
            let head_root = self.resolve_diff_subtree_root(&head.doc, raw_node_id)?;
            if base_root.is_none() && head_root.is_none() {
                return Err(DesignError::NotFound(format!(
                    "node `{raw_node_id}` not found in base `{base_file}` or head `{head_file}`"
                )));
            }
            diff_document_subtrees(&base.doc, &head.doc, base_root.as_ref(), head_root.as_ref())
        } else {
            diff_documents(&base.doc, &head.doc)
        };
        let base_png = base.png;
        let head_png = head.png;
        drop(base.doc);
        drop(head.doc);

        let visual_report = if let (Some(base_payload), Some(head_payload)) = (base_png, head_png) {
            let rgba_a = self.decode_rendered_png(base_payload, &budget)?;
            let rgba_b = self.decode_rendered_png(head_payload, &budget)?;
            let (mut report, _bounds) =
                diff_rgba_with_bounds_precharged(&rgba_a, &rgba_b, true, true, opts, &budget)?;
            report.normalize();
            Some(report)
        } else {
            None
        };

        Ok(DesignDiffResult {
            semantic,
            visual: visual_report,
        })
    }

    pub fn diff_png_files(
        &self,
        png_a_rel: &str,
        png_b_rel: &str,
        opts: DiffOptions,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<PixelDiffReport> {
        enforce_budget_ceiling(budget)?;
        let (rgba_a, rgba_b) = self.tx.with_read_lock(|| {
            let rgba_a =
                read_and_decode_png_budgeted(&self.fs, png_a_rel, &self.config.limits, budget)?;
            let rgba_b =
                read_and_decode_png_budgeted(&self.fs, png_b_rel, &self.config.limits, budget)?;
            Ok((rgba_a, rgba_b))
        })?;
        let (mut report, _bounds) =
            diff_rgba_with_bounds_precharged(&rgba_a, &rgba_b, true, true, opts, budget)?;
        report.normalize();
        Ok(report)
    }

    pub(super) fn compile_fig_bytes_internal(
        &self,
        file: &str,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
        budget: &RequestMemoryBudget,
        persist_cache: bool,
    ) -> DesignResult<CompiledFigBytes> {
        enforce_budget_ceiling(budget)?;
        let linked =
            self.load_and_link_with_budget(file, ParseMode::LosslessImport, Some(budget))?;
        let (eff_overlay, theme_sha256) =
            self.resolve_effective_overlay(&linked.document, overlay)?;
        self.compile_linked_to_fig_bytes_with_budget(
            &linked,
            CompileFigOptions {
                eff_overlay: eff_overlay.as_ref(),
                theme_sha256: theme_sha256.as_deref(),
                viewport,
                precomputed_resolved: None,
                persist_cache,
            },
            budget,
        )
    }

    pub(super) fn compile_linked_to_fig_bytes_with_budget(
        &self,
        linked: &LinkedProject,
        opts: CompileFigOptions<'_>,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<CompiledFigBytes> {
        enforce_budget_ceiling(budget)?;
        let cache_key =
            compute_project_cache_key(linked, opts.eff_overlay, opts.theme_sha256, opts.viewport)?;
        let cache_rel = cache_rel_path(&cache_key);
        if self.fs.exists(&cache_rel)? {
            match self.read_bytes_budgeted(&cache_rel, MAX_FIG_INPUT_BYTES, budget) {
                Ok((fig_bytes, guard)) => {
                    let sha256 = sha256_hex(&fig_bytes);
                    let artifact = CompiledFigArtifact {
                        path: cache_rel,
                        sha256,
                        bytes_len: fig_bytes.len(),
                        cache_hit: true,
                    };
                    return Ok(CompiledFigBytes {
                        artifact,
                        fig_bytes,
                        guard,
                    });
                }
                Err(DesignError::NotFound(_)) => {}
                Err(err) => return Err(err),
            }
        }

        let invalidation =
            compute_invalidation_closure(&linked.document, opts.eff_overlay, opts.viewport);
        let asset_store = WorkspaceAssetStore::load_referenced_from_fs(
            &self.fs,
            &linked.document,
            &self.config.limits,
            budget,
        )?;
        let is_clean_preserved =
            invalidation.is_clean_roundtrip && linked.document.preserved.is_some();
        let owned_resolved = if is_clean_preserved || opts.precomputed_resolved.is_some() {
            None
        } else {
            Some(self.resolve_linked_view(&linked.document, opts.eff_overlay, opts.viewport)?)
        };
        let resolved_ref = if is_clean_preserved {
            None
        } else {
            opts.precomputed_resolved.or(owned_resolved.as_ref())
        };

        let has_active_overrides = opts
            .eff_overlay
            .is_some_and(|ov| !ov.active_modes.is_empty() || !ov.token_overrides.is_empty());
        let doc_to_compile: Cow<'_, AkDesignDocument> = if !invalidation.is_clean_roundtrip
            && has_active_overrides
            && let Some(resolved) = resolved_ref
            && let Some(active_overlay) = opts.eff_overlay
        {
            let mut cloned = linked.document.clone();
            apply_effective_theme_to_doc(&mut cloned, active_overlay, resolved);
            Cow::Owned(cloned)
        } else {
            Cow::Borrowed(&linked.document)
        };

        let prepared = if is_clean_preserved {
            None
        } else if let Some(resolved) = resolved_ref {
            build_prepared_render_data(
                doc_to_compile.as_ref(),
                resolved,
                &invalidation,
                &self.shaper,
                budget,
            )?
        } else {
            None
        };

        let fig_bytes = compile_fig_with_budget(
            doc_to_compile.as_ref(),
            asset_store.as_asset_store(),
            prepared.as_ref(),
            budget,
        )?;
        drop(prepared);
        drop(asset_store);
        drop(doc_to_compile);
        drop(owned_resolved);

        let artifact = if opts.persist_cache {
            store_cached_fig(&self.fs, &cache_key, &fig_bytes)?
        } else {
            CompiledFigArtifact {
                path: String::new(),
                sha256: sha256_hex(&fig_bytes),
                bytes_len: fig_bytes.len(),
                cache_hit: false,
            }
        };
        let guard = budget.try_reserve(fig_bytes.len())?;
        Ok(CompiledFigBytes {
            artifact,
            fig_bytes,
            guard,
        })
    }

    fn render_doc_to_raster_output(
        &self,
        doc: &AkDesignDocument,
        assets: AssetStore,
        overlay: Option<&ThemeOverlay>,
        node_id: Option<&str>,
        req: &RenderRequest,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<RasterOutput> {
        let resolved = self.resolve_linked_view(doc, overlay, req.viewport.as_ref())?;
        let asset_store = WorkspaceAssetStore::from_asset_store(assets);
        let rasterizer = Rasterizer::new_with_cosmic_shaper(
            doc,
            &resolved,
            &asset_store,
            &self.shaper,
            &self.icons,
        );
        let opts = RasterOptions {
            scale: req.scale,
            max_edge: req.max_edge,
            background: req.background,
            budget: budget.clone(),
        };
        render_target_from_rasterizer(doc, &resolved, &rasterizer, node_id, &opts)
    }

    fn render_compiled_fig_to_png_payload(
        &self,
        compiled: CompiledFigBytes,
        node_id: Option<&str>,
        req: &RenderRequest,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<(CompiledFigArtifact, RenderedPngPayload)> {
        let CompiledFigBytes {
            artifact,
            fig_bytes,
            guard,
        } = compiled;
        let (compiled_doc, compiled_assets) = import_fig_with_budget(&fig_bytes, budget)?;
        drop((fig_bytes, guard));
        let payload = self.render_doc_to_png_payload(
            &compiled_doc,
            compiled_assets,
            None,
            node_id,
            req,
            budget,
        )?;
        Ok((artifact, payload))
    }

    fn decode_rendered_png(
        &self,
        payload: RenderedPngPayload,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<RgbaImage> {
        let RenderedPngPayload {
            png_bytes,
            diagnostics: _diags,
            png_guard,
        } = payload;
        let rgba =
            decode_png_rgba_budgeted_precharged(&png_bytes, &self.config.limits, true, budget)?;
        drop((png_bytes, png_guard));
        Ok(rgba)
    }

    pub(super) fn render_from_compiled_fig_payload(
        &self,
        compiled: CompiledFigBytes,
        node_id: Option<&str>,
        req: &RenderRequest,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<RenderResult> {
        let CompiledFigBytes {
            artifact,
            fig_bytes,
            guard,
        } = compiled;
        let (compiled_doc, compiled_assets) = import_fig_with_budget(&fig_bytes, budget)?;
        drop((fig_bytes, guard));
        let output = self.render_doc_to_raster_output(
            &compiled_doc,
            compiled_assets,
            None,
            node_id,
            req,
            budget,
        )?;
        Ok(RenderResult { artifact, output })
    }

    pub(super) fn render_doc_to_png_payload(
        &self,
        doc: &AkDesignDocument,
        assets: AssetStore,
        overlay: Option<&ThemeOverlay>,
        node_id: Option<&str>,
        req: &RenderRequest,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<RenderedPngPayload> {
        let output =
            self.render_doc_to_raster_output(doc, assets, overlay, node_id, req, budget)?;
        Ok(RenderedPngPayload {
            png_bytes: output.png_bytes,
            diagnostics: output.diagnostics,
            png_guard: output.budget_guard,
        })
    }

    pub(super) fn render_and_load_diff_rgba(
        &self,
        file: &str,
        target: &str,
        node_id: Option<&str>,
        scale: f32,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<DiffPixelInputs> {
        let req = RenderRequest {
            scale,
            ..RenderRequest::default()
        };
        // Drop compiled doc, asset blobs, and raster image before decoding PNGs for diffing.
        let compiled = self.compile_fig_bytes_internal(file, None, None, budget, false)?;
        let (artifact, rendered) =
            self.render_compiled_fig_to_png_payload(compiled, node_id, &req, budget)?;
        let rgba_a = self.decode_rendered_png(rendered, budget)?;
        let rgba_b = read_and_decode_png_budgeted(&self.fs, target, &self.config.limits, budget)?;
        Ok(DiffPixelInputs {
            artifact,
            rgba_a,
            rgba_b,
        })
    }
}

impl RenderAndCompare for DesignEngine {
    fn render_and_compare(&self, target: &ParityTarget) -> DesignResult<ParityReport> {
        let budget = RequestMemoryBudget::new(self.config.limits.max_peak_request_bytes);
        let (compiled_fig_path, compiled_fig_sha256, diagnostics, rgba_a, rgba_b) =
            self.tx.with_read_lock(|| {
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
                if !target.color_threshold.is_finite()
                    || !(0.0..=1.0).contains(&target.color_threshold)
                {
                    return Err(DesignError::InvalidParams(format!(
                        "parity target `{}`: invalid color_threshold {}",
                        target.name, target.color_threshold
                    )));
                }

                let req = RenderRequest {
                    viewport: target.viewport.clone(),
                    scale: target.scale,
                    ..RenderRequest::default()
                };

                // Drop compiled doc, asset store, and raster surface before decoding PNGs for diffing.
                let (compiled_fig_path, compiled_fig_sha256, rendered) =
                    if is_fig_path(&target.source) {
                        let (fig_bytes, fig_guard) = self.read_bytes_budgeted(
                            &target.source,
                            self.config.limits.max_fig_input_bytes,
                            &budget,
                        )?;
                        let fig_sha = sha256_hex(&fig_bytes);
                        let (doc, assets) = import_fig_with_budget(&fig_bytes, &budget)?;
                        drop((fig_bytes, fig_guard));
                        let raw_overlay = build_parity_overlay(
                            &doc,
                            target.mode.as_deref(),
                            target.theme.as_deref(),
                        )?;
                        let (eff_overlay, _) =
                            self.resolve_effective_overlay(&doc, raw_overlay.as_ref())?;
                        let payload = self.render_doc_to_png_payload(
                            &doc,
                            assets,
                            eff_overlay.as_ref(),
                            target.node_id.as_deref(),
                            &req,
                            &budget,
                        )?;
                        (Some(target.source.clone()), Some(fig_sha), payload)
                    } else {
                        let compiled = {
                            let linked = self.load_and_link_with_budget(
                                &target.source,
                                ParseMode::LosslessImport,
                                Some(&budget),
                            )?;
                            let raw_overlay = build_parity_overlay(
                                &linked.document,
                                target.mode.as_deref(),
                                target.theme.as_deref(),
                            )?;
                            let (eff_overlay, theme_sha256) = self.resolve_effective_overlay(
                                &linked.document,
                                raw_overlay.as_ref(),
                            )?;
                            self.compile_linked_to_fig_bytes_with_budget(
                                &linked,
                                CompileFigOptions {
                                    eff_overlay: eff_overlay.as_ref(),
                                    theme_sha256: theme_sha256.as_deref(),
                                    viewport: target.viewport.as_ref(),
                                    precomputed_resolved: None,
                                    persist_cache: true,
                                },
                                &budget,
                            )?
                        };
                        let (artifact, payload) = self.render_compiled_fig_to_png_payload(
                            compiled,
                            target.node_id.as_deref(),
                            &req,
                            &budget,
                        )?;
                        (Some(artifact.path), Some(artifact.sha256), payload)
                    };

                let diagnostics = format_capability_diagnostics(&rendered.diagnostics);
                let rgba_a = self.decode_rendered_png(rendered, &budget)?;

                let rgba_b = read_and_decode_png_budgeted(
                    &self.fs,
                    target_png_rel,
                    &self.config.limits,
                    &budget,
                )?;

                Ok((
                    compiled_fig_path,
                    compiled_fig_sha256,
                    diagnostics,
                    rgba_a,
                    rgba_b,
                ))
            })?;

        let diff_opts = DiffOptions {
            threshold: target.color_threshold,
            ignore_aa: target.ignore_aa,
            include_diff_image: false,
        };
        let (mut report, _bounds) =
            diff_rgba_with_bounds_precharged(&rgba_a, &rgba_b, true, true, diff_opts, &budget)?;
        report.normalize();

        let ssim_ok = target.min_ssim <= SSIM_CHECK_DISABLED || report.ssim >= target.min_ssim;
        let passed = report.diff_pct <= target.max_diff_pct && ssim_ok;

        Ok(ParityReport {
            target_name: target.name.clone(),
            passed,
            diff: Some(report),
            compiled_fig_path,
            compiled_fig_sha256,
            diagnostics,
        })
    }
}
