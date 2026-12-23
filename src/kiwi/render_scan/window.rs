//! Walks a Kiwi message as a stream, holding only the record or blob being read.
use std::io::Read;

use crate::error::{DesignError, DesignResult};
use crate::kiwi::schema_table::KiwiSchema;
use crate::limits::{DesignLimits, RequestMemoryBudget};

use super::RecordSink;

/// The window grows to hold one record or blob, but never beyond this.
pub(crate) const MAX_SCAN_WINDOW_BYTES: usize = 16 * 1024 * 1024;

/// What one walk went past; two walks over the same message must agree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ScanTotals {
    pub(crate) records: u32,
    pub(crate) blobs: u32,
    pub(crate) message_bytes: u32,
}

/// Feeds every record and blob of the decompressed `message` to `sink`, in message order.
///
/// Enforces `max_kiwi_scan_bytes` as `MAX_KIWI_DECOMPRESSED_BYTES` and `max_kiwi_scan_records` as
/// `MAX_NODE_CHANGES`. The window is charged to `budget` and holds one record or blob of at most
/// [`MAX_SCAN_WINDOW_BYTES`]. A message without `nodeChanges`, a truncated one and trailing bytes are errors.
pub(crate) fn scan_message_records<R: Read>(
    message: R,
    schema: &KiwiSchema,
    limits: &DesignLimits,
    budget: &RequestMemoryBudget,
    sink: &mut impl RecordSink,
) -> DesignResult<ScanTotals> {
    let _ = (message, schema, limits, budget, sink);
    Err(DesignError::Internal(
        "scan_message_records is not written yet (lane B1)".to_owned(),
    ))
}
