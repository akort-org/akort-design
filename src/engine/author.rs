use std::collections::BTreeMap;

use crate::assets::{ValidationMode, check_project_strict, validate_project_strict};
use crate::error::{DesignError, DesignResult};
use crate::inspector_bridge::{
    ProjectionOptions, ProjectionResult, project_resolved_to_inspector_v1,
    validate_inspector_v1_json,
};
use crate::ir::{
    AkDesignDocument, AssetStore, EditPlan, FilePrecondition, LintFixPlan, ModuleKind, ParseMode,
    ParsedModule, PlannedFileWrite, ThemeOverlay, ViewportSpec,
};
use crate::kiwi::convert::{
    FigImportSource, import_fig_source_with_budget_and_limits, import_fig_with_budget_and_limits,
};
use crate::lang::{AkDesignFormatter, AkDesignParser};
use crate::limits::{DEFAULT_MAX_MATRIX, DesignLimits, RequestMemoryBudget};
use crate::linker::{LinkedProject, link_project_with_limits, load_project_graph_with_limits};
use crate::lint::autofix::apply_fix_plan_to_modules;
use crate::lint::rules::detect_overlaps_scoped_with_limits;
use crate::lint::{
    LintConfig, LintReport, apply_fix_plan, generate_fix_plan_with_config, lint_view,
    lint_view_scoped,
};
use crate::split_io::split_import::{
    plan_single_file_import_with_budget, split_import_with_budget,
};
use crate::split_io::sync_back::sync_back_with_budget;
use crate::split_io::{extract_component_with_limits, plan_project_gitignore, unreadable_texts};
use crate::traits::DesignFormatter as _;
use crate::variables::{
    TokenExportFormat, enumerate_mode_matrices, export_tokens_with_overlay, resolve_tokens,
};

use super::filter::{
    collect_overlap_scope_occurrence_ids, lint_scope, resolve_split_project_node_id,
};
use super::format::format_loaded_module;
use super::load::{is_fig_path, parse_mode_for_validation};
use super::{
    CheckReport, CommitReport, CompileFigOptions, CompiledFigBytes, DesignEngine, FormatReport,
    MatrixSweepCell, MatrixSweepOptions, MatrixSweepReport,
};

impl DesignEngine {
    fn load_fig_for_import(
        &self,
        fig_rel_path: &str,
        budget: &RequestMemoryBudget,
        limits: &DesignLimits,
    ) -> DesignResult<(AkDesignDocument, AssetStore)> {
        let section = self.open_fig_section(fig_rel_path, limits)?;
        import_fig_source_with_budget_and_limits(FigImportSource::File(&section), budget, limits)
    }

    /// Imports a workspace `.fig` file into a single `.akd` file (`{out_stem}.akd`, or `out_stem` itself if it ends in `.akd` or `.akdesign`), sidecar, and assets via an atomic transaction.
    ///
    /// # Errors
    /// Returns [`DesignError::PathOutsideRoot`], [`DesignError::NotFound`], [`DesignError::Codec`], [`DesignError::LimitExceeded`], [`DesignError::Merge`] on concurrent edits, or transaction commit errors.
    pub fn import(&self, fig_rel_path: &str, out_stem: &str) -> DesignResult<CommitReport> {
        let (budgeted, diagnostics, effective_budget, peeked) = self.tx.with_read_lock(|| {
            let peeked = self.peek_manifest_under_fence()?;
            let effective_budget =
                RequestMemoryBudget::new(peeked.effective_limits.max_peak_request_bytes);
            let (doc, assets) = self.load_fig_for_import(
                fig_rel_path,
                &effective_budget,
                &peeked.effective_limits,
            )?;
            let diagnostics = doc
                .preserved
                .as_ref()
                .map(|p| p.import_diagnostics().to_capability_diagnostics())
                .unwrap_or_default();
            let existing_digests =
                self.collect_workspace_digests_with_limits(&peeked.effective_limits)?;
            Self::verify_manifest_digest_against_peeked(&existing_digests, &peeked)?;
            let formatter = AkDesignFormatter::new();
            let budgeted = plan_single_file_import_with_budget(
                out_stem,
                &doc,
                &assets,
                &existing_digests,
                &formatter,
                &peeked.effective_limits,
                &effective_budget,
            )?;
            Ok((budgeted, diagnostics, effective_budget, peeked))
        })?;

        let mut report = self.tx.commit_edit_plan_with_budget(
            &budgeted.plan,
            &peeked.effective_limits,
            Some(&peeked.manifest_precondition),
            &effective_budget,
        )?;
        report.diagnostics = diagnostics;
        report.diagnostics.extend(peeked.raised_limits.clone());
        let unread = unreadable_texts(&budgeted.plan, &peeked.effective_limits);
        report.diagnostics.extend(unread);
        Ok(report)
    }

