pub mod cache;
pub mod commit;
pub mod watch;

pub use crate::assets::png_budget::decode_png_rgba_budgeted;
pub use cache::{
    COMPILER_VERSION, DESIGN_CACHE_DIR, InvalidationReport, SCHEMA_VERSION,
    build_prepared_render_data, cache_rel_path, compute_invalidation_closure,
    compute_project_cache_key, lookup_cached_fig, store_cached_fig,
};
pub use commit::{
    AKORT_DIR, CONFLICTS_DIR, CommitFailpoint, CommitHooks, CommitReport, LOCK_FILE_REL,
    RecoveryReport, TX_ACTIVE_DIR, TX_RETIRED_DIR, TX_STAGING_DIR, TxManager, TxManifest,
    TxManifestOp, TxOpKind,
};
pub use watch::{WatchChanges, WatchConfig, WatchTickResult, WorkspaceWatcher};

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
#[cfg(unix)]
use std::os::fd::OwnedFd;
use std::path::Path;

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::assets::png_budget::{
    decode_png_rgba_budgeted_precharged, enforce_budget_ceiling, read_and_decode_png_budgeted,
};
use crate::assets::{
    AssetValidationResult, ValidationMode, WorkspaceAssetStore, check_project_strict,
    validate_project_strict,
};
use crate::codegen::{get_code_connect_map, get_design_context_mcp};
use crate::error::{DesignError, DesignResult};
use crate::fs::{FileDigest, JailedFs, WorkspaceFs};
use crate::inspector_bridge::{
    ProjectionOptions, ProjectionResult, project_resolved_to_inspector_v1,
    validate_inspector_v1_json,
};
use crate::ir::{
    AkDesignDocument, AssetStore, CapabilityDiagnostic, CodeConnectEntry, ColorRgba,
    CompiledFigArtifact, DiffOptions, DiffReport, EditPlan, FilePrecondition, LintFixPlan,
    LintSeverity, McpContentBlock, McpToolResult, ModuleKind, NodeId, OccurrenceId, Paint,
    PaintKind, ParityReport, ParityTarget, ParseMode, ParsedModule, PixelDiffReport,
    PlannedFileWrite, ResolvedView, SplitProject, ThemeOverlay, VariableValue, ViewportSpec,
};
use crate::kiwi::{compile_fig_with_budget, import_fig_with_budget};
use crate::lang::{AkDesignFormatter, AkDesignParser, parse_source};
use crate::layout::{TaffyLayoutEngine, compute_world_transforms, materialize_node_bindings};
use crate::limits::{
    DEFAULT_MAX_MATRIX, DesignLimits, MAX_FIG_INPUT_BYTES, MAX_PEAK_REQUEST_BYTES,
    MemoryReservation, RequestMemoryBudget, ReservationHandle,
};
use crate::linker::{
    LinkedProject, MANIFEST_FILE, ProjectGraph, link_project, load_project_graph,
    load_project_graph_with_budget, sha256_hex,
};
use crate::lint::autofix::apply_fix_plan_to_modules;
use crate::lint::{
    LintConfig, LintPreset, LintReport, OverlapAnalysis, apply_fix_plan, detect_overlaps,
    detect_overlaps_scoped, generate_fix_plan_with_config, lint_view,
};
use crate::raster::{
    RasterOptions, RasterOutput, Rasterizer, SvgExportOutput, diff_rgba_with_bounds_precharged,
    export_svg_with_budget,
};
use crate::scene::{emit_metadata_xml, expand_scene, subtree_ids, validate_tree};
use crate::split_io::{
    extract_component, plan_single_file_import, split_import_with_digests, sync_back_with_assets,
};
use crate::text_icons::{CosmicTextShaper, LucideIconResolver};
use crate::traits::{DesignFormatter as _, DesignService, LayoutEngine as _, RenderAndCompare};
use crate::variables::{
    TokenExportFormat, enumerate_mode_matrices, export_tokens_with_overlay, get_variable_defs_mcp,
    merge_theme_overlays_for_doc, resolve_tokens, resolve_view_bindings,
};
use crate::vcs::{diff_document_subtrees, diff_documents};

const DIGEST_IGNORE_DIRS: &[&str] = &[".akort", ".git", "target", "node_modules"];
const SSIM_CHECK_DISABLED: f64 = -1.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesignEngineConfig {
    pub limits: DesignLimits,
    pub max_matrix: usize,
}

