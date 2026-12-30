use std::collections::BTreeMap;

use akort_design::engine::inspect::InspectReport;
use akort_design::engine::{CommitReport, DesignDiffResult, ListCacheStatus, WatchTickResult};
use akort_design::error::{DesignError, DesignResult};
use akort_design::ir::{
    BlurLook, CapabilityDiagnostic, CompiledFigArtifact, LintFixPlan, LintIssue,
    ResolvedRenderBackend, ViewportSpec, extend_diagnostics_dedup, summarize_diagnostics,
};
use akort_design::lint::LintReport;
use serde::Serialize;

use crate::args::CliErrorDetail;

#[derive(Serialize)]
pub(super) struct CheckJsonOutput<'a> {
    pub(super) passed: bool,
    pub(super) file: &'a str,
    pub(super) validation_issues: &'a [LintIssue],
    pub(super) lint: &'a LintReport,
}

#[derive(Serialize)]
pub(super) struct BuildJsonOutput<'a> {
    pub(super) file: &'a str,
    pub(super) path: &'a str,
    pub(super) sha256: &'a str,
    pub(super) bytes_len: usize,
    pub(super) cache_hit: bool,
    pub(super) out: Option<&'a str>,
    pub(super) diagnostics: &'a [CapabilityDiagnostic],
}

#[derive(Serialize)]
pub(super) struct ExtractJsonOutput<'a> {
    pub(super) node_id: &'a str,
    pub(super) to: &'a str,
    pub(super) component: &'a str,
    pub(super) commit: &'a CommitReport,
}

#[derive(Serialize)]
pub(super) struct TokensFileJsonOutput<'a> {
    pub(super) file: &'a str,
    pub(super) format: &'a str,
    pub(super) out: &'a str,
    pub(super) bytes_len: usize,
}

#[derive(Serialize)]
pub(super) struct TokensInlineJsonOutput<'a> {
    pub(super) file: &'a str,
    pub(super) format: &'a str,
    pub(super) output: &'a str,
}

#[derive(Serialize)]
pub(super) struct FmtCheckJsonOutput<'a> {
    pub(super) checked: usize,
    pub(super) passed: bool,
    pub(super) unformatted: &'a [String],
}

#[derive(Serialize)]
pub(super) struct FmtWriteJsonOutput<'a> {
    pub(super) formatted_files: Vec<&'a str>,
    pub(super) commit: Option<&'a CommitReport>,
}

#[derive(Serialize)]
pub(super) struct LintFixJsonOutput<'a> {
    pub(super) file: &'a str,
    pub(super) ops_count: usize,
    pub(super) plan: &'a LintFixPlan,
    pub(super) commit: Option<&'a CommitReport>,
}

#[derive(Serialize)]
pub(super) struct RenderMatrixCellOutput {
    pub(super) active_modes: BTreeMap<String, String>,
    pub(super) viewport: Option<ViewportSpec>,
    pub(super) result: RenderOneOutput,
}

#[derive(Serialize)]
pub(super) struct RenderMatrixJsonOutput<'a> {
    pub(super) file: &'a str,
    pub(super) format: &'a str,
    pub(super) total_combinations: usize,
    pub(super) cells: &'a [RenderMatrixCellOutput],
}

#[derive(Serialize)]
pub(super) struct RenderSvgFileOutput {
    pub(super) file: String,
    pub(super) format: &'static str,
    pub(super) out: String,
    pub(super) bytes_len: usize,
    pub(super) diagnostics: Vec<CapabilityDiagnostic>,
}

#[derive(Serialize)]
pub(super) struct RenderSvgInlineOutput {
    pub(super) file: String,
    pub(super) format: &'static str,
    pub(super) svg: String,
    pub(super) diagnostics: Vec<CapabilityDiagnostic>,
}

fn is_false(v: &bool) -> bool {
    !*v
}

#[derive(Serialize)]
pub(super) struct DiffJsonOutput<'a> {
    #[serde(flatten)]
    pub(super) diff: &'a DesignDiffResult,
    #[serde(flatten)]
    pub(super) look: Option<BlurLook>,
}

#[derive(Serialize)]
pub(super) struct RenderPngOutput {
    pub(super) file: String,
    pub(super) format: &'static str,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) scale_applied: f32,
    pub(super) png_sha256: String,
    pub(super) compiled_fig_path: String,
    pub(super) compiled_fig_sha256: String,
    pub(super) cache_hit: bool,
    pub(super) list_cache: ListCacheStatus,
    #[serde(skip_serializing_if = "is_false")]
    pub(super) direct: bool,
    pub(super) backend_used: ResolvedRenderBackend,
    #[serde(flatten)]
    pub(super) look: Option<BlurLook>,
    pub(super) out: Option<String>,
    pub(super) diagnostics: Vec<CapabilityDiagnostic>,
}

