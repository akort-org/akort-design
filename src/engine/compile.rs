use std::borrow::Cow;
use std::io::{BufWriter, Write as _};
use std::ops::Deref;

use crate::assets::WorkspaceAssetStore;
use crate::assets::png_budget::{enforce_budget_ceiling, read_and_decode_png_budgeted};
use crate::error::{DesignError, DesignResult};
use crate::fs::{JailedFs, WorkspaceFs as _};
use crate::fs_section::STREAM_CHUNK_BYTES;
use crate::ir::{
    AkDesignDocument, AssetStore, CapabilityDiagnostic, CompiledFigArtifact, DiffOptions,
    LINK_TARGET_MISSING, ParseMode, PixelDiffReport, PreparedRenderData, RenderBackend,
    ResolvedRenderBackend, ThemeOverlay, ViewportSpec, absent_records, assumed_ratios,
    check_text_fill_color_conflict, extend_diagnostics_dedup, is_file_reference,
    link_target_missing, missing_link_targets, stored_paint_conflict,
};
use crate::kiwi::convert::{
    RenderOnlyDocument, compile_fig_to_writer_with_diagnostics, compile_fig_with_diagnostics,
    lost_thumbnails, missing_envelope, moved_components, unused_in_slices,
};
use crate::kiwi::render_scan::RenderScope;
use crate::limits::{DesignLimits, RequestMemoryBudget};
use crate::linker::{LinkedProject, PeekedManifestSnapshot, ProjectGraph, sha256_hex};
use crate::raster::{SvgExportOutput, export_svg_with_budget};
use crate::scene::validate_tree_with_limits;
use crate::vcs::{diff_document_subtrees, diff_documents};

use super::cache::{
    BakeContext, artifact_bytes_len, bake_document, build_prepared_render_data, cache_rel_path,
    compute_invalidation_closure, compute_project_cache_key, lookup_cached_fig,
    read_cached_diagnostics, view_covers_roots, with_transient_components,
    write_cached_diagnostics,
};
use super::filter::{resolve_target_node_id, validate_render_request};
use super::load::{apply_effective_theme_to_doc, is_fig_path};
use super::{
    CompileFigOptions, CompiledFig, CompiledFigBytes, DesignDiffResult, DesignEngine,
    RenderRequest, diff_rgba_normalized, scope_cache_key_for_limits,
};

/// Lent out only by reference, so the render-only variant stays private to rendering.
pub(super) enum DirectRenderDoc {
    Linked(Box<AkDesignDocument>),
    Fig(Box<RenderOnlyDocument>),
}

impl Deref for DirectRenderDoc {
    type Target = AkDesignDocument;

    fn deref(&self) -> &AkDesignDocument {
        match self {
            Self::Linked(doc) => doc,
            Self::Fig(doc) => doc,
        }
    }
}

impl DirectRenderDoc {
    /// A linked document with what stands for the effects that no renderer draws yet, as the import of a `.fig` has it.
    pub(super) fn linked(doc: AkDesignDocument) -> (Self, Vec<CapabilityDiagnostic>) {
        let found: Vec<_> = absent_records(&doc).collect();
        (Self::Linked(Box::new(doc)), found)
    }
}

pub(super) struct DirectRenderInputs {
    pub(super) doc: DirectRenderDoc,
    /// About the document itself, beside what drawing it reports.
    pub(super) diagnostics: Vec<CapabilityDiagnostic>,
    pub(super) assets: AssetStore,
    pub(super) overlay: Option<ThemeOverlay>,
    pub(super) artifact: CompiledFigArtifact,
    pub(super) limits: DesignLimits,
    pub(super) budget: RequestMemoryBudget,
    #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
    _gpu_prewarm: Option<crate::raster::gpu::GpuPrewarm>,
}

/// The cache slot of one compile, with the jail, limits and budget it runs under.
struct FigCompileTarget {
    fs: JailedFs,
    cache_key: String,
    limits: DesignLimits,
    budget: RequestMemoryBudget,
}

struct FigEncoderInput<'a> {
    doc: Cow<'a, AkDesignDocument>,
    assets: WorkspaceAssetStore,
    prepared: Option<PreparedRenderData>,
    diagnostics: Vec<CapabilityDiagnostic>,
}