    /// Imports a workspace `.fig` file into a multi-file split project (`akdesign.toml`, modules, sidecar, and assets) via an atomic transaction.
    ///
    /// # Errors
    /// Returns [`DesignError::PathOutsideRoot`], [`DesignError::NotFound`], [`DesignError::Codec`], [`DesignError::LimitExceeded`], [`DesignError::Merge`], or transaction commit errors.
    pub fn split_import(&self, fig_rel_path: &str) -> DesignResult<CommitReport> {
        let (budgeted, diagnostics, effective_budget, peeked) = self.tx.with_read_lock(|| {
            let peeked = self.peek_manifest_under_fence()?;
            let effective_budget =
                RequestMemoryBudget::new(peeked.effective_limits.max_peak_request_bytes);
            let (doc, assets) = self.load_fig_for_import(
                fig_rel_path,
                &effective_budget,
                &peeked.effective_limits,
            )?;
            let mut diagnostics = doc
                .preserved
                .as_ref()
                .map(|p| p.import_diagnostics().to_capability_diagnostics())
                .unwrap_or_default();
            let existing_digests =
                self.collect_workspace_digests_with_limits(&peeked.effective_limits)?;
            Self::verify_manifest_digest_against_peeked(&existing_digests, &peeked)?;
            let formatter = AkDesignFormatter::new();
            let mut budgeted = split_import_with_budget(
                &doc,
                &assets,
                &existing_digests,
                &formatter,
                &peeked.effective_limits,
                &effective_budget,
            )?;
            diagnostics.extend(plan_project_gitignore(
                &self.fs,
                &mut budgeted,
                &peeked.effective_limits,
                &effective_budget,
            )?);
            Ok((budgeted, diagnostics, effective_budget, peeked))
        })?;

        let mut report = self.tx.commit_edit_plan_with_budget(
            &budgeted.plan,
            &peeked.effective_limits,
            Some(&peeked.manifest_precondition),
            &effective_budget,
        )?;
        report.diagnostics = diagnostics;
        report.diagnostics.extend(peeked.raised_limits.clone());
        let unread = unreadable_texts(&budgeted.plan, &peeked.effective_limits);
        report.diagnostics.extend(unread);
        Ok(report)
    }

