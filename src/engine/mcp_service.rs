use std::collections::BTreeMap;

use serde_json::{Value, json};

use crate::codegen::{get_code_connect_map, get_design_context_mcp};
use crate::error::{DesignError, DesignResult};
use crate::ir::{
    CodeConnectEntry, CompiledFigArtifact, DiffOptions, McpToolResult, ParseMode, ThemeOverlay,
    ViewportSpec,
};
use crate::limits::{MAX_PEAK_REQUEST_BYTES, RequestMemoryBudget};
use crate::lint::{LintConfig, LintPreset, detect_overlaps_scoped, lint_view};
use crate::raster::diff_rgba_with_bounds_precharged;
use crate::scene::emit_metadata_xml;
use crate::traits::DesignService;
use crate::variables::get_variable_defs_mcp;

use super::compile::DiffPixelInputs;
use super::filter::{
    collect_overlap_scope_occurrence_ids, collect_subtree_filter_keys, encode_mcp_png_block,
    filter_lint_report, parse_lint_preset, parse_mode_string_for_doc, parse_viewport_size_str,
    resolve_metadata_root_id, validate_render_request,
};
use super::{DesignEngine, MatrixSweepOptions, RenderRequest};

impl DesignEngine {
    fn clamped_budget(&self) -> RequestMemoryBudget {
        RequestMemoryBudget::new(
            self.config
                .limits
                .max_peak_request_bytes
                .min(MAX_PEAK_REQUEST_BYTES),
        )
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

            let budget = self.clamped_budget();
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

            let budget = self.clamped_budget();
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
                let threshold = optional_threshold_param(params)?;
                let ignore_aa = params
                    .get("ignoreAa")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let include_diff_image = params
                    .get("includeDiffImage")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let DiffPixelInputs {
                    artifact,
                    rgba_a,
                    rgba_b,
                } = self.render_and_load_diff_rgba(file, target, node_id, scale, &budget)?;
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
            extra_blocks.push(encode_mcp_png_block(
                diff_png,
                self.config.limits.max_mcp_response_bytes,
                "retry with `includeDiffImage: false`, lower `scale`, or narrower `nodeId`",
            )?);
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
        let structured = json!({
            "mode": "diff_pixels",
            "file": file,
            "target": target,
            "nodeId": node_id,
            "compiled_fig_path": artifact_path_json(&artifact),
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
        let threshold = match optional_threshold_param(params) {
            Ok(t) => t,
            Err(err) => {
                self.tx.check_read_only_clean()?;
                return Err(err);
            }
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
        let image_block = encode_mcp_png_block(
            &rendered.output.png_bytes,
            self.config.limits.max_mcp_response_bytes,
            "lower `scale`, set a smaller `maxEdge`, or target a narrower `nodeId`",
        )?;
        let summary = format!(
            "Screenshot of `{}` ({}x{}, scale {:.2}, fig sha256 {}, cache_hit={})",
            node_id.unwrap_or(file),
            rendered.output.image.width,
            rendered.output.image.height,
            rendered.output.scale_applied,
            rendered.artifact.sha256,
            rendered.artifact.cache_hit,
        );
        let structured = json!({
            "file": file,
            "nodeId": node_id,
            "compiled_fig_path": artifact_path_json(&rendered.artifact),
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
            vec![image_block],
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

fn artifact_path_json(artifact: &CompiledFigArtifact) -> Value {
    if artifact.path.is_empty() {
        Value::Null
    } else {
        json!(artifact.path)
    }
}

fn optional_threshold_param(params: &Value) -> DesignResult<f32> {
    match params.get("threshold") {
        None | Some(Value::Null) => Ok(0.1),
        Some(v) => match v.as_f64().map(|n| n as f32) {
            Some(t) if t.is_finite() && (0.0..=1.0).contains(&t) => Ok(t),
            _ => Err(DesignError::InvalidParams(
                "parameter `threshold` must be within 0.0..=1.0".to_owned(),
            )),
        },
    }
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
