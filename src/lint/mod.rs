pub mod autofix;
pub mod contrast;
pub mod dedup;
pub mod rules;

use serde::{Deserialize, Serialize};

use crate::ir::{AkDesignDocument, LintIssue, LintSeverity, ProjectSourceIndex, ResolvedView};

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
    ALL_RULE_IDS, LintConfig, LintPreset, OPENPENCIL_RULE_IDS, OverlapAnalysis,
    RULE_CONSISTENT_RADIUS, RULE_CONSISTENT_SPACING, RULE_CONSISTENT_TYPOGRAPHY,
    RULE_MAX_NESTING_DEPTH, RULE_MIN_TEXT_SIZE, RULE_NO_DETACHED_OPACITY,
    RULE_NO_DUPLICATE_SUBTREE, RULE_NO_EMPTY_FRAMES, RULE_NO_HARDCODED_COLORS,
    RULE_NO_HIDDEN_LAYERS, RULE_NO_OVERLAPPING_SIBLINGS, RULE_NO_PARENT_OVERFLOW,
    RULE_NO_PLACEHOLDER_NAMES, RULE_NO_REDUNDANT_GROUPS, RULE_NO_ZERO_SIZE, RULE_PIXEL_PERFECT,
    RULE_PREFER_EXISTING_COMPONENT, RULE_TOUCH_TARGET_SIZE, RULE_WCAG_CONTRAST, detect_overlaps,
    detect_overlaps_scoped,
};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct LintReport {
    pub issues: Vec<LintIssue>,
    pub overlaps: OverlapAnalysis,
    pub error_count: usize,
    pub warning_count: usize,
    pub info_count: usize,
}

pub fn lint_view(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    source_index: Option<&ProjectSourceIndex>,
    config: &LintConfig,
) -> LintReport {
    let (mut issues, overlaps) = rules::run_rules(doc, resolved, source_index, config);
    issues.extend(dedup::lint_duplicates(doc, resolved, source_index, config));

    issues.sort_by(|a, b| {
        a.severity
            .cmp(&b.severity)
            .then_with(|| a.rule.cmp(&b.rule))
            .then_with(|| a.file.cmp(&b.file))
            .then_with(|| a.line.cmp(&b.line))
            .then_with(|| a.node_id.cmp(&b.node_id))
            .then_with(|| a.message.cmp(&b.message))
    });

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
    }
}
