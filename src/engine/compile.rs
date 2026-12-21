use std::borrow::Cow;

use crate::assets::WorkspaceAssetStore;
use crate::assets::png_budget::{
    decode_png_rgba_budgeted_precharged, enforce_budget_ceiling, read_and_decode_png_budgeted,
};
use crate::error::{DesignError, DesignResult};
use crate::fs::WorkspaceFs as _;
use crate::ir::{
    AkDesignDocument, AssetStore, CapabilityDiagnostic, CompiledFigArtifact, DiffOptions,
    ParityReport, ParityTarget, ParseMode, PixelDiffReport, RgbaImage, ThemeOverlay, ViewportSpec,
};
use crate::kiwi::convert::{compile_fig_with_budget_and_limits, import_fig_with_budget_and_limits};
use crate::limits::{DesignLimits, RequestMemoryBudget};
use crate::linker::{LinkedProject, PeekedManifestSnapshot, sha256_hex};
use crate::raster::{
    RasterOptions, RasterOutput, Rasterizer, SvgExportOutput, export_svg_with_budget,
};
use crate::scene::validate_tree_with_limits;
use crate::traits::RenderAndCompare;
use crate::vcs::{diff_document_subtrees, diff_documents};

use super::cache::{
    build_prepared_render_data, cache_rel_path, compute_invalidation_closure,
    compute_project_cache_key, read_cached_diagnostics, write_cached_diagnostics,
};
use super::filter::{
    build_parity_overlay, format_capability_diagnostics, render_target_from_rasterizer,
    resolve_target_node_id, validate_render_request,
};
use super::load::{apply_effective_theme_to_doc, is_fig_path};
use super::{
    CompileFigOptions, CompiledFigBytes, DesignDiffResult, DesignEngine, DiffPixelInputs,
    RenderRequest, RenderResult, RenderedPngPayload, SSIM_CHECK_DISABLED, diff_rgba_normalized,
    enforce_render_limits_before_raster, extend_diagnostics_dedup, into_png_payload,
    scope_cache_key_for_limits,
};

struct DirectRenderInputs {
    doc: AkDesignDocument,
    assets: AssetStore,
    overlay: Option<ThemeOverlay>,
    artifact: CompiledFigArtifact,
    limits: DesignLimits,
    budget: RequestMemoryBudget,
}

impl DesignEngine {
    pub fn compile_to_fig(
        &self,
        file: &str,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
    ) -> DesignResult<CompiledFigArtifact> {
        self.compile_to_fig_inner(file, overlay, viewport, None)
    }