    /// Merges edits from a workspace `.fig` file back into an existing split project (`akdesign.toml` required) and commits atomically.
    ///
    /// Reads `fig_rel_path` into memory bounded by `max_fig_input_bytes` and `max_peak_request_bytes`.
    ///
    /// # Errors
    /// Returns [`DesignError::NotFound`] if `akdesign.toml` or `fig_rel_path` is missing, [`DesignError::Codec`], [`DesignError::LimitExceeded`], [`DesignError::Merge`], or commit errors.
    pub fn sync_back(&self, fig_rel_path: &str) -> DesignResult<CommitReport> {
        let (budgeted, diagnostics, effective_budget, peeked) = self.tx.with_read_lock(|| {
            let peeked = self.peek_manifest_under_fence()?;
            let effective_budget =
                RequestMemoryBudget::new(peeked.effective_limits.max_peak_request_bytes);
            let existing_digests =
                self.collect_workspace_digests_with_limits(&peeked.effective_limits)?;
            Self::verify_manifest_digest_against_peeked(&existing_digests, &peeked)?;
            let split_project = self.load_split_project_verified_with_peeked(
                true,
                &existing_digests,
                &effective_budget,
                &peeked,
            )?;
            let (fig_bytes, fig_guard) = self.read_bytes_budgeted_with_limits(
                fig_rel_path,
                peeked.effective_limits.max_fig_input_bytes,
                &peeked.effective_limits,
                &effective_budget,
            )?;
            let (edited_doc, incoming_assets) = import_fig_with_budget_and_limits(
                &fig_bytes,
                &effective_budget,
                &peeked.effective_limits,
            )?;
            let diagnostics = edited_doc
                .preserved
                .as_ref()
                .map(|p| p.import_diagnostics().to_capability_diagnostics())
                .unwrap_or_default();
            drop((fig_bytes, fig_guard));
            let formatter = AkDesignFormatter::new();
            let budgeted = sync_back_with_budget(
                &edited_doc,
                &split_project,
                Some(&incoming_assets),
                &existing_digests,
                &formatter,
                &peeked.effective_limits,
                &effective_budget,
            )?;
            Ok((budgeted, diagnostics, effective_budget, peeked))
        })?;

        let mut report = self.tx.commit_edit_plan_with_budget(
            &budgeted.plan,
            &peeked.effective_limits,
            Some(&peeked.manifest_precondition),
            &effective_budget,
        )?;
        report.diagnostics = diagnostics;
        report.diagnostics.extend(peeked.raised_limits.clone());
        let unread = unreadable_texts(&budgeted.plan, &peeked.effective_limits);
        report.diagnostics.extend(unread);
        Ok(report)
    }

    /// Extracts `node_id` from a split project into a new component module at `target_kebab_path` named `pascal_name` and commits atomically.
    ///
    /// # Errors
    /// Returns [`DesignError::NotFound`] if `akdesign.toml` or `node_id` is absent, [`DesignError::Validation`] on invalid path/name, [`DesignError::Merge`], or commit errors.
    pub fn extract(
        &self,
        node_id: &str,
        target_kebab_path: &str,
        pascal_name: &str,
    ) -> DesignResult<CommitReport> {
        let (plan, effective_budget, peeked) = self.tx.with_read_lock(|| {
            let peeked = self.peek_manifest_under_fence()?;
            let effective_budget =
                RequestMemoryBudget::new(peeked.effective_limits.max_peak_request_bytes);
            let existing_digests =
                self.collect_workspace_digests_with_limits(&peeked.effective_limits)?;
            Self::verify_manifest_digest_against_peeked(&existing_digests, &peeked)?;
            let split_project = self.load_split_project_verified_with_peeked(
                false,
                &existing_digests,
                &effective_budget,
                &peeked,
            )?;
            let target_node_id = resolve_split_project_node_id(&split_project, node_id);
            let formatter = AkDesignFormatter::new();
            let plan = extract_component_with_limits(
                &split_project,
                &target_node_id,
                target_kebab_path,
                pascal_name,
                &existing_digests,
                &formatter,
                &peeked.effective_limits,
            )?;
            Ok((plan, effective_budget, peeked))
        })?;

        self.tx.commit_edit_plan_with_budget(
            &plan,
            &peeked.effective_limits,
            Some(&peeked.manifest_precondition),
            &effective_budget,
        )
    }

