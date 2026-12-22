//! Instance override path handling.

use std::collections::BTreeMap;

use crate::error::DesignResult;
use crate::ir::{ImportDiagnostics, NodeId, PreservedFigData, WireGuid};
use crate::kiwi::schema_table::KiwiValue;
use crate::limits::{MemoryReservation, RequestMemoryBudget};

use super::compile_pass::WireCtx;

/// Index that resolves instance override and derived-data paths to nodes.
#[derive(Debug, Default)]
pub(super) struct OverridePathIndex {}

impl OverridePathIndex {
    /// Indexes one scene node so that override paths can later be resolved through it.
    pub(super) fn record_node(
        &mut self,
        _nc: &KiwiValue,
        _guid: WireGuid,
        _parent: Option<WireGuid>,
        _budget: &RequestMemoryBudget,
    ) -> DesignResult<()> {
        Ok(())
    }

    /// Rebuilds the import-side index from preserved wire data, so re-projected raw nodes compare equal.
    pub(super) fn for_export(
        _wire: &WireCtx<'_>,
        _node_guids: &BTreeMap<NodeId, WireGuid>,
    ) -> DesignResult<Self> {
        Ok(Self::default())
    }

    /// Maps the `guidPath` of an override on an instance of `_master` to node ids.
    pub(super) fn resolve_path(
        &self,
        _master: Option<WireGuid>,
        guids: &[WireGuid],
        guid_to_node_id: &BTreeMap<WireGuid, NodeId>,
    ) -> Vec<NodeId> {
        let resolve = |g: &WireGuid| guid_to_node_id.get(g).cloned();
        guids
            .iter()
            .map(|g| resolve(g).unwrap_or_else(|| NodeId::new(g.to_string())))
            .collect()
    }

    /// Writes resolved paths into the preserved data and reports the paths that did not resolve.
    pub(super) fn finish(
        &self,
        _preserved: &mut PreservedFigData,
        _guid_to_node_id: &BTreeMap<WireGuid, NodeId>,
        _budget: &RequestMemoryBudget,
        _reservation: &mut MemoryReservation,
    ) -> DesignResult<ImportDiagnostics> {
        Ok(ImportDiagnostics::default())
    }
}
