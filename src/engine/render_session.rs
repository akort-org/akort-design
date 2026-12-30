use std::collections::BTreeMap;

use crate::assets::WorkspaceAssetStore;
use crate::assets::png_budget::read_and_decode_png_budgeted;
use crate::error::{DesignError, DesignResult};
use crate::ir::scoped_id::{FoundNode, ambiguous_node_message, local_id, split_address};
use crate::ir::{
    AkDesignDocument, AssetStore, CapabilityDiagnostic, CompiledFigArtifact, DiffOptions, NodeId,
    ParityReport, ParityTarget, ParseMode, RenderSettings, ResolvedView, SourceSpan, ThemeOverlay,
    extend_diagnostics_dedup, without_file_only,
};
use crate::kiwi::convert::{FigImportSource, import_fig_for_render, lost_thumbnails};
use crate::kiwi::render_scan::RenderScope;
use crate::limits::{DesignLimits, RequestMemoryBudget};
use crate::linker::{LinkedProject, MANIFEST_FILE, PeekedManifestSnapshot, ProjectGraph};
use crate::parity::targets_share_session;
use crate::raster::RasterOutput;
use crate::traits::ParitySession;

use super::compile::DirectRenderDoc;
use super::filter::{
    build_parity_overlay, format_capability_diagnostics, resolve_authored_target_input,
    validate_render_request,
};
use super::id_report::id_diagnostics;
use super::load::is_fig_path;
use super::profiling::record_list_cache_outcome;
use super::{
    CompileFigOptions, DesignEngine, ListCacheStatus, RenderRequest, RenderResult,
    SSIM_CHECK_DISABLED, diff_rgba_normalized, into_png_payload,
};

type OverlayFor<'a> = &'a dyn Fn(&AkDesignDocument) -> DesignResult<Option<ThemeOverlay>>;

/// The files a source was loaded from, by content hash.
struct SourceFence {
    manifest_sha256: Option<String>,
    files: BTreeMap<String, String>,
}

impl SourceFence {
    fn for_file(peeked: &PeekedManifestSnapshot, path: &str, sha256: &str) -> Self {
        Self {
            manifest_sha256: peeked.manifest_sha256.clone(),
            files: BTreeMap::from([(path.to_owned(), sha256.to_owned())]),
        }
    }

    fn for_graph(peeked: &PeekedManifestSnapshot, graph: &ProjectGraph) -> Self {
        let modules = graph
            .modules
            .iter()
            .map(|(path, module)| (path.clone(), module.sha256.clone()));
        let others = graph.sidecar_digests.iter().chain(&graph.asset_digests);
        Self {
            manifest_sha256: peeked.manifest_sha256.clone(),
            files: modules
                .chain(others.map(|(path, sha256)| (path.clone(), sha256.clone())))
                .collect(),
        }
    }

    fn add_theme(&mut self, overlay: Option<&ThemeOverlay>, sha256: Option<String>) {
        if let (Some(path), Some(sha256)) = (overlay.and_then(|o| o.theme_file.clone()), sha256) {
            self.files.insert(path, sha256);
        }
    }

    /// Call it under the read lock.
    fn verify(&self, engine: &DesignEngine) -> DesignResult<()> {
        let changed = |path: &str| {
            DesignError::Merge(format!(
                "file `{path}` changed after the render session loaded it"
            ))
        };
        if engine.peek_manifest_under_fence()?.manifest_sha256 != self.manifest_sha256 {
            return Err(changed(MANIFEST_FILE));
        }
        for (path, sha256) in &self.files {
            match engine.fs.stat_digest_streamed(path) {
                Ok(digest) if digest.sha256 == *sha256 => {}
                Ok(_) | Err(DesignError::NotFound(_)) => return Err(changed(path)),
                Err(err) => return Err(err),
            }
        }
        Ok(())
    }
}

