use std::collections::BTreeMap;

use crate::codegen::{get_code_connect_map, get_design_context_mcp};
use crate::error::{DesignError, DesignResult};
use crate::ir::{
    BlurLook, CodeConnectEntry, CompiledFigArtifact, DiffOptions, FigmaRounding, McpDiffBounds,
    McpLintReport, McpMatrixSweepCell, McpMetadataContent, McpOverlapAnalysis,
    McpScreenshotContent, McpStructuredContent, McpToolResult, McpVerifyDiffDesignContent,
    McpVerifyDiffPixelsContent, McpVerifyLintContent, McpVerifyLintMatrixContent,
    McpVerifyOverlapsContent, McpVerifyOverlapsMatrixContent, ParseMode, RenderBackend,
    ThemeOverlay, VerifyDesignParams, ViewportSpec, summarize_diagnostics,
};
use crate::limits::RequestMemoryBudget;
use crate::lint::rules::detect_overlaps_scoped_with_limits;
use crate::lint::{LintConfig, LintPreset, LintReport, OverlapAnalysis, lint_view};
use crate::raster::{DiffBounds, diff_rgba_with_bounds_precharged};
use crate::scene::emit_metadata_xml_with_limits;
use crate::traits::DesignService;
use crate::variables::resolve::get_variable_defs_mcp_with_limits;

use super::filter::{
    collect_overlap_scope_occurrence_ids, collect_subtree_filter_keys, encode_mcp_png_block,
    filter_lint_report, parse_lint_preset, parse_mode_string_for_doc, parse_viewport_size_str,
    resolve_metadata_root_id, validate_render_request,
};
use super::{
    DesignEngine, DiffPixelInputs, ListCacheMode, MatrixSweepCell, MatrixSweepOptions,
    RenderRequest,
};

const DEFAULT_PIXEL_DIFF_THRESHOLD: f32 = 0.1;

impl DesignEngine {
    #[allow(clippy::too_many_arguments)]
    fn verify_lint(
        &self,
        file: &str,
        node_id: Option<&str>,
        preset: Option<&str>,
        theme_mode: Option<&str>,
        all_modes: bool,
        all_viewports: bool,
        max_matrix: Option<usize>,
    ) -> DesignResult<McpToolResult> {
        self.tx.with_read_lock(|| {
            let preset = match preset {
                Some(raw) => parse_lint_preset(raw)?,
                None => LintPreset::All,
            };
            let peek = self.peek_manifest_under_fence()?;
            let effective_budget =
                RequestMemoryBudget::new(peek.effective_limits.max_peak_request_bytes);
            let mut lint_config = LintConfig::for_preset(preset);
            lint_config.max_overlap_checks = peek.effective_limits.max_overlap_checks;
            lint_config.max_overlap_reports = peek.effective_limits.max_overlap_reports;

            let linked = self.load_and_link_with_peeked(
                file,
                ParseMode::LosslessImport,
                Some(&effective_budget),
                &peek,
            )?;
            let lint_config = lint_config
                .with_manifest_spacing_grid(linked.graph.manifest.manifest.rules.spacing_grid)?;
            let overlay = match theme_mode {
                Some(raw) => Some(ThemeOverlay {
                    active_modes: parse_mode_string_for_doc(&linked.document, raw)?,
                    token_overrides: BTreeMap::new(),
                    theme_file: None,
                }),
                None => None,
            };
            let (eff_overlay, theme_sha256) = self.resolve_effective_overlay_with_limits(
                &linked.document,
                overlay.as_ref(),
                &peek.effective_limits,
            )?;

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
                let mut report = self.sweep_matrix_for_linked_with_limits(
                    &linked,
                    eff_overlay.as_ref(),
                    theme_sha256.as_deref(),
                    &sweep_opts,
                    None,
                    &effective_budget,
                    &peek.effective_limits,
                )?;
                if let Some(target_raw) = node_id {
                    let resolved_base = self.resolve_linked_view_with_limits(
                        &linked.document,
                        None,
                        None,
                        &peek.effective_limits,
                    )?;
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
                let structured =
                    McpStructuredContent::VerifyLintMatrix(McpVerifyLintMatrixContent {
                        mode: "lint".to_owned(),
                        file: file.to_owned(),
                        node_id: node_id.map(str::to_owned),
                        total_combinations: report.total_combinations,
                        max_matrix: report.max_matrix,
                        error_count: total_errors,
                        warning_count: total_warnings,
                        info_count: total_info,
                        passed: total_errors == 0,
                        cells: report.cells.into_iter().map(matrix_cell_to_mcp).collect(),
                    });
                return Ok(McpToolResult::ok(summary, structured)
                    .with_response_limit_bytes(peek.effective_limits.max_mcp_response_bytes));
            }

            let resolved = self.resolve_linked_view_with_limits(
                &linked.document,
                eff_overlay.as_ref(),
                None,
                &peek.effective_limits,
            )?;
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
            let structured = McpStructuredContent::VerifyLint(McpVerifyLintContent {
                mode: "lint".to_owned(),
                file: file.to_owned(),
                node_id: node_id.map(str::to_owned),
                passed: lint.error_count == 0,
                error_count: lint.error_count,
                warning_count: lint.warning_count,
                info_count: lint.info_count,
                issues: lint.issues,
                overlaps: overlap_analysis_to_mcp(lint.overlaps),
            });
            Ok(McpToolResult::ok(summary, structured)
                .with_response_limit_bytes(peek.effective_limits.max_mcp_response_bytes))
        })
    }

