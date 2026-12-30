//! Static design linting, overlap analysis, WCAG contrast checks, and autofix planning.
//!
//! Runs rule checks and duplicate-subtree detection via [`lint_view`] using [`LintConfig`] and
//! [`LintPreset`], returning a deterministically sorted [`LintReport`]. Also exposes standalone
//! overlap detection ([`detect_overlaps`], [`detect_overlaps_scoped`]), WCAG contrast helpers
//! ([`contrast_ratio`], [`required_contrast_ratio`]), and autofix planning/application
//! ([`generate_fix_plan_with_config`], [`apply_fix_plan`]). Overlap checks are capped by
//! [`LintConfig::max_overlap_checks`] and [`LintConfig::max_overlap_reports`], setting
//! [`OverlapAnalysis::truncated`] when exceeded.

pub mod autofix;
pub mod contrast;
pub mod dedup;
pub mod rules;

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::ir::{
    AkDesignDocument, LintIssue, LintSeverity, OccurrenceId, ProjectSourceIndex, ResolvedView,
};

pub use autofix::{apply_fix_plan, generate_fix_plan, generate_fix_plan_with_config};
pub use contrast::{
    WCAG_LARGE_BOLD_FONT_SIZE, WCAG_LARGE_BOLD_WEIGHT, WCAG_LARGE_FONT_SIZE, WCAG_LARGE_THRESHOLD,
    WCAG_NORMAL_THRESHOLD, composite_over, contrast_ratio, is_large_text, relative_luminance,
    required_contrast_ratio, resolve_effective_background, resolve_run_foreground,
    resolve_text_foreground, srgb_channel_to_linear,
};
pub use dedup::{
    OverrideEligibility, check_override_eligibility, compute_subtree_merkle_hash,
    is_valid_kebab_name, lint_duplicates, to_kebab_case,
};
pub use rules::{
    ALL_RULE_IDS, LintConfig, LintPreset, OPENPENCIL_RULE_IDS, OverlapAnalysis, OverlapGroup,
    RULE_CONSISTENT_RADIUS, RULE_CONSISTENT_SPACING, RULE_CONSISTENT_TYPOGRAPHY,
    RULE_GLASS_NOT_CHECKED, RULE_GLASS_NOT_DRAWN, RULE_GRADIENT_INTERPOLATION_NOT_DRAWN,
    RULE_MAX_NESTING_DEPTH, RULE_MIN_TEXT_SIZE, RULE_NO_DETACHED_OPACITY,
    RULE_NO_DUPLICATE_SUBTREE, RULE_NO_EMPTY_FRAMES, RULE_NO_HARDCODED_COLORS,
    RULE_NO_HIDDEN_LAYERS, RULE_NO_OVERLAPPING_SIBLINGS, RULE_NO_PARENT_OVERFLOW,
    RULE_NO_PLACEHOLDER_NAMES, RULE_NO_REDUNDANT_GROUPS, RULE_NO_ZERO_SIZE,
    RULE_OVERRIDE_PROPERTY_MISSING, RULE_OVERRIDE_TARGET_NOT_FOUND, RULE_OVERRIDE_TARGET_NOT_SHOWN,
    RULE_OVERRIDES_NOT_CHECKED, RULE_PIXEL_PERFECT, RULE_PREFER_EXISTING_COMPONENT,
    RULE_REPEATED_PAINT, RULE_REPEATED_SIBLINGS, RULE_TOKEN_TYPE_MISMATCH, RULE_TOUCH_TARGET_SIZE,
    RULE_UNKNOWN_BIND_FIELD, RULE_WCAG_CONTRAST, STYLE_RULE_IDS, detect_overlaps,
    detect_overlaps_scoped, is_style_rule,
};

/// Aggregated lint findings, overlap analysis, and severity counts returned by [`lint_view`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct LintReport {
    /// Deterministically sorted lint issues (severity, rule, file, line, node ID, message).
    pub issues: Vec<LintIssue>,
    /// Sibling overlap and parent overflow analysis collected during the lint pass.
    pub overlaps: OverlapAnalysis,
    /// Number of issues with [`LintSeverity::Error`].
    pub error_count: usize,
    /// Number of issues with [`LintSeverity::Warning`].
    pub warning_count: usize,
    /// Number of issues with [`LintSeverity::Info`].
    pub info_count: usize,
    /// Overlapping pairs by authored parent, for text output only; the pairs are all in `issues`.
    #[serde(skip)]
    pub overlap_groups: Vec<OverlapGroup>,
}

impl LintReport {
    /// The errors in one line, each with its rule and its node.
    pub(crate) fn error_summary(&self) -> String {
        let errors = self.issues.iter();
        let errors = errors.filter(|issue| issue.severity == LintSeverity::Error);
        let lines: Vec<String> = errors
            .map(|issue| {
                let node = issue.node_id.as_ref();
                let node = node.map_or_else(String::new, |id| format!("({id}) "));
                format!("[{}] {node}{}", issue.rule, issue.message)
            })
            .collect();
        lines.join("; ")
    }
}

/// The part of a view that a lint of one node covers.
#[derive(Debug, Clone, Default)]
pub(crate) struct LintScope {
    /// Occurrences of the node and of everything below them.
    pub(crate) occurrences: BTreeSet<String>,
    /// The node and everything written below it.
    pub(crate) nodes: BTreeSet<String>,
}

