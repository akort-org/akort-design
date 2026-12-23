//! Layout taken from the geometry stored in a file instead of computed.
use std::collections::{BTreeMap, BTreeSet};

use crate::error::DesignResult;
use crate::ir::{
    AkDesignDocument, CapabilityDiagnostic, LayoutBox, NodeId, OccurrenceId, RenderFacts,
    ResolvedView, Transform2D,
};
use crate::limits::DesignLimits;

/// The layout of a page, with the occurrences whose box came from the file.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StoredLayout {
    /// Boxes by occurrence.
    pub layout: BTreeMap<OccurrenceId, LayoutBox>,
    /// World transforms by occurrence.
    pub world_transforms: BTreeMap<OccurrenceId, Transform2D>,
    /// Occurrences whose box came from stored geometry.
    pub stored_geometry: BTreeSet<OccurrenceId>,
    /// What could not be taken from stored geometry.
    pub diagnostics: Vec<CapabilityDiagnostic>,
}

/// `None` means stored geometry was not used and the caller runs the layout engine.
pub fn resolve_stored(
    doc: &AkDesignDocument,
    page_id: &NodeId,
    roots: Option<&BTreeSet<NodeId>>,
    view: &ResolvedView,
    facts: &RenderFacts,
    limits: &DesignLimits,
) -> DesignResult<Option<StoredLayout>> {
    // No import captures stored geometry yet, so there is nothing to resolve.
    let _ = (doc, page_id, roots, view, facts, limits);
    Ok(None)
}
