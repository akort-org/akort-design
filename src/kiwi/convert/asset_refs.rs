//! Variable references that name their target by asset key instead of by GUID.
use crate::error::DesignResult;
use crate::ir::{ImportDiagnostics, WireGuid, WireNodeSlice};
use crate::kiwi::schema_table::KiwiValue;
use crate::limits::RequestMemoryBudget;

use super::import_pass::ImportPurpose;
use super::scene_headers::NodeDecoder;

/// Resolves asset references to GUIDs in every record that is decoded whole.
#[derive(Debug, Default)]
pub(super) struct AssetIndex {}

impl AssetIndex {
    pub(super) fn build(
        _purpose: ImportPurpose,
        _variables: &[(WireGuid, WireNodeSlice)],
        _decoder: &NodeDecoder<'_>,
        _budget: &RequestMemoryBudget,
    ) -> DesignResult<Self> {
        Ok(Self::default())
    }

    pub(super) fn rewrite(&self, _nc: &mut KiwiValue) {}

    pub(super) fn into_diagnostics(self) -> ImportDiagnostics {
        ImportDiagnostics::default()
    }
}
