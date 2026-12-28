use std::fmt::Write as _;

use crate::error::{DesignError, DesignResult};
use crate::ir::{DiffChange, DiffKind, DiffReport, DiffValue};

fn kind_rank(kind: DiffKind) -> u8 {
    match kind {
        DiffKind::Added => 0,
        DiffKind::Removed => 1,
        DiffKind::Reparented => 2,
        DiffKind::Reordered => 3,
        DiffKind::Renamed => 4,
        DiffKind::PropertyChanged => 5,
        DiffKind::TokenChanged => 6,
        DiffKind::CodeConnectChanged => 7,
    }
}

fn kind_label(kind: DiffKind) -> &'static str {
    match kind {
        DiffKind::Added => "added",
        DiffKind::Removed => "removed",
        DiffKind::Reparented => "reparented",
        DiffKind::Reordered => "reordered",
        DiffKind::Renamed => "renamed",
        DiffKind::PropertyChanged => "property changed",
        DiffKind::TokenChanged => "token changed",
        DiffKind::CodeConnectChanged => "code connect changed",
    }
}

fn build_summary(changes: &[DiffChange]) -> String {
    if changes.is_empty() {
        return "no changes".to_owned();
    }
    let mut counts = [0usize; 8];
    for change in changes {
        counts[usize::from(kind_rank(change.kind))] += 1;
    }
    let labels = [
        "added",
        "removed",
        "reparented",
        "reordered",
        "renamed",
        "property changed",
        "token changed",
        "code connect changed",
    ];
    let parts: Vec<String> = counts
        .iter()
        .zip(labels)
        .filter(|&(&count, _)| count > 0)
        .map(|(&count, label)| format!("{count} {label}"))
        .collect();
    parts.join(", ")
}

pub(super) fn finalize_report(mut changes: Vec<DiffChange>) -> DiffReport {
    changes.sort_by(|a, b| {
        a.node_id
            .cmp(&b.node_id)
            .then_with(|| kind_rank(a.kind).cmp(&kind_rank(b.kind)))
            .then_with(|| a.property.as_deref().cmp(&b.property.as_deref()))
    });
    let summary = build_summary(&changes);
    DiffReport { changes, summary }
}

/// Serializes `report` as pretty-printed JSON.
///
/// # Errors
/// Returns [`DesignError::Codec`] if JSON serialization fails.
pub fn format_diff_json(report: &DiffReport) -> DesignResult<String> {
    serde_json::to_string_pretty(report)
        .map_err(|e| DesignError::Codec(format!("failed to serialize diff report: {e}")))
}

fn format_compact_value(val: Option<&DiffValue>) -> String {
    match val {
        None => "-".to_owned(),
        Some(v) => v.to_compact_string(),
    }
}

/// Formats `report` as ANSI-colored terminal lines with `+`/`-`/`@`/`~` change sigils.
pub fn format_diff_ansi(report: &DiffReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "\x1b[1mSummary:\x1b[0m {}", report.summary);
    for change in &report.changes {
        let (color, sigil) = match change.kind {
            DiffKind::Added => ("\x1b[32m", "+"),
            DiffKind::Removed => ("\x1b[31m", "-"),
            DiffKind::Reparented | DiffKind::Reordered => ("\x1b[36m", "@"),
            DiffKind::Renamed
            | DiffKind::PropertyChanged
            | DiffKind::TokenChanged
            | DiffKind::CodeConnectChanged => ("\x1b[33m", "~"),
        };
        let target = match &change.property {
            Some(prop) => format!("{}.{prop}", change.node_id),
            None => change.node_id.clone(),
        };
        match (&change.before, &change.after) {
            (None, Some(after)) => {
                let _ = writeln!(
                    out,
                    "{color}{sigil} [{}] {target}: {}\x1b[0m",
                    kind_label(change.kind),
                    format_compact_value(Some(after))
                );
            }
            (Some(before), None) => {
                let _ = writeln!(
                    out,
                    "{color}{sigil} [{}] {target}: {}\x1b[0m",
                    kind_label(change.kind),
                    format_compact_value(Some(before))
                );
            }
            (before, after) => {
                let _ = writeln!(
                    out,
                    "{color}{sigil} [{}] {target}: {} -> {}\x1b[0m",
                    kind_label(change.kind),
                    format_compact_value(before.as_ref()),
                    format_compact_value(after.as_ref())
                );
            }
        }
    }
    out
}

fn escape_markdown_cell(raw: &str) -> String {
    raw.replace("\r\n", "<br>")
        .replace('\n', "<br>")
        .replace('|', "\\|")
}

/// Formats `report` as a GitHub-flavored Markdown summary and table.
pub fn format_diff_markdown(report: &DiffReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "### Design Diff\n");
    let _ = writeln!(
        out,
        "**Summary:** {}\n",
        escape_markdown_cell(&report.summary)
    );
    if report.changes.is_empty() {
        return out;
    }
    out.push_str("| Kind | Node / Target | Property | Before | After |\n");
    out.push_str("| --- | --- | --- | --- | --- |\n");
    for change in &report.changes {
        let kind = escape_markdown_cell(kind_label(change.kind));
        let node = escape_markdown_cell(&change.node_id);
        let prop = escape_markdown_cell(change.property.as_deref().unwrap_or("-"));
        let before = escape_markdown_cell(&format_compact_value(change.before.as_ref()));
        let after = escape_markdown_cell(&format_compact_value(change.after.as_ref()));
        let _ = writeln!(
            out,
            "| {kind} | `{node}` | `{prop}` | `{before}` | `{after}` |"
        );
    }
    out
}
