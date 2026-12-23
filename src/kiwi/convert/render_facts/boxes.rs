//! Stored sizes and transforms of nodes and instance sublayers.

use crate::error::DesignResult;
use crate::ir::{StoredBoxTable, WireGuid};
use crate::kiwi::schema_table::KiwiValue;
use crate::limits::{MemoryReservation, RequestMemoryBudget};

/// Captures nothing yet.
pub(super) fn capture_boxes(
    _nc: &KiwiValue,
    _guid: WireGuid,
    _boxes: &mut StoredBoxTable,
    _budget: &RequestMemoryBudget,
    _reservation: &mut MemoryReservation,
) -> DesignResult<()> {
    Ok(())
}
