use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

use crate::error::{DesignError, DesignResult};
use crate::ir::{BlurLook, FigmaRounding, ParityReport};
use crate::parity::manifest::SSIM_CHECK_DISABLED;
use crate::parity::runner::ParityEngine;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParityTargetResult {
    pub target_name: String,
    pub source: String,
    pub passed: bool,
    pub max_diff_pct: f64,
    pub color_threshold: f32,
    pub min_ssim: f64,
    pub ignore_aa: bool,
    pub scale: f32,
    pub report: ParityReport,
    #[serde(default)]
    pub failure_reasons: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParitySuiteReport {
    pub engine: ParityEngine,
    #[serde(default)]
    pub rounding: FigmaRounding,
    /// A look that Figma does not have, whose numbers are therefore no measure of parity; absent for Figma's own.
    #[serde(flatten)]
    pub look: Option<BlurLook>,
    pub manifest_path: Option<String>,
    pub total_targets: usize,
    pub passed_count: usize,
    pub failed_count: usize,
    pub passed: bool,
    pub results: Vec<ParityTargetResult>,
}

impl ParitySuiteReport {
    pub fn ensure_passed(&self) -> DesignResult<()> {
        if self.total_targets == 0 {
            return Err(DesignError::Validation(
                "parity suite executed zero targets".to_owned(),
            ));
        }
        if !self.passed || self.failed_count > 0 {
            let failed_names: Vec<&str> = self
                .results
                .iter()
                .filter(|r| !r.passed)
                .map(|r| r.target_name.as_str())
                .collect();
            return Err(DesignError::Validation(format!(
                "parity suite failed ({}/{} failed: {})",
                self.failed_count,
                self.total_targets,
                failed_names.join(", ")
            )));
        }
        Ok(())
    }

    pub fn exit_code(&self) -> i32 {
        if self.passed { 0 } else { 1 }
    }

    pub fn to_json(&self) -> DesignResult<String> {
        serde_json::to_string(self).map_err(|err| {
            DesignError::Internal(format!("failed to serialize parity report: {err}"))
        })
    }

    pub fn to_json_pretty(&self) -> DesignResult<String> {
        serde_json::to_string_pretty(self).map_err(|err| {
            DesignError::Internal(format!("failed to serialize parity report: {err}"))
        })
    }

    pub fn format_table(&self) -> String {
        let headers = [
            "TARGET", "SIZE", "DIFF %", "MAX %", "SSIM", "MIN SSIM", "STATUS", "DETAILS",
        ];
        let mut widths = headers.map(str::len);
        let mut rows = Vec::with_capacity(self.results.len());

        for result in &self.results {
            let (size, diff_pct, ssim) = match &result.report.diff {
                Some(diff) => (
                    format!("{}x{}", diff.width, diff.height),
                    format!("{:.3}%", diff.diff_pct),
                    format!("{:.4}", diff.ssim),
                ),
                None => ("-".to_owned(), "-".to_owned(), "-".to_owned()),
            };
            let max_pct = format!("{:.3}%", result.max_diff_pct);
            let min_ssim = if result.min_ssim <= SSIM_CHECK_DISABLED {
                "off".to_owned()
            } else {
                format!("{:.4}", result.min_ssim)
            };
            let status = if result.passed { "PASS" } else { "FAIL" }.to_owned();
            let details = if result.failure_reasons.is_empty() {
                "-".to_owned()
            } else {
                result.failure_reasons.join("; ")
            };
            let row = [
                result.target_name.clone(),
                size,
                diff_pct,
                max_pct,
                ssim,
                min_ssim,
                status,
                details,
            ];
            for (width, cell) in widths.iter_mut().zip(&row) {
                *width = (*width).max(cell.len());
            }
            rows.push(row);
        }

        let mut out = String::new();
        let format_row = |buf: &mut String, cols: &[&str; 8]| {
            for (idx, (col, width)) in cols.iter().zip(widths.iter()).enumerate() {
                if idx > 0 {
                    buf.push_str(" | ");
                }
                let _ = write!(buf, "{col:<width$}");
            }
            buf.push('\n');
        };

        format_row(&mut out, &headers);
        for (idx, width) in widths.iter().enumerate() {
            if idx > 0 {
                out.push_str("-+-");
            }
            for _ in 0..*width {
                out.push('-');
            }
        }
        out.push('\n');

        for row in &rows {
            let refs = [
                row[0].as_str(),
                row[1].as_str(),
                row[2].as_str(),
                row[3].as_str(),
                row[4].as_str(),
                row[5].as_str(),
                row[6].as_str(),
                row[7].as_str(),
            ];
            format_row(&mut out, &refs);
        }

        let overall = if self.passed { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "Summary: engine={} passed={}/{} failed={} status={overall} rounding={}",
            self.engine, self.passed_count, self.total_targets, self.failed_count, self.rounding
        );
        if let Some(BlurLook { kernel, dither }) = self.look {
            let dither = if dither { "on" } else { "off" };
            let _ = write!(
                out,
                " blur-kernel={kernel} dither={dither} (NOT A PARITY RESULT: this look does not match Figma's pixels)"
            );
        }
        out
    }
}
