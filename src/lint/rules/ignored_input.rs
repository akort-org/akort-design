//! Findings of the resolved view about input that the renderer ignores, as lint issues.

use crate::ir::{
    AkDesignDocument, IgnoredKind, LintIssue, NodeId, ProjectSourceIndex, ResolvedView,
};

use super::{
    LintConfig, RULE_BOOLEAN_NOT_SCALED, RULE_GLASS_NOT_CHECKED, RULE_GLASS_NOT_DRAWN,
    RULE_GRADIENT_INTERPOLATION_NOT_DRAWN, RULE_OVERRIDE_PROPERTY_MISSING,
    RULE_OVERRIDE_TARGET_NOT_FOUND, RULE_OVERRIDE_TARGET_NOT_SHOWN, RULE_OVERRIDES_NOT_CHECKED,
    RULE_TOKEN_TYPE_MISMATCH, RULE_UNKNOWN_BIND_FIELD, make_issue,
};

fn rule_of(kind: IgnoredKind) -> &'static str {
    match kind {
        IgnoredKind::OverrideTargetNotFound => RULE_OVERRIDE_TARGET_NOT_FOUND,
        IgnoredKind::OverrideTargetNotShown => RULE_OVERRIDE_TARGET_NOT_SHOWN,
        IgnoredKind::OverridePropertyMissing => RULE_OVERRIDE_PROPERTY_MISSING,
        IgnoredKind::OverridesNotChecked => RULE_OVERRIDES_NOT_CHECKED,
        IgnoredKind::UnknownBindField => RULE_UNKNOWN_BIND_FIELD,
        IgnoredKind::TokenTypeMismatch => RULE_TOKEN_TYPE_MISMATCH,
        IgnoredKind::GradientInterpolationNotDrawn => RULE_GRADIENT_INTERPOLATION_NOT_DRAWN,
        IgnoredKind::GlassNotChecked => RULE_GLASS_NOT_CHECKED,
        IgnoredKind::GlassNotDrawn => RULE_GLASS_NOT_DRAWN,
        IgnoredKind::BooleanNotScaled => RULE_BOOLEAN_NOT_SCALED,
    }
}

pub(crate) fn ignored_input_issues(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    source_index: Option<&ProjectSourceIndex>,
    config: &LintConfig,
) -> Vec<LintIssue> {
    let found = resolved.diagnostics.iter().filter_map(|diag| {
        let kind = IgnoredKind::from_code(&diag.code)?;
        let rule = rule_of(kind);
        config.is_rule_enabled(rule).then(|| {
            make_issue(
                rule,
                config.effective_severity(kind.severity(diag.node_id.as_deref())),
                diag.node_id.as_deref().map(NodeId::new).as_ref(),
                doc,
                source_index,
                diag.message.clone(),
                None,
            )
        })
    });
    found.collect()
}