impl DesignEngine {
    /// Links `file`, bakes layout and shaped text, and writes a content-addressed `.fig` to `.akort/design-cache/` under a workspace read lock.
    ///
    /// Drops the diagnostics; use [`Self::compile_to_fig_reported`] to get them.
    ///
    /// # Errors
    /// Returns parse, link, validation, limit, codec, or I/O errors.
    pub fn compile_to_fig(
        &self,
        file: &str,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
    ) -> DesignResult<CompiledFigArtifact> {
        Ok(self
            .compile_to_fig_inner(file, overlay, viewport, None)?
            .artifact)
    }

    /// `compile_to_fig` with what was approximated or left out while the texts were shaped.
    /// # Errors
    /// Returns the same parse, link, validation, limit, codec, and I/O errors as [`Self::compile_to_fig`].
    pub fn compile_to_fig_reported(
        &self,
        file: &str,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
    ) -> DesignResult<(CompiledFigArtifact, Vec<CapabilityDiagnostic>)> {
        let compiled = self.compile_to_fig_inner(file, overlay, viewport, None)?;
        Ok((compiled.artifact, compiled.diagnostics))
    }

    /// Compiles `file` to a cached `.fig` artifact while charging allocations to `budget` (must not exceed `MAX_PEAK_REQUEST_BYTES`).
    /// # Errors
    /// Returns [`DesignError::LimitExceeded`] if `budget` exceeds the hard ceiling or runs out, plus [`Self::compile_to_fig`] errors.
    pub fn compile_to_fig_with_budget(
        &self,
        file: &str,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<CompiledFigArtifact> {
        enforce_budget_ceiling(budget)?;
        Ok(self
            .compile_to_fig_inner(file, overlay, viewport, Some(budget))?
            .artifact)
    }

    fn compile_to_fig_inner(
        &self,
        file: &str,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
        budget: Option<&RequestMemoryBudget>,
    ) -> DesignResult<CompiledFig> {
        self.tx.with_read_lock(|| {
            let peeked = self.peek_manifest_under_fence()?;
            let effective_budget = Self::effective_budget(budget, &peeked.effective_limits);
            self.compile_fig_artifact_with_peeked(
                file,
                overlay,
                viewport,
                &effective_budget,
                &peeked,
            )
        })
    }

    /// Exports `file` (or `node_id`, defaulting to the first page) directly to SVG without compiling an intermediate `.fig`.
    /// # Errors
    /// Returns [`DesignError::NotFound`] if the file, page, or `node_id` is absent, plus load, layout, limit, or export errors.
    pub fn export_svg(
        &self,
        file: &str,
        node_id: Option<&str>,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
    ) -> DesignResult<SvgExportOutput> {
        self.export_svg_inner(file, node_id, overlay, viewport, None)
    }

    /// Same as [`Self::export_svg`], charging allocations to `budget`.
    /// # Errors
    /// Returns [`DesignError::LimitExceeded`] if `budget` exceeds the hard ceiling or runs out, plus [`Self::export_svg`] errors.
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

    /// Exports `file` directly to SVG (identical code path to [`Self::export_svg`]).
    /// # Errors
    /// Returns the same errors as [`Self::export_svg`].
    pub fn export_svg_direct(
        &self,
        file: &str,
        node_id: Option<&str>,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
    ) -> DesignResult<SvgExportOutput> {
        self.export_svg_inner(file, node_id, overlay, viewport, None)
    }

    /// Exports `file` directly to SVG under `budget` (identical code path to [`Self::export_svg_with_budget`]).
    /// # Errors
    /// Returns the same errors as [`Self::export_svg_with_budget`].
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
        scope: RenderScope<'_>,
        budget: Option<&RequestMemoryBudget>,
        validate_req: Option<&RenderRequest>,
    ) -> DesignResult<DirectRenderInputs> {
        self.tx.with_read_lock(|| {
            let peeked = self.peek_manifest_under_fence()?;
            let effective_budget = Self::effective_budget(budget, &peeked.effective_limits);
            if let Some(req) = validate_req {
                validate_render_request(req)?;
            }
            #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
            let gpu_prewarm = validate_req.map(|req| crate::raster::gpu::prewarm(req.backend));
            if is_fig_path(file) {
                let (doc, assets, eff_overlay, artifact) = self.load_fig_for_render_with_peeked(
                    file,
                    overlay,
                    scope,
                    &effective_budget,
                    &peeked,
                )?;
                return Ok(DirectRenderInputs {
                    doc: DirectRenderDoc::Fig(Box::new(doc)),
                    diagnostics: peeked.raised_limits.into_iter().collect(),
                    assets,
                    overlay: eff_overlay,
                    artifact,
                    limits: peeked.effective_limits,
                    budget: effective_budget,
                    #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
                    _gpu_prewarm: gpu_prewarm,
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
            let asset_store = WorkspaceAssetStore::open_referenced_lazy(
                &fs,
                &linked.document,
                &peeked.effective_limits,
                &effective_budget,
            )?;
            let lost = lost_thumbnails(
                &linked.document,
                asset_store.as_asset_store(),
                &effective_budget,
                &peeked.effective_limits,
            )?;
            let (doc, mut diagnostics) = DirectRenderDoc::linked(linked.document);
            diagnostics.extend(lost.into_iter().chain(peeked.raised_limits));
            Ok(DirectRenderInputs {
                doc,
                diagnostics,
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
                #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
                _gpu_prewarm: gpu_prewarm,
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
        let targets = node_id.as_ref().map(std::slice::from_ref);
        let scope = RenderScope::for_targets(targets, viewport.is_some(), Some(1.0));
        let inputs = self.load_doc_assets_for_direct_render(file, overlay, scope, budget, None)?;
        let asset_store = WorkspaceAssetStore::from_asset_store(inputs.assets);
        let first_page = || inputs.doc.pages.first().map(|page| page.id.as_str());
        let target = node_id.or_else(first_page);
        let resolved = self.resolve_linked_view_scoped(
            &inputs.doc,
            inputs.overlay.as_ref(),
            viewport,
            &inputs.limits,
            target.as_ref().map(std::slice::from_ref),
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
        let mut output = export_svg_with_budget(
            &inputs.doc,
            &target_id,
            &resolved,
            &asset_store,
            &self.shaper,
            &self.icons,
            &inputs.budget,
        )?;
        extend_diagnostics_dedup(&mut output.diagnostics, inputs.diagnostics);
        extend_diagnostics_dedup(
            &mut output.diagnostics,
            self.shaper.font_diagnostics().to_vec(),
        );
        Ok(output)
    }

    /// Computes a semantic diff between `base_file` and `head_file` (optionally scoped to `node_id`), plus a CPU visual pixel diff when `visual` is `true`.
    /// # Errors
    /// Returns [`DesignError::NotFound`] if `node_id` is missing from both files, [`DesignError::UnsupportedFeature`] for expanded instance occurrences, or load/render/diff errors.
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

    /// Same as [`Self::diff`], selecting `backend` for visual rendering (if `Auto` falls back to CPU on `base_file`, `head_file` also renders on CPU).
    /// # Errors
    /// Returns the same errors as [`Self::diff`], plus [`DesignError::UnsupportedFeature`] or [`DesignError::Render`] for GPU failures.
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

    /// Reads two workspace-relative PNG files under a read lock and compares them using `opts` and `budget`.
    /// # Errors
    /// Returns [`DesignError::PathOutsideRoot`], [`DesignError::NotFound`], [`DesignError::Codec`], [`DesignError::InvalidParams`], or [`DesignError::LimitExceeded`].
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
            drop(self.collect_and_verify_workspace_digests(&peeked)?);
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

    fn load_compile_source_with_peeked(
        &self,
        file: &str,
        overlay: Option<&ThemeOverlay>,
        budget: &RequestMemoryBudget,
        peeked: &PeekedManifestSnapshot,
    ) -> DesignResult<(
        LinkedProject,
        Option<ThemeOverlay>,
        Option<String>,
        RequestMemoryBudget,
    )> {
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
        Ok((linked, eff_overlay, theme_sha256, effective_budget))
    }

    /// Compiles `file` into the design cache without holding the output or its images in memory.
    pub(super) fn compile_fig_artifact_with_peeked(
        &self,
        file: &str,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
        budget: &RequestMemoryBudget,
        peeked: &PeekedManifestSnapshot,
    ) -> DesignResult<CompiledFig> {
        let (linked, eff_overlay, theme_sha256, budget) =
            self.load_compile_source_with_peeked(file, overlay, budget, peeked)?;
        let opts = CompileFigOptions {
            eff_overlay: eff_overlay.as_ref(),
            theme_sha256: theme_sha256.as_deref(),
            viewport,
            precomputed_resolved: None,
            persist_cache: true,
        };
        let target = self.fig_compile_target(&linked, &opts, &budget, &peeked.effective_limits)?;
        let missing = missing_ids(&linked.graph);
        let mut compiled =
            self.compile_document_to_fig_artifact(into_document(linked), &opts, &target)?;
        let own = missing.into_iter().chain(peeked.raised_limits.clone());
        compiled.diagnostics.extend(own);
        Ok(compiled)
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
        let (linked, eff_overlay, theme_sha256, budget) =
            self.load_compile_source_with_peeked(file, overlay, budget, peeked)?;
        let opts = CompileFigOptions {
            eff_overlay: eff_overlay.as_ref(),
            theme_sha256: theme_sha256.as_deref(),
            viewport,
            precomputed_resolved: None,
            persist_cache,
        };
        let target = self.fig_compile_target(&linked, &opts, &budget, &peeked.effective_limits)?;
        let missing = missing_ids(&linked.graph);
        let mut compiled =
            self.compile_document_to_fig_bytes(into_document(linked), &opts, &target)?;
        let own = missing.into_iter().chain(peeked.raised_limits.clone());
        compiled.diagnostics.extend(own);
        Ok(compiled)
    }

    /// Always writes the design cache; the output size is not limited by `max_fig_input_bytes`.
    pub(super) fn compile_linked_to_fig_artifact_with_limits(
        &self,
        linked: &LinkedProject,
        opts: CompileFigOptions<'_>,
        budget: &RequestMemoryBudget,
        limits: &DesignLimits,
    ) -> DesignResult<CompiledFig> {
        let target = self.fig_compile_target(linked, &opts, budget, limits)?;
        self.compile_document_to_fig_artifact(Cow::Borrowed(&linked.document), &opts, &target)
    }

    pub(super) fn compile_linked_to_fig_bytes_with_limits(
        &self,
        linked: &LinkedProject,
        opts: CompileFigOptions<'_>,
        budget: &RequestMemoryBudget,
        limits: &DesignLimits,
    ) -> DesignResult<CompiledFigBytes> {
        let target = self.fig_compile_target(linked, &opts, budget, limits)?;
        self.compile_document_to_fig_bytes(Cow::Borrowed(&linked.document), &opts, &target)
    }

    fn fig_compile_target(
        &self,
        linked: &LinkedProject,
        opts: &CompileFigOptions<'_>,
        budget: &RequestMemoryBudget,
        limits: &DesignLimits,
    ) -> DesignResult<FigCompileTarget> {
        enforce_budget_ceiling(budget)?;
        let limits = limits.clamped_to_hard_ceilings();
        let nodes = linked.document.nodes.values();
        for node in nodes.filter(|node| !is_file_reference(node.id.as_str())) {
            check_text_fill_color_conflict(&linked.document, node)
                .map_err(DesignError::Validation)?;
        }
        let base_cache_key =
            compute_project_cache_key(linked, opts.eff_overlay, opts.theme_sha256, opts.viewport)?;
        Ok(FigCompileTarget {
            fs: self.fs_for_limits(&limits)?,
            cache_key: self
                .scope_cache_key_for_fonts(scope_cache_key_for_limits(&base_cache_key, &limits)),
            budget: Self::effective_budget(Some(budget), &limits),
            limits,
        })
    }

    /// A file laid out with fonts from outside must not be taken for one with the built-in fonts.
    fn scope_cache_key_for_fonts(&self, key: String) -> String {
        match self.shaper.font_fingerprint() {
            Some(fonts) => sha256_hex(format!("fonts-v1:{key}:{fonts}").as_bytes()),
            None => key,
        }
    }

    fn compile_document_to_fig_artifact(
        &self,
        doc: Cow<'_, AkDesignDocument>,
        opts: &CompileFigOptions<'_>,
        target: &FigCompileTarget,
    ) -> DesignResult<CompiledFig> {
        if !opts.persist_cache {
            return Err(DesignError::Internal(
                "a `.fig` artifact is always written to the design cache, but the caller asked for no cache write"
                    .to_owned(),
            ));
        }
        let FigCompileTarget {
            fs,
            cache_key,
            limits,
            budget,
        } = target;

        let hash_buffer = budget.try_reserve(STREAM_CHUNK_BYTES)?;
        let cached = lookup_cached_fig(fs, cache_key)?;
        drop(hash_buffer);
        if let Some(artifact) = cached {
            let diagnostics = read_cached_diagnostics(fs, cache_key, budget)?;
            return Ok(CompiledFig {
                artifact,
                diagnostics,
            });
        }

        let FigEncoderInput {
            doc,
            assets,
            prepared,
            mut diagnostics,
        } = self.prepare_fig_encoder_input(doc, opts, target)?;
        let cache_rel = cache_rel_path(cache_key);
        let _write_buffer = budget.try_reserve(STREAM_CHUNK_BYTES)?;
        let mut encoded = None;
        fs.write_atomic_stream(&cache_rel, &mut |file| {
            let mut out = BufWriter::with_capacity(STREAM_CHUNK_BYTES, file);
            let (stream, export_diagnostics) = compile_fig_to_writer_with_diagnostics(
                doc.as_ref(),
                assets.as_asset_store(),
                prepared.as_ref(),
                &mut out,
                budget,
                limits,
            )?;
            out.flush()?;
            encoded = Some(stream);
            extend_diagnostics_dedup(&mut diagnostics, export_diagnostics);
            write_cached_diagnostics(fs, cache_key, &diagnostics)?;
            Ok(())
        })?;
        let encoded = encoded.ok_or_else(|| {
            DesignError::Internal(format!("`{cache_rel}` was written without encoding a file"))
        })?;
        Ok(CompiledFig {
            artifact: CompiledFigArtifact {
                path: cache_rel,
                sha256: encoded.sha256,
                bytes_len: artifact_bytes_len(encoded.bytes_len)?,
                cache_hit: false,
            },
            diagnostics,
        })
    }

    fn compile_document_to_fig_bytes(
        &self,
        doc: Cow<'_, AkDesignDocument>,
        opts: &CompileFigOptions<'_>,
        target: &FigCompileTarget,
    ) -> DesignResult<CompiledFigBytes> {
        let FigCompileTarget {
            fs,
            cache_key,
            limits,
            budget,
        } = target;
        let cache_rel = cache_rel_path(cache_key);
        if fs.exists(&cache_rel)? {
            match self.read_bytes_budgeted_with_limits(
                &cache_rel,
                limits.max_fig_input_bytes,
                limits,
                budget,
            ) {
                Ok((fig_bytes, guard)) => {
                    let diagnostics = read_cached_diagnostics(fs, cache_key, budget)?;
                    let artifact = CompiledFigArtifact {
                        path: cache_rel,
                        sha256: sha256_hex(&fig_bytes),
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

        let FigEncoderInput {
            doc,
            assets,
            prepared,
            mut diagnostics,
        } = self.prepare_fig_encoder_input(doc, opts, target)?;
        let (fig_bytes, export_diagnostics) = compile_fig_with_diagnostics(
            doc.as_ref(),
            assets.as_asset_store(),
            prepared.as_ref(),
            budget,
            limits,
        )?;
        extend_diagnostics_dedup(&mut diagnostics, export_diagnostics);
        drop((prepared, assets, doc));

        if fig_bytes.len() > limits.max_fig_input_bytes {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_FIG_INPUT_BYTES",
                actual: fig_bytes.len() as u64,
                max: limits.max_fig_input_bytes as u64,
            });
        }

        let path = if opts.persist_cache {
            write_cached_diagnostics(fs, cache_key, &diagnostics)?;
            fs.write_atomic(&cache_rel, &fig_bytes)?;
            cache_rel
        } else {
            String::new()
        };
        let artifact = CompiledFigArtifact {
            path,
            sha256: sha256_hex(&fig_bytes),
            bytes_len: fig_bytes.len(),
            cache_hit: false,
        };
        let guard = budget.try_reserve(fig_bytes.len())?;
        Ok(CompiledFigBytes {
            artifact,
            fig_bytes,
            guard,
            diagnostics,
        })
    }

    /// Lays out, themes, bakes and shapes `doc`; keeps only what the encoder reads.
    fn prepare_fig_encoder_input<'a>(
        &self,
        doc: Cow<'a, AkDesignDocument>,
        opts: &CompileFigOptions<'_>,
        target: &FigCompileTarget,
    ) -> DesignResult<FigEncoderInput<'a>> {
        let FigCompileTarget {
            fs, limits, budget, ..
        } = target;
        validate_tree_with_limits(&doc, limits)?;
        let invalidation = compute_invalidation_closure(&doc, opts.eff_overlay, opts.viewport);
        let assets = WorkspaceAssetStore::open_referenced_lazy(fs, &doc, limits, budget)?;
        let is_clean_preserved = invalidation.is_clean_roundtrip && doc.preserved.is_some();
        let (source_doc, transient_roots) = if is_clean_preserved {
            (Cow::Borrowed(&*doc), Vec::new())
        } else {
            with_transient_components(&doc, &invalidation)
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
                limits,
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

        let mut diagnostics = self.shaper.font_diagnostics().to_vec();
        let missing = missing_link_targets(&doc).into_iter();
        diagnostics.extend(missing.map(|(target, node)| CapabilityDiagnostic {
            code: LINK_TARGET_MISSING.to_owned(),
            node_id: Some(node.as_str().to_owned()),
            message: link_target_missing(target),
        }));
        diagnostics.extend(missing_envelope(&doc));
        diagnostics.extend(absent_records(&doc));
        diagnostics.extend(lost_thumbnails(
            &doc,
            assets.as_asset_store(),
            budget,
            limits,
        )?);
        diagnostics.extend(moved_components(&doc, budget, limits)?);
        diagnostics.extend(unused_in_slices(&doc));
        let texts = doc.nodes.values();
        diagnostics.extend(texts.filter_map(|node| stored_paint_conflict(&doc, node)));
        diagnostics.extend(assumed_ratios(&doc));
        let texts = doc.nodes.values().filter(|node| {
            let text = node.text.as_ref();
            text.is_some_and(|text| text.hanging_punctuation)
        });
        diagnostics.extend(texts.map(|node| CapabilityDiagnostic {
            code: "HangingPunctuationNotLaidOut".to_owned(),
            node_id: Some(node.id.as_str().to_owned()),
            message: "hanging punctuation is kept, but a text that is laid out again keeps its marks inside the box".to_owned(),
        }));
        let mut prepared = None;
        if let Some(resolved) = resolved_ref {
            let ctx = BakeContext {
                source: source_doc.as_ref(),
                resolved,
                invalidation: &invalidation,
                overlay: opts.eff_overlay,
            };
            let mut bake_diagnostics = Vec::new();
            bake_document(&mut doc_to_compile, &ctx, &mut bake_diagnostics)?;
            prepared = build_prepared_render_data(
                doc_to_compile.as_ref(),
                resolved,
                &invalidation,
                &self.shaper,
                budget,
            )?;
            extend_diagnostics_dedup(&mut diagnostics, resolved.diagnostics.clone());
            if let Some(prep) = prepared.as_ref() {
                extend_diagnostics_dedup(&mut diagnostics, prep.diagnostics.clone());
            }
            extend_diagnostics_dedup(&mut diagnostics, bake_diagnostics);
        }

        let rebuilt =
            into_owned_document(doc_to_compile).or_else(|| into_owned_document(source_doc));
        Ok(FigEncoderInput {
            doc: rebuilt.map_or(doc, Cow::Owned),
            assets,
            prepared,
            diagnostics,
        })
    }
}

/// `check` refuses these; the build takes them and says what they mean for the file.
fn missing_ids(graph: &ProjectGraph) -> Option<CapabilityDiagnostic> {
    let mut made = graph
        .modules
        .values()
        .flat_map(|module| &module.parsed.made_ids);
    let first = made.next()?;
    let count = 1 + made.count();
    Some(CapabilityDiagnostic {
        code: "IdMissing".to_owned(),
        node_id: Some(first.as_str().to_owned()),
        message: format!(
            "{count} page(s) or layer(s) have no `id` and get one from their name, so a new name makes another layer in the .fig file; `check` refuses them, and `fmt --assign-ids` writes them into the text"
        ),
    })
}

/// Keeps the linked document only; the parsed modules hold a second copy of every node.
fn into_document(linked: LinkedProject) -> Cow<'static, AkDesignDocument> {
    Cow::Owned(linked.document)
}

fn into_owned_document(doc: Cow<'_, AkDesignDocument>) -> Option<AkDesignDocument> {
    match doc {
        Cow::Owned(doc) => Some(doc),
        Cow::Borrowed(_) => None,
    }
}