impl Default for DesignEngineConfig {
    fn default() -> Self {
        Self {
            limits: DesignLimits::default(),
            max_matrix: DEFAULT_MAX_MATRIX,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CheckReport {
    pub validation: AssetValidationResult,
    pub lint: LintReport,
    pub passed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FormatReport {
    pub formatted_files: BTreeMap<String, String>,
    pub commit: Option<CommitReport>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RenderRequest {
    pub overlay: Option<ThemeOverlay>,
    pub viewport: Option<ViewportSpec>,
    pub scale: f32,
    pub max_edge: Option<u32>,
    pub background: Option<ColorRgba>,
}

impl Default for RenderRequest {
    fn default() -> Self {
        Self {
            overlay: None,
            viewport: None,
            scale: 1.0,
            max_edge: None,
            background: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RenderResult {
    pub artifact: CompiledFigArtifact,
    pub output: RasterOutput,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesignDiffResult {
    pub semantic: DiffReport,
    pub visual: Option<PixelDiffReport>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct MatrixSweepOptions {
    pub all_modes: bool,
    pub all_viewports: bool,
    pub overlay: Option<ThemeOverlay>,
    pub viewports: Vec<ViewportSpec>,
    pub max_matrix: Option<usize>,
    pub lint_config: Option<LintConfig>,
    pub check_overlaps: bool,
    pub compile_fig: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MatrixSweepCell {
    pub active_modes: BTreeMap<String, String>,
    pub viewport: Option<ViewportSpec>,
    pub artifact: Option<CompiledFigArtifact>,
    pub lint: Option<LintReport>,
    pub overlaps: Option<OverlapAnalysis>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MatrixSweepReport {
    pub total_combinations: usize,
    pub max_matrix: usize,
    pub cells: Vec<MatrixSweepCell>,
}

pub struct DesignEngine {
    fs: JailedFs,
    tx: TxManager,
    shaper: CosmicTextShaper,
    icons: LucideIconResolver,
    config: DesignEngineConfig,
}

impl fmt::Debug for DesignEngine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DesignEngine")
            .field("fs", &self.fs)
            .field("tx", &self.tx)
            .field("icons", &self.icons)
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

struct CompiledFigBytes {
    artifact: CompiledFigArtifact,
    fig_bytes: Vec<u8>,
    guard: MemoryReservation,
}

struct CompileFigOptions<'a> {
    eff_overlay: Option<&'a ThemeOverlay>,
    theme_sha256: Option<&'a str>,
    viewport: Option<&'a ViewportSpec>,
    precomputed_resolved: Option<&'a ResolvedView>,
    persist_cache: bool,
}

struct RenderedPngPayload {
    png_bytes: Vec<u8>,
    diagnostics: Vec<CapabilityDiagnostic>,
    png_guard: ReservationHandle,
}

struct LoadedDocAndPng {
    doc: AkDesignDocument,
    png: Option<RenderedPngPayload>,
}

impl DesignEngine {
    pub fn new(root: impl AsRef<Path>) -> DesignResult<Self> {
        Self::with_config(root, DesignEngineConfig::default())
    }

    pub fn with_config(root: impl AsRef<Path>, config: DesignEngineConfig) -> DesignResult<Self> {
        if config.limits.max_peak_request_bytes > MAX_PEAK_REQUEST_BYTES {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: config.limits.max_peak_request_bytes as u64,
                max: MAX_PEAK_REQUEST_BYTES as u64,
            });
        }
        let root = root.as_ref();
        let fs = JailedFs::new(root)?;
        let tx = TxManager::new(root)?;
        Ok(Self {
            fs,
            tx,
            shaper: CosmicTextShaper::new(),
            icons: LucideIconResolver::new(),
            config,
        })
    }

    #[cfg(unix)]
    pub fn from_verified_root_fd(
        root_display: String,
        root_fd: OwnedFd,
        config: DesignEngineConfig,
    ) -> DesignResult<Self> {
        if config.limits.max_peak_request_bytes > MAX_PEAK_REQUEST_BYTES {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: config.limits.max_peak_request_bytes as u64,
                max: MAX_PEAK_REQUEST_BYTES as u64,
            });
        }
        let tx_fd = root_fd.try_clone()?;
        let fs = JailedFs::from_root_fd(root_display.clone(), root_fd)?;
        let tx = TxManager::from_root_fd_with_display(root_display, tx_fd)?;
        Ok(Self {
            fs,
            tx,
            shaper: CosmicTextShaper::new(),
            icons: LucideIconResolver::new(),
            config,
        })
    }

    pub fn fs(&self) -> &JailedFs {
        &self.fs
    }

    pub fn tx(&self) -> &TxManager {
        &self.tx
    }

    pub fn config(&self) -> &DesignEngineConfig {
        &self.config
    }

    pub fn limits(&self) -> &DesignLimits {
        &self.config.limits
    }

    pub fn max_matrix(&self) -> usize {
        self.config.max_matrix
    }

    pub fn shaper(&self) -> &CosmicTextShaper {
        &self.shaper
    }

    pub fn icons(&self) -> &LucideIconResolver {
        &self.icons
    }

    pub fn resolve_effective_overlay(
        &self,
        doc: &AkDesignDocument,
        overlay: Option<&ThemeOverlay>,
    ) -> DesignResult<(Option<ThemeOverlay>, Option<String>)> {
        let Some(explicit) = overlay else {
            return Ok((None, None));
        };

        if let Some(rel_path) = explicit.theme_file.as_deref() {
            if rel_path.trim().is_empty() {
                return Err(DesignError::Validation(
                    "theme_file must not be empty".to_owned(),
                ));
            }
            let (raw_bytes, digest) =
                self.read_snapshot_with_digest(rel_path, self.config.limits.max_source_bytes)?;
            let raw = String::from_utf8(raw_bytes).map_err(|err| {
                DesignError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, err))
            })?;
            let theme_sha256 = digest.sha256;
            let parsed = parse_source(&raw, Some(rel_path), ParseMode::LosslessImport)?;

            let mut file_overlay = ThemeOverlay::default();
            for (col_name, col) in &parsed.document.collections {
                for (var_name, var_def) in &col.variables {
                    let chosen = var_def
                        .values_by_mode
                        .get(&col.default_mode)
                        .or_else(|| var_def.values_by_mode.values().next());
                    if let Some(val) = chosen {
                        file_overlay
                            .token_overrides
                            .insert(format!("{col_name}.{var_name}"), val.clone());
                    }
                }
            }

            let mut merged = merge_theme_overlays_for_doc(doc, &[file_overlay, explicit.clone()])?;
            merged.theme_file = Some(rel_path.to_owned());
            return Ok((Some(merged), Some(theme_sha256)));
        }

        if explicit.active_modes.is_empty() && explicit.token_overrides.is_empty() {
            return Ok((None, None));
        }

        let merged = merge_theme_overlays_for_doc(doc, std::slice::from_ref(explicit))?;
        Ok((Some(merged), None))
    }

    pub fn resolve_linked_view(
        &self,
        doc: &AkDesignDocument,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
    ) -> DesignResult<ResolvedView> {
        validate_tree(doc)?;

        let mut instances = BTreeMap::new();
        for page in &doc.pages {
            let expanded = expand_scene(doc, &page.id)?;
            instances.extend(expanded);
        }

        let (tokens, bindings) = resolve_view_bindings(doc, &instances, overlay)?;
        let active_modes = tokens.active_modes.clone();

        let mut resolved = ResolvedView {
            active_modes,
            viewport: viewport.cloned(),
            tokens,
            bindings,
            instances,
            layout: BTreeMap::new(),
            world_transforms: BTreeMap::new(),
            diagnostics: Vec::new(),
        };

        let layout_engine = TaffyLayoutEngine;
        for page in &doc.pages {
            let page_layout =
                layout_engine.compute_layout(doc, &page.id, &resolved, &self.shaper)?;
            let page_transforms = compute_world_transforms(doc, &page.id, &resolved, &page_layout)?;
            resolved.layout.extend(page_layout);
            resolved.world_transforms.extend(page_transforms);
        }

        resolved.normalize();
        Ok(resolved)
    }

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

    pub fn import(&self, fig_rel_path: &str, out_stem: &str) -> DesignResult<CommitReport> {
        let budget = RequestMemoryBudget::new(self.config.limits.max_peak_request_bytes);
        let (doc, assets, existing_digests) = self.tx.with_read_lock(|| {
            let (fig_bytes, fig_guard) = self.read_bytes_budgeted(
                fig_rel_path,
                self.config.limits.max_fig_input_bytes,
                &budget,
            )?;
            let (doc, assets) = import_fig_with_budget(&fig_bytes, &budget)?;
            drop((fig_bytes, fig_guard));
            let existing_digests = self.collect_workspace_digests()?;
            Ok((doc, assets, existing_digests))
        })?;

        let formatter = AkDesignFormatter::new();
        let plan = plan_single_file_import(out_stem, &doc, &assets, &existing_digests, &formatter)?;
        self.tx.commit_edit_plan(&plan)
    }

    pub fn split_import(&self, fig_rel_path: &str) -> DesignResult<CommitReport> {
        let budget = RequestMemoryBudget::new(self.config.limits.max_peak_request_bytes);
        let (doc, assets, existing_digests) = self.tx.with_read_lock(|| {
            let (fig_bytes, fig_guard) = self.read_bytes_budgeted(
                fig_rel_path,
                self.config.limits.max_fig_input_bytes,
                &budget,
            )?;
            let (doc, assets) = import_fig_with_budget(&fig_bytes, &budget)?;
            drop((fig_bytes, fig_guard));
            let existing_digests = self.collect_workspace_digests()?;
            Ok((doc, assets, existing_digests))
        })?;

        let formatter = AkDesignFormatter::new();
        let plan = split_import_with_digests(&doc, &assets, &existing_digests, &formatter)?;
        self.tx.commit_edit_plan(&plan)
    }

    pub fn sync_back(&self, fig_rel_path: &str) -> DesignResult<CommitReport> {
        let budget = RequestMemoryBudget::new(self.config.limits.max_peak_request_bytes);
        let (split_project, edited_doc, incoming_assets, existing_digests) =
            self.tx.with_read_lock(|| {
                let existing_digests = self.collect_workspace_digests()?;
                let split_project =
                    self.load_split_project_verified(true, &existing_digests, &budget)?;
                let (fig_bytes, fig_guard) = self.read_bytes_budgeted(
                    fig_rel_path,
                    self.config.limits.max_fig_input_bytes,
                    &budget,
                )?;
                let (edited_doc, incoming_assets) = import_fig_with_budget(&fig_bytes, &budget)?;
                drop((fig_bytes, fig_guard));
                Ok((split_project, edited_doc, incoming_assets, existing_digests))
            })?;

        let formatter = AkDesignFormatter::new();
        let plan = sync_back_with_assets(
            &edited_doc,
            &split_project,
            Some(&incoming_assets),
            &existing_digests,
            &formatter,
        )?;
        self.tx.commit_edit_plan(&plan)
    }

    pub fn extract(
        &self,
        node_id: &str,
        target_kebab_path: &str,
        pascal_name: &str,
    ) -> DesignResult<CommitReport> {
        let budget = RequestMemoryBudget::new(self.config.limits.max_peak_request_bytes);
        let (split_project, existing_digests) = self.tx.with_read_lock(|| {
            let existing_digests = self.collect_workspace_digests()?;
            let split_project =
                self.load_split_project_verified(false, &existing_digests, &budget)?;
            Ok((split_project, existing_digests))
        })?;
        let target_node_id = resolve_split_project_node_id(&split_project, node_id);
        let formatter = AkDesignFormatter::new();
        let plan = extract_component(
            &split_project,
            &target_node_id,
            target_kebab_path,
            pascal_name,
            &existing_digests,
            &formatter,
        )?;
        self.tx.commit_edit_plan(&plan)
    }

    pub fn recover_transactions(&self) -> DesignResult<RecoveryReport> {
        self.tx.recover_transactions()
    }

    pub fn check(&self, file: &str, mode: ValidationMode) -> DesignResult<CheckReport> {
        let parse_mode = parse_mode_for_validation(mode);
        let budget = RequestMemoryBudget::new(self.config.limits.max_peak_request_bytes);
        let (linked, validation) = self.tx.with_read_lock(|| {
            let linked = self.load_and_link_with_budget(file, parse_mode, Some(&budget))?;
            let module_files: Vec<(&str, ModuleKind)> = linked
                .graph
                .modules
                .values()
                .map(|m| (m.rel_path.as_str(), m.kind))
                .collect();
            let validation = validate_project_strict(
                &self.fs,
                &linked.document,
                &module_files,
                mode,
                linked.graph.manifest.manifest.rules.allow_orphan_assets,
                &self.config.limits,
                &budget,
            )?;
            Ok((linked, validation))
        })?;
        let resolved = self.resolve_linked_view(&linked.document, None, None)?;
        let lint_config = LintConfig {
            min_duplicate_nodes: linked.graph.manifest.manifest.rules.min_duplicate_nodes,
            ..LintConfig::default()
        };
        let lint = lint_view(
            &linked.document,
            &resolved,
            Some(&linked.source_index),
            &lint_config,
        );
        let passed = !validation.has_errors() && lint.error_count == 0;
        Ok(CheckReport {
            validation,
            lint,
            passed,
        })
    }

    pub fn check_strict(&self, file: &str, mode: ValidationMode) -> DesignResult<CheckReport> {
        let parse_mode = parse_mode_for_validation(mode);
        let budget = RequestMemoryBudget::new(self.config.limits.max_peak_request_bytes);
        let (linked, validation) = self.tx.with_read_lock(|| {
            let linked = self.load_and_link_with_budget(file, parse_mode, Some(&budget))?;
            let module_files: Vec<(&str, ModuleKind)> = linked
                .graph
                .modules
                .values()
                .map(|m| (m.rel_path.as_str(), m.kind))
                .collect();
            let allow_orphans = linked.graph.manifest.manifest.rules.allow_orphan_assets;
            check_project_strict(
                &self.fs,
                &linked.document,
                &module_files,
                mode,
                allow_orphans,
                &self.config.limits,
                &budget,
            )?;
            let validation = validate_project_strict(
                &self.fs,
                &linked.document,
                &module_files,
                mode,
                allow_orphans,
                &self.config.limits,
                &budget,
            )?;
            Ok((linked, validation))
        })?;
        let resolved = self.resolve_linked_view(&linked.document, None, None)?;
        let lint_config = LintConfig {
            min_duplicate_nodes: linked.graph.manifest.manifest.rules.min_duplicate_nodes,
            ..LintConfig::default()
        };
        let lint = lint_view(
            &linked.document,
            &resolved,
            Some(&linked.source_index),
            &lint_config,
        );
        if lint.error_count > 0 {
            let messages: Vec<String> = lint
                .issues
                .iter()
                .filter(|issue| issue.severity == LintSeverity::Error)
                .map(|issue| format!("[{}] {}", issue.rule, issue.message))
                .collect();
            return Err(DesignError::Validation(messages.join("; ")));
        }
        Ok(CheckReport {
            validation,
            lint,
            passed: true,
        })
    }

    pub fn tokens(
        &self,
        file: &str,
        overlay: Option<&ThemeOverlay>,
        format: TokenExportFormat,
    ) -> DesignResult<String> {
        let (linked, eff_overlay) = self.tx.with_read_lock(|| {
            let linked = self.load_and_link(file, ParseMode::LosslessImport)?;
            let (eff_overlay, _) = self.resolve_effective_overlay(&linked.document, overlay)?;
            Ok((linked, eff_overlay))
        })?;
        let resolved_tokens = resolve_tokens(&linked.document, eff_overlay.as_ref())?;
        export_tokens_with_overlay(
            &linked.document,
            &resolved_tokens,
            eff_overlay.as_ref(),
            format,
        )
    }

    pub fn fmt(&self, file: &str, assign_ids: bool, write: bool) -> DesignResult<FormatReport> {
        let parse_mode = if assign_ids {
            ParseMode::DraftAssignIds
        } else {
            ParseMode::LosslessImport
        };
        let (graph, existing_digests) = self.tx.with_read_lock(|| {
            let existing_digests = self.collect_workspace_digests()?;
            let parser = AkDesignParser::new();
            let graph = load_project_graph(&self.fs, &parser, file, parse_mode)?;
            verify_graph_digests(&graph, &existing_digests)?;
            Ok((graph, existing_digests))
        })?;
        let formatter = AkDesignFormatter::new();

        let mut formatted_files = BTreeMap::new();
        for (rel_path, mut loaded) in graph.modules {
            if assign_ids {
                formatter.assign_missing_ids(&mut loaded.parsed.document);
            }
            let formatted = formatter.format_module(&loaded.parsed)?;
            formatted_files.insert(rel_path, formatted);
        }

        let commit = if write {
            let mut writes = Vec::with_capacity(formatted_files.len());
            for (rel_path, content) in &formatted_files {
                let digest = existing_digests.get(rel_path).ok_or_else(|| {
                    DesignError::Merge(format!(
                        "file `{rel_path}` missing verified snapshot digest"
                    ))
                })?;
                writes.push(PlannedFileWrite {
                    rel_path: rel_path.clone(),
                    contents: content.as_bytes().to_vec(),
                    precondition: FilePrecondition::from_digest(digest),
                });
            }
            let plan = EditPlan {
                description: format!("format `{file}`"),
                writes,
                deletes: Vec::new(),
            };
            Some(self.tx.commit_edit_plan(&plan)?)
        } else {
            None
        };

        Ok(FormatReport {
            formatted_files,
            commit,
        })
    }

    pub fn lint(
        &self,
        file: &str,
        config: &LintConfig,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
    ) -> DesignResult<LintReport> {
        let (linked, eff_overlay) = self.tx.with_read_lock(|| {
            let linked = self.load_and_link(file, ParseMode::LosslessImport)?;
            let (eff_overlay, _) = self.resolve_effective_overlay(&linked.document, overlay)?;
            Ok((linked, eff_overlay))
        })?;
        let resolved =
            self.resolve_linked_view(&linked.document, eff_overlay.as_ref(), viewport)?;
        Ok(lint_view(
            &linked.document,
            &resolved,
            Some(&linked.source_index),
            config,
        ))
    }

    pub fn lint_fix(
        &self,
        file: &str,
        config: &LintConfig,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
        write: bool,
    ) -> DesignResult<(LintFixPlan, Option<CommitReport>)> {
        let (linked, eff_overlay, existing_digests) = self.tx.with_read_lock(|| {
            let existing_digests = self.collect_workspace_digests()?;
            let linked = self.load_and_link(file, ParseMode::LosslessImport)?;
            verify_graph_digests(&linked.graph, &existing_digests)?;
            let (eff_overlay, _) = self.resolve_effective_overlay(&linked.document, overlay)?;
            Ok((linked, eff_overlay, existing_digests))
        })?;
        let resolved =
            self.resolve_linked_view(&linked.document, eff_overlay.as_ref(), viewport)?;
        let report = lint_view(
            &linked.document,
            &resolved,
            Some(&linked.source_index),
            config,
        );
        let plan =
            generate_fix_plan_with_config(&linked.document, &resolved, &report.issues, config);

        let commit = if write && !plan.ops.is_empty() {
            let formatter = AkDesignFormatter::new();
            let mut modules: BTreeMap<String, ParsedModule> = linked
                .graph
                .modules
                .iter()
                .map(|(k, m)| (k.clone(), m.parsed.clone()))
                .collect();
            let applied = if linked.graph.manifest.is_single_file && modules.len() == 1 {
                modules
                    .values_mut()
                    .next()
                    .map_or(0, |only| apply_fix_plan(&mut only.document, &plan))
            } else {
                apply_fix_plan_to_modules(&mut modules, Some(&linked.source_index), &plan)
            };
            if applied > 0 {
                let mut writes = Vec::with_capacity(modules.len());
                for (rel_path, module) in &modules {
                    let formatted = formatter.format_module(module)?;
                    let digest = existing_digests.get(rel_path).ok_or_else(|| {
                        DesignError::Merge(format!(
                            "file `{rel_path}` missing verified snapshot digest"
                        ))
                    })?;
                    writes.push(PlannedFileWrite {
                        rel_path: rel_path.clone(),
                        contents: formatted.into_bytes(),
                        precondition: FilePrecondition::from_digest(digest),
                    });
                }
                let edit_plan = EditPlan {
                    description: format!("lint --fix `{file}`"),
                    writes,
                    deletes: Vec::new(),
                };
                Some(self.tx.commit_edit_plan(&edit_plan)?)
            } else {
                None
            }
        } else {
            None
        };

        Ok((plan, commit))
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
            let RenderedPngPayload {
                png_bytes: base_bytes,
                diagnostics: _base_diags,
                png_guard: base_guard,
            } = base_payload;
            let rgba_a = decode_png_rgba_budgeted_precharged(
                &base_bytes,
                &self.config.limits,
                true,
                &budget,
            )?;
            drop((base_bytes, base_guard));
            let RenderedPngPayload {
                png_bytes: head_bytes,
                diagnostics: _head_diags,
                png_guard: head_guard,
            } = head_payload;
            let rgba_b = decode_png_rgba_budgeted_precharged(
                &head_bytes,
                &self.config.limits,
                true,
                &budget,
            )?;
            drop((head_bytes, head_guard));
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

    pub fn project_to_inspector_v1(
        &self,
        file: &str,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
        opts: &ProjectionOptions,
    ) -> DesignResult<ProjectionResult> {
        let budget = RequestMemoryBudget::new(self.config.limits.max_peak_request_bytes);
        let compiled_doc = self.tx.with_read_lock(|| {
            let CompiledFigBytes {
                artifact: _artifact,
                fig_bytes,
                guard,
            } = self.compile_fig_bytes_internal(file, overlay, viewport, &budget, false)?;
            let (compiled_doc, compiled_assets) = import_fig_with_budget(&fig_bytes, &budget)?;
            drop((fig_bytes, guard));
            drop(compiled_assets);
            Ok(compiled_doc)
        })?;
        let resolved = self.resolve_linked_view(&compiled_doc, None, viewport)?;
        let result = project_resolved_to_inspector_v1(&compiled_doc, &resolved, opts)?;
        validate_inspector_v1_json(result.json.as_bytes())?;
        Ok(result)
    }

    pub fn sweep_matrix(
        &self,
        file: &str,
        opts: &MatrixSweepOptions,
    ) -> DesignResult<MatrixSweepReport> {
        self.tx.with_read_lock(|| {
            let budget = RequestMemoryBudget::new(
                self.config
                    .limits
                    .max_peak_request_bytes
                    .min(MAX_PEAK_REQUEST_BYTES),
            );
            let linked =
                self.load_and_link_with_budget(file, ParseMode::LosslessImport, Some(&budget))?;
            let (base_overlay, base_theme_sha256) =
                self.resolve_effective_overlay(&linked.document, opts.overlay.as_ref())?;
            self.sweep_matrix_for_linked(
                &linked,
                base_overlay.as_ref(),
                base_theme_sha256.as_deref(),
                opts,
                None,
                &budget,
            )
        })
    }

    pub fn watch(&self, config: WatchConfig) -> DesignResult<WorkspaceWatcher> {
        self.tx
            .with_read_lock(|| WorkspaceWatcher::new(&self.fs, config.clone()))
    }

    pub fn watch_tick(
        &self,
        watcher: &mut WorkspaceWatcher,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
    ) -> DesignResult<WatchTickResult> {
        let entrypoint = watcher.config().entrypoint.clone();
        let (next_watcher, tick_result) = self.tx.with_read_lock(|| {
            let mut candidate = watcher.clone();
            let result = candidate.poll_and_recompile(
                &self.fs,
                |_changes| {
                    let budget =
                        RequestMemoryBudget::new(self.config.limits.max_peak_request_bytes);
                    let CompiledFigBytes {
                        artifact,
                        fig_bytes,
                        guard,
                    } = self.compile_fig_bytes_internal(
                        &entrypoint,
                        overlay,
                        viewport,
                        &budget,
                        true,
                    )?;
                    drop((fig_bytes, guard));
                    Ok(artifact)
                },
                None::<fn(&WatchChanges, &CompiledFigArtifact) -> DesignResult<()>>,
            )?;
            Ok((candidate, result))
        })?;
        *watcher = next_watcher;
        Ok(tick_result)
    }

    fn read_snapshot_with_digest(
        &self,
        rel_path: &str,
        max_bytes: usize,
    ) -> DesignResult<(Vec<u8>, FileDigest)> {
        let digest = self.fs.stat_digest(rel_path)?;
        if digest.len > max_bytes as u64 {
            return Err(DesignError::LimitExceeded {
                limit: "read_bytes",
                actual: digest.len,
                max: max_bytes as u64,
            });
        }
        let bytes = self.fs.read_bytes(rel_path, max_bytes)?;
        if sha256_hex(&bytes) != digest.sha256 {
            return Err(DesignError::Merge(format!(
                "file `{rel_path}` changed concurrently during snapshot read"
            )));
        }
        Ok((bytes, digest))
    }

    fn read_bytes_budgeted(
        &self,
        rel_path: &str,
        max_bytes: usize,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<(Vec<u8>, MemoryReservation)> {
        crate::assets::png_budget::read_bytes_budgeted(&self.fs, rel_path, max_bytes, budget)
    }

    fn load_and_link(&self, file: &str, parse_mode: ParseMode) -> DesignResult<LinkedProject> {
        self.load_and_link_with_budget(file, parse_mode, None)
    }

    fn load_and_link_with_budget(
        &self,
        file: &str,
        parse_mode: ParseMode,
        budget: Option<&RequestMemoryBudget>,
    ) -> DesignResult<LinkedProject> {
        let parser = AkDesignParser::new();
        let graph = load_project_graph_with_budget(&self.fs, &parser, file, parse_mode, budget)?;
        link_project(graph)
    }

    fn resolve_diff_subtree_root(
        &self,
        doc: &AkDesignDocument,
        raw_id: &str,
    ) -> DesignResult<Option<NodeId>> {
        let direct = NodeId::new(raw_id);
        if doc.nodes.contains_key(&direct) || doc.pages.iter().any(|p| p.id == direct) {
            return Ok(Some(direct));
        }
        if let Some((id, _)) = doc.nodes.iter().find(|(_, node)| {
            node.source_id
                .as_ref()
                .is_some_and(|sid| sid.as_str() == raw_id)
        }) {
            return Ok(Some(id.clone()));
        }
        let resolved = self.resolve_linked_view(doc, None, None)?;
        if resolved.instances.contains_key(&OccurrenceId::new(raw_id))
            || resolved.instances.values().any(|inst| {
                inst.effective_node
                    .source_id
                    .as_ref()
                    .is_some_and(|sid| sid.as_str() == raw_id)
            })
        {
            return Err(DesignError::UnsupportedFeature(format!(
                "semantic diff targets authored nodes or component instances, not expanded instance occurrence `{raw_id}`"
            )));
        }
        Ok(None)
    }

    fn compile_fig_bytes_internal(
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

    fn compile_linked_to_fig_bytes_with_budget(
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

    fn render_from_compiled_fig_payload(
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
        let resolved = self.resolve_linked_view(&compiled_doc, None, req.viewport.as_ref())?;
        let asset_store = WorkspaceAssetStore::from_asset_store(compiled_assets);
        let rasterizer = Rasterizer::new_with_cosmic_shaper(
            &compiled_doc,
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
        let output =
            render_target_from_rasterizer(&compiled_doc, &resolved, &rasterizer, node_id, &opts)?;
        Ok(RenderResult { artifact, output })
    }

    fn render_doc_to_png_payload(
        &self,
        doc: &AkDesignDocument,
        assets: AssetStore,
        overlay: Option<&ThemeOverlay>,
        node_id: Option<&str>,
        req: &RenderRequest,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<RenderedPngPayload> {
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
        let output = render_target_from_rasterizer(doc, &resolved, &rasterizer, node_id, &opts)?;
        Ok(RenderedPngPayload {
            png_bytes: output.png_bytes,
            diagnostics: output.diagnostics,
            png_guard: output.budget_guard,
        })
    }

    fn sweep_matrix_for_linked(
        &self,
        linked: &LinkedProject,
        base_overlay: Option<&ThemeOverlay>,
        base_theme_sha256: Option<&str>,
        opts: &MatrixSweepOptions,
        overlap_scope_node_id: Option<&str>,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<MatrixSweepReport> {
        let max_matrix = opts.max_matrix.unwrap_or(self.config.max_matrix);

        let viewport_sets: Vec<Option<ViewportSpec>> = if !opts.viewports.is_empty() {
            opts.viewports.iter().cloned().map(Some).collect()
        } else if opts.all_viewports && !linked.graph.manifest.manifest.viewports.is_empty() {
            linked
                .graph
                .manifest
                .manifest
                .viewports
                .values()
                .cloned()
                .map(Some)
                .collect()
        } else {
            vec![None]
        };

        let mode_sets: Vec<BTreeMap<String, String>> = if opts.all_modes {
            let matrices =
                enumerate_mode_matrices(&linked.document, max_matrix).map_err(|err| match err {
                    DesignError::LimitExceeded { actual, max, .. } => DesignError::LimitExceeded {
                        limit: "MAX_MATRIX",
                        actual: actual.saturating_mul(viewport_sets.len() as u64),
                        max,
                    },
                    other => other,
                })?;
            if matrices.is_empty() {
                vec![BTreeMap::new()]
            } else {
                matrices
            }
        } else {
            let resolved_tokens = resolve_tokens(&linked.document, base_overlay)?;
            vec![resolved_tokens.active_modes]
        };

        let total_combinations = mode_sets.len().saturating_mul(viewport_sets.len());
        if total_combinations > max_matrix {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_MATRIX",
                actual: total_combinations as u64,
                max: max_matrix as u64,
            });
        }

        let mut cells = Vec::with_capacity(total_combinations);
        for mode_map in &mode_sets {
            for vp in &viewport_sets {
                let mut cell_overlay = base_overlay.cloned().unwrap_or_default();
                for (col, mode_val) in mode_map {
                    cell_overlay
                        .active_modes
                        .insert(col.clone(), mode_val.clone());
                }
                cell_overlay.normalize();
                let eff_cell_overlay = if cell_overlay.active_modes.is_empty()
                    && cell_overlay.token_overrides.is_empty()
                    && cell_overlay.theme_file.is_none()
                {
                    None
                } else {
                    Some(cell_overlay)
                };

                let resolved = self.resolve_linked_view(
                    &linked.document,
                    eff_cell_overlay.as_ref(),
                    vp.as_ref(),
                )?;
                let artifact = if opts.compile_fig {
                    let CompiledFigBytes {
                        artifact,
                        fig_bytes,
                        guard,
                    } = self.compile_linked_to_fig_bytes_with_budget(
                        linked,
                        CompileFigOptions {
                            eff_overlay: eff_cell_overlay.as_ref(),
                            theme_sha256: base_theme_sha256,
                            viewport: vp.as_ref(),
                            precomputed_resolved: Some(&resolved),
                            persist_cache: true,
                        },
                        budget,
                    )?;
                    drop((fig_bytes, guard));
                    Some(artifact)
                } else {
                    None
                };
                let lint = opts.lint_config.as_ref().map(|cfg| {
                    lint_view(&linked.document, &resolved, Some(&linked.source_index), cfg)
                });
                let overlaps = if opts.check_overlaps {
                    let overlap_cfg = opts.lint_config.clone().unwrap_or_default();
                    if let Some(target_raw) = overlap_scope_node_id {
                        let scope_keys = collect_overlap_scope_occurrence_ids(
                            &linked.document,
                            &resolved,
                            target_raw,
                        )?;
                        Some(detect_overlaps_scoped(
                            &linked.document,
                            &resolved,
                            &overlap_cfg,
                            Some(&scope_keys),
                        ))
                    } else {
                        Some(detect_overlaps(&linked.document, &resolved, &overlap_cfg))
                    }
                } else {
                    None
                };
                cells.push(MatrixSweepCell {
                    active_modes: resolved.active_modes,
                    viewport: vp.clone(),
                    artifact,
                    lint,
                    overlaps,
                });
            }
        }

        Ok(MatrixSweepReport {
            total_combinations,
            max_matrix,
            cells,
        })
    }

    fn load_split_project_verified(
        &self,
        load_assets: bool,
        existing_digests: &BTreeMap<String, FileDigest>,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<SplitProject> {
        if !self.fs.exists(MANIFEST_FILE)? {
            return Err(DesignError::NotFound(format!(
                "{MANIFEST_FILE} not found in workspace"
            )));
        }
        let parser = AkDesignParser::new();
        let graph = load_project_graph_with_budget(
            &self.fs,
            &parser,
            MANIFEST_FILE,
            ParseMode::LosslessImport,
            Some(budget),
        )?;
        verify_graph_digests(&graph, existing_digests)?;
        let modules = graph
            .modules
            .into_iter()
            .map(|(path, loaded)| (path, loaded.parsed))
            .collect();
        let assets = if load_assets {
            WorkspaceAssetStore::load_from_fs_with_budget(&self.fs, &self.config.limits, budget)?
                .into_inner()
        } else {
            AssetStore::new()
        };
        Ok(SplitProject {
            manifest: graph.manifest.manifest,
            modules,
            preservation: graph.preservation,
            assets,
        })
    }

    fn collect_workspace_digests(&self) -> DesignResult<BTreeMap<String, FileDigest>> {
        let mut digests = BTreeMap::new();
        let mut visited_dirs = BTreeSet::new();
        let mut stack = vec![String::new()];

        while let Some(dir) = stack.pop() {
            if !visited_dirs.insert(dir.clone()) {
                continue;
            }
            let entries = match self.fs.list_dir(&dir) {
                Ok(entries) => entries,
                Err(DesignError::NotFound(_)) if !dir.is_empty() => continue,
                Err(err) => return Err(err),
            };
            for entry in entries {
                if entry.is_dir {
                    if !is_ignored_dir(&entry.rel_path) {
                        stack.push(entry.rel_path);
                    }
                    continue;
                }
                if let Some((parent, _)) = entry.rel_path.rsplit_once('/')
                    && is_ignored_dir(parent)
                {
                    continue;
                }
                match self.fs.stat_digest(&entry.rel_path) {
                    Ok(digest) => {
                        digests.insert(entry.rel_path, digest);
                    }
                    Err(DesignError::NotFound(_)) => continue,
                    Err(err) => return Err(err),
                }
            }
        }

        Ok(digests)
    }

    fn load_doc_and_optional_png(
        &self,
        file: &str,
        node_id: Option<&str>,
        render_png: bool,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<LoadedDocAndPng> {
        let req = RenderRequest::default();
        if is_fig_path(file) {
            let (fig_bytes, fig_guard) =
                self.read_bytes_budgeted(file, self.config.limits.max_fig_input_bytes, budget)?;
            let (doc, assets) = import_fig_with_budget(&fig_bytes, budget)?;
            drop((fig_bytes, fig_guard));

            let png = if render_png {
                Some(self.render_doc_to_png_payload(&doc, assets, None, node_id, &req, budget)?)
            } else {
                drop(assets);
                None
            };
            Ok(LoadedDocAndPng { doc, png })
        } else {
            let linked =
                self.load_and_link_with_budget(file, ParseMode::LosslessImport, Some(budget))?;
            let png = if render_png {
                let CompiledFigBytes {
                    artifact: _artifact,
                    fig_bytes,
                    guard,
                } = self.compile_linked_to_fig_bytes_with_budget(
                    &linked,
                    CompileFigOptions {
                        eff_overlay: None,
                        theme_sha256: None,
                        viewport: None,
                        precomputed_resolved: None,
                        persist_cache: false,
                    },
                    budget,
                )?;
                let (compiled_doc, compiled_assets) = import_fig_with_budget(&fig_bytes, budget)?;
                drop((fig_bytes, guard));
                Some(self.render_doc_to_png_payload(
                    &compiled_doc,
                    compiled_assets,
                    None,
                    node_id,
                    &req,
                    budget,
                )?)
            } else {
                None
            };
            Ok(LoadedDocAndPng {
                doc: linked.document,
                png,
            })
        }
    }

    fn verify_lint(&self, file: &str, params: &Value) -> DesignResult<McpToolResult> {
        self.tx.with_read_lock(|| {
            let preset = match params.get("preset").and_then(Value::as_str) {
                Some(raw) => parse_lint_preset(raw)?,
                None => LintPreset::All,
            };
            let lint_config = LintConfig::for_preset(preset);
            let node_id = params.get("nodeId").and_then(Value::as_str);
            let theme_mode = params.get("themeMode").and_then(Value::as_str);
            let all_modes = params
                .get("allModes")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let all_viewports = params
                .get("allViewports")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let max_matrix = optional_usize_param(params, "maxMatrix")?;

            let budget = RequestMemoryBudget::new(
                self.config
                    .limits
                    .max_peak_request_bytes
                    .min(MAX_PEAK_REQUEST_BYTES),
            );
            let linked =
                self.load_and_link_with_budget(file, ParseMode::LosslessImport, Some(&budget))?;
            let overlay = match theme_mode {
                Some(raw) => Some(ThemeOverlay {
                    active_modes: parse_mode_string_for_doc(&linked.document, raw)?,
                    token_overrides: BTreeMap::new(),
                    theme_file: None,
                }),
                None => None,
            };
            let (eff_overlay, theme_sha256) =
                self.resolve_effective_overlay(&linked.document, overlay.as_ref())?;

            if all_modes || all_viewports {
                let sweep_opts = MatrixSweepOptions {
                    all_modes,
                    all_viewports,
                    overlay: eff_overlay.clone(),
                    viewports: Vec::new(),
                    max_matrix,
                    lint_config: Some(lint_config),
                    check_overlaps: false,
                    compile_fig: false,
                };
                let mut report = self.sweep_matrix_for_linked(
                    &linked,
                    eff_overlay.as_ref(),
                    theme_sha256.as_deref(),
                    &sweep_opts,
                    None,
                    &budget,
                )?;
                if let Some(target_raw) = node_id {
                    let resolved_base = self.resolve_linked_view(&linked.document, None, None)?;
                    let lint_keys =
                        collect_subtree_filter_keys(&linked.document, &resolved_base, target_raw)?;
                    let overlap_keys = collect_overlap_scope_occurrence_ids(
                        &linked.document,
                        &resolved_base,
                        target_raw,
                    )?;
                    for cell in &mut report.cells {
                        if let Some(lint) = &mut cell.lint {
                            filter_lint_report(lint, &lint_keys, &overlap_keys);
                        }
                    }
                }

                let mut total_errors = 0usize;
                let mut total_warnings = 0usize;
                let mut total_info = 0usize;
                for cell in &report.cells {
                    if let Some(lint) = &cell.lint {
                        total_errors = total_errors.saturating_add(lint.error_count);
                        total_warnings = total_warnings.saturating_add(lint.warning_count);
                        total_info = total_info.saturating_add(lint.info_count);
                    }
                }
                let summary = format!(
                    "Lint matrix sweep on `{file}` ({} cells): {total_errors} error(s), {total_warnings} warning(s), {total_info} info",
                    report.total_combinations
                );
                let structured = json!({
                    "mode": "lint",
                    "file": file,
                    "nodeId": node_id,
                    "total_combinations": report.total_combinations,
                    "max_matrix": report.max_matrix,
                    "error_count": total_errors,
                    "warning_count": total_warnings,
                    "info_count": total_info,
                    "passed": total_errors == 0,
                    "cells": report.cells,
                });
                return Ok(McpToolResult::ok(summary, structured));
            }

            let resolved =
                self.resolve_linked_view(&linked.document, eff_overlay.as_ref(), None)?;
            let mut lint = lint_view(
                &linked.document,
                &resolved,
                Some(&linked.source_index),
                &lint_config,
            );
            if let Some(target_raw) = node_id {
                let lint_keys =
                    collect_subtree_filter_keys(&linked.document, &resolved, target_raw)?;
                let overlap_keys =
                    collect_overlap_scope_occurrence_ids(&linked.document, &resolved, target_raw)?;
                filter_lint_report(&mut lint, &lint_keys, &overlap_keys);
            }
            let summary = format!(
                "Lint `{file}`: {} error(s), {} warning(s), {} info",
                lint.error_count, lint.warning_count, lint.info_count
            );
            let structured = json!({
                "mode": "lint",
                "file": file,
                "nodeId": node_id,
                "passed": lint.error_count == 0,
                "error_count": lint.error_count,
                "warning_count": lint.warning_count,
                "info_count": lint.info_count,
                "issues": lint.issues,
                "overlaps": lint.overlaps,
            });
            Ok(McpToolResult::ok(summary, structured))
        })
    }

    fn verify_overlaps(&self, file: &str, params: &Value) -> DesignResult<McpToolResult> {
        self.tx.with_read_lock(|| {
            let node_id = params.get("nodeId").and_then(Value::as_str);
            let size_vp = match params.get("size").and_then(Value::as_str) {
                Some(raw) => Some(parse_viewport_size_str(raw)?),
                None => None,
            };
            let all_viewports = params
                .get("allViewports")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let max_matrix = optional_usize_param(params, "maxMatrix")?;

            let budget = RequestMemoryBudget::new(
                self.config
                    .limits
                    .max_peak_request_bytes
                    .min(MAX_PEAK_REQUEST_BYTES),
            );
            let linked =
                self.load_and_link_with_budget(file, ParseMode::LosslessImport, Some(&budget))?;
            if all_viewports {
                let sweep_opts = MatrixSweepOptions {
                    all_modes: false,
                    all_viewports: true,
                    overlay: None,
                    viewports: size_vp.into_iter().collect(),
                    max_matrix,
                    lint_config: None,
                    check_overlaps: true,
                    compile_fig: false,
                };
                let report = self.sweep_matrix_for_linked(
                    &linked,
                    None,
                    None,
                    &sweep_opts,
                    node_id,
                    &budget,
                )?;
                let total_overlaps: usize = report
                    .cells
                    .iter()
                    .filter_map(|c| c.overlaps.as_ref())
                    .map(|o| o.reports.len())
                    .sum();
                let any_truncated = report
                    .cells
                    .iter()
                    .filter_map(|c| c.overlaps.as_ref())
                    .any(|o| o.truncated);
                let summary = format!(
                    "Overlap sweep on `{file}` ({} viewport(s)): {total_overlaps} overlap(s), truncated={any_truncated}",
                    report.total_combinations
                );
                let structured = json!({
                    "mode": "overlaps",
                    "file": file,
                    "nodeId": node_id,
                    "total_combinations": report.total_combinations,
                    "max_matrix": report.max_matrix,
                    "overlap_count": total_overlaps,
                    "truncated": any_truncated,
                    "passed": total_overlaps == 0 && !any_truncated,
                    "cells": report.cells,
                });
                return Ok(McpToolResult::ok(summary, structured));
            }

            let resolved = self.resolve_linked_view(&linked.document, None, size_vp.as_ref())?;
            let scope_keys = match node_id {
                Some(target_raw) => Some(collect_overlap_scope_occurrence_ids(
                    &linked.document,
                    &resolved,
                    target_raw,
                )?),
                None => None,
            };
            let overlaps = detect_overlaps_scoped(
                &linked.document,
                &resolved,
                &LintConfig::default(),
                scope_keys.as_ref(),
            );
            let summary = format!(
                "Overlaps in `{file}`: {} overlap(s) ({} checks, truncated={})",
                overlaps.reports.len(),
                overlaps.checks_performed,
                overlaps.truncated
            );
            let structured = json!({
                "mode": "overlaps",
                "file": file,
                "nodeId": node_id,
                "passed": overlaps.reports.is_empty() && !overlaps.truncated,
                "overlap_count": overlaps.reports.len(),
                "checks_performed": overlaps.checks_performed,
                "truncated": overlaps.truncated,
                "reports": overlaps.reports,
            });
            Ok(McpToolResult::ok(summary, structured))
        })
    }

    /// Runs pixel diff verification under the strictly read-only MCP contract (`persist_cache: false`).
    /// Warm cache hit: `compiled_fig_path` is the workspace-relative `.akort/cache/...fig` path, `compiled_fig_in_memory: false`, `cache_hit: true`.
    /// Cold cache miss: `compiled_fig_path` is `null`, `compiled_fig_in_memory: true`, `cache_hit: false` (compiled strictly in memory with zero workspace writes).
    fn verify_diff_pixels(&self, file: &str, params: &Value) -> DesignResult<McpToolResult> {
        let budget = RequestMemoryBudget::new(self.config.limits.max_peak_request_bytes);
        let (target, node_id, threshold, ignore_aa, include_diff_image, artifact, rgba_a, rgba_b) =
            self.tx.with_read_lock(|| {
                let target = params
                    .get("target")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| {
                        DesignError::InvalidParams(
                            "verify_design mode `diff_pixels` requires parameter `target`"
                                .to_owned(),
                        )
                    })?;
                let node_id = params.get("nodeId").and_then(Value::as_str);
                let scale = match params.get("scale") {
                    None | Some(Value::Null) => 1.0,
                    Some(v) => match v.as_f64().map(|n| n as f32) {
                        Some(s) if s.is_finite() && s > 0.0 => s,
                        _ => {
                            return Err(DesignError::InvalidParams(
                                "parameter `scale` must be a finite number > 0".to_owned(),
                            ));
                        }
                    },
                };
                let threshold = match params.get("threshold") {
                    None | Some(Value::Null) => 0.1,
                    Some(v) => match v.as_f64().map(|n| n as f32) {
                        Some(t) if t.is_finite() && (0.0..=1.0).contains(&t) => t,
                        _ => {
                            return Err(DesignError::InvalidParams(
                                "parameter `threshold` must be within 0.0..=1.0".to_owned(),
                            ));
                        }
                    },
                };
                let ignore_aa = params
                    .get("ignoreAa")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let include_diff_image = params
                    .get("includeDiffImage")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);

                let req = RenderRequest {
                    overlay: None,
                    viewport: None,
                    scale,
                    max_edge: None,
                    background: None,
                };

                // Drop compiled doc, asset blobs, and raster image before decoding PNGs for diffing.
                let (artifact, rendered) = {
                    let CompiledFigBytes {
                        artifact,
                        fig_bytes,
                        guard,
                    } = self.compile_fig_bytes_internal(file, None, None, &budget, false)?;
                    let (compiled_doc, compiled_assets) =
                        import_fig_with_budget(&fig_bytes, &budget)?;
                    drop((fig_bytes, guard));
                    let payload = self.render_doc_to_png_payload(
                        &compiled_doc,
                        compiled_assets,
                        None,
                        node_id,
                        &req,
                        &budget,
                    )?;
                    (artifact, payload)
                };

                let RenderedPngPayload {
                    png_bytes: rendered_png_bytes,
                    diagnostics: _diags,
                    png_guard: rendered_png_guard,
                } = rendered;
                let rgba_a = decode_png_rgba_budgeted_precharged(
                    &rendered_png_bytes,
                    &self.config.limits,
                    true,
                    &budget,
                )?;
                drop((rendered_png_bytes, rendered_png_guard));

                let rgba_b =
                    read_and_decode_png_budgeted(&self.fs, target, &self.config.limits, &budget)?;

                Ok((
                    target,
                    node_id,
                    threshold,
                    ignore_aa,
                    include_diff_image,
                    artifact,
                    rgba_a,
                    rgba_b,
                ))
            })?;

        let diff_opts = DiffOptions {
            threshold,
            ignore_aa,
            include_diff_image,
        };
        let (mut report, bounds) =
            diff_rgba_with_bounds_precharged(&rgba_a, &rgba_b, true, true, diff_opts, &budget)?;
        report.normalize();

        let mut extra_blocks = Vec::new();
        if include_diff_image && let Some(ref diff_png) = report.diff_png {
            let b64_len = diff_png.len().div_ceil(3).saturating_mul(4);
            let max_resp = self.config.limits.max_mcp_response_bytes;
            if b64_len > max_resp {
                return Err(DesignError::ResponseTooLarge {
                    actual: b64_len,
                    max: max_resp,
                    hint:
                        "retry with `includeDiffImage: false`, lower `scale`, or narrower `nodeId`"
                            .to_owned(),
                });
            }
            let b64 = base64::engine::general_purpose::STANDARD.encode(diff_png);
            extra_blocks.push(McpContentBlock::Image {
                data: b64,
                mime_type: "image/png".to_owned(),
            });
        }

        let summary = format!(
            "Pixel diff `{file}` vs `{target}` ({}x{}): diff_pct={:.4}%, ssim={:.4}, changed_pixels={}/{}",
            report.width,
            report.height,
            report.diff_pct,
            report.ssim,
            report.changed_pixels,
            report.total_pixels
        );
        let bounds_json = bounds.map(|b| {
            json!({
                "min_x": b.min_x,
                "min_y": b.min_y,
                "max_x": b.max_x,
                "max_y": b.max_y,
            })
        });
        let compiled_fig_path = if artifact.path.is_empty() {
            Value::Null
        } else {
            json!(artifact.path)
        };
        let structured = json!({
            "mode": "diff_pixels",
            "file": file,
            "target": target,
            "nodeId": node_id,
            "compiled_fig_path": compiled_fig_path,
            "compiled_fig_in_memory": artifact.path.is_empty(),
            "compiled_fig_sha256": artifact.sha256,
            "cache_hit": artifact.cache_hit,
            "width": report.width,
            "height": report.height,
            "total_pixels": report.total_pixels,
            "changed_pixels": report.changed_pixels,
            "diff_pct": report.diff_pct,
            "ssim": report.ssim,
            "diff_bounds": bounds_json,
        });
        Ok(McpToolResult::ok_with_blocks(
            summary,
            extra_blocks,
            structured,
        ))
    }

    fn verify_diff_design(&self, file: &str, params: &Value) -> DesignResult<McpToolResult> {
        let Some(base) = params
            .get("base")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        else {
            self.tx.check_read_only_clean()?;
            return Err(DesignError::InvalidParams(
                "verify_design mode `diff_design` requires parameter `base`".to_owned(),
            ));
        };
        let node_id = params.get("nodeId").and_then(Value::as_str);
        let visual = params
            .get("visual")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let threshold = match params.get("threshold") {
            None | Some(Value::Null) => 0.1,
            Some(v) => match v.as_f64().map(|n| n as f32) {
                Some(t) if t.is_finite() && (0.0..=1.0).contains(&t) => t,
                _ => {
                    self.tx.check_read_only_clean()?;
                    return Err(DesignError::InvalidParams(
                        "parameter `threshold` must be within 0.0..=1.0".to_owned(),
                    ));
                }
            },
        };
        let ignore_aa = params
            .get("ignoreAa")
            .and_then(Value::as_bool)
            .unwrap_or(true);

        let result = self.diff(
            base,
            file,
            node_id,
            visual,
            DiffOptions {
                threshold,
                ignore_aa,
                include_diff_image: false,
            },
        )?;
        let summary = match &result.visual {
            Some(vis) => format!(
                "Design diff `{base}` -> `{file}`: {} (visual diff_pct={:.4}%, ssim={:.4})",
                result.semantic.summary, vis.diff_pct, vis.ssim
            ),
            None => format!(
                "Design diff `{base}` -> `{file}`: {}",
                result.semantic.summary
            ),
        };
        let structured = json!({
            "mode": "diff_design",
            "base": base,
            "head": file,
            "nodeId": node_id,
            "semantic": result.semantic,
            "visual": result.visual,
        });
        Ok(McpToolResult::ok(summary, structured))
    }
}

impl DesignService for DesignEngine {
    fn compile_to_fig(
        &self,
        file: &str,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
    ) -> DesignResult<CompiledFigArtifact> {
        DesignEngine::compile_to_fig(self, file, overlay, viewport)
    }

    fn get_metadata(
        &self,
        file: &str,
        node_id: Option<&str>,
        max_depth: Option<u32>,
    ) -> DesignResult<McpToolResult> {
        let linked = self
            .tx
            .with_read_lock(|| self.load_and_link(file, ParseMode::LosslessImport))?;
        let resolved = self.resolve_linked_view(&linked.document, None, None)?;
        let root_node = match node_id {
            Some(raw) => Some(resolve_metadata_root_id(&linked.document, &resolved, raw)?),
            None => None,
        };
        let xml = emit_metadata_xml(
            &linked.document,
            &resolved.layout,
            root_node.as_ref(),
            max_depth,
        )?;
        let structured = json!({
            "xml": xml,
            "file": file,
            "nodeId": node_id,
        });
        Ok(McpToolResult::ok(xml, structured))
    }

    #[allow(clippy::too_many_arguments)]
    fn get_design_context(
        &self,
        file: &str,
        node_id: &str,
        client_frameworks: Option<&str>,
        client_languages: Option<&str>,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
    ) -> DesignResult<McpToolResult> {
        let (linked, eff_overlay) = self.tx.with_read_lock(|| {
            let linked = self.load_and_link(file, ParseMode::LosslessImport)?;
            let (eff_overlay, _) = self.resolve_effective_overlay(&linked.document, overlay)?;
            Ok((linked, eff_overlay))
        })?;
        let resolved =
            self.resolve_linked_view(&linked.document, eff_overlay.as_ref(), viewport)?;
        get_design_context_mcp(
            &linked.document,
            &resolved,
            node_id,
            client_frameworks,
            client_languages,
        )
    }

    fn get_variable_defs(
        &self,
        file: &str,
        node_id: Option<&str>,
        overlay: Option<&ThemeOverlay>,
        format: Option<&str>,
    ) -> DesignResult<McpToolResult> {
        let (linked, eff_overlay) = self.tx.with_read_lock(|| {
            let linked = self.load_and_link(file, ParseMode::LosslessImport)?;
            let (eff_overlay, _) = self.resolve_effective_overlay(&linked.document, overlay)?;
            Ok((linked, eff_overlay))
        })?;
        get_variable_defs_mcp(&linked.document, node_id, eff_overlay.as_ref(), format)
    }

    /// Renders an MCP screenshot under the strictly read-only contract (`persist_cache: false`).
    /// Warm cache hit: `compiled_fig_path` is the workspace-relative `.akort/cache/...fig` path, `compiled_fig_in_memory: false`, `cache_hit: true`.
    /// Cold cache miss: `compiled_fig_path` is `null`, `compiled_fig_in_memory: true`, `cache_hit: false` (compiled strictly in memory with zero workspace writes).
    fn get_screenshot(
        &self,
        file: &str,
        node_id: Option<&str>,
        scale: Option<f32>,
        max_edge: Option<u32>,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
    ) -> DesignResult<McpToolResult> {
        let req = RenderRequest {
            overlay: overlay.cloned(),
            viewport: viewport.cloned(),
            scale: scale.unwrap_or(1.0),
            max_edge,
            background: None,
        };
        let budget = RequestMemoryBudget::new(self.config.limits.max_peak_request_bytes);
        let compiled = self.tx.with_read_lock(|| {
            validate_render_request(&req)?;
            self.compile_fig_bytes_internal(
                file,
                req.overlay.as_ref(),
                req.viewport.as_ref(),
                &budget,
                false,
            )
        })?;
        let rendered = self.render_from_compiled_fig_payload(compiled, node_id, &req, &budget)?;

        let b64_len = rendered
            .output
            .png_bytes
            .len()
            .div_ceil(3)
            .saturating_mul(4);
        let max_resp = self.config.limits.max_mcp_response_bytes;
        if b64_len > max_resp {
            return Err(DesignError::ResponseTooLarge {
                actual: b64_len,
                max: max_resp,
                hint: "lower `scale`, set a smaller `maxEdge`, or target a narrower `nodeId`"
                    .to_owned(),
            });
        }

        let b64 = base64::engine::general_purpose::STANDARD.encode(&rendered.output.png_bytes);
        let summary = format!(
            "Screenshot of `{}` ({}x{}, scale {:.2}, fig sha256 {}, cache_hit={})",
            node_id.unwrap_or(file),
            rendered.output.image.width,
            rendered.output.image.height,
            rendered.output.scale_applied,
            rendered.artifact.sha256,
            rendered.artifact.cache_hit,
        );
        let compiled_fig_path = if rendered.artifact.path.is_empty() {
            Value::Null
        } else {
            json!(rendered.artifact.path)
        };
        let structured = json!({
            "file": file,
            "nodeId": node_id,
            "compiled_fig_path": compiled_fig_path,
            "compiled_fig_in_memory": rendered.artifact.path.is_empty(),
            "compiled_fig_sha256": rendered.artifact.sha256,
            "png_sha256": rendered.output.png_sha256,
            "width": rendered.output.image.width,
            "height": rendered.output.image.height,
            "scale_applied": rendered.output.scale_applied,
            "cache_hit": rendered.artifact.cache_hit,
            "diagnostics": rendered.output.diagnostics,
        });
        Ok(McpToolResult::ok_with_blocks(
            summary,
            vec![McpContentBlock::Image {
                data: b64,
                mime_type: "image/png".to_owned(),
            }],
            structured,
        ))
    }

    fn get_code_connect_map(
        &self,
        file: &str,
        node_ids: Option<&[String]>,
    ) -> DesignResult<BTreeMap<String, CodeConnectEntry>> {
        let linked = self
            .tx
            .with_read_lock(|| self.load_and_link(file, ParseMode::LosslessImport))?;
        get_code_connect_map(&linked.document, node_ids)
    }

    fn verify_design(&self, file: &str, mode: &str, params: &Value) -> DesignResult<McpToolResult> {
        match mode {
            "lint" => self.verify_lint(file, params),
            "overlaps" => self.verify_overlaps(file, params),
            "diff_pixels" => self.verify_diff_pixels(file, params),
            "diff_design" => self.verify_diff_design(file, params),
            other => {
                self.tx.check_read_only_clean()?;
                Err(DesignError::InvalidParams(format!(
                    "unsupported verify_design mode `{other}` (expected: lint, overlaps, diff_pixels, diff_design)"
                )))
            }
        }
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
                    overlay: None,
                    viewport: target.viewport.clone(),
                    scale: target.scale,
                    max_edge: None,
                    background: None,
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
                        let CompiledFigBytes {
                            artifact,
                            fig_bytes,
                            guard,
                        } = {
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
                        let (compiled_doc, compiled_assets) =
                            import_fig_with_budget(&fig_bytes, &budget)?;
                        drop((fig_bytes, guard));
                        let payload = self.render_doc_to_png_payload(
                            &compiled_doc,
                            compiled_assets,
                            None,
                            target.node_id.as_deref(),
                            &req,
                            &budget,
                        )?;
                        (Some(artifact.path), Some(artifact.sha256), payload)
                    };

                let RenderedPngPayload {
                    png_bytes: rendered_png_bytes,
                    diagnostics: rendered_diagnostics,
                    png_guard: rendered_png_guard,
                } = rendered;
                let diagnostics = format_capability_diagnostics(&rendered_diagnostics);
                let rgba_a = decode_png_rgba_budgeted_precharged(
                    &rendered_png_bytes,
                    &self.config.limits,
                    true,
                    &budget,
                )?;
                drop((rendered_png_bytes, rendered_png_guard));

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

fn verify_graph_digests(
    graph: &ProjectGraph,
    existing_digests: &BTreeMap<String, FileDigest>,
) -> DesignResult<()> {
    for (rel_path, loaded) in &graph.modules {
        let matches = existing_digests
            .get(rel_path)
            .is_some_and(|digest| digest.sha256 == loaded.sha256);
        if !matches {
            return Err(DesignError::Merge(format!(
                "file `{rel_path}` changed concurrently during snapshot read"
            )));
        }
    }
    if let (Some(manifest_path), Some(manifest_sha)) = (
        graph.manifest.manifest_path.as_deref(),
        graph.manifest.manifest_sha256.as_deref(),
    ) {
        let matches = existing_digests
            .get(manifest_path)
            .is_some_and(|digest| digest.sha256 == manifest_sha);
        if !matches {
            return Err(DesignError::Merge(format!(
                "file `{manifest_path}` changed concurrently during snapshot read"
            )));
        }
    }
    for (sidecar_path, sidecar_sha) in &graph.sidecar_digests {
        let matches = existing_digests
            .get(sidecar_path)
            .is_some_and(|digest| digest.sha256 == *sidecar_sha);
        if !matches {
            return Err(DesignError::Merge(format!(
                "file `{sidecar_path}` changed concurrently during snapshot read"
            )));
        }
    }
    for (asset_path, asset_sha) in &graph.asset_digests {
        let matches = existing_digests
            .get(asset_path)
            .is_some_and(|digest| digest.sha256 == *asset_sha);
        if !matches {
            return Err(DesignError::Merge(format!(
                "file `{asset_path}` changed concurrently during snapshot read"
            )));
        }
    }
    Ok(())
}

fn find_matching_token_override<'a>(
    overrides: &'a BTreeMap<String, VariableValue>,
    col_key: &str,
    col_name: &str,
    var_name: &str,
) -> Option<&'a VariableValue> {
    let mut col_name_match: Option<&'a VariableValue> = None;
    let mut bare_match: Option<&'a VariableValue> = None;
    for (raw_key, value) in overrides {
        let trimmed = raw_key.trim().trim_start_matches('$');
        if let Some(rest) = trimmed.strip_prefix(col_key)
            && let Some(var_part) = rest.strip_prefix('.').or_else(|| rest.strip_prefix('/'))
            && var_part == var_name
        {
            return Some(value);
        }
        if col_name_match.is_none()
            && let Some(rest) = trimmed.strip_prefix(col_name)
            && let Some(var_part) = rest.strip_prefix('.').or_else(|| rest.strip_prefix('/'))
            && var_part == var_name
        {
            col_name_match = Some(value);
        }
        if bare_match.is_none() && trimmed == var_name {
            bare_match = Some(value);
        }
    }
    col_name_match.or(bare_match)
}

fn lookup_resolved_color(
    token_ref: &str,
    tokens: &BTreeMap<String, VariableValue>,
) -> Option<ColorRgba> {
    let trimmed = token_ref.trim().trim_start_matches('$');
    if let Some(VariableValue::Color(c)) = tokens.get(trimmed) {
        return Some(*c);
    }
    if let Some((col, rest)) = trimmed.split_once('/')
        && let Some(VariableValue::Color(c)) = tokens.get(&format!("{col}.{rest}"))
    {
        return Some(*c);
    }
    let suffix = format!(".{trimmed}");
    let mut matched = None;
    for (k, v) in tokens {
        if k.ends_with(&suffix)
            && let VariableValue::Color(c) = v
        {
            if matched.is_some() {
                return None;
            }
            matched = Some(*c);
        }
    }
    matched
}

fn materialize_paint_color_from_tokens(
    paint: &mut Paint,
    tokens: &BTreeMap<String, VariableValue>,
) {
    match &mut paint.kind {
        PaintKind::Solid {
            color,
            token_ref: Some(tok),
        } => {
            if let Some(resolved) = lookup_resolved_color(tok, tokens) {
                *color = resolved;
            }
        }
        PaintKind::GradientLinear { stops, .. }
        | PaintKind::GradientRadial { stops, .. }
        | PaintKind::GradientAngular { stops, .. }
        | PaintKind::GradientDiamond { stops, .. } => {
            for stop in stops {
                if let Some(tok) = stop.token_ref.as_deref()
                    && let Some(resolved) = lookup_resolved_color(tok, tokens)
                {
                    stop.color = resolved;
                }
            }
        }
        PaintKind::Solid {
            token_ref: None, ..
        }
        | PaintKind::Image { .. }
        | PaintKind::Pattern { .. }
        | PaintKind::Video { .. }
        | PaintKind::Custom { .. } => {}
    }
}

fn apply_effective_theme_to_doc(
    doc: &mut AkDesignDocument,
    overlay: &ThemeOverlay,
    resolved: &ResolvedView,
) {
    for (col_key, col) in &mut doc.collections {
        let (prev_default_id, prev_default_name) = col
            .modes
            .iter()
            .find(|m| m.id == col.default_mode || m.name == col.default_mode)
            .map(|m| (m.id.clone(), Some(m.name.clone())))
            .unwrap_or_else(|| {
                if !col.default_mode.is_empty() {
                    (col.default_mode.clone(), None)
                } else if let Some(first) = col.modes.first() {
                    (first.id.clone(), Some(first.name.clone()))
                } else {
                    ("default".to_owned(), None)
                }
            });
        let requested_mode = overlay
            .active_modes
            .get(col_key)
            .or_else(|| overlay.active_modes.get(&col.name));
        if let Some(req) = requested_mode
            && let Some(matched) = col.modes.iter().find(|m| m.id == *req || m.name == *req)
        {
            let target_mode = matched.id.clone();
            if target_mode != prev_default_id {
                let all_modes: Vec<(String, String)> = col
                    .modes
                    .iter()
                    .map(|m| (m.id.clone(), m.name.clone()))
                    .collect();
                for var_def in col.variables.values_mut() {
                    let Some(fallback) = var_def
                        .values_by_mode
                        .get(&prev_default_id)
                        .or_else(|| {
                            prev_default_name
                                .as_deref()
                                .and_then(|name| var_def.values_by_mode.get(name))
                        })
                        .or_else(|| var_def.values_by_mode.get(&col.default_mode))
                        .cloned()
                    else {
                        continue;
                    };
                    // Materialize the previous default verbatim into every sparse mode before promoting a new default.
                    for (mode_id, mode_name) in &all_modes {
                        let has_explicit = (!mode_id.is_empty()
                            && var_def.values_by_mode.contains_key(mode_id))
                            || (!mode_name.is_empty()
                                && var_def.values_by_mode.contains_key(mode_name));
                        if !has_explicit {
                            let key = if !mode_id.is_empty() {
                                mode_id.clone()
                            } else {
                                mode_name.clone()
                            };
                            var_def.values_by_mode.insert(key, fallback.clone());
                        }
                    }
                }
            }
            col.default_mode = target_mode;
        }

        let active_mode_id = if !col.default_mode.is_empty() {
            col.default_mode.clone()
        } else if let Some(first) = col.modes.first() {
            first.id.clone()
        } else {
            "default".to_owned()
        };

        let col_name = col.name.clone();
        let mode_ids: Vec<String> = col.modes.iter().map(|m| m.id.clone()).collect();
        for (var_name, var_def) in &mut col.variables {
            if let Some(override_val) =
                find_matching_token_override(&overlay.token_overrides, col_key, &col_name, var_name)
            {
                if mode_ids.is_empty() {
                    var_def
                        .values_by_mode
                        .insert(active_mode_id.clone(), override_val.clone());
                } else {
                    for mid in &mode_ids {
                        var_def
                            .values_by_mode
                            .insert(mid.clone(), override_val.clone());
                    }
                }
            }
        }
    }

    for style in doc.styles.values_mut() {
        for paint in &mut style.paints {
            materialize_paint_color_from_tokens(paint, &resolved.tokens.values);
        }
    }

    let mut node_to_occ: BTreeMap<NodeId, OccurrenceId> = BTreeMap::new();
    let mut stack: Vec<(NodeId, OccurrenceId)> = Vec::new();
    for page in &doc.pages {
        for root_id in &page.root_children {
            let occ = OccurrenceId::new(root_id.as_str());
            if node_to_occ.insert(root_id.clone(), occ.clone()).is_none() {
                stack.push((root_id.clone(), occ));
            }
        }
    }
    while let Some((nid, occ)) = stack.pop() {
        if let Some(node) = doc.nodes.get(&nid) {
            for cid in &node.children {
                let child_occ = occ.child(cid.as_str());
                if node_to_occ.insert(cid.clone(), child_occ.clone()).is_none() {
                    stack.push((cid.clone(), child_occ));
                }
            }
        }
    }

    for (nid, node) in &mut doc.nodes {
        let occ_id = node_to_occ
            .get(nid)
            .cloned()
            .unwrap_or_else(|| OccurrenceId::new(nid.as_str()));
        let materialized = materialize_node_bindings(node, &occ_id, Some(nid), resolved);
        if let Cow::Owned(updated) = materialized {
            *node = updated;
        }
    }
}

fn parse_mode_for_validation(mode: ValidationMode) -> ParseMode {
    match mode {
        ValidationMode::StrictAuthoring => ParseMode::Strict,
        ValidationMode::LosslessImport => ParseMode::LosslessImport,
    }
}

fn is_ignored_dir(rel_path: &str) -> bool {
    rel_path
        .split('/')
        .any(|seg| !seg.is_empty() && DIGEST_IGNORE_DIRS.contains(&seg))
}

fn is_fig_path(rel_path: &str) -> bool {
    let bytes = rel_path.as_bytes();
    bytes.len() >= 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".fig")
}

fn validate_render_request(req: &RenderRequest) -> DesignResult<()> {
    if !req.scale.is_finite() || req.scale <= 0.0 {
        return Err(DesignError::InvalidParams(format!(
            "invalid render scale {}: expected finite number > 0",
            req.scale
        )));
    }
    if req.max_edge == Some(0) {
        return Err(DesignError::InvalidParams(
            "render `max_edge` must be > 0".to_owned(),
        ));
    }
    Ok(())
}

fn resolve_target_node_id(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    raw_id: &str,
) -> DesignResult<NodeId> {
    let direct = NodeId::new(raw_id);
    if doc.nodes.contains_key(&direct) || doc.pages.iter().any(|p| p.id == direct) {
        return Ok(direct);
    }
    if let Some((id, _)) = doc.nodes.iter().find(|(_, node)| {
        node.source_id
            .as_ref()
            .is_some_and(|sid| sid.as_str() == raw_id)
    }) {
        return Ok(id.clone());
    }
    let occ = OccurrenceId::new(raw_id);
    if resolved.instances.contains_key(&occ) || resolved.layout.contains_key(&occ) {
        return Ok(NodeId::new(raw_id));
    }
    Err(DesignError::NotFound(format!("node `{raw_id}` not found")))
}

fn resolve_metadata_root_id(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    raw_id: &str,
) -> DesignResult<NodeId> {
    let direct = NodeId::new(raw_id);
    if doc.nodes.contains_key(&direct) || doc.pages.iter().any(|p| p.id == direct) {
        return Ok(direct);
    }
    if let Some((id, _)) = doc.nodes.iter().find(|(_, node)| {
        node.source_id
            .as_ref()
            .is_some_and(|sid| sid.as_str() == raw_id)
    }) {
        return Ok(id.clone());
    }
    let occ = OccurrenceId::new(raw_id);
    if let Some(inst) = resolved.instances.get(&occ) {
        return Ok(inst.source_node_id.clone());
    }
    Err(DesignError::NotFound(format!(
        "root node or page `{raw_id}` not found"
    )))
}

fn resolve_split_project_node_id(project: &SplitProject, raw_id: &str) -> NodeId {
    let direct = NodeId::new(raw_id);
    for module in project.modules.values() {
        if module.document.nodes.contains_key(&direct) {
            return direct;
        }
    }
    for module in project.modules.values() {
        if let Some((id, _)) = module.document.nodes.iter().find(|(_, node)| {
            node.source_id
                .as_ref()
                .is_some_and(|sid| sid.as_str() == raw_id)
        }) {
            return id.clone();
        }
    }
    direct
}

fn render_target_from_rasterizer(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    rasterizer: &Rasterizer<'_>,
    node_id: Option<&str>,
    opts: &RasterOptions,
) -> DesignResult<RasterOutput> {
    if let Some(raw) = node_id {
        let target_id = resolve_target_node_id(doc, resolved, raw)?;
        rasterizer.render_node(&target_id, opts)
    } else {
        let first_page = doc.pages.first().ok_or_else(|| {
            DesignError::NotFound("document contains no pages to render".to_owned())
        })?;
        rasterizer.render_page(&first_page.id, opts)
    }
}

fn format_capability_diagnostics(diagnostics: &[CapabilityDiagnostic]) -> Vec<String> {
    diagnostics
        .iter()
        .map(|d| match &d.node_id {
            Some(nid) => format!("[{}] {}: {}", d.code, nid, d.message),
            None => format!("[{}] {}", d.code, d.message),
        })
        .collect()
}

fn parse_lint_preset(raw: &str) -> DesignResult<LintPreset> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "all" => Ok(LintPreset::All),
        "recommended" => Ok(LintPreset::Recommended),
        "strict" => Ok(LintPreset::Strict),
        "accessibility" | "a11y" => Ok(LintPreset::Accessibility),
        _ => Err(DesignError::InvalidParams(format!(
            "invalid lint preset `{raw}` (expected: all, recommended, strict, accessibility)"
        ))),
    }
}

fn parse_viewport_size_str(raw: &str) -> DesignResult<ViewportSpec> {
    let trimmed = raw.trim();
    let (w_str, h_str) = trimmed.split_once(['x', 'X']).ok_or_else(|| {
        DesignError::InvalidParams(format!("invalid size `{raw}`: expected `WxH`"))
    })?;
    let width = w_str.parse::<u32>().map_err(|_| {
        DesignError::InvalidParams(format!("invalid width in size `{raw}`: expected `WxH`"))
    })?;
    let height = h_str.parse::<u32>().map_err(|_| {
        DesignError::InvalidParams(format!("invalid height in size `{raw}`: expected `WxH`"))
    })?;
    if width == 0 || height == 0 {
        return Err(DesignError::InvalidParams(format!(
            "size `{raw}` must have positive width and height"
        )));
    }
    Ok(ViewportSpec {
        name: None,
        width,
        height,
        scale: 1.0,
    })
}

fn optional_usize_param(params: &Value, key: &str) -> DesignResult<Option<usize>> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let n = v.as_u64().ok_or_else(|| {
                DesignError::InvalidParams(format!(
                    "parameter `{key}` must be a non-negative integer"
                ))
            })?;
            let parsed = usize::try_from(n).map_err(|_| {
                DesignError::InvalidParams(format!("parameter `{key}` is out of range"))
            })?;
            Ok(Some(parsed))
        }
    }
}

fn parse_mode_string_for_doc(
    doc: &AkDesignDocument,
    raw: &str,
) -> DesignResult<BTreeMap<String, String>> {
    let mut active_modes = BTreeMap::new();
    for segment in raw.split(',') {
        let entry = segment.trim();
        if entry.is_empty() {
            return Err(DesignError::InvalidParams(format!(
                "invalid mode `{raw}`: expected `Collection=mode` or bare mode name"
            )));
        }
        if let Some((col, mode_val)) = entry.split_once('=') {
            let col = col.trim();
            let mode_val = mode_val.trim();
            if col.is_empty() || mode_val.is_empty() || mode_val.contains('=') {
                return Err(DesignError::InvalidParams(format!(
                    "invalid mode entry `{entry}`: expected `Collection=mode`"
                )));
            }
            active_modes.insert(col.to_owned(), mode_val.to_owned());
        } else {
            let col_key = doc
                .collections
                .iter()
                .find(|(_, col)| {
                    col.default_mode == entry
                        || col.modes.iter().any(|m| m.id == entry || m.name == entry)
                })
                .or_else(|| doc.collections.iter().next())
                .map(|(k, _)| k.clone())
                .ok_or_else(|| {
                    DesignError::Validation(format!(
                        "mode `{entry}` requested but document defines no variable collections"
                    ))
                })?;
            active_modes.insert(col_key, entry.to_owned());
        }
    }
    Ok(active_modes)
}

fn build_parity_overlay(
    doc: &AkDesignDocument,
    mode: Option<&str>,
    theme: Option<&str>,
) -> DesignResult<Option<ThemeOverlay>> {
    let mode_clean = mode.map(str::trim).filter(|s| !s.is_empty());
    let theme_clean = theme.map(str::trim).filter(|s| !s.is_empty());
    if mode_clean.is_none() && theme_clean.is_none() {
        return Ok(None);
    }
    let active_modes = match mode_clean {
        Some(raw) => parse_mode_string_for_doc(doc, raw)?,
        None => BTreeMap::new(),
    };
    Ok(Some(ThemeOverlay {
        active_modes,
        token_overrides: BTreeMap::new(),
        theme_file: theme_clean.map(str::to_owned),
    }))
}

fn collect_subtree_filter_keys(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    raw_id: &str,
) -> DesignResult<BTreeSet<String>> {
    let target_id = resolve_target_node_id(doc, resolved, raw_id)?;
    let mut keys = BTreeSet::new();
    keys.insert(raw_id.to_owned());
    keys.insert(target_id.0.clone());

    let mut node_ids = BTreeSet::new();
    if let Some(page) = doc.pages.iter().find(|p| p.id == target_id) {
        for root_child in &page.root_children {
            if doc.nodes.contains_key(root_child) {
                for nid in subtree_ids(doc, root_child)? {
                    node_ids.insert(nid);
                }
            }
        }
    } else if doc.nodes.contains_key(&target_id) {
        for nid in subtree_ids(doc, &target_id)? {
            node_ids.insert(nid);
        }
    }

    for nid in &node_ids {
        keys.insert(nid.0.clone());
        if let Some(node) = doc.nodes.get(nid)
            && let Some(sid) = &node.source_id
        {
            keys.insert(sid.as_str().to_owned());
        }
    }

    let prefix = format!("{raw_id}/");
    for (occ_id, inst) in &resolved.instances {
        if node_ids.contains(&inst.source_node_id)
            || occ_id.as_str() == raw_id
            || occ_id.as_str().starts_with(&prefix)
        {
            keys.insert(occ_id.as_str().to_owned());
            keys.insert(inst.source_node_id.0.clone());
            if let Some(sid) = &inst.effective_node.source_id {
                keys.insert(sid.as_str().to_owned());
            }
        }
    }

    Ok(keys)
}

fn collect_overlap_scope_occurrence_ids(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    raw_id: &str,
) -> DesignResult<BTreeSet<String>> {
    let mut children_by_parent: BTreeMap<&OccurrenceId, Vec<&OccurrenceId>> = BTreeMap::new();
    for (occ_id, inst) in &resolved.instances {
        if let Some(parent) = inst.parent.as_ref() {
            children_by_parent.entry(parent).or_default().push(occ_id);
        }
    }

    let mut root_occs: Vec<OccurrenceId> = Vec::new();
    let direct_occ = OccurrenceId::new(raw_id);
    if resolved.instances.contains_key(&direct_occ) {
        root_occs.push(direct_occ);
    } else if let Some(page) = doc.pages.iter().find(|p| p.id.as_str() == raw_id) {
        let mut seen = BTreeSet::new();
        for child in &page.root_children {
            let occ = OccurrenceId::new(child.as_str());
            if resolved.instances.contains_key(&occ) && seen.insert(occ.clone()) {
                root_occs.push(occ);
            }
        }
        for (occ_id, inst) in &resolved.instances {
            if inst
                .parent
                .as_ref()
                .is_some_and(|pid| pid.as_str() == raw_id)
                && seen.insert(occ_id.clone())
            {
                root_occs.push(occ_id.clone());
            }
        }
    } else if let Some((authored_id, _)) =
        doc.nodes.get_key_value(&NodeId::new(raw_id)).or_else(|| {
            doc.nodes.iter().find(|(_, node)| {
                node.source_id
                    .as_ref()
                    .is_some_and(|sid| sid.as_str() == raw_id)
            })
        })
    {
        let authored_occ = OccurrenceId::new(authored_id.as_str());
        if resolved.instances.contains_key(&authored_occ) {
            root_occs.push(authored_occ);
        } else {
            for (occ_id, inst) in &resolved.instances {
                if occ_id.as_str() == authored_id.as_str()
                    || inst
                        .effective_node
                        .source_id
                        .as_ref()
                        .is_some_and(|sid| sid.as_str() == raw_id)
                {
                    root_occs.push(occ_id.clone());
                }
            }
        }
    } else {
        for (occ_id, inst) in &resolved.instances {
            if inst
                .effective_node
                .source_id
                .as_ref()
                .is_some_and(|sid| sid.as_str() == raw_id)
            {
                root_occs.push(occ_id.clone());
            }
        }
    }

    if root_occs.is_empty() {
        resolve_target_node_id(doc, resolved, raw_id)?;
        return Ok(BTreeSet::new());
    }

    let mut keys = BTreeSet::new();
    let mut stack = root_occs;
    while let Some(occ) = stack.pop() {
        if !keys.insert(occ.as_str().to_owned()) {
            continue;
        }
        if let Some(children) = children_by_parent.get(&occ) {
            for child in children {
                if !keys.contains(child.as_str()) {
                    stack.push((*child).clone());
                }
            }
        }
    }

    Ok(keys)
}

fn filter_lint_report(
    report: &mut LintReport,
    lint_keys: &BTreeSet<String>,
    overlap_keys: &BTreeSet<String>,
) {
    report.issues.retain(|issue| {
        issue
            .node_id
            .as_deref()
            .is_some_and(|nid| lint_keys.contains(nid))
    });
    filter_overlap_analysis(&mut report.overlaps, overlap_keys);

    let mut errors = 0usize;
    let mut warnings = 0usize;
    let mut infos = 0usize;
    for issue in &report.issues {
        match issue.severity {
            LintSeverity::Error => errors += 1,
            LintSeverity::Warning => warnings += 1,
            LintSeverity::Info => infos += 1,
        }
    }
    report.error_count = errors;
    report.warning_count = warnings;
    report.info_count = infos;
}

fn filter_overlap_analysis(overlaps: &mut OverlapAnalysis, keys: &BTreeSet<String>) {
    overlaps
        .reports
        .retain(|r| keys.contains(r.a.as_str()) || keys.contains(r.b.as_str()));
}