/// Exactly one of `result` and `error` is set.
#[derive(Serialize)]
pub(super) struct RenderBatchNodeOutput<'a> {
    pub(super) node_id: &'a str,
    pub(super) result: Option<RenderPngOutput>,
    pub(super) error: Option<CliErrorDetail>,
}

#[derive(Serialize)]
pub(super) struct RenderBatchJsonOutput<'a> {
    pub(super) file: &'a str,
    pub(super) format: &'static str,
    pub(super) rendered: usize,
    pub(super) failed: usize,
    pub(super) nodes: &'a [RenderBatchNodeOutput<'a>],
}

#[derive(Serialize)]
#[serde(untagged)]
pub(super) enum RenderOneOutput {
    SvgFile(RenderSvgFileOutput),
    SvgInline(RenderSvgInlineOutput),
    Png(RenderPngOutput),
}

impl RenderOneOutput {
    pub(super) fn inline_svg(&self) -> Option<&str> {
        match self {
            Self::SvgInline(out) => Some(&out.svg),
            Self::SvgFile(_) | Self::Png(_) => None,
        }
    }

    fn diagnostics_mut(&mut self) -> &mut Vec<CapabilityDiagnostic> {
        match self {
            Self::SvgFile(out) => &mut out.diagnostics,
            Self::SvgInline(out) => &mut out.diagnostics,
            Self::Png(out) => &mut out.diagnostics,
        }
    }

    /// Prints the warnings and leaves their short form for the summary.
    pub(super) fn report_diagnostics(&mut self) {
        let diagnostics = self.diagnostics_mut();
        *diagnostics = emit_diagnostics_stderr(diagnostics);
    }

    pub(super) fn summary_json(&self) -> DesignResult<String> {
        serde_json::to_string(self).map_err(|err| {
            DesignError::Internal(format!("failed to serialize render summary: {err}"))
        })
    }
}

/// Prints the warnings in their short form and returns it for summaries in text output.
pub(super) fn emit_diagnostics_stderr(
    diagnostics: &[CapabilityDiagnostic],
) -> Vec<CapabilityDiagnostic> {
    emit_diagnostics_of("", diagnostics)
}

/// [`emit_diagnostics_stderr`] with `source` before every line.
pub(super) fn emit_diagnostics_of(
    source: &str,
    diagnostics: &[CapabilityDiagnostic],
) -> Vec<CapabilityDiagnostic> {
    let mut unique = Vec::new();
    extend_diagnostics_dedup(&mut unique, diagnostics.iter().cloned());
    let short = summarize_diagnostics(&unique);
    for d in &short {
        if d.code == "DisplayListCacheStale" {
            match d.node_id.as_deref() {
                Some(node_id) => {
                    let display_id = akort_design::ir::scoped_id::human_node_id(node_id);
                    eprintln!("{source}note: [{}] ({display_id}): {}", d.code, d.message);
                }
                None => eprintln!("{source}note: [{}]: {}", d.code, d.message),
            }
        } else {
            match d.node_id.as_deref() {
                Some(node_id) => {
                    let display_id = akort_design::ir::scoped_id::human_node_id(node_id);
                    eprintln!("{source}warning[{}] ({display_id}): {}", d.code, d.message);
                }
                None => eprintln!("{source}warning[{}]: {}", d.code, d.message),
            }
        }
    }
    if short.len() < unique.len() {
        eprintln!(
            "{source}note: {} warnings are grouped; --json lists each",
            unique.len()
        );
    }
    short
}

#[derive(Serialize)]
pub(super) struct WatchOnceJsonOutput<'a> {
    pub(super) file: &'a str,
    pub(super) initial: &'a CompiledFigArtifact,
    pub(super) tick: &'a WatchTickResult,
}

#[derive(Serialize)]
pub(super) struct WatchRecompiledJsonOutput<'a> {
    pub(super) event: &'static str,
    pub(super) tick: &'a WatchTickResult,
}

#[derive(Serialize)]
pub(super) struct InspectFilesJson {
    pub(super) context: String,
    pub(super) elements: Vec<Option<String>>,
}

#[derive(Serialize)]
pub(super) struct InspectJsonOutput<'a> {
    #[serde(flatten)]
    pub(super) report: &'a InspectReport,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) files: Option<InspectFilesJson>,
}