/// What the importer or linker produced, before the view is resolved.
struct LoadedSource {
    doc: DirectRenderDoc,
    assets: AssetStore,
    overlay: Option<ThemeOverlay>,
    artifact: CompiledFigArtifact,
    compile_diagnostics: Vec<CapabilityDiagnostic>,
    fence: SourceFence,
    resolved_nodes: Option<Vec<String>>,
    target_map: BTreeMap<String, String>,
    node_sources: BTreeMap<NodeId, SourceSpan>,
}

/// A source that was loaded and resolved once and renders many nodes, from any number of threads.
///
/// Each render has its own budget and diagnostics, and fails once a source file has changed.
pub struct RenderSession<'e> {
    engine: &'e DesignEngine,
    req: RenderRequest,
    limits: DesignLimits,
    doc: DirectRenderDoc,
    assets: WorkspaceAssetStore,
    resolved: ResolvedView,
    artifact: CompiledFigArtifact,
    compile_diagnostics: Vec<CapabilityDiagnostic>,
    fence: SourceFence,
    target_map: BTreeMap<String, String>,
    node_sources: BTreeMap<NodeId, SourceSpan>,
    /// What a single render would still hold for the source; charged to every render as well.
    retained_bytes: usize,
}

impl DesignEngine {
    /// `nodes` lists every node that will be rendered; `None` allows any. `direct` is [`Self::render_direct`].
    ///
    /// # Errors
    /// Returns [`DesignError::InvalidParams`] on invalid `req`, plus load, compile, layout,
    /// limit, or [`DesignError::Merge`] errors if workspace files change concurrently.
    pub fn open_render_session(
        &self,
        file: &str,
        nodes: Option<&[&str]>,
        req: &RenderRequest,
        direct: bool,
    ) -> DesignResult<RenderSession<'_>> {
        self.open_session(file, nodes, (req, req.known_scale()), direct, &|_| {
            Ok(req.overlay.clone())
        })
    }

    /// `targets` must share their source, mode, theme and viewport.
    pub(super) fn open_target_session(
        &self,
        targets: &[&ParityTarget],
    ) -> DesignResult<RenderSession<'_>> {
        let Some((first, rest)) = targets.split_first() else {
            return Err(DesignError::InvalidParams(
                "a parity session needs at least one target".to_owned(),
            ));
        };
        if let Some(other) = rest.iter().find(|t| !targets_share_session(first, t)) {
            return Err(DesignError::InvalidParams(format!(
                "parity targets `{}` and `{}` do not share one source",
                first.name, other.name
            )));
        }
        let nodes: Option<Vec<&str>> = targets.iter().map(|t| t.node_id.as_deref()).collect();
        let req = RenderRequest {
            viewport: first.viewport.clone(),
            ..RenderRequest::default()
        };
        let scale = targets
            .iter()
            .map(|t| t.scale)
            .fold(f32::INFINITY, f32::min);
        self.open_session(
            &first.source,
            nodes.as_deref(),
            (&req, Some(scale)),
            false,
            &|doc| build_parity_overlay(doc, first.mode.as_deref(), first.theme.as_deref()),
        )
    }

    fn open_session(
        &self,
        file: &str,
        nodes: Option<&[&str]>,
        (req, scale): (&RenderRequest, Option<f32>),
        direct: bool,
        overlay_for: OverlayFor<'_>,
    ) -> DesignResult<RenderSession<'_>> {
        let fig_scope = RenderScope::for_targets(nodes, req.viewport.is_some(), scale);
        let (source, budget, limits) = self.tx.with_read_lock(|| {
            let peeked = self.peek_manifest_under_fence()?;
            let budget = Self::effective_budget(None, &peeked.effective_limits);
            validate_render_request(req)?;
            #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
            let _gpu_prewarm = crate::raster::gpu::prewarm(req.backend);
            let mut source = if is_fig_path(file) {
                self.load_fig_source(file, fig_scope, overlay_for, &budget, &peeked)?
            } else {
                self.load_authored_source(
                    file,
                    nodes,
                    scale,
                    req,
                    direct,
                    overlay_for,
                    &budget,
                    &peeked,
                )?
            };
            source.compile_diagnostics.extend(peeked.raised_limits);
            Ok((source, budget, peeked.effective_limits))
        })?;
        let retained_bytes = budget.current_bytes();
        let resolved_nodes = match source.resolved_nodes {
            Some(list) => Some(list),
            None => nodes
                .map(|list| {
                    list.iter()
                        .map(|raw| resolve_authored_target_input(&source.doc, raw))
                        .collect::<DesignResult<Vec<_>>>()
                })
                .transpose()?,
        };
        let target_refs: Option<Vec<&str>> = resolved_nodes
            .as_ref()
            .map(|list| list.iter().map(String::as_str).collect());
        let resolved = self.resolve_linked_view_scoped(
            &source.doc,
            source.overlay.as_ref(),
            req.viewport.as_ref(),
            &limits,
            target_refs.as_deref(),
        )?;
        Ok(RenderSession {
            engine: self,
            req: req.clone(),
            limits,
            doc: source.doc,
            assets: WorkspaceAssetStore::from_asset_store(source.assets),
            resolved,
            artifact: source.artifact,
            compile_diagnostics: source.compile_diagnostics,
            fence: source.fence,
            target_map: source.target_map,
            node_sources: source.node_sources,
            retained_bytes,
        })
    }

    fn load_fig_source(
        &self,
        file: &str,
        scope: RenderScope<'_>,
        overlay_for: OverlayFor<'_>,
        budget: &RequestMemoryBudget,
        peeked: &PeekedManifestSnapshot,
    ) -> DesignResult<LoadedSource> {
        let (doc, assets, _, artifact) =
            self.load_fig_for_render_with_peeked(file, None, scope, budget, peeked)?;
        let (overlay, theme_sha256) = self.resolve_effective_overlay_with_limits(
            &doc,
            overlay_for(&doc)?.as_ref(),
            &peeked.effective_limits,
        )?;
        let mut fence = SourceFence::for_file(peeked, file, &artifact.sha256);
        fence.add_theme(overlay.as_ref(), theme_sha256);
        Ok(LoadedSource {
            doc: DirectRenderDoc::Fig(Box::new(doc)),
            assets,
            overlay,
            artifact,
            compile_diagnostics: Vec::new(),
            fence,
            resolved_nodes: None,
            target_map: BTreeMap::new(),
            node_sources: BTreeMap::new(),
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn load_authored_source(
        &self,
        file: &str,
        nodes: Option<&[&str]>,
        scale: Option<f32>,
        req: &RenderRequest,
        direct: bool,
        overlay_for: OverlayFor<'_>,
        budget: &RequestMemoryBudget,
        peeked: &PeekedManifestSnapshot,
    ) -> DesignResult<LoadedSource> {
        let limits = &peeked.effective_limits;
        let linked =
            self.load_and_link_with_peeked(file, ParseMode::LosslessImport, Some(budget), peeked)?;
        let mut target_map = BTreeMap::new();
        let resolved_nodes = nodes
            .map(|list| {
                list.iter()
                    .map(|raw| {
                        let resolved = resolve_authored_target_input(&linked.document, raw)?;
                        target_map.insert((*raw).to_owned(), resolved.clone());
                        Ok(resolved)
                    })
                    .collect::<DesignResult<Vec<_>>>()
            })
            .transpose()?;
        let (overlay, theme_sha256) = self.resolve_effective_overlay_with_limits(
            &linked.document,
            overlay_for(&linked.document)?.as_ref(),
            limits,
        )?;
        let mut fence = SourceFence::for_graph(peeked, &linked.graph);
        fence.add_theme(overlay.as_ref(), theme_sha256.clone());
        if direct {
            let fs = self.fs_for_limits(limits)?;
            let ids = id_diagnostics(&linked.graph);
            let LinkedProject { document: doc, .. } = linked;
            let assets = WorkspaceAssetStore::open_referenced_lazy(&fs, &doc, limits, budget)?;
            let lost = lost_thumbnails(&doc, assets.as_asset_store(), budget, limits)?;
            let (doc, mut diagnostics) = DirectRenderDoc::linked(doc);
            diagnostics.extend(lost.into_iter().chain(ids));
            return Ok(LoadedSource {
                doc,
                assets: assets.into_inner(),
                overlay,
                artifact: CompiledFigArtifact {
                    path: String::new(),
                    sha256: String::new(),
                    bytes_len: 0,
                    cache_hit: false,
                },
                compile_diagnostics: diagnostics,
                fence,
                resolved_nodes,
                target_map,
                node_sources: BTreeMap::new(),
            });
        }
        let opts = CompileFigOptions {
            eff_overlay: overlay.as_ref(),
            theme_sha256: theme_sha256.as_deref(),
            viewport: req.viewport.as_ref(),
            precomputed_resolved: None,
            persist_cache: true,
        };
        let compiled =
            self.compile_linked_to_fig_artifact_with_limits(&linked, opts, budget, limits)?;
        let node_sources = linked.source_index.node_to_file;
        drop(linked.document);
        drop(linked.graph);
        let scope_refs: Option<Vec<&str>> = resolved_nodes
            .as_ref()
            .map(|list| list.iter().map(String::as_str).collect());
        let scope = RenderScope::for_targets(scope_refs.as_deref(), req.viewport.is_some(), scale);
        let section = self.open_compiled_fig_section(&compiled.artifact, limits)?;
        let source = FigImportSource::File(&section);
        let (mut doc, assets) = import_fig_for_render(source, scope, budget, limits)?;
        doc.mark_compiled_from_akdesign();
        Ok(LoadedSource {
            doc: DirectRenderDoc::Fig(Box::new(doc)),
            assets,
            // The compiled file already carries the theme.
            overlay: None,
            artifact: compiled.artifact,
            compile_diagnostics: without_file_only(compiled.diagnostics),
            fence,
            resolved_nodes,
            target_map,
            node_sources,
        })
    }
}

impl RenderSession<'_> {
    /// Renders like [`DesignEngine::render`] does with the request that opened this session.
    ///
    /// # Errors
    /// Returns [`DesignError::Merge`] if any loaded source or manifest file changed after session open,
    /// [`DesignError::NotFound`] if `node_id` is absent, [`DesignError::LimitExceeded`], or render errors.
    pub fn render(&self, node_id: Option<&str>) -> DesignResult<RenderResult> {
        let budget = self.new_budget();
        let output = self.rasterize(node_id, &self.req, &budget)?;
        self.engine
            .tx
            .with_read_lock(|| self.fence.verify(self.engine))?;
        record_list_cache_outcome(ListCacheStatus::Off);
        Ok(RenderResult {
            artifact: self.artifact.clone(),
            output,
            list_cache: ListCacheStatus::Off,
        })
    }

    fn new_budget(&self) -> RequestMemoryBudget {
        DesignEngine::effective_budget(None, &self.limits)
    }

    fn resolve_session_target(&self, raw: &str) -> DesignResult<String> {
        if let Some(mapped) = self.target_map.get(raw) {
            return Ok(mapped.clone());
        }
        if !self.node_sources.is_empty()
            && let Some((want_path, want_local)) = split_address(raw)
        {
            let matches: Vec<&NodeId> = self
                .node_sources
                .iter()
                .filter(|(id, span)| span.file == want_path && local_id(id) == want_local)
                .map(|(id, _)| id)
                .collect();
            if matches.len() == 1 {
                return Ok(matches[0].as_str().to_owned());
            }
            if matches.len() > 1 {
                let mut addrs: Vec<String> =
                    matches.iter().map(|id| id.as_str().to_owned()).collect();
                addrs.sort();
                return Err(DesignError::InvalidParams(ambiguous_node_message(
                    raw, &addrs,
                )));
            }
        }
        match self.doc.find_node(raw) {
            FoundNode::One(id) => Ok(id.as_str().to_owned()),
            FoundNode::Many(addrs) => Err(DesignError::InvalidParams(ambiguous_node_message(
                raw, &addrs,
            ))),
            FoundNode::None => Ok(raw.to_owned()),
        }
    }

    fn rasterize(
        &self,
        node_id: Option<&str>,
        req: &RenderRequest,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<RasterOutput> {
        // The raster picks its band size by what is left, so a session must leave as much as a single render.
        let _retained = budget.try_reserve(self.retained_bytes)?;
        let resolved_node = node_id
            .map(|raw| self.resolve_session_target(raw))
            .transpose()?;
        let mut output = self.engine.rasterize_resolved_with_limits(
            &self.doc,
            &self.resolved,
            &self.assets,
            resolved_node.as_deref(),
            req,
            budget,
            &self.limits,
        )?;
        extend_diagnostics_dedup(&mut output.diagnostics, self.compile_diagnostics.clone());
        Ok(output)
    }
}

impl ParitySession for RenderSession<'_> {
    fn render_and_compare(
        &self,
        target: &ParityTarget,
        settings: RenderSettings,
    ) -> DesignResult<ParityReport> {
        let target_png = validate_compared_target(target)?;
        let req = RenderRequest {
            scale: target.scale,
            backend: settings.backend,
            rounding: settings.rounding,
            look: settings.look,
            ..self.req.clone()
        };
        let budget = self.new_budget();
        let (rgba_a, rgba_b, diagnostics, backend_used) = self.engine.tx.with_read_lock(|| {
            // Only the encoded PNG outlives the raster, so both images fit the budget for the diff.
            let rendered =
                into_png_payload(self.rasterize(target.node_id.as_deref(), &req, &budget)?);
            self.fence.verify(self.engine)?;
            let backend_used = rendered.backend_used;
            let (rgba_a, diagnostics) =
                self.engine
                    .decode_rendered_png_with_limits(rendered, &self.limits, &budget)?;
            let fs = self.engine.fs_for_limits(&self.limits)?;
            let rgba_b = read_and_decode_png_budgeted(&fs, target_png, &self.limits, &budget)?;
            Ok((rgba_a, rgba_b, diagnostics, backend_used))
        })?;
        let diff_opts = DiffOptions {
            threshold: target.color_threshold,
            ignore_aa: target.ignore_aa,
            include_diff_image: false,
        };
        let report = diff_rgba_normalized(&rgba_a, &rgba_b, diff_opts, &budget)?;
        let ssim_ok = target.min_ssim <= SSIM_CHECK_DISABLED || report.ssim >= target.min_ssim;
        Ok(ParityReport {
            target_name: target.name.clone(),
            passed: report.diff_pct <= target.max_diff_pct && ssim_ok,
            diff: Some(report),
            compiled_fig_path: Some(self.artifact.path.clone()),
            compiled_fig_sha256: Some(self.artifact.sha256.clone()),
            diagnostics: format_capability_diagnostics(&diagnostics),
            backend_used: Some(backend_used),
        })
    }
}

/// Returns the path of the PNG to compare with.
pub(super) fn validate_compared_target(target: &ParityTarget) -> DesignResult<&str> {
    let target_png = target
        .target_png
        .as_deref()
        .filter(|path| !path.trim().is_empty())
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
    if !target.color_threshold.is_finite() || !(0.0..=1.0).contains(&target.color_threshold) {
        return Err(DesignError::InvalidParams(format!(
            "parity target `{}`: invalid color_threshold {}",
            target.name, target.color_threshold
        )));
    }
    Ok(target_png)
}
