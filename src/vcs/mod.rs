//! Semantic design diffing, 3-way scene merging, and Git textconv/merge-driver helpers.
//!
//! Compares normalized documents or subtrees via [`diff_documents`] and
//! [`diff_document_subtrees`], formats diff reports via [`format_diff_json`],
//! [`format_diff_ansi`], and [`format_diff_markdown`], and performs property-level 3-way
//! merges via [`merge_scenes`], [`merge_scenes_with_budget`], and
//! [`merge_scenes_with_budget_and_limits`] (preserving wire blobs and validating output via
//! [`validate_document_invariants_with_limits`]). Also provides [`format_textconv_summary`],
//! [`gitattributes_snippet`], and [`gitconfig_snippet`] for Git integration. Merges charge
//! cloned document memory to [`crate::limits::RequestMemoryBudget`] and fail with
//! [`crate::error::DesignError::LimitExceeded`] or [`crate::error::DesignError::Validation`].

pub mod merge3;
pub(crate) mod scoped;
pub mod semantic_diff;
pub(crate) mod token_refs;

pub use merge3::*;
pub use semantic_diff::*;

use std::collections::BTreeSet;
use std::fmt::{self, Write as _};

use serde::{Deserialize, Serialize};

use crate::ir::{
    AkDesignDocument, DocumentColorProfile, NodeId, NodeRecord, PaintKind, SourceId, VariableValue,
    authored_ref, node_address, normalize_f32, split_scoped_id,
};

/// Stable identity key used to match nodes across document revisions in diffs and 3-way merges.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum MergeEntityKey {
    /// Authored dot-kebab-case [`SourceId`], preferred when unambiguous across compared documents.
    Source(SourceId),
    /// Fallback raw [`NodeId`] used when `source_id` is absent or duplicated.
    RawNode(NodeId),
}

impl MergeEntityKey {
    /// Returns the underlying string identifier without the `"source:"` or `"node:"` display prefix.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Source(id) => id.as_str(),
            Self::RawNode(id) => id.as_str(),
        }
    }
}

impl fmt::Display for MergeEntityKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Source(id) => write!(f, "source:{}", id.as_str()),
            Self::RawNode(id) => match split_scoped_id(id.as_str()) {
                Some((local, rel_path)) => write!(f, "{}", node_address(&rel_path, &local)),
                None => write!(f, "node:{}", id.as_str()),
            },
        }
    }
}

/// Returns [`MergeEntityKey::Source`] if `node.source_id` is present, otherwise [`MergeEntityKey::RawNode`].
pub fn stable_node_key(node: &NodeRecord) -> MergeEntityKey {
    match &node.source_id {
        Some(sid) => MergeEntityKey::Source(sid.clone()),
        None => MergeEntityKey::RawNode(node.id.clone()),
    }
}

fn format_f32_compact(v: f32) -> String {
    let v = normalize_f32(v);
    if normalize_f32(v.fract()).to_bits() == 0 {
        format!("{v:.0}")
    } else {
        format!("{v}")
    }
}

fn format_variable_value(val: &VariableValue) -> String {
    match val {
        VariableValue::Color(c) => c.to_hex_string(),
        VariableValue::Float(v) => format_f32_compact(*v),
        VariableValue::String(s) => format!("{s:?}"),
        VariableValue::Boolean(b) => b.to_string(),
        VariableValue::Alias { collection, name } => {
            format!("${}", token_refs::shown_alias(collection, name))
        }
    }
}

fn format_color_profile(profile: DocumentColorProfile) -> &'static str {
    match profile {
        DocumentColorProfile::Srgb => "srgb",
        DocumentColorProfile::DisplayP3 => "display-p3",
    }
}

fn textconv_node_label(node: &NodeRecord) -> String {
    match split_scoped_id(node.id.as_str()) {
        Some((local, rel_path)) => node_address(&rel_path, &local),
        None => stable_node_key(node).to_string(),
    }
}

fn write_node_tree(
    out: &mut String,
    doc: &AkDesignDocument,
    node_id: &NodeId,
    depth: usize,
    visited: &mut BTreeSet<NodeId>,
) {
    let indent = "  ".repeat(depth);
    let Some(node) = doc.nodes.get(node_id) else {
        let _ = writeln!(out, "{indent}- <missing node id={node_id:?}>");
        return;
    };
    if !visited.insert(node_id.clone()) {
        let _ = writeln!(out, "{indent}- <cycle id={:?}>", textconv_node_label(node));
        return;
    }

    let kind_label = if node.is_artboard {
        format!("{:?}(artboard)", node.kind)
    } else {
        format!("{:?}", node.kind)
    };
    let _ = write!(
        out,
        "{indent}- {kind_label} {:?} id={:?} {}x{}",
        node.name,
        textconv_node_label(node),
        format_f32_compact(node.width),
        format_f32_compact(node.height)
    );
    if !node.visible {
        out.push_str(" hidden");
    }
    if (node.opacity - 1.0).abs() > f32::EPSILON {
        let _ = write!(out, " opacity={}", format_f32_compact(node.opacity));
    }
    if let Some(comp_id) = &node.component_id {
        let _ = write!(
            out,
            " component={:?}",
            scoped::display_scoped_id(comp_id.as_str()).as_ref()
        );
    }
    if let Some(first_fill) = node.fills.iter().find(|p| p.visible) {
        match &first_fill.kind {
            PaintKind::Solid { color, token_ref } => {
                if let Some(tok) = token_ref {
                    let _ = write!(out, " fill={}", token_refs::shown_ref(tok));
                } else {
                    let _ = write!(out, " fill={}", color.to_hex_string());
                }
            }
            PaintKind::Image { asset_hash, .. } => {
                let _ = write!(out, " fill=image:{asset_hash}");
            }
            _ => {
                out.push_str(" fill=gradient/other");
            }
        }
    }
    if let Some(text) = &node.text {
        let preview: String = text.content.chars().take(48).collect();
        let _ = write!(out, " text={preview:?}");
    }
    if !node.variable_bindings.fields.is_empty() {
        let bindings: Vec<String> = node
            .variable_bindings
            .fields
            .iter()
            .map(|(k, v)| format!("{k}={}", token_refs::shown_ref(v)))
            .collect();
        let _ = write!(out, " bindings=[{}]", bindings.join(", "));
    }
    out.push('\n');

    for child_id in &node.children {
        write_node_tree(out, doc, child_id, depth + 1, visited);
    }
}

