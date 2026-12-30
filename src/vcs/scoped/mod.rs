//! File-scoped node and page identity keys, normalization for comparison, provenance merge, and display helpers.

mod infer;
mod plan;
mod provenance;
mod rewrite;

use std::borrow::Cow;

use crate::ir::{AkDesignDocument, NodeId, NodeRecord, NodeSummary, node_address, split_scoped_id};

pub(crate) use plan::{ScopeKeyPlan, normalize_doc_for_plan};
pub(crate) use provenance::merge_provenance;
pub(crate) use rewrite::{remap_component_props, remap_shared_style, remap_visual_slot_content};

/// Returns the relative file path for `id` from `doc.provenance.node_sources`, else from a file scope in `id`.
pub(crate) fn node_file<'a>(doc: &'a AkDesignDocument, id: &'a NodeId) -> Option<Cow<'a, str>> {
    node_file_before(doc, id, id)
}

/// Like [`node_file`] for a normalized `id`, reading the file scope from `original`, the id before normalization.
pub(crate) fn node_file_before<'a>(
    doc: &'a AkDesignDocument,
    id: &NodeId,
    original: &NodeId,
) -> Option<Cow<'a, str>> {
    let span = doc
        .provenance
        .as_ref()
        .and_then(|prov| prov.node_sources.get(id))
        .filter(|span| !span.file.is_empty());
    match span {
        Some(span) => Some(Cow::Borrowed(span.file.as_str())),
        None => split_scoped_id(original.as_str()).map(|(_, path)| Cow::Owned(path)),
    }
}

/// Formats a scoped `NodeId` as its human-facing `path#id` address, leaving other ids unchanged.
pub(crate) fn display_scoped_id(raw: &str) -> Cow<'_, str> {
    match split_scoped_id(raw) {
        Some((local, rel_path)) => Cow::Owned(node_address(&rel_path, &local)),
        None => Cow::Borrowed(raw),
    }
}

/// Builds a [`NodeSummary`] with scoped node and parent ids formatted as `path#id` addresses.
pub(crate) fn display_node_summary(node: &NodeRecord) -> NodeSummary {
    let mut summary = NodeSummary::from_node(node);
    summary.id = display_scoped_id(&summary.id).into_owned();
    summary.parent = summary
        .parent
        .map(|parent| display_scoped_id(&parent).into_owned());
    summary
}
