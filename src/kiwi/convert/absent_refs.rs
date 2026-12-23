//! Resolves component references whose target may be missing from the imported file.
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use crate::error::{DesignError, DesignResult};
use crate::ir::{ImportDiagnostics, NodeId, WireGuid};

use super::import_pass::ImportPurpose;

type NodeIds = BTreeMap<WireGuid, NodeId>;

#[derive(Debug)]
pub(super) struct AbsentRefs<'a> {
    purpose: ImportPurpose,
    /// Live GUIDs that exist in the file but were pruned by a scoped import; `None` when nothing was pruned.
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

    /// The component of `instance`, or `None` when it must be drawn as a plain container.
    pub(super) fn master(
        &self,
        master: WireGuid,
        instance: WireGuid,
        ids: &NodeIds,
    ) -> DesignResult<Option<NodeId>> {
        self.resolve(
            master,
            Some(instance),
            ids,
            "MissingComponentMaster",
            "an instance uses a component that was not found in the file and is drawn as a plain container",
        )
    }

    /// The component a swap on `instance` selects, or `None` when the swap must be dropped.
    pub(super) fn swap_target(
        &self,
        target: WireGuid,
        instance: Option<WireGuid>,
        ids: &NodeIds,
    ) -> DesignResult<Option<NodeId>> {
        self.resolve(
            target,
            instance,
            ids,
            "MissingSwapTarget",
            "an instance swaps in a component that was not found in the file; the swap was dropped",
        )
    }

    fn resolve(
        &self,
        target: WireGuid,
        instance: Option<WireGuid>,
        ids: &NodeIds,
        code: &str,
        message: &str,
    ) -> DesignResult<Option<NodeId>> {
        if let Some(id) = ids.get(&target) {
            return Ok(Some(id.clone()));
        }
        if self.purpose == ImportPurpose::Editable {
            return Ok(Some(NodeId::new(target.to_string())));
        }
        if self.file_guids.is_some_and(|all| all.contains(&target)) {
            let user = instance.map_or_else(|| "unknown".to_owned(), |g| g.to_string());
            return Err(DesignError::Internal(format!(
                "component `{target}` used by instance `{user}` is in the file but the scoped import did not keep it"
            )));
        }
        let instance_id = instance.map(|g| {
            ids.get(&g)
                .map_or_else(|| g.to_string(), |id| id.as_str().to_owned())
        });
        self.diagnostics
            .borrow_mut()
            .record(code, message, instance_id.as_deref());
        Ok(None)
    }

    pub(super) fn into_diagnostics(self) -> ImportDiagnostics {
        self.diagnostics.into_inner()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEPT: WireGuid = guid(10);
    const PRUNED: WireGuid = guid(20);
    const ABSENT: WireGuid = guid(30);
    const INSTANCE: WireGuid = guid(40);

    const fn guid(local_id: u32) -> WireGuid {
        WireGuid {
            session_id: 1,
            local_id,
        }
    }

    fn ids() -> NodeIds {
        BTreeMap::from([(KEPT, NodeId::new("card")), (INSTANCE, NodeId::new("inst"))])
    }

    #[test]
    fn render_only_keeps_known_targets_and_reports_absent_ones() {
        let (ids, file) = (ids(), BTreeSet::from([KEPT, PRUNED, INSTANCE]));
        for file_guids in [None, Some(&file)] {
            let refs = AbsentRefs::new(ImportPurpose::RenderOnly, file_guids);
            let card = Some(NodeId::new("card"));
            assert_eq!(refs.master(KEPT, INSTANCE, &ids).unwrap(), card);
            assert_eq!(refs.swap_target(KEPT, Some(INSTANCE), &ids).unwrap(), card);
            assert!(refs.diagnostics.borrow().is_empty());

            assert_eq!(refs.master(ABSENT, INSTANCE, &ids).unwrap(), None);
            for _ in 0..2 {
                let swap = refs.swap_target(ABSENT, Some(INSTANCE), &ids).unwrap();
                assert_eq!(swap, None);
            }
            let diagnostics = refs.into_diagnostics();
            assert_eq!(diagnostics.entries().len(), 2);
            for (code, count) in [("MissingComponentMaster", 1), ("MissingSwapTarget", 2)] {
                let entry = &diagnostics.entries()[code];
                assert_eq!(entry.count, count, "{code}");
                assert_eq!(entry.sample_node_ids, ["inst"], "{code}");
            }
        }
    }

    #[test]
    fn target_in_the_file_but_not_kept_is_an_internal_error() {
        let (ids, file) = (ids(), BTreeSet::from([KEPT, PRUNED, INSTANCE]));
        let refs = AbsentRefs::new(ImportPurpose::RenderOnly, Some(&file));
        for result in [
            refs.master(PRUNED, INSTANCE, &ids),
            refs.swap_target(PRUNED, Some(INSTANCE), &ids),
        ] {
            let error = result.expect_err("a pruned target is a closure bug");
            assert!(matches!(error, DesignError::Internal(_)), "{error:?}");
            assert!(error.to_string().contains("1:20"), "{error}");
        }
        assert!(refs.into_diagnostics().is_empty());
    }

    #[test]
    fn editable_import_keeps_the_raw_guid_without_a_diagnostic() {
        let refs = AbsentRefs::inactive();
        let raw = Some(NodeId::new("1:30"));
        assert_eq!(refs.master(ABSENT, INSTANCE, &ids()).unwrap(), raw);
        assert_eq!(refs.swap_target(ABSENT, None, &ids()).unwrap(), raw);
        assert!(refs.into_diagnostics().is_empty());
    }
}
