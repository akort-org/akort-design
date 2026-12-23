//! Resolves component references whose target may be missing from the imported file.
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use crate::error::DesignResult;
use crate::ir::{ImportDiagnostics, NodeId, WireGuid};

use super::import_pass::ImportPurpose;

#[derive(Debug)]
pub(super) struct AbsentRefs<'a> {
    #[expect(dead_code, reason = "read by Wave 1 lane D")]
    purpose: ImportPurpose,
    /// Every GUID in the file when a scoped import kept only some records; `None` when nothing was pruned.
    #[expect(dead_code, reason = "read by Wave 1 lane D")]
    file_guids: Option<&'a BTreeSet<WireGuid>>,
    diagnostics: RefCell<ImportDiagnostics>,
}

impl<'a> AbsentRefs<'a> {
    pub(super) fn new(purpose: ImportPurpose, file_guids: Option<&'a BTreeSet<WireGuid>>) -> Self {
        Self {
            purpose,
            file_guids,
            diagnostics: RefCell::default(),
        }
    }

    /// For export and tests, where no reference is treated as absent.
    pub(super) fn inactive() -> Self {
        Self::new(ImportPurpose::Editable, None)
    }

    pub(super) fn master(
        &self,
        master: WireGuid,
        _instance: WireGuid,
        ids: &BTreeMap<WireGuid, NodeId>,
    ) -> DesignResult<Option<NodeId>> {
        Ok(Some(mapped_or_raw(master, ids)))
    }

    pub(super) fn swap_target(
        &self,
        target: WireGuid,
        ids: &BTreeMap<WireGuid, NodeId>,
    ) -> DesignResult<Option<NodeId>> {
        Ok(Some(mapped_or_raw(target, ids)))
    }

    pub(super) fn into_diagnostics(self) -> ImportDiagnostics {
        self.diagnostics.into_inner()
    }
}

fn mapped_or_raw(guid: WireGuid, ids: &BTreeMap<WireGuid, NodeId>) -> NodeId {
    ids.get(&guid)
        .cloned()
        .unwrap_or_else(|| NodeId::new(guid.to_string()))
}
