//! Content that nodes and overrides name or carry as text: bundled icon names and SVG path data.

use super::ValidationMode;
use crate::error::DesignError;
use crate::ir::{
    AkDesignDocument, LintIssue, LintSeverity, NodeKind, NodeRecord, OverrideValue,
    is_file_reference,
};
use crate::kiwi::convert::parse_svg_path_strict;
use crate::text_icons::{LucideIconResolver, unknown_icon_message};
use crate::traits::IconResolver;

/// Reports unknown icons and broken path data; in a lossless check, records of a `.fig` file only get warnings.
pub(super) fn content_issues(doc: &AkDesignDocument, mode: ValidationMode) -> Vec<LintIssue> {
    let mut issues = Vec::new();
    for node in doc.nodes.values() {
        let imported =
            mode == ValidationMode::LosslessImport && is_file_reference(node.id.as_str());
        let severity = if imported {
            LintSeverity::Warning
        } else {
            LintSeverity::Error
        };
        let mut report = |rule: &str, message: String, fix_hint: &str| {
            issues.push(LintIssue {
                rule: rule.to_owned(),
                severity,
                node_id: Some(node.id.as_str().to_owned()),
                file: None,
                line: None,
                message,
                fix_hint: Some(fix_hint.to_owned()),
            });
        };
        icon_problems(node, |message| {
            report(
                "unknown-icon-name",
                message,
                "use a name that `akort-design icons` lists",
            );
        });
        path_problems(node, |message| {
            report("invalid-path-data", message, "correct the SVG path data");
        });
    }
    issues
}

fn icon_problems(node: &NodeRecord, mut report: impl FnMut(String)) {
    let id = node.id.as_str();
    if node.kind == NodeKind::Icon
        && let Some(problem) = icon_name_problem(node.icon_name.as_deref().unwrap_or_default())
    {
        report(format!("node `{id}`: {problem}"));
    }
    for change in &node.instance_overrides {
        if let OverrideValue::Icon(name) = &change.value
            && let Some(problem) = icon_name_problem(name)
        {
            let target = &change.target_path;
            report(format!("node `{id}` override `{target}`: {problem}"));
        }
    }
}

fn icon_name_problem(name: &str) -> Option<String> {
    let icons = LucideIconResolver::new();
    if name.is_empty() {
        return Some("the icon has no name".to_owned());
    }
    let is_known = icons.resolve_svg(name).is_some();
    (!is_known).then(|| unknown_icon_message(name, &icons))
}

fn path_problems(node: &NodeRecord, mut report: impl FnMut(String)) {
    let Some(vector) = &node.vector else {
        return;
    };
    for (attribute, paths) in [
        ("path", &vector.path_commands),
        ("outline", &vector.outline),
        ("stroke-path", &vector.stroke_path_commands),
        ("baked-stroke-path", &vector.baked_stroke_paths),
    ] {
        for (index, path) in paths.iter().enumerate() {
            let problem = match parse_svg_path_strict(path) {
                Ok(_) => continue,
                Err(DesignError::Validation(problem)) => problem,
                Err(other) => other.to_string(),
            };
            let number = index + 1;
            report(format!(
                "node `{}` `{attribute}` {number}: {problem}",
                node.id
            ));
        }
    }
}
