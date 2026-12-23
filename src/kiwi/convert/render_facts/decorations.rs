//! Stored underline and strikethrough rectangles of texts.

use crate::error::DesignResult;
use crate::ir::{DecorationTable, WireGuid};
use crate::kiwi::schema_table::KiwiValue;
use crate::limits::{MemoryReservation, RequestMemoryBudget};

/// Captures nothing yet.
pub(super) fn capture_decorations(
    _nc: &KiwiValue,
    _guid: WireGuid,
    _decorations: &mut DecorationTable,
    _budget: &RequestMemoryBudget,
    _reservation: &mut MemoryReservation,
) -> DesignResult<()> {
    Ok(())
}