/// Formats a deterministic plain-text summary of `doc` suitable for Git `diff.*.textconv`.
pub fn format_textconv_summary(doc: &AkDesignDocument) -> String {
    let mut normalized = doc.clone();
    normalized.normalize();
    let doc = &normalized;

    let mut out = String::new();
    let _ = writeln!(
        out,
        "design {:?} version={} color_profile={}",
        doc.name,
        doc.version,
        format_color_profile(doc.color_profile)
    );

    if !doc.collections.is_empty() {
        out.push_str("\n[collections]\n");
        for (col_name, col) in &doc.collections {
            let mode_names: Vec<&str> = col.modes.iter().map(|m| m.name.as_str()).collect();
            let _ = writeln!(
                out,
                "collection {col_name:?} default_mode={:?} modes=[{}]",
                col.default_mode,
                mode_names.join(", ")
            );
            for (var_key, var) in &col.variables {
                let vals: Vec<String> = var
                    .values_by_mode
                    .iter()
                    .map(|(mode, val)| format!("{mode}={}", format_variable_value(val)))
                    .collect();
                let _ = writeln!(
                    out,
                    "  token {var_key} ({:?}): {}",
                    var.var_type,
                    vals.join(", ")
                );
            }
        }
    }

    if !doc.styles.is_empty() {
        out.push_str("\n[styles]\n");
        for (style_name, style) in &doc.styles {
            let _ = writeln!(
                out,
                "style {style_name:?} kind={:?} paints={} text={} effects={}",
                style.kind,
                style.paints.len(),
                style.text_style.is_some(),
                style.effects.len()
            );
        }
    }

    if !doc.code_connect.is_empty() {
        out.push_str("\n[code_connect]\n");
        for (key, entry) in &doc.code_connect {
            let _ = writeln!(
                out,
                "code_connect {:?} node={:?} component={:?} source={:?} label={:?}",
                scoped::display_scoped_id(key).as_ref(),
                scoped::display_scoped_id(&entry.node_id).as_ref(),
                entry.component_name,
                entry.source,
                entry.label
            );
        }
    }

    let mut visited = BTreeSet::new();
    if !doc.pages.is_empty() {
        out.push_str("\n[pages]\n");
        for page in &doc.pages {
            let _ = write!(
                out,
                "page {:?} id={:?}",
                page.name,
                scoped::display_scoped_id(page.id.as_str()).as_ref()
            );
            if let Some(token) = &page.background_token {
                let _ = write!(out, " background={}", authored_ref(token));
            } else if let Some(bg) = &page.background {
                let _ = write!(out, " background={}", bg.to_hex_string());
            }
            out.push('\n');
            for root_id in &page.root_children {
                write_node_tree(&mut out, doc, root_id, 1, &mut visited);
            }
        }
    }

    let orphans: Vec<&NodeId> = doc
        .nodes
        .keys()
        .filter(|id| !visited.contains(*id))
        .collect();
    if !orphans.is_empty() {
        out.push_str("\n[unattached_nodes]\n");
        for node_id in orphans {
            if !visited.contains(node_id) {
                write_node_tree(&mut out, doc, node_id, 1, &mut visited);
            }
        }
    }

    out
}

/// Returns the `.gitattributes` lines wiring `*.fig`, `*.akd`, and `*.akdesign` to the `akort-design` diff and merge drivers.
pub fn gitattributes_snippet() -> &'static str {
    "*.fig diff=akort-design merge=akort-design\n*.akd diff=akort-design merge=akort-design\n*.akdesign diff=akort-design merge=akort-design\n"
}

/// Returns the `.gitconfig` snippet configuring the `akort-design` `textconv` diff and 3-way merge drivers.
pub fn gitconfig_snippet() -> &'static str {
    "[diff \"akort-design\"]\n\ttextconv = akort-design vcs textconv\n\tcachetextconv = true\n\n[merge \"akort-design\"]\n\tname = akort-design semantic 3-way merge driver\n\tdriver = akort-design vcs merge %O %A %B -o %A\n"
}
