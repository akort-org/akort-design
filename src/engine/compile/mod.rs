use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ops::Deref;

use crate::assets::WorkspaceAssetStore;
use crate::assets::png_budget::enforce_budget_ceiling;
use crate::error::{DesignError, DesignResult};
use crate::fs::JailedFs;
use crate::ir::{
    AkDesignDocument, AssetStore, CapabilityDiagnostic, CompiledFigArtifact, NodeId, ParseMode,
    SourceSpan, ThemeOverlay, ViewportSpec, absent_records, extend_diagnostics_dedup,
};
use crate::kiwi::convert::{RenderOnlyDocument, lost_thumbnails};
use crate::kiwi::render_scan::RenderScope;
use crate::limits::{DesignLimits, RequestMemoryBudget};
use crate::linker::{LinkedProject, PeekedManifestSnapshot};
use crate::raster::{SvgExportOutput, export_svg_with_budget};

pub(super) use super::cache::deps::{CanonicalCompile, CompileOrigin};
use super::cache::deps::{
    Dependency, TraceIncomplete, finalize_canonical_compile, merge_dependency,
    resolve_overlay_with_dep,
};
use super::cache::fig_write::{UnkeptFig, WrittenFig};
use super::filter::{
    resolve_authored_target_input, resolve_target_node_id, validate_render_request,
};
use super::id_report::id_diagnostics;
use super::load::is_fig_path;
use super::{CompileFigOptions, CompiledFig, CompiledFigBytes, DesignEngine, RenderRequest};

mod encode;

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

pub(super) struct CompiledForRender {
    pub(super) compiled: CompiledFig,
    pub(super) origin: Option<Result<CompileOrigin, TraceIncomplete>>,
    /// Where the file is when the design cache could not take it.
    pub(super) unkept: Option<UnkeptFig>,
    /// Canonical node id (or occurrence path with resolved addresses) resolved from the linked project.
    pub(super) resolved_node_id: Option<String>,
    /// Exact `file:line:col` spans from the linked project when tracing/inspection needs them.
    pub(super) sources: BTreeMap<NodeId, SourceSpan>,
}

/// The cache slot of one compile, with the jail, limits and budget it runs under.
struct FigCompileTarget {
    fs: JailedFs,
    cache_key: String,
    limits: DesignLimits,
    budget: RequestMemoryBudget,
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
        self.profiled("compile_to_fig", || {
            Ok(self
                .compile_to_fig_inner(file, overlay, viewport, None)?
                .artifact)
        })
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
        self.profiled("compile_to_fig_reported", || {
            let compiled = self.compile_to_fig_inner(file, overlay, viewport, None)?;
            Ok((compiled.artifact, compiled.diagnostics))
        })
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
        self.profiled("compile_to_fig_with_budget", || {
            enforce_budget_ceiling(budget)?;
            Ok(self
                .compile_to_fig_inner(file, overlay, viewport, Some(budget))?
                .artifact)
        })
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
            let compiled = self.compile_fig_artifact_with_peeked(
                file,
                overlay,
                viewport,
                &effective_budget,
                &peeked,
            )?;
            crate::perf::count(
                crate::perf::Counter::PeakRequestBytes,
                effective_budget.peak_bytes() as u64,
            );
            Ok(compiled)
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
        self.profiled("export_svg", || {
            self.export_svg_inner(file, node_id, overlay, viewport, None)
        })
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
        self.profiled("export_svg_with_budget", || {
            enforce_budget_ceiling(budget)?;
            self.export_svg_inner(file, node_id, overlay, viewport, Some(budget))
        })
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
        self.profiled("export_svg_direct", || {
            self.export_svg_inner(file, node_id, overlay, viewport, None)
        })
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
        self.profiled("export_svg_direct_with_budget", || {
            enforce_budget_ceiling(budget)?;
            self.export_svg_inner(file, node_id, overlay, viewport, Some(budget))
        })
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
            let ids = id_diagnostics(&linked.graph);
            let (doc, mut diagnostics) = DirectRenderDoc::linked(linked.document);
            diagnostics.extend(ids);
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
        let resolved_node = node_id
            .map(|raw| resolve_authored_target_input(&inputs.doc, raw))
            .transpose()?;
        let first_page = || inputs.doc.pages.first().map(|page| page.id.as_str());
        let target = resolved_node.as_deref().or_else(first_page);
        let resolved = self.resolve_linked_view_scoped(
            &inputs.doc,
            inputs.overlay.as_ref(),
            viewport,
            &inputs.limits,
            target.as_ref().map(std::slice::from_ref),
        )?;
        let target_id = match resolved_node.as_deref() {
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
        let (eff_overlay, theme_deps) =
            resolve_overlay_with_dep(self, &linked.document, overlay, &peeked.effective_limits)?;
        let theme_sha256 = theme_deps.first().and_then(Dependency::content_sha256);
        let traced_deps = traced_deps.and_then(|mut deps| {
            for dep in theme_deps {
                merge_dependency(&mut deps, dep)?;
            }
            Ok(deps)
        });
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

    /// Compiles `file` for rendering, also when `.akort/design-cache` cannot take the file; it then exists for this request only.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn compile_fig_artifact_for_render(
        &self,
        file: &str,
        node_id: Option<&str>,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
        budget: &RequestMemoryBudget,
        peeked: &PeekedManifestSnapshot,
        trace: bool,
    ) -> DesignResult<CompiledForRender> {
        self.compile_fig_artifact_impl_inner(
            file, node_id, overlay, viewport, budget, peeked, trace, true,
        )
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
        let CompiledForRender {
            compiled,
            origin,
            unkept,
            ..
        } = self.compile_fig_artifact_impl_inner(
            file, None, overlay, viewport, budget, peeked, trace, false,
        )?;
        let written = WrittenFig {
            artifact: compiled.artifact,
            diagnostics: compiled.diagnostics,
            unkept,
        };
        Ok((written.into_kept()?, origin))
    }