    pub fn compile_to_fig_with_budget(
        &self,
        file: &str,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<CompiledFigArtifact> {
        enforce_budget_ceiling(budget)?;
        self.compile_to_fig_inner(file, overlay, viewport, Some(budget))
    }

    fn compile_to_fig_inner(
        &self,
        file: &str,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
        budget: Option<&RequestMemoryBudget>,
    ) -> DesignResult<CompiledFigArtifact> {
        self.tx.with_read_lock(|| {
            let peeked = self.peek_manifest_under_fence()?;
            let effective_budget = Self::effective_budget(budget, &peeked.effective_limits);
            Ok(self
                .compile_fig_bytes_with_peeked(
                    file,
                    overlay,
                    viewport,
                    &effective_budget,
                    &peeked,
                    true,
                )?
                .artifact)
        })
    }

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
        let (compiled, effective_limits, effective_budget) = self.tx.with_read_lock(|| {
            let peeked = self.peek_manifest_under_fence()?;
            let effective_budget = Self::effective_budget(budget, &peeked.effective_limits);
            validate_render_request(req)?;
            let compiled = self.compile_fig_bytes_with_peeked(
                file,
                req.overlay.as_ref(),
                req.viewport.as_ref(),
                &effective_budget,
                &peeked,
                true,
            )?;
            Ok((compiled, peeked.effective_limits, effective_budget))
        })?;
        self.render_from_compiled_fig_payload_with_limits(
            compiled,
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

    pub fn export_svg(
        &self,
        file: &str,
        node_id: Option<&str>,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
    ) -> DesignResult<SvgExportOutput> {
        self.export_svg_inner(file, node_id, overlay, viewport, None)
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
        self.export_svg_inner(file, node_id, overlay, viewport, Some(budget))
    }

    pub fn export_svg_direct(
        &self,
        file: &str,
        node_id: Option<&str>,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
    ) -> DesignResult<SvgExportOutput> {
        self.export_svg_inner(file, node_id, overlay, viewport, None)
    }

    pub fn export_svg_direct_with_budget(
        &self,
        file: &str,
        node_id: Option<&str>,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<SvgExportOutput> {
        enforce_budget_ceiling(budget)?;
        self.export_svg_inner(file, node_id, overlay, viewport, Some(budget))
    }

    fn load_doc_assets_for_direct_render(
        &self,
        file: &str,
        overlay: Option<&ThemeOverlay>,
        budget: Option<&RequestMemoryBudget>,
        validate_req: Option<&RenderRequest>,
    ) -> DesignResult<DirectRenderInputs> {
        self.tx.with_read_lock(|| {
            let peeked = self.peek_manifest_under_fence()?;
            let effective_budget = Self::effective_budget(budget, &peeked.effective_limits);
            if let Some(req) = validate_req {
                validate_render_request(req)?;
            }
            if is_fig_path(file) {
                let (doc, assets, eff_overlay, artifact) = self.load_fig_for_render_with_peeked(
                    file,
                    overlay,
                    &effective_budget,
                    &peeked,
                )?;
                return Ok(DirectRenderInputs {
                    doc,
                    assets,
                    overlay: eff_overlay,
                    artifact,
                    limits: peeked.effective_limits,
                    budget: effective_budget,
                });
            }
            let fs = self.fs_for_limits(&peeked.effective_limits)?;
            let linked = self.load_and_link_with_peeked(
                file,
                ParseMode::LosslessImport,
                Some(&effective_budget),
                &peeked,
            )?;
            let (eff_overlay, _) = self.resolve_effective_overlay_with_limits(
                &linked.document,
                overlay,
                &peeked.effective_limits,
            )?;
            let asset_store = WorkspaceAssetStore::load_referenced_from_fs(
                &fs,
                &linked.document,
                &peeked.effective_limits,
                &effective_budget,
            )?;
            Ok(DirectRenderInputs {
                doc: linked.document,
                assets: asset_store.into_inner(),
                overlay: eff_overlay,
                artifact: CompiledFigArtifact {
                    path: String::new(),
                    sha256: String::new(),
                    bytes_len: 0,
                    cache_hit: false,
                },
                limits: peeked.effective_limits,
                budget: effective_budget,
            })
        })
    }

    fn export_svg_inner(
        &self,
        file: &str,
        node_id: Option<&str>,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
        budget: Option<&RequestMemoryBudget>,
    ) -> DesignResult<SvgExportOutput> {
        let inputs = self.load_doc_assets_for_direct_render(file, overlay, budget, None)?;
        let asset_store = WorkspaceAssetStore::from_asset_store(inputs.assets);
        let resolved = self.resolve_linked_view_with_limits(
            &inputs.doc,
            inputs.overlay.as_ref(),
            viewport,
            &inputs.limits,
        )?;
        let target_id = match node_id {
            Some(raw) => resolve_target_node_id(&inputs.doc, &resolved, raw)?,
            None => inputs
                .doc
                .pages
                .first()
                .map(|p| p.id.clone())
                .ok_or_else(|| {
                    DesignError::NotFound("document contains no pages to export".to_owned())
                })?,
        };
        export_svg_with_budget(
            &inputs.doc,
            &target_id,
            &resolved,
            &asset_store,
            &self.shaper,
            &self.icons,
            &inputs.budget,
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
        self.diff_with_effective_limits(base_file, head_file, node_id, visual, opts)
            .map(|(result, _)| result)
    }

    pub(super) fn diff_with_effective_limits(
        &self,
        base_file: &str,
        head_file: &str,
        node_id: Option<&str>,
        visual: bool,
        opts: DiffOptions,
    ) -> DesignResult<(DesignDiffResult, DesignLimits)> {
        let (base, head, effective_limits, effective_budget) = self.tx.with_read_lock(|| {
            let peeked = self.peek_manifest_under_fence()?;
            let effective_budget =
                RequestMemoryBudget::new(peeked.effective_limits.max_peak_request_bytes);
            let base = self.load_doc_and_optional_png_with_peeked(
                base_file,
                node_id,
                visual,
                &effective_budget,
                &peeked,
            )?;
            let head = self.load_doc_and_optional_png_with_peeked(
                head_file,
                node_id,
                visual,
                &effective_budget,
                &peeked,
            )?;
            Ok((base, head, peeked.effective_limits, effective_budget))
        })?;
        let semantic = if let Some(raw_node_id) = node_id {
            let resolve = |doc: &AkDesignDocument| {
                self.resolve_diff_subtree_root_with_limits(doc, raw_node_id, &effective_limits)
            };
            let base_root = resolve(&base.doc)?;
            let head_root = resolve(&head.doc)?;
            if base_root.is_none() && head_root.is_none() {
                return Err(DesignError::NotFound(format!(
                    "node `{raw_node_id}` not found in base `{base_file}` or head `{head_file}`"
                )));
            }
            diff_document_subtrees(&base.doc, &head.doc, base_root.as_ref(), head_root.as_ref())
        } else {
            diff_documents(&base.doc, &head.doc)
        };
        let (base_png, head_png) = (base.png, head.png);
        drop((base.doc, head.doc));

        let mut diagnostics = Vec::new();
        let visual_report = if let (Some(base_payload), Some(head_payload)) = (base_png, head_png) {
            let (rgba_a, base_diags) = self.decode_rendered_png_with_limits(
                base_payload,
                &effective_limits,
                &effective_budget,
            )?;
            let (rgba_b, head_diags) = self.decode_rendered_png_with_limits(
                head_payload,
                &effective_limits,
                &effective_budget,
            )?;
            extend_diagnostics_dedup(&mut diagnostics, base_diags);
            extend_diagnostics_dedup(&mut diagnostics, head_diags);
            Some(diff_rgba_normalized(
                &rgba_a,
                &rgba_b,
                opts,
                &effective_budget,
            )?)
        } else {
            None
        };

        Ok((
            DesignDiffResult {
                semantic,
                visual: visual_report,
                diagnostics,
            },
            effective_limits,
        ))
    }

    pub fn diff_png_files(
        &self,
        png_a_rel: &str,
        png_b_rel: &str,
        opts: DiffOptions,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<PixelDiffReport> {
        enforce_budget_ceiling(budget)?;
        let (rgba_a, rgba_b, effective_budget) = self.tx.with_read_lock(|| {
            let peeked = self.peek_manifest_under_fence()?;
            let existing_digests =
                self.collect_workspace_digests_with_limits(&peeked.effective_limits)?;
            Self::verify_manifest_digest_against_peeked(&existing_digests, &peeked)?;
            let effective_budget =
                budget.with_effective_cap(peeked.effective_limits.max_peak_request_bytes);
            let fs = self.fs_for_limits(&peeked.effective_limits)?;
            let rgba_a = read_and_decode_png_budgeted(
                &fs,
                png_a_rel,
                &peeked.effective_limits,
                &effective_budget,
            )?;
            let rgba_b = read_and_decode_png_budgeted(
                &fs,
                png_b_rel,
                &peeked.effective_limits,
                &effective_budget,
            )?;
            Ok((rgba_a, rgba_b, effective_budget))
        })?;
        diff_rgba_normalized(&rgba_a, &rgba_b, opts, &effective_budget)
    }

    pub(super) fn compile_fig_bytes_with_peeked(
        &self,
        file: &str,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
        budget: &RequestMemoryBudget,
        peeked: &PeekedManifestSnapshot,
        persist_cache: bool,
    ) -> DesignResult<CompiledFigBytes> {
        enforce_budget_ceiling(budget)?;
        let effective_budget = Self::effective_budget(Some(budget), &peeked.effective_limits);
        let linked = self.load_and_link_with_peeked(
            file,
            ParseMode::LosslessImport,
            Some(&effective_budget),
            peeked,
        )?;
        let (eff_overlay, theme_sha256) = self.resolve_effective_overlay_with_limits(
            &linked.document,
            overlay,
            &peeked.effective_limits,
        )?;
        self.compile_linked_to_fig_bytes_with_limits(
            &linked,
            CompileFigOptions {
                eff_overlay: eff_overlay.as_ref(),
                theme_sha256: theme_sha256.as_deref(),
                viewport,
                precomputed_resolved: None,
                persist_cache,
            },
            &effective_budget,
            &peeked.effective_limits,
        )
    }

    pub(super) fn compile_linked_to_fig_bytes_with_limits(
        &self,
        linked: &LinkedProject,
        opts: CompileFigOptions<'_>,
        budget: &RequestMemoryBudget,
        limits: &DesignLimits,
    ) -> DesignResult<CompiledFigBytes> {
        enforce_budget_ceiling(budget)?;
        let effective_limits = limits.clamped_to_hard_ceilings();
        let effective_budget = Self::effective_budget(Some(budget), &effective_limits);
        let fs = self.fs_for_limits(&effective_limits)?;
        let base_cache_key =
            compute_project_cache_key(linked, opts.eff_overlay, opts.theme_sha256, opts.viewport)?;
        let cache_key = scope_cache_key_for_limits(&base_cache_key, &effective_limits);
        let cache_rel = cache_rel_path(&cache_key);
        if fs.exists(&cache_rel)? {
            match self.read_bytes_budgeted_with_limits(
                &cache_rel,
                effective_limits.max_fig_input_bytes,
                &effective_limits,
                &effective_budget,
            ) {
                Ok((fig_bytes, guard)) => {
                    let diagnostics = read_cached_diagnostics(&fs, &cache_key, &effective_budget)?;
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
                        diagnostics,
                    });
                }
                Err(DesignError::NotFound(_)) => {}
                Err(err) => return Err(err),
            }
        }

        validate_tree_with_limits(&linked.document, &effective_limits)?;
        let invalidation =
            compute_invalidation_closure(&linked.document, opts.eff_overlay, opts.viewport);
        let asset_store = WorkspaceAssetStore::load_referenced_from_fs(
            &fs,
            &linked.document,
            &effective_limits,
            &effective_budget,
        )?;
        let is_clean_preserved =
            invalidation.is_clean_roundtrip && linked.document.preserved.is_some();
        let owned_resolved = if is_clean_preserved || opts.precomputed_resolved.is_some() {
            None
        } else {
            Some(self.resolve_linked_view_with_limits(
                &linked.document,
                opts.eff_overlay,
                opts.viewport,
                &effective_limits,
            )?)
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
                &effective_budget,
            )?
        } else {
            None
        };

        let mut compile_diagnostics = Vec::new();
        if let Some(resolved) = resolved_ref {
            extend_diagnostics_dedup(&mut compile_diagnostics, resolved.diagnostics.clone());
        }
        if let Some(prep) = prepared.as_ref() {
            extend_diagnostics_dedup(&mut compile_diagnostics, prep.diagnostics.clone());
        }

        let fig_bytes = compile_fig_with_budget_and_limits(
            doc_to_compile.as_ref(),
            asset_store.as_asset_store(),
            prepared.as_ref(),
            &effective_budget,
            &effective_limits,
        )?;
        drop(prepared);
        drop(asset_store);
        drop(doc_to_compile);
        drop(owned_resolved);

        if fig_bytes.len() > effective_limits.max_fig_input_bytes {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_FIG_INPUT_BYTES",
                actual: fig_bytes.len() as u64,
                max: effective_limits.max_fig_input_bytes as u64,
            });
        }

        let artifact = if opts.persist_cache {
            write_cached_diagnostics(&fs, &cache_key, &compile_diagnostics)?;
            fs.write_atomic(&cache_rel, &fig_bytes)?;
            CompiledFigArtifact {
                path: cache_rel,
                sha256: sha256_hex(&fig_bytes),
                bytes_len: fig_bytes.len(),
                cache_hit: false,
            }
        } else {
            CompiledFigArtifact {
                path: String::new(),
                sha256: sha256_hex(&fig_bytes),
                bytes_len: fig_bytes.len(),
                cache_hit: false,
            }
        };
        let guard = effective_budget.try_reserve(fig_bytes.len())?;
        Ok(CompiledFigBytes {
            artifact,
            fig_bytes,
            guard,
            diagnostics: compile_diagnostics,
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
            budget: effective_budget,
        };
        render_target_from_rasterizer(doc, &resolved, &rasterizer, node_id, &opts)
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

    fn decode_rendered_png_with_limits(
        &self,
        payload: RenderedPngPayload,
        limits: &DesignLimits,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<(RgbaImage, Vec<CapabilityDiagnostic>)> {
        let RenderedPngPayload {
            png_bytes,
            diagnostics,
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
            diagnostics: compile_diagnostics,
        } = compiled;
        let (compiled_doc, compiled_assets) =
            import_fig_with_budget_and_limits(&fig_bytes, budget, limits)?;
        drop((fig_bytes, guard));
        let mut output = self.render_doc_to_raster_output_with_limits(
            &compiled_doc,
            compiled_assets,
            None,
            node_id,
            req,
            budget,
            limits,
        )?;
        extend_diagnostics_dedup(&mut output.diagnostics, compile_diagnostics);
        Ok(RenderResult { artifact, output })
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
        let (compiled_fig_path, compiled_fig_sha256, diagnostics, rgba_a, rgba_b, effective_budget) =
            self.tx.with_read_lock(|| {
                let peeked = self.peek_manifest_under_fence()?;
                let existing_digests =
                    self.collect_workspace_digests_with_limits(&peeked.effective_limits)?;
                Self::verify_manifest_digest_against_peeked(&existing_digests, &peeked)?;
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
                        let raw_overlay = build_parity_overlay(
                            &doc,
                            target.mode.as_deref(),
                            target.theme.as_deref(),
                        )?;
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
                            let (eff_overlay, theme_sha256) = self
                                .resolve_effective_overlay_with_limits(
                                    &linked.document,
                                    raw_overlay.as_ref(),
                                    &peeked.effective_limits,
                                )?;
                            self.compile_linked_to_fig_bytes_with_limits(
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
                        let (artifact, payload) = self
                            .render_compiled_fig_to_png_payload_with_limits(
                                compiled,
                                target.node_id.as_deref(),
                                &req,
                                &effective_budget,
                                &peeked.effective_limits,
                            )?;
                        (Some(artifact.path), Some(artifact.sha256), payload)
                    };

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
        })
    }
}
