use std::collections::BTreeMap;

use crate::assets::{ValidationMode, check_project_strict, validate_project_strict};
use crate::error::{DesignError, DesignResult};
use crate::inspector_bridge::{
    ProjectionOptions, ProjectionResult, project_resolved_to_inspector_v1,
    validate_inspector_v1_json,
};
use crate::ir::{
    EditPlan, FilePrecondition, LintFixPlan, LintSeverity, ModuleKind, ParseMode, ParsedModule,
    PlannedFileWrite, ThemeOverlay, ViewportSpec,
};
use crate::kiwi::import_fig_with_budget;
use crate::lang::{AkDesignFormatter, AkDesignParser};
use crate::limits::{MAX_PEAK_REQUEST_BYTES, RequestMemoryBudget};
use crate::linker::{LinkedProject, load_project_graph};
use crate::lint::autofix::apply_fix_plan_to_modules;
use crate::lint::{
    LintConfig, LintReport, apply_fix_plan, detect_overlaps, detect_overlaps_scoped,
    generate_fix_plan_with_config, lint_view,
};
use crate::split_io::{
    extract_component, plan_single_file_import, split_import_with_digests, sync_back_with_assets,
};
use crate::traits::DesignFormatter as _;
use crate::variables::{
    TokenExportFormat, enumerate_mode_matrices, export_tokens_with_overlay, resolve_tokens,
};

use super::filter::{collect_overlap_scope_occurrence_ids, resolve_split_project_node_id};
use super::load::{parse_mode_for_validation, verify_graph_digests};
use super::{
    CheckReport, CommitReport, CompileFigOptions, CompiledFigBytes, DesignEngine, FormatReport,
    MatrixSweepCell, MatrixSweepOptions, MatrixSweepReport,
};

impl DesignEngine {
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

    pub(super) fn sweep_matrix_for_linked(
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
}