    /// Validates project files/assets under `mode` and runs static lint rules, returning a [`CheckReport`] (`passed` may be `false`).
    ///
    /// # Errors
    /// Returns parse, link, manifest, invalid `spacing_grid`, limit, or I/O errors; validation and lint issues themselves are returned inside [`CheckReport`].
    pub fn check(&self, file: &str, mode: ValidationMode) -> DesignResult<CheckReport> {
        self.profiled("check", || {
            let parse_mode = parse_mode_for_validation(mode);
            let (linked, validation, effective_limits) = self.tx.with_read_lock(|| {
                let peeked = self.peek_manifest_under_fence()?;
                let effective_budget =
                    RequestMemoryBudget::new(peeked.effective_limits.max_peak_request_bytes);
                let fs = self.fs_for_limits(&peeked.effective_limits)?;
                let linked = self.load_and_link_with_peeked(
                    file,
                    parse_mode,
                    Some(&effective_budget),
                    &peeked,
                )?;
                let module_files: Vec<(&str, ModuleKind)> = linked
                    .graph
                    .modules
                    .values()
                    .map(|m| (m.rel_path.as_str(), m.kind))
                    .collect();
                let validation = validate_project_strict(
                    &fs,
                    &linked.document,
                    &module_files,
                    mode,
                    linked.graph.manifest.manifest.rules.allow_orphan_assets,
                    &peeked.effective_limits,
                    &effective_budget,
                )?;
                Ok((linked, validation, peeked.effective_limits))
            })?;
            let resolved = self.resolve_linked_view_with_limits(
                &linked.document,
                None,
                None,
                &effective_limits,
            )?;
            let lint_config = LintConfig {
                min_duplicate_nodes: linked.graph.manifest.manifest.rules.min_duplicate_nodes,
                max_overlap_checks: effective_limits.max_overlap_checks,
                max_overlap_reports: effective_limits.max_overlap_reports,
                ..LintConfig::default()
            }
            .with_manifest_spacing_grid(linked.graph.manifest.manifest.rules.spacing_grid)?;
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
        })
    }

    /// Runs [`Self::check`] with strict failure semantics: returns `Err(DesignError::Validation)` if project validation or any lint error fails.
    ///
    /// # Errors
    /// Returns [`DesignError::Validation`] on any validation or lint error, plus all parse, link, limit, and I/O errors of [`Self::check`].
    pub fn check_strict(&self, file: &str, mode: ValidationMode) -> DesignResult<CheckReport> {
        self.profiled("check_strict", || {
            let parse_mode = parse_mode_for_validation(mode);
            let (linked, validation, effective_limits) = self.tx.with_read_lock(|| {
                let peeked = self.peek_manifest_under_fence()?;
                let effective_budget =
                    RequestMemoryBudget::new(peeked.effective_limits.max_peak_request_bytes);
                let fs = self.fs_for_limits(&peeked.effective_limits)?;
                let linked = self.load_and_link_with_peeked(
                    file,
                    parse_mode,
                    Some(&effective_budget),
                    &peeked,
                )?;
                let module_files: Vec<(&str, ModuleKind)> = linked
                    .graph
                    .modules
                    .values()
                    .map(|m| (m.rel_path.as_str(), m.kind))
                    .collect();
                let allow_orphans = linked.graph.manifest.manifest.rules.allow_orphan_assets;
                check_project_strict(
                    &fs,
                    &linked.document,
                    &module_files,
                    mode,
                    allow_orphans,
                    &peeked.effective_limits,
                    &effective_budget,
                )?;
                let validation = validate_project_strict(
                    &fs,
                    &linked.document,
                    &module_files,
                    mode,
                    allow_orphans,
                    &peeked.effective_limits,
                    &effective_budget,
                )?;
                Ok((linked, validation, peeked.effective_limits))
            })?;
            let resolved = self.resolve_linked_view_with_limits(
                &linked.document,
                None,
                None,
                &effective_limits,
            )?;
            let lint_config = LintConfig {
                min_duplicate_nodes: linked.graph.manifest.manifest.rules.min_duplicate_nodes,
                max_overlap_checks: effective_limits.max_overlap_checks,
                max_overlap_reports: effective_limits.max_overlap_reports,
                ..LintConfig::default()
            }
            .with_manifest_spacing_grid(linked.graph.manifest.manifest.rules.spacing_grid)?;
            let lint = lint_view(
                &linked.document,
                &resolved,
                Some(&linked.source_index),
                &lint_config,
            );
            if lint.error_count > 0 {
                return Err(DesignError::Validation(lint.error_summary()));
            }
            Ok(CheckReport {
                validation,
                lint,
                passed: true,
            })
        })
    }

