//! What inspection says about a node, taken while it is recorded.

use std::collections::BTreeMap;

use crate::ir::{AkDesignDocument, NodeDetails, NodeId, ResolvedView, SourceSpan};
use crate::layout::ResolvedOccurrence;

/// So far only name and kind; the other fields keep their defaults.
pub(super) fn details_of(
    _doc: &AkDesignDocument,
    _resolved: &ResolvedView,
    occ: &ResolvedOccurrence<'_>,
    _sources: Option<&BTreeMap<NodeId, SourceSpan>>,
) -> NodeDetails {
    NodeDetails {
        name: occ.node.name.clone(),
        kind: occ.node.kind,
        ..NodeDetails::default()
    }
}
