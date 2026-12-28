use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ops::Deref;

use crate::assets::WorkspaceAssetStore;
use crate::assets::png_budget::enforce_budget_ceiling;
use crate::error::{DesignError, DesignResult};
use crate::fs::{JailedFs, WorkspaceFs as _};
use crate::ir::{
    AkDesignDocument, AssetStore, CapabilityDiagnostic, CompiledFigArtifact, LINK_TARGET_MISSING,
    NodeId, ParseMode, PreparedRenderData, SourceSpan, ThemeOverlay, ViewportSpec, absent_records,
    assumed_ratios, check_text_fill_color_conflict, extend_diagnostics_dedup, is_file_reference,
    link_target_missing, missing_link_targets, stored_paint_conflict,
};
use crate::kiwi::convert::{
    RenderOnlyDocument, compile_fig_with_diagnostics, lost_thumbnails, missing_envelope,
    moved_components, unused_in_slices,
};
use crate::kiwi::render_scan::RenderScope;
use crate::limits::{DesignLimits, RequestMemoryBudget};
use crate::linker::{LinkedProject, PeekedManifestSnapshot, ProjectGraph, sha256_hex};
use crate::raster::{SvgExportOutput, export_svg_with_budget};
use crate::scene::validate_tree_with_limits;

pub(super) use super::cache::deps::{CanonicalCompile, CompileOrigin};
use super::cache::deps::{
    Dependency, TraceIncomplete, finalize_canonical_compile, merge_dependency,
    resolve_overlay_with_dep,
};
use super::cache::fig_write::{
    CacheLookupStep, WrittenFig, lookup_cached_fig_or_fallback, write_or_compile_fig_in_memory,
};
use super::cache::{
    BakeContext, bake_document, build_prepared_render_data, cache_rel_path,
    compute_invalidation_closure, compute_project_cache_key, read_cached_diagnostics,
    view_covers_roots, with_transient_components, write_cached_diagnostics,
};
use super::filter::{resolve_target_node_id, validate_render_request};
use super::load::{apply_effective_theme_to_doc, is_fig_path};
use super::{
    CompileFigOptions, CompiledFig, CompiledFigBytes, DesignEngine, RenderRequest,
    scope_cache_key_for_limits,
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

pub(super) enum CompiledForRender {
    OnDisk {
        compiled: CompiledFig,
        origin: Option<Result<CompileOrigin, TraceIncomplete>>,
    },
    InMemory {
        compiled: CompiledFigBytes,
        sources: BTreeMap<NodeId, SourceSpan>,
        fallback_reason: String,
    },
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

struct LoadedCompileSource {
    linked: LinkedProject,
    eff_overlay: Option<ThemeOverlay>,
    theme_sha256: Option<String>,
    budget: RequestMemoryBudget,
    traced_deps: Option<Result<Vec<Dependency>, TraceIncomplete>>,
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
                let loaded = self.load_fig_for_render_traced(
                    file,
                    overlay,
                    scope,
                    &effective_budget,
                    &peeked,
                )?;
                return Ok(DirectRenderInputs {
                    doc: DirectRenderDoc::Fig(Box::new(loaded.doc)),
                    diagnostics: peeked.raised_limits.into_iter().collect(),
                    assets: loaded.assets,
                    overlay: loaded.overlay,
                    artifact: loaded.artifact,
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
        Ok(output)
    }

    fn load_compile_source_with_peeked(
        &self,
        file: &str,
        overlay: Option<&ThemeOverlay>,
        budget: &RequestMemoryBudget,
        peeked: &PeekedManifestSnapshot,
    ) -> DesignResult<LoadedCompileSource> {
        self.load_compile_source_impl(file, overlay, budget, peeked, false)
    }

    fn load_compile_source_impl(
        &self,
        file: &str,
        overlay: Option<&ThemeOverlay>,
        budget: &RequestMemoryBudget,
        peeked: &PeekedManifestSnapshot,
        trace: bool,
    ) -> DesignResult<LoadedCompileSource> {
        enforce_budget_ceiling(budget)?;
        let effective_budget = Self::effective_budget(Some(budget), &peeked.effective_limits);
        if !trace {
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
            return Ok(LoadedCompileSource {
                linked,
                eff_overlay,
                theme_sha256,
                budget: effective_budget,
                traced_deps: None,
            });
        }
        let (linked, traced_deps) = self.load_and_link_traced(
            file,
            ParseMode::LosslessImport,
            Some(&effective_budget),
            peeked,
        )?;
        let (eff_overlay, theme_dep) =
            resolve_overlay_with_dep(self, &linked.document, overlay, &peeked.effective_limits)?;
        let theme_sha256 = theme_dep.as_ref().and_then(Dependency::content_sha256);
        let traced_deps = match (traced_deps, theme_dep) {
            (Ok(mut deps), Some(dep)) => merge_dependency(&mut deps, dep).map(|()| deps),
            (other, _) => other,
        };
        Ok(LoadedCompileSource {
            linked,
            eff_overlay,
            theme_sha256,
            budget: effective_budget,
            traced_deps: Some(traced_deps),
        })
    }

    /// Compiles `file` into the design cache and returns the observed inputs alongside the artifact.
    #[cfg(test)]
    pub(super) fn compile_fig_artifact_traced(
        &self,
        file: &str,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
        budget: &RequestMemoryBudget,
        peeked: &PeekedManifestSnapshot,
    ) -> DesignResult<(CompiledFig, Result<CompileOrigin, TraceIncomplete>)> {
        let (compiled, origin) =
            self.compile_fig_artifact_impl(file, overlay, viewport, budget, peeked, true)?;
        Ok((
            compiled,
            origin.unwrap_or_else(|| {
                Err(TraceIncomplete {
                    reason: "traced compile returned no origin".to_owned(),
                })
            }),
        ))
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
        let (compiled, _) =
            self.compile_fig_artifact_impl(file, overlay, viewport, budget, peeked, false)?;
        Ok(compiled)
    }

    /// Compiles `file` for rendering, falling back to an in-memory `.fig` if `.akort/design-cache` cannot be written.
    pub(super) fn compile_fig_artifact_for_render(
        &self,
        file: &str,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
        budget: &RequestMemoryBudget,
        peeked: &PeekedManifestSnapshot,
        trace: bool,
    ) -> DesignResult<CompiledForRender> {
        self.compile_fig_artifact_impl_inner(file, overlay, viewport, budget, peeked, trace, true)
    }

    fn compile_fig_artifact_impl(
        &self,
        file: &str,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
        budget: &RequestMemoryBudget,
        peeked: &PeekedManifestSnapshot,
        trace: bool,
    ) -> DesignResult<(CompiledFig, Option<Result<CompileOrigin, TraceIncomplete>>)> {
        match self.compile_fig_artifact_impl_inner(
            file, overlay, viewport, budget, peeked, trace, false,
        )? {
            CompiledForRender::OnDisk { compiled, origin } => Ok((compiled, origin)),
            CompiledForRender::InMemory { .. } => Err(DesignError::Internal(
                "in-memory fallback ran when persistence was required".to_owned(),
            )),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn compile_fig_artifact_impl_inner(
        &self,
        file: &str,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
        budget: &RequestMemoryBudget,
        peeked: &PeekedManifestSnapshot,
        trace: bool,
        allow_in_memory_fallback: bool,
    ) -> DesignResult<CompiledForRender> {
        let LoadedCompileSource {
            linked,
            eff_overlay,
            theme_sha256,
            budget,
            traced_deps,
        } = self.load_compile_source_impl(file, overlay, budget, peeked, trace)?;
        let opts = CompileFigOptions {
            eff_overlay: eff_overlay.as_ref(),
            theme_sha256: theme_sha256.as_deref(),
            viewport,
            precomputed_resolved: None,
            persist_cache: true,
        };
        let target = self.fig_compile_target(&linked, &opts, &budget, &peeked.effective_limits)?;
        let appended: Vec<CapabilityDiagnostic> = missing_ids(&linked.graph)
            .into_iter()
            .chain(peeked.raised_limits.clone())
            .collect();
        let LinkedProject {
            document,
            source_index,
            graph,
        } = linked;
        // It holds every parsed module, which the compile does not need.
        drop(graph);
        let sources = source_index.node_to_file;
        match self.compile_document_to_fig_artifact_or_memory(
            Cow::Owned(document),
            &opts,
            &target,
            allow_in_memory_fallback,
        )? {
            WrittenFig::OnDisk {
                artifact,
                mut diagnostics,
            } => {
                let origin = traced_deps.map(|deps| {
                    deps.map(|dependencies| CompileOrigin {
                        cache_key: target.cache_key.clone(),
                        dependencies,
                        sources,
                        appended: appended.clone(),
                    })
                });
                diagnostics.extend(appended);
                Ok(CompiledForRender::OnDisk {
                    compiled: CompiledFig {
                        artifact,
                        diagnostics,
                    },
                    origin,
                })
            }
            WrittenFig::InMemory {
                artifact,
                fig_bytes,
                guard,
                mut diagnostics,
                fallback_reason,
            } => {
                diagnostics.extend(appended);
                Ok(CompiledForRender::InMemory {
                    compiled: CompiledFigBytes {
                        artifact,
                        fig_bytes,
                        guard,
                        diagnostics,
                    },
                    sources,
                    fallback_reason,
                })
            }
        }
    }

    /// Under the read lock of the compile, after `open_compiled_fig_section` returned the section that will be imported.
    pub(super) fn canonical_compile(
        &self,
        origin: CompileOrigin,
        artifact: &CompiledFigArtifact,
        budget: &RequestMemoryBudget,
        limits: &DesignLimits,
    ) -> DesignResult<CanonicalCompile> {
        finalize_canonical_compile(self, origin, artifact, budget, limits)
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
        let LoadedCompileSource {
            linked,
            eff_overlay,
            theme_sha256,
            budget,
            ..
        } = self.load_compile_source_with_peeked(file, overlay, budget, peeked)?;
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
        match self.compile_document_to_fig_artifact_or_memory(doc, opts, target, false)? {
            WrittenFig::OnDisk {
                artifact,
                diagnostics,
            } => Ok(CompiledFig {
                artifact,
                diagnostics,
            }),
            WrittenFig::InMemory { .. } => Err(DesignError::Internal(
                "in-memory fallback ran when persistence was required".to_owned(),
            )),
        }
    }

    fn compile_document_to_fig_artifact_or_memory(
        &self,
        doc: Cow<'_, AkDesignDocument>,
        opts: &CompileFigOptions<'_>,
        target: &FigCompileTarget,
        allow_in_memory_fallback: bool,
    ) -> DesignResult<WrittenFig> {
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

        let fallback_reason =
            match lookup_cached_fig_or_fallback(fs, cache_key, budget, allow_in_memory_fallback)? {
                CacheLookupStep::Hit {
                    artifact,
                    diagnostics,
                } => {
                    return Ok(WrittenFig::OnDisk {
                        artifact,
                        diagnostics,
                    });
                }
                CacheLookupStep::Miss { fallback_reason } => fallback_reason,
            };

        let FigEncoderInput {
            doc,
            assets,
            prepared,
            diagnostics,
        } = self.prepare_fig_encoder_input(doc, opts, target)?;

        write_or_compile_fig_in_memory(
            fs,
            cache_key,
            doc,
            assets,
            prepared,
            diagnostics,
            budget,
            limits,
            fallback_reason,
            allow_in_memory_fallback,
        )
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