    /// Links `file`, resolves design tokens with optional `overlay`, and exports them in `format`.
    ///
    /// # Errors
    /// Returns parse, link, overlay/token resolution ([`DesignError::Validation`]), or limit errors.
    pub fn tokens(
        &self,
        file: &str,
        overlay: Option<&ThemeOverlay>,
        format: TokenExportFormat,
    ) -> DesignResult<String> {
        let (linked, eff_overlay) = self.tx.with_read_lock(|| {
            let peeked = self.peek_manifest_under_fence()?;
            let effective_budget =
                RequestMemoryBudget::new(peeked.effective_limits.max_peak_request_bytes);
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

    /// Formats `file` (and all linked modules in its graph), optionally assigning missing IDs and atomically writing changes when `write` is `true`.
    ///
    /// # Errors
    /// Returns parse, link, [`DesignError::Merge`] on concurrent changes, limit, or atomic commit errors.
    pub fn fmt(&self, file: &str, assign_ids: bool, write: bool) -> DesignResult<FormatReport> {
        let parse_mode = if assign_ids {
            ParseMode::DraftAssignIds
        } else {
            ParseMode::LosslessImport
        };
        let (formatted_files, plan, effective_budget, peeked) = self.tx.with_read_lock(|| {
            let peeked = self.peek_manifest_under_fence()?;
            let effective_budget =
                RequestMemoryBudget::new(peeked.effective_limits.max_peak_request_bytes);
            let fs = self.fs_for_limits(&peeked.effective_limits)?;
            let existing_digests =
                self.collect_workspace_digests_with_limits(&peeked.effective_limits)?;
            Self::verify_manifest_digest_against_peeked(&existing_digests, &peeked)?;
            let parser = AkDesignParser::new();
            let graph = load_project_graph_with_limits(
                &fs,
                &parser,
                file,
                parse_mode,
                Some(&effective_budget),
                &peeked.effective_limits,
                Some(peeked.manifest_sha256.as_deref()),
            )?;
            Self::verify_graph_digests_with_peeked(&graph, &existing_digests, &peeked)?;

            let formatter = AkDesignFormatter::new();
            let mut formatted_files = BTreeMap::new();
            for (rel_path, mut loaded) in graph.modules {
                if assign_ids {
                    formatter.assign_missing_ids(&mut loaded.parsed.document);
                }
                let formatted = format_loaded_module(
                    &fs,
                    &loaded.parsed,
                    &loaded.sha256,
                    parse_mode,
                    &peeked.effective_limits,
                )?;
                formatted_files.insert(rel_path, formatted);
            }

            let plan = if write {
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
                        stream_source: None,
                    });
                }
                Some(EditPlan {
                    description: format!("format `{file}`"),
                    writes,
                    deletes: Vec::new(),
                })
            } else {
                None
            };

            Ok((formatted_files, plan, effective_budget, peeked))
        })?;

        let commit = match plan {
            Some(edit_plan) => Some(self.tx.commit_edit_plan_with_budget(
                &edit_plan,
                &peeked.effective_limits,
                Some(&peeked.manifest_precondition),
                &effective_budget,
            )?),
            None => None,
        };

        Ok(FormatReport {
            formatted_files,
            commit,
        })
    }