    fn verify_overlaps(
        &self,
        file: &str,
        node_id: Option<&str>,
        size: Option<&str>,
        all_viewports: bool,
        max_matrix: Option<usize>,
    ) -> DesignResult<McpToolResult> {
        self.tx.with_read_lock(|| {
            let size_vp = match size {
                Some(raw) => Some(parse_viewport_size_str(raw)?),
                None => None,
            };
            let peek = self.peek_manifest_under_fence()?;
            let effective_budget =
                RequestMemoryBudget::new(peek.effective_limits.max_peak_request_bytes);
            let linked = self.load_and_link_with_peeked(
                file,
                ParseMode::LosslessImport,
                Some(&effective_budget),
                &peek,
            )?;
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
                let report = self.sweep_matrix_for_linked_with_limits(
                    &linked,
                    None,
                    None,
                    &sweep_opts,
                    node_id,
                    &effective_budget,
                    &peek.effective_limits,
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
                let structured =
                    McpStructuredContent::VerifyOverlapsMatrix(McpVerifyOverlapsMatrixContent {
                        mode: "overlaps".to_owned(),
                        file: file.to_owned(),
                        node_id: node_id.map(str::to_owned),
                        total_combinations: report.total_combinations,
                        max_matrix: report.max_matrix,
                        overlap_count: total_overlaps,
                        truncated: any_truncated,
                        passed: total_overlaps == 0 && !any_truncated,
                        cells: report.cells.into_iter().map(matrix_cell_to_mcp).collect(),
                    });
                return Ok(McpToolResult::ok(summary, structured)
                    .with_response_limit_bytes(peek.effective_limits.max_mcp_response_bytes));
            }

            let resolved = self.resolve_linked_view_with_limits(
                &linked.document,
                None,
                size_vp.as_ref(),
                &peek.effective_limits,
            )?;
            let scope_keys = match node_id {
                Some(target_raw) => Some(collect_overlap_scope_occurrence_ids(
                    &linked.document,
                    &resolved,
                    target_raw,
                )?),
                None => None,
            };
            let overlap_cfg = LintConfig {
                max_overlap_checks: peek.effective_limits.max_overlap_checks,
                max_overlap_reports: peek.effective_limits.max_overlap_reports,
                ..LintConfig::default()
            };
            let overlaps = detect_overlaps_scoped_with_limits(
                &linked.document,
                &resolved,
                &overlap_cfg,
                scope_keys.as_ref(),
                &peek.effective_limits,
            );
            let summary = format!(
                "Overlaps in `{file}`: {} overlap(s) ({} checks, truncated={})",
                overlaps.reports.len(),
                overlaps.checks_performed,
                overlaps.truncated
            );
            let structured = McpStructuredContent::VerifyOverlaps(McpVerifyOverlapsContent {
                mode: "overlaps".to_owned(),
                file: file.to_owned(),
                node_id: node_id.map(str::to_owned),
                passed: overlaps.reports.is_empty() && !overlaps.truncated,
                overlap_count: overlaps.reports.len(),
                checks_performed: overlaps.checks_performed,
                truncated: overlaps.truncated,
                reports: overlaps.reports,
            });
            Ok(McpToolResult::ok(summary, structured)
                .with_response_limit_bytes(peek.effective_limits.max_mcp_response_bytes))
        })
    }