    #[allow(clippy::too_many_arguments)]
    fn compile_fig_artifact_impl_inner(
        &self,
        file: &str,
        node_id: Option<&str>,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
        budget: &RequestMemoryBudget,
        peeked: &PeekedManifestSnapshot,
        trace: bool,
        may_stay_unkept: bool,
    ) -> DesignResult<CompiledForRender> {
        let LoadedCompileSource {
            linked,
            eff_overlay,
            theme_sha256,
            budget,
            traced_deps,
        } = self.load_compile_source_impl(file, overlay, budget, peeked, trace)?;
        let resolved_node_id = node_id
            .map(|raw| resolve_authored_target_input(&linked.document, raw))
            .transpose()?;
        let opts = CompileFigOptions {
            eff_overlay: eff_overlay.as_ref(),
            theme_sha256: theme_sha256.as_deref(),
            viewport,
            precomputed_resolved: None,
            persist_cache: true,
        };
        let target = self.fig_compile_target(&linked, &opts, &budget, &peeked.effective_limits)?;
        let appended: Vec<CapabilityDiagnostic> = id_diagnostics(&linked.graph)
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
        let sources = if trace {
            source_index.node_to_file
        } else {
            BTreeMap::new()
        };
        let WrittenFig {
            artifact,
            mut diagnostics,
            unkept,
        } = self.write_document_as_fig(Cow::Owned(document), &opts, &target, may_stay_unkept)?;
        let origin = traced_deps.map(|deps| {
            deps.map(|dependencies| CompileOrigin {
                cache_key: target.cache_key.clone(),
                dependencies,
                sources: sources.clone(),
                appended: appended.clone(),
            })
        });
        diagnostics.extend(appended);
        Ok(CompiledForRender {
            compiled: CompiledFig {
                artifact,
                diagnostics,
            },
            origin,
            unkept,
            resolved_node_id,
            sources,
        })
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
        self.compile_fig_bytes_for_target_with_peeked(
            file,
            None,
            overlay,
            viewport,
            budget,
            peeked,
            persist_cache,
        )
        .map(|(compiled, _)| compiled)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn compile_fig_bytes_for_target_with_peeked(
        &self,
        file: &str,
        node_id: Option<&str>,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
        budget: &RequestMemoryBudget,
        peeked: &PeekedManifestSnapshot,
        persist_cache: bool,
    ) -> DesignResult<(CompiledFigBytes, Option<String>)> {
        let LoadedCompileSource {
            linked,
            eff_overlay,
            theme_sha256,
            budget,
            ..
        } = self.load_compile_source_with_peeked(file, overlay, budget, peeked)?;
        let resolved_node_id = node_id
            .map(|raw| resolve_authored_target_input(&linked.document, raw))
            .transpose()?;
        let opts = CompileFigOptions {
            eff_overlay: eff_overlay.as_ref(),
            theme_sha256: theme_sha256.as_deref(),
            viewport,
            precomputed_resolved: None,
            persist_cache,
        };
        let target = self.fig_compile_target(&linked, &opts, &budget, &peeked.effective_limits)?;
        let ids = id_diagnostics(&linked.graph);
        let mut compiled =
            self.compile_document_to_fig_bytes(encode::into_document(linked), &opts, &target)?;
        let own = ids.into_iter().chain(peeked.raised_limits.clone());
        compiled.diagnostics.extend(own);
        Ok((compiled, resolved_node_id))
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
        let doc = Cow::Borrowed(&linked.document);
        let mut compiled = self.compile_document_to_fig_artifact(doc, &opts, &target)?;
        compiled.diagnostics.extend(id_diagnostics(&linked.graph));
        Ok(compiled)
    }

    pub(super) fn compile_linked_to_fig_bytes_with_limits(
        &self,
        linked: &LinkedProject,
        opts: CompileFigOptions<'_>,
        budget: &RequestMemoryBudget,
        limits: &DesignLimits,
    ) -> DesignResult<CompiledFigBytes> {
        let target = self.fig_compile_target(linked, &opts, budget, limits)?;
        let doc = Cow::Borrowed(&linked.document);
        let mut compiled = self.compile_document_to_fig_bytes(doc, &opts, &target)?;
        compiled.diagnostics.extend(id_diagnostics(&linked.graph));
        Ok(compiled)
    }
}