    /// Links and resolves `file` under optional `overlay`/`viewport` and evaluates `config` lint rules.
    ///
    /// # Errors
    /// Returns [`DesignError::InvalidParams`] if the effective `spacing_grid` is invalid, plus parse, link, layout, or limit errors.
    pub fn lint(
        &self,
        file: &str,
        config: &LintConfig,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
    ) -> DesignResult<LintReport> {
        let (linked, eff_overlay, effective_limits) = self.tx.with_read_lock(|| {
            let peeked = self.peek_manifest_under_fence()?;
            let effective_budget =
                RequestMemoryBudget::new(peeked.effective_limits.max_peak_request_bytes);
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
            Ok((linked, eff_overlay, peeked.effective_limits))
        })?;
        let resolved = self.resolve_linked_view_with_limits(
            &linked.document,
            eff_overlay.as_ref(),
            viewport,
            &effective_limits,
        )?;
        let config =
            config.with_manifest_spacing_grid(linked.graph.manifest.manifest.rules.spacing_grid)?;
        Ok(lint_view(
            &linked.document,
            &resolved,
            Some(&linked.source_index),
            &config,
        ))
    }

    /// Plans deterministic lint autofixes for `file`, and atomically writes updated modules when `write` is `true` and fixes apply.
    ///
    /// # Errors
    /// Returns [`DesignError::InvalidParams`] on invalid `spacing_grid`, [`DesignError::Merge`] on concurrent changes, plus parse, link, layout, limit, or commit errors.
    pub fn lint_fix(
        &self,
        file: &str,
        config: &LintConfig,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
        write: bool,
    ) -> DesignResult<(LintFixPlan, Option<CommitReport>)> {
        let (plan, edit_plan, effective_budget, peeked) = self.tx.with_read_lock(|| {
            let peeked = self.peek_manifest_under_fence()?;
            let effective_budget =
                RequestMemoryBudget::new(peeked.effective_limits.max_peak_request_bytes);
            let fs = self.fs_for_limits(&peeked.effective_limits)?;
            let existing_digests =
                self.collect_workspace_digests_with_limits(&peeked.effective_limits)?;
            Self::verify_manifest_digest_against_peeked(&existing_digests, &peeked)?;
            let parser = AkDesignParser::new();
            let graph = load_project_graph_with_limits(
                &fs,
                &parser,
                file,
                ParseMode::LosslessImport,
                Some(&effective_budget),
                &peeked.effective_limits,
                Some(peeked.manifest_sha256.as_deref()),
            )?;
            Self::verify_graph_digests_with_peeked(&graph, &existing_digests, &peeked)?;
            let linked = link_project_with_limits(graph, &peeked.effective_limits)?;
            let (eff_overlay, _) = self.resolve_effective_overlay_with_limits(
                &linked.document,
                overlay,
                &peeked.effective_limits,
            )?;
            let resolved = self.resolve_linked_view_with_limits(
                &linked.document,
                eff_overlay.as_ref(),
                viewport,
                &peeked.effective_limits,
            )?;
            let config = config
                .with_manifest_spacing_grid(linked.graph.manifest.manifest.rules.spacing_grid)?;
            let report = lint_view(
                &linked.document,
                &resolved,
                Some(&linked.source_index),
                &config,
            );
            let plan =
                generate_fix_plan_with_config(&linked.document, &resolved, &report.issues, &config);

            let edit_plan = if write && !plan.ops.is_empty() {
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
                        let loaded = linked.graph.modules.get(rel_path).ok_or_else(|| {
                            DesignError::Internal(format!("module `{rel_path}` was not loaded"))
                        })?;
                        let formatted = format_loaded_module(
                            &fs,
                            module,
                            &loaded.sha256,
                            ParseMode::LosslessImport,
                            &peeked.effective_limits,
                        )?;
                        let digest = existing_digests.get(rel_path).ok_or_else(|| {
                            DesignError::Merge(format!(
                                "file `{rel_path}` missing verified snapshot digest"
                            ))
                        })?;
                        writes.push(PlannedFileWrite {
                            rel_path: rel_path.clone(),
                            contents: formatted.into_bytes(),
                            precondition: FilePrecondition::from_digest(digest),
                            stream_source: None,
                        });
                    }
                    Some(EditPlan {
                        description: format!("lint --fix `{file}`"),
                        writes,
                        deletes: Vec::new(),
                    })
                } else {
                    None
                }
            } else {
                None
            };

            Ok((plan, edit_plan, effective_budget, peeked))
        })?;

        let commit = match edit_plan {
            Some(ep) => Some(self.tx.commit_edit_plan_with_budget(
                &ep,
                &peeked.effective_limits,
                Some(&peeked.manifest_precondition),
                &effective_budget,
            )?),
            None => None,
        };

        Ok((plan, commit))
    }

    /// Projects a `.fig` or `.akd` workspace file to validated inspector v1 JSON under `opts`.
    ///
    /// # Errors
    /// Returns [`DesignError::Validation`] if no projectable artboards exist or schema validation fails, [`DesignError::LimitExceeded`], or load/compile/layout errors.
    pub fn project_to_inspector_v1(
        &self,
        file: &str,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
        opts: &ProjectionOptions,
    ) -> DesignResult<ProjectionResult> {
        let (doc, eff_overlay, effective_limits) = self.tx.with_read_lock(|| {
            let peeked = self.peek_manifest_under_fence()?;
            let effective_budget =
                RequestMemoryBudget::new(peeked.effective_limits.max_peak_request_bytes);
            if is_fig_path(file) {
                let existing_digests =
                    self.collect_workspace_digests_with_limits(&peeked.effective_limits)?;
                Self::verify_manifest_digest_against_peeked(&existing_digests, &peeked)?;
                let (fig_bytes, fig_guard) = self.read_bytes_budgeted_with_limits(
                    file,
                    peeked.effective_limits.max_fig_input_bytes,
                    &peeked.effective_limits,
                    &effective_budget,
                )?;
                let (doc, assets) = import_fig_with_budget_and_limits(
                    &fig_bytes,
                    &effective_budget,
                    &peeked.effective_limits,
                )?;
                drop((fig_bytes, fig_guard));
                drop(assets);
                let (eff_overlay, _) = self.resolve_effective_overlay_with_limits(
                    &doc,
                    overlay,
                    &peeked.effective_limits,
                )?;
                Ok((doc, eff_overlay, peeked.effective_limits))
            } else {
                let CompiledFigBytes {
                    artifact: _artifact,
                    fig_bytes,
                    guard,
                    diagnostics: _diagnostics,
                } = self.compile_fig_bytes_with_peeked(
                    file,
                    overlay,
                    viewport,
                    &effective_budget,
                    &peeked,
                    false,
                )?;
                let (compiled_doc, compiled_assets) = import_fig_with_budget_and_limits(
                    &fig_bytes,
                    &effective_budget,
                    &peeked.effective_limits,
                )?;
                drop((fig_bytes, guard));
                drop(compiled_assets);
                Ok((compiled_doc, None, peeked.effective_limits))
            }
        })?;
        let resolved = self.resolve_linked_view_with_limits(
            &doc,
            eff_overlay.as_ref(),
            viewport,
            &effective_limits,
        )?;
        let result = project_resolved_to_inspector_v1(&doc, &resolved, opts)?;
        validate_inspector_v1_json(result.json.as_bytes())?;
        Ok(result)
    }

    /// Evaluates every requested `(mode, viewport)` combination in `opts` for `file`, running optional compile, lint, and overlap checks.
    ///
    /// # Errors
    /// Returns [`DesignError::LimitExceeded`] if total combinations exceed `max_matrix`, [`DesignError::InvalidParams`] on invalid `spacing_grid`, or link/layout/compile errors.
    pub fn sweep_matrix(
        &self,
        file: &str,
        opts: &MatrixSweepOptions,
    ) -> DesignResult<MatrixSweepReport> {
        self.tx.with_read_lock(|| {
            let peeked = self.peek_manifest_under_fence()?;
            let effective_budget =
                RequestMemoryBudget::new(peeked.effective_limits.max_peak_request_bytes);
            let linked = self.load_and_link_with_peeked(
                file,
                ParseMode::LosslessImport,
                Some(&effective_budget),
                &peeked,
            )?;
            let (base_overlay, base_theme_sha256) = self.resolve_effective_overlay_with_limits(
                &linked.document,
                opts.overlay.as_ref(),
                &peeked.effective_limits,
            )?;
            self.sweep_matrix_for_linked_with_limits(
                &linked,
                base_overlay.as_ref(),
                base_theme_sha256.as_deref(),
                opts,
                None,
                &effective_budget,
                &peeked.effective_limits,
            )
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn sweep_matrix_for_linked_with_limits(
        &self,
        linked: &LinkedProject,
        base_overlay: Option<&ThemeOverlay>,
        base_theme_sha256: Option<&str>,
        opts: &MatrixSweepOptions,
        scope_node_id: Option<&str>,
        budget: &RequestMemoryBudget,
        limits: &DesignLimits,
    ) -> DesignResult<MatrixSweepReport> {
        let effective_limits = limits.clamped_to_hard_ceilings();
        let effective_budget = Self::effective_budget(Some(budget), &effective_limits);
        let default_max_matrix = if self.config.max_matrix == DEFAULT_MAX_MATRIX {
            effective_limits.default_max_matrix
        } else {
            self.config.max_matrix
        };
        let max_matrix = opts.max_matrix.unwrap_or(default_max_matrix);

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

        let manifest_grid = linked.graph.manifest.manifest.rules.spacing_grid;
        let lint_config = opts
            .lint_config
            .as_ref()
            .map(|cfg| cfg.with_manifest_spacing_grid(manifest_grid))
            .transpose()?;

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

                let resolved = self.resolve_linked_view_with_limits(
                    &linked.document,
                    eff_cell_overlay.as_ref(),
                    vp.as_ref(),
                    &effective_limits,
                )?;
                let (artifact, diagnostics) = if opts.compile_fig {
                    let CompiledFigBytes {
                        artifact,
                        fig_bytes,
                        guard,
                        diagnostics,
                    } = self.compile_linked_to_fig_bytes_with_limits(
                        linked,
                        CompileFigOptions {
                            eff_overlay: eff_cell_overlay.as_ref(),
                            theme_sha256: base_theme_sha256,
                            viewport: vp.as_ref(),
                            precomputed_resolved: Some(&resolved),
                            persist_cache: true,
                        },
                        &effective_budget,
                        &effective_limits,
                    )?;
                    drop((fig_bytes, guard));
                    (Some(artifact), diagnostics)
                } else {
                    (None, Vec::new())
                };
                let lint = match lint_config.as_ref() {
                    Some(cfg) => {
                        let scope = match scope_node_id {
                            Some(raw) => Some(lint_scope(&linked.document, &resolved, raw)?),
                            None => None,
                        };
                        Some(lint_view_scoped(
                            &linked.document,
                            &resolved,
                            Some(&linked.source_index),
                            cfg,
                            scope.as_ref(),
                        ))
                    }
                    None => None,
                };
                let overlaps = if opts.check_overlaps {
                    let mut overlap_cfg = lint_config.clone().unwrap_or_default();
                    if lint_config.is_none() {
                        overlap_cfg.max_overlap_checks = effective_limits.max_overlap_checks;
                        overlap_cfg.max_overlap_reports = effective_limits.max_overlap_reports;
                    }
                    let scope_keys = match scope_node_id {
                        Some(target_raw) => Some(collect_overlap_scope_occurrence_ids(
                            &linked.document,
                            &resolved,
                            target_raw,
                        )?),
                        None => None,
                    };
                    Some(detect_overlaps_scoped_with_limits(
                        &linked.document,
                        &resolved,
                        &overlap_cfg,
                        scope_keys.as_ref(),
                        &effective_limits,
                    ))
                } else {
                    None
                };
                cells.push(MatrixSweepCell {
                    active_modes: resolved.active_modes,
                    viewport: vp.clone(),
                    artifact,
                    lint,
                    overlaps,
                    diagnostics,
                });
            }
        }

        Ok(MatrixSweepReport {
            total_combinations,
            max_matrix,
            cells,
        })
    }
}