    // Read-only MCP contract (`persist_cache: false`): cold compiles stay strictly in memory.
    #[allow(clippy::too_many_arguments)]
    fn verify_diff_pixels(
        &self,
        file: &str,
        target: &str,
        node_id: Option<&str>,
        scale: Option<f32>,
        threshold: Option<f32>,
        ignore_aa: bool,
        include_diff_image: bool,
    ) -> DesignResult<McpToolResult> {
        let (threshold, inputs) = self.tx.with_read_lock(|| {
            if target.trim().is_empty() {
                return Err(DesignError::InvalidParams(
                    "verify_design mode `diff_pixels` requires parameter `target`".to_owned(),
                ));
            }
            let scale = validate_scale(scale)?;
            let threshold = validate_threshold(threshold)?;
            let inputs = self.render_and_load_diff_rgba(file, target, node_id, scale)?;
            Ok((threshold, inputs))
        })?;
        let DiffPixelInputs {
            artifact,
            rgba_a,
            rgba_b,
            diagnostics,
            effective_limits,
            effective_budget,
        } = inputs;

        let diff_opts = DiffOptions {
            threshold,
            ignore_aa,
            include_diff_image,
        };
        let (mut report, bounds) = diff_rgba_with_bounds_precharged(
            &rgba_a,
            &rgba_b,
            true,
            true,
            diff_opts,
            &effective_budget,
        )?;
        report.normalize();

        let mut extra_blocks = Vec::new();
        if include_diff_image && let Some(ref diff_png) = report.diff_png {
            extra_blocks.push(encode_mcp_png_block(
                diff_png,
                effective_limits.max_mcp_response_bytes,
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
        let structured = McpStructuredContent::VerifyDiffPixels(McpVerifyDiffPixelsContent {
            mode: "diff_pixels".to_owned(),
            file: file.to_owned(),
            target: target.to_owned(),
            node_id: node_id.map(str::to_owned),
            compiled_fig_path: artifact_path_option(&artifact),
            compiled_fig_in_memory: artifact.path.is_empty(),
            compiled_fig_sha256: artifact.sha256,
            cache_hit: artifact.cache_hit,
            width: report.width,
            height: report.height,
            total_pixels: report.total_pixels,
            changed_pixels: report.changed_pixels,
            diff_pct: report.diff_pct,
            ssim: report.ssim,
            diff_bounds: bounds.map(diff_bounds_to_mcp),
            diagnostics: summarize_diagnostics(&diagnostics),
        });
        Ok(
            McpToolResult::ok_with_blocks(summary, extra_blocks, structured)
                .with_response_limit_bytes(effective_limits.max_mcp_response_bytes),
        )
    }

    fn verify_diff_design(
        &self,
        file: &str,
        base: &str,
        node_id: Option<&str>,
        visual: bool,
        threshold: Option<f32>,
        ignore_aa: bool,
    ) -> DesignResult<McpToolResult> {
        if base.trim().is_empty() {
            self.tx.check_read_only_clean()?;
            return Err(DesignError::InvalidParams(
                "verify_design mode `diff_design` requires parameter `base`".to_owned(),
            ));
        }
        let threshold = match validate_threshold(threshold) {
            Ok(t) => t,
            Err(err) => {
                self.tx.check_read_only_clean()?;
                return Err(err);
            }
        };

        let (result, effective_limits) = self.diff_with_effective_limits(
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
        let structured = McpStructuredContent::VerifyDiffDesign(McpVerifyDiffDesignContent {
            mode: "diff_design".to_owned(),
            base: base.to_owned(),
            head: file.to_owned(),
            node_id: node_id.map(str::to_owned),
            semantic: result.semantic,
            visual: result.visual,
            diagnostics: summarize_diagnostics(&result.diagnostics),
        });
        Ok(McpToolResult::ok(summary, structured)
            .with_response_limit_bytes(effective_limits.max_mcp_response_bytes))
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
        let (linked, effective_limits) = self.tx.with_read_lock(|| {
            let peek = self.peek_manifest_under_fence()?;
            let effective_budget =
                RequestMemoryBudget::new(peek.effective_limits.max_peak_request_bytes);
            let linked = self.load_and_link_with_peeked(
                file,
                ParseMode::LosslessImport,
                Some(&effective_budget),
                &peek,
            )?;
            Ok((linked, peek.effective_limits))
        })?;
        let resolved =
            self.resolve_linked_view_with_limits(&linked.document, None, None, &effective_limits)?;
        let root_node = match node_id {
            Some(raw) => Some(resolve_metadata_root_id(&linked.document, &resolved, raw)?),
            None => None,
        };
        let xml = emit_metadata_xml_with_limits(
            &linked.document,
            &resolved.layout,
            root_node.as_ref(),
            max_depth,
            &effective_limits,
        )?;
        let structured = McpStructuredContent::Metadata(McpMetadataContent {
            xml: xml.clone(),
            file: file.to_owned(),
            node_id: node_id.map(str::to_owned),
        });
        Ok(McpToolResult::ok(xml, structured)
            .with_response_limit_bytes(effective_limits.max_mcp_response_bytes))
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
        let (linked, eff_overlay, effective_limits) = self.tx.with_read_lock(|| {
            let peek = self.peek_manifest_under_fence()?;
            let effective_budget =
                RequestMemoryBudget::new(peek.effective_limits.max_peak_request_bytes);
            let linked = self.load_and_link_with_peeked(
                file,
                ParseMode::LosslessImport,
                Some(&effective_budget),
                &peek,
            )?;
            let (eff_overlay, _) = self.resolve_effective_overlay_with_limits(
                &linked.document,
                overlay,
                &peek.effective_limits,
            )?;
            Ok((linked, eff_overlay, peek.effective_limits))
        })?;
        let resolved = self.resolve_linked_view_with_limits(
            &linked.document,
            eff_overlay.as_ref(),
            viewport,
            &effective_limits,
        )?;
        get_design_context_mcp(
            &linked.document,
            &resolved,
            node_id,
            client_frameworks,
            client_languages,
        )
        .map(|res| res.with_response_limit_bytes(effective_limits.max_mcp_response_bytes))
    }

    fn get_variable_defs(
        &self,
        file: &str,
        node_id: Option<&str>,
        overlay: Option<&ThemeOverlay>,
        format: Option<&str>,
    ) -> DesignResult<McpToolResult> {
        let (linked, eff_overlay, effective_limits) = self.tx.with_read_lock(|| {
            let peek = self.peek_manifest_under_fence()?;
            let effective_budget =
                RequestMemoryBudget::new(peek.effective_limits.max_peak_request_bytes);
            let linked = self.load_and_link_with_peeked(
                file,
                ParseMode::LosslessImport,
                Some(&effective_budget),
                &peek,
            )?;
            let (eff_overlay, _) = self.resolve_effective_overlay_with_limits(
                &linked.document,
                overlay,
                &peek.effective_limits,
            )?;
            Ok((linked, eff_overlay, peek.effective_limits))
        })?;
        get_variable_defs_mcp_with_limits(
            &linked.document,
            node_id,
            eff_overlay.as_ref(),
            format,
            &effective_limits,
        )
        .map(|res| res.with_response_limit_bytes(effective_limits.max_mcp_response_bytes))
    }

    // Read-only MCP contract (`persist_cache: false`): cold compiles stay strictly in memory.
    fn get_screenshot(
        &self,
        file: &str,
        node_id: Option<&str>,
        scale: Option<f32>,
        max_edge: Option<u32>,
        overlay: Option<&ThemeOverlay>,
        viewport: Option<&ViewportSpec>,
        look: BlurLook,
    ) -> DesignResult<McpToolResult> {
        let req = RenderRequest {
            overlay: overlay.cloned(),
            viewport: viewport.cloned(),
            scale: scale.unwrap_or(1.0),
            max_edge,
            background: None,
            backend: RenderBackend::Cpu,
            rounding: FigmaRounding::DEFAULT,
            look,
            list_cache: ListCacheMode::Off,
            emoji: None,
        };
        let (compiled, effective_limits, effective_budget) = self.tx.with_read_lock(|| {
            let peek = self.peek_manifest_under_fence()?;
            let effective_budget =
                RequestMemoryBudget::new(peek.effective_limits.max_peak_request_bytes);
            validate_render_request(&req)?;
            let compiled = self.compile_fig_bytes_with_peeked(
                file,
                req.overlay.as_ref(),
                req.viewport.as_ref(),
                &effective_budget,
                &peek,
                false,
            )?;
            Ok((compiled, peek.effective_limits, effective_budget))
        })?;
        let rendered = self.render_from_compiled_fig_payload_with_limits(
            compiled,
            node_id,
            &req,
            &effective_budget,
            &effective_limits,
        )?;
        let image_block = encode_mcp_png_block(
            &rendered.output.png_bytes,
            effective_limits.max_mcp_response_bytes,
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
        let structured = McpStructuredContent::Screenshot(McpScreenshotContent {
            file: file.to_owned(),
            node_id: node_id.map(str::to_owned),
            compiled_fig_path: artifact_path_option(&rendered.artifact),
            compiled_fig_in_memory: rendered.artifact.path.is_empty(),
            compiled_fig_sha256: rendered.artifact.sha256,
            png_sha256: rendered.output.png_sha256,
            width: rendered.output.image.width,
            height: rendered.output.image.height,
            scale_applied: rendered.output.scale_applied,
            cache_hit: rendered.artifact.cache_hit,
            blur_kernel: look.changed().map(|look| look.kernel),
            dither: look.changed().map(|look| look.dither),
            diagnostics: summarize_diagnostics(&rendered.output.diagnostics),
        });
        Ok(
            McpToolResult::ok_with_blocks(summary, vec![image_block], structured)
                .with_response_limit_bytes(effective_limits.max_mcp_response_bytes),
        )
    }

    fn get_code_connect_map(
        &self,
        file: &str,
        node_ids: Option<&[String]>,
    ) -> DesignResult<BTreeMap<String, CodeConnectEntry>> {
        self.get_code_connect_map_with_limit(file, node_ids)
            .map(|(map, _)| map)
    }

    fn get_code_connect_map_with_limit(
        &self,
        file: &str,
        node_ids: Option<&[String]>,
    ) -> DesignResult<(BTreeMap<String, CodeConnectEntry>, Option<usize>)> {
        let (linked, max_response_bytes) = self.tx.with_read_lock(|| {
            let peek = self.peek_manifest_under_fence()?;
            let effective_budget =
                RequestMemoryBudget::new(peek.effective_limits.max_peak_request_bytes);
            let linked = self.load_and_link_with_peeked(
                file,
                ParseMode::LosslessImport,
                Some(&effective_budget),
                &peek,
            )?;
            Ok((linked, peek.effective_limits.max_mcp_response_bytes))
        })?;
        let map = get_code_connect_map(&linked.document, node_ids)?;
        Ok((map, Some(max_response_bytes)))
    }

    fn effective_mcp_response_limit_bytes(&self) -> Option<usize> {
        self.tx
            .with_read_lock(|| {
                let peek = self.peek_manifest_under_fence()?;
                Ok(peek.effective_limits.max_mcp_response_bytes)
            })
            .ok()
            .or(Some(self.config.limits.max_mcp_response_bytes))
    }

    fn verify_design(
        &self,
        file: &str,
        params: &VerifyDesignParams,
    ) -> DesignResult<McpToolResult> {
        match params {
            VerifyDesignParams::Lint {
                node_id,
                preset,
                theme_mode,
                all_modes,
                all_viewports,
                max_matrix,
            } => self.verify_lint(
                file,
                node_id.as_deref(),
                preset.as_deref(),
                theme_mode.as_deref(),
                *all_modes,
                *all_viewports,
                *max_matrix,
            ),
            VerifyDesignParams::Overlaps {
                node_id,
                size,
                all_viewports,
                max_matrix,
            } => self.verify_overlaps(
                file,
                node_id.as_deref(),
                size.as_deref(),
                *all_viewports,
                *max_matrix,
            ),
            VerifyDesignParams::DiffPixels {
                target,
                node_id,
                scale,
                threshold,
                ignore_aa,
                include_diff_image,
            } => self.verify_diff_pixels(
                file,
                target,
                node_id.as_deref(),
                *scale,
                *threshold,
                *ignore_aa,
                *include_diff_image,
            ),
            VerifyDesignParams::DiffDesign {
                base,
                node_id,
                visual,
                threshold,
                ignore_aa,
            } => self.verify_diff_design(
                file,
                base,
                node_id.as_deref(),
                *visual,
                *threshold,
                *ignore_aa,
            ),
        }
    }
}

fn overlap_analysis_to_mcp(overlaps: OverlapAnalysis) -> McpOverlapAnalysis {
    McpOverlapAnalysis {
        reports: overlaps.reports,
        checks_performed: overlaps.checks_performed,
        truncated: overlaps.truncated,
    }
}

fn lint_report_to_mcp(lint: LintReport) -> McpLintReport {
    McpLintReport {
        issues: lint.issues,
        overlaps: overlap_analysis_to_mcp(lint.overlaps),
        error_count: lint.error_count,
        warning_count: lint.warning_count,
        info_count: lint.info_count,
    }
}

fn matrix_cell_to_mcp(cell: MatrixSweepCell) -> McpMatrixSweepCell {
    McpMatrixSweepCell {
        active_modes: cell.active_modes,
        viewport: cell.viewport,
        artifact: cell.artifact,
        lint: cell.lint.map(lint_report_to_mcp),
        overlaps: cell.overlaps.map(overlap_analysis_to_mcp),
    }
}

fn diff_bounds_to_mcp(bounds: DiffBounds) -> McpDiffBounds {
    McpDiffBounds {
        min_x: bounds.min_x,
        min_y: bounds.min_y,
        max_x: bounds.max_x,
        max_y: bounds.max_y,
    }
}

fn artifact_path_option(artifact: &CompiledFigArtifact) -> Option<String> {
    if artifact.path.is_empty() {
        None
    } else {
        Some(artifact.path.clone())
    }
}

fn validate_threshold(threshold: Option<f32>) -> DesignResult<f32> {
    match threshold {
        None => Ok(DEFAULT_PIXEL_DIFF_THRESHOLD),
        Some(t) if t.is_finite() && (0.0..=1.0).contains(&t) => Ok(t),
        Some(_) => Err(DesignError::InvalidParams(
            "parameter `threshold` must be within 0.0..=1.0".to_owned(),
        )),
    }
}

fn validate_scale(scale: Option<f32>) -> DesignResult<f32> {
    match scale {
        None => Ok(1.0),
        Some(s) if s.is_finite() && s > 0.0 => Ok(s),
        Some(_) => Err(DesignError::InvalidParams(
            "parameter `scale` must be a finite number > 0".to_owned(),
        )),
    }
}
