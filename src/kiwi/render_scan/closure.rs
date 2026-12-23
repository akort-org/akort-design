//! Picks the records a render needs from the skeleton of the whole message.
use crate::error::{DesignError, DesignResult};
use crate::limits::{MemoryReservation, RequestMemoryBudget};

use super::RenderScope;
use super::skeleton::Skeleton;

/// The records and blobs to copy; both lists are strictly ascending.
#[derive(Debug)]
pub(crate) struct KeptRecords {
    /// `record_order` of every kept record.
    pub(crate) records: Vec<u32>,
    /// Index of every blob that a kept record uses.
    pub(crate) blobs: Vec<u32>,
    pub(crate) reservation: MemoryReservation,
}

impl KeptRecords {
    pub(crate) fn contains_record(&self, record_order: u32) -> bool {
        self.records.binary_search(&record_order).is_ok()
    }

    pub(crate) fn contains_blob(&self, index: u32) -> bool {
        self.blobs.binary_search(&index).is_ok()
    }
}

/// Selects what `scope` draws and everything that content depends on.
///
/// `Document` keeps every record. So does a target the skeleton cannot place under a page root, exactly as in
/// `roots_of_targets`. The caller checks `records.len()` against `max_node_changes`, so an oversized fallback fails.
pub(crate) fn select_records(
    skeleton: &Skeleton,
    scope: RenderScope<'_>,
    budget: &RequestMemoryBudget,
) -> DesignResult<KeptRecords> {
    let _ = (skeleton, scope, budget);
    Err(DesignError::Internal(
        "select_records is not written yet (lane B2)".to_owned(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kept_records_answer_only_for_what_they_list() {
        let kept = KeptRecords {
            records: vec![0, 4, 9],
            blobs: vec![2],
            reservation: RequestMemoryBudget::new(0).try_reserve(0).unwrap(),
        };
        assert!(kept.contains_record(4) && !kept.contains_record(2));
        assert!(kept.contains_blob(2) && !kept.contains_blob(4));
    }
}