impl LintScope {
    /// Whether a finding about `node` on `occ` belongs to the scope.
    pub(crate) fn covers(&self, occ: &OccurrenceId, node: &str) -> bool {
        self.occurrences.contains(occ.as_str()) || self.nodes.contains(node)
    }

    /// The nodes whose stated input the scope shows, for findings without an occurrence.
    fn shown_nodes(&self, resolved: &ResolvedView) -> BTreeSet<String> {
        let mut out = self.nodes.clone();
        let instances = resolved.instances.iter();
        for (_, inst) in instances.filter(|(occ, _)| self.occurrences.contains(occ.as_str())) {
            out.insert(inst.source_node_id.as_str().to_owned());
            out.extend(inst.component_id.iter().map(|id| id.as_str().to_owned()));
        }
        out
    }
}

/// Evaluates all enabled lint rules and duplicate-subtree checks against a resolved view.
///
/// Uses `source_index` when available to attach file paths and line numbers to reported issues.
/// Never fails; invalid `spacing_grid` values should be validated ahead of time with
/// [`LintConfig::with_manifest`].
pub fn lint_view(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    source_index: Option<&ProjectSourceIndex>,
    config: &LintConfig,
) -> LintReport {
    lint_view_scoped(doc, resolved, source_index, config, None)
}

/// [`lint_view`] of `scope` only, applied before findings are joined and counted.
pub(crate) fn lint_view_scoped(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    source_index: Option<&ProjectSourceIndex>,
    config: &LintConfig,
    scope: Option<&LintScope>,
) -> LintReport {
    collect_findings(doc, resolved, source_index, config, scope).into_report(
        doc,
        resolved,
        source_index,
    )
}

/// The findings of one view before they are sorted, joined and counted.
pub(crate) struct Findings {
    pub(crate) issues: Vec<LintIssue>,
    /// The `wcag-contrast` part of `issues`, whether in scope or not.
    pub(crate) contrast: contrast::ContrastByOccurrence,
    overlaps: OverlapAnalysis,
}

pub(crate) fn collect_findings(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    source_index: Option<&ProjectSourceIndex>,
    config: &LintConfig,
    scope: Option<&LintScope>,
) -> Findings {
    let (mut issues, overlaps, contrast) =
        rules::run_rules(doc, resolved, source_index, config, scope);
    issues.extend(dedup::lint_reuse_scoped(
        doc,
        resolved,
        source_index,
        config,
        scope,
    ));
    let mut ignored = rules::ignored_input_issues(doc, resolved, source_index, config);
    if let Some(scope) = scope {
        let shown = scope.shown_nodes(resolved);
        ignored.retain(|issue| issue.node_id.as_ref().is_some_and(|id| shown.contains(id)));
    }
    issues.extend(ignored);
    Findings {
        issues,
        contrast,
        overlaps,
    }
}

impl Findings {
    /// The report of the view that the findings come from.
    pub(crate) fn into_report(
        self,
        doc: &AkDesignDocument,
        resolved: &ResolvedView,
        source_index: Option<&ProjectSourceIndex>,
    ) -> LintReport {
        let Self {
            mut issues,
            overlaps,
            ..
        } = self;
        issues.sort_by(|a, b| {
            a.severity
                .cmp(&b.severity)
                .then_with(|| a.rule.cmp(&b.rule))
                .then_with(|| a.file.cmp(&b.file))
                .then_with(|| a.line.cmp(&b.line))
                .then_with(|| a.node_id.cmp(&b.node_id))
                .then_with(|| a.message.cmp(&b.message))
                .then_with(|| a.fix_hint.cmp(&b.fix_hint))
        });

        let merged = merge_repeats(issues);
        let index: BTreeMap<&str, usize> = merged
            .iter()
            .enumerate()
            .filter(|(_, (issue, _))| issue.rule == RULE_NO_OVERLAPPING_SIBLINGS)
            .map(|(at, (issue, _))| (issue.message.as_str(), at))
            .collect();
        let overlap_groups = rules::overlap_groups(doc, resolved, source_index, &overlaps, &index);
        let issues: Vec<LintIssue> = merged.into_iter().map(with_count).collect();

        let mut error_count = 0usize;
        let mut warning_count = 0usize;
        let mut info_count = 0usize;
        for issue in &issues {
            match issue.severity {
                LintSeverity::Error => error_count += 1,
                LintSeverity::Warning => warning_count += 1,
                LintSeverity::Info => info_count += 1,
            }
        }

        LintReport {
            issues,
            overlaps,
            error_count,
            warning_count,
            info_count,
            overlap_groups,
        }
    }
}

/// Counts what every occurrence of one authored node repeats.
fn merge_repeats(sorted: Vec<LintIssue>) -> Vec<(LintIssue, usize)> {
    let mut merged: Vec<(LintIssue, usize)> = Vec::with_capacity(sorted.len());
    for issue in sorted {
        match merged.last_mut() {
            Some((last, count)) if *last == issue => *count += 1,
            _ => merged.push((issue, 1)),
        }
    }
    merged
}

fn with_count((mut issue, count): (LintIssue, usize)) -> LintIssue {
    if count > 1 {
        issue.message.push_str(&format!(" ({count} occurrences)"));
    }
    issue
}
