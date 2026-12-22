use std::borrow::Cow;

use crate::assets::WorkspaceAssetStore;
use crate::assets::png_budget::{enforce_budget_ceiling, read_and_decode_png_budgeted};
use crate::error::{DesignError, DesignResult};
use crate::fs::WorkspaceFs as _;
use crate::ir::{
    AkDesignDocument, AssetStore, CompiledFigArtifact, DiffOptions, ParseMode, PixelDiffReport,
    RenderBackend, ResolvedRenderBackend, ThemeOverlay, ViewportSpec,
    check_text_fill_color_conflict,
};
use crate::kiwi::convert::compile_fig_with_budget_and_limits;
use crate::limits::{DesignLimits, RequestMemoryBudget};
use crate::linker::{LinkedProject, PeekedManifestSnapshot, sha256_hex};
use crate::raster::{SvgExportOutput, export_svg_with_budget};
use crate::scene::validate_tree_with_limits;
use crate::vcs::{diff_document_subtrees, diff_documents};

use super::cache::{
    BakeContext, bake_document, build_prepared_render_data, cache_rel_path,
    compute_invalidation_closure, compute_project_cache_key, read_cached_diagnostics,
    view_covers_roots, with_transient_components, write_cached_diagnostics,
};
use super::filter::{resolve_target_node_id, validate_render_request};
use super::load::{apply_effective_theme_to_doc, is_fig_path};
use super::{
    CompileFigOptions, CompiledFigBytes, DesignDiffResult, DesignEngine, RenderRequest,
    diff_rgba_normalized, extend_diagnostics_dedup, scope_cache_key_for_limits,
};

pub(super) struct DirectRenderInputs {
    pub(super) doc: AkDesignDocument,
    pub(super) assets: AssetStore,
    pub(super) overlay: Option<ThemeOverlay>,
    pub(super) artifact: CompiledFigArtifact,
    pub(super) limits: DesignLimits,
    pub(super) budget: RequestMemoryBudget,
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

    pub(super) fn load_doc_assets_for_direct_render(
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
        self.diff_with_backend(
            base_file,
            head_file,
            node_id,
            visual,
            opts,
            RenderBackend::Cpu,
        )
    }

    pub fn diff_with_backend(
        &self,
        base_file: &str,
        head_file: &str,
        node_id: Option<&str>,
        visual: bool,
        opts: DiffOptions,
        backend: RenderBackend,
    ) -> DesignResult<DesignDiffResult> {
        self.diff_with_effective_limits_and_backend(
            base_file, head_file, node_id, visual, opts, backend,
        )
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
        self.diff_with_effective_limits_and_backend(
            base_file,
            head_file,
            node_id,
            visual,
            opts,
            RenderBackend::Cpu,
        )
    }

    pub(super) fn diff_with_effective_limits_and_backend(
        &self,
        base_file: &str,
        head_file: &str,
        node_id: Option<&str>,
        visual: bool,
        opts: DiffOptions,
        backend: RenderBackend,
    ) -> DesignResult<(DesignDiffResult, DesignLimits)> {
        let (base, head, effective_limits, effective_budget) = self.tx.with_read_lock(|| {
            let peeked = self.peek_manifest_under_fence()?;
            let effective_budget =
                RequestMemoryBudget::new(peeked.effective_limits.max_peak_request_bytes);
            let base = self.load_doc_and_optional_png_with_peeked(
                base_file,
                node_id,
                visual.then_some(backend),
                &effective_budget,
                &peeked,
            )?;
            let head_render_backend = visual.then(|| {
                if backend == RenderBackend::Auto
                    && base
                        .png
                        .as_ref()
                        .is_some_and(|p| p.backend_used == ResolvedRenderBackend::Cpu)
                {
                    RenderBackend::Cpu
                } else {
                    backend
                }
            });
            let head = self.load_doc_and_optional_png_with_peeked(
                head_file,
                node_id,
                head_render_backend,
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
        let mut backend_used = None;
        let mut backend_used_right = None;
        let visual_report = if let (Some(base_payload), Some(head_payload)) = (base_png, head_png) {
            backend_used = Some(base_payload.backend_used);
            backend_used_right = Some(head_payload.backend_used);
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
                backend_used,
                backend_used_right,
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
        for node in linked.document.nodes.values() {
            check_text_fill_color_conflict(&linked.document, node)
                .map_err(DesignError::Validation)?;
        }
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
        let (source_doc, transient_roots) = if is_clean_preserved {
            (Cow::Borrowed(&linked.document), Vec::new())
        } else {
            with_transient_components(&linked.document, &invalidation)
        };
        let precomputed = opts
            .precomputed_resolved
            .filter(|view| view_covers_roots(view, &transient_roots));
        let owned_resolved = if is_clean_preserved || precomputed.is_some() {
            None
        } else {
            Some(self.resolve_linked_view_with_limits(
                &source_doc,
                opts.eff_overlay,
                opts.viewport,
                &effective_limits,
            )?)
        };
        let resolved_ref = if is_clean_preserved {
            None
        } else {
            precomputed.or(owned_resolved.as_ref())
        };

        let has_active_overrides = opts
            .eff_overlay
            .is_some_and(|ov| !ov.active_modes.is_empty() || !ov.token_overrides.is_empty());
        let mut doc_to_compile: Cow<'_, AkDesignDocument> = if !invalidation.is_clean_roundtrip
            && has_active_overrides
            && let Some(resolved) = resolved_ref
            && let Some(active_overlay) = opts.eff_overlay
        {
            let mut cloned = source_doc.as_ref().clone();
            apply_effective_theme_to_doc(&mut cloned, active_overlay, resolved);
            Cow::Owned(cloned)
        } else {
            Cow::Borrowed(source_doc.as_ref())
        };

        let mut bake_diagnostics = Vec::new();
        if let Some(resolved) = resolved_ref {
            let ctx = BakeContext {
                source: source_doc.as_ref(),
                resolved,
                invalidation: &invalidation,
                overlay: opts.eff_overlay,
            };
            bake_document(&mut doc_to_compile, &ctx, &mut bake_diagnostics)?;
        }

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
        extend_diagnostics_dedup(&mut compile_diagnostics, bake_diagnostics);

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
        drop(source_doc);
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
}
