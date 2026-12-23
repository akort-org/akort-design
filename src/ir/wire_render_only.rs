//! Marks a wire store that was imported only to render and must never be exported, saved or merged.
use std::fmt;
use std::sync::Arc;

use serde::Serializer;

use crate::error::{DesignError, DesignResult};
use crate::ir::{CompactWireStore, WireBlobSlice, WireByteRange};
use crate::limits::{MemoryReservation, RequestMemoryBudget};

const REFUSAL: &str =
    "this document was imported for rendering only and cannot be exported, saved or merged";

/// Stands for bytes a render-only import did not keep; no message can hold it, so reading it is an error.
#[allow(dead_code, reason = "lane B4 connects the scoped import")]
pub(crate) const PRUNED_RANGE: WireByteRange = WireByteRange::new(u32::MAX, 0);

/// The uncompressed Kiwi message of a render-only import; only this crate can create one.
#[derive(Clone, PartialEq, Eq)]
pub struct RenderOnlyMessage(Arc<Vec<u8>>);

impl RenderOnlyMessage {
    pub(crate) fn new(message: Vec<u8>) -> Self {
        Self(Arc::new(message))
    }

    pub(crate) fn share(&self) -> Arc<Vec<u8>> {
        Arc::clone(&self.0)
    }
}

#[allow(dead_code, reason = "lanes B3 and B4 connect the scoped import")]
impl RenderOnlyMessage {
    /// A reader of records that shares this message; `budget` pays for what the reader caches.
    pub(crate) fn record_reader(
        &self,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<RetainedRecordReader> {
        Ok(RetainedRecordReader {
            message: self.clone(),
            _cache_reservation: budget.try_reserve(0)?,
        })
    }

    /// The payload that `slice.payload_range` names; a pruned or out-of-range slice is an error.
    pub(crate) fn blob_payload(&self, slice: WireBlobSlice) -> DesignResult<&[u8]> {
        if slice.payload_range == PRUNED_RANGE {
            return Err(codec("blob was pruned from this render-only import"));
        }
        self.bytes_at(slice.payload_range, "blob")
    }

    /// Drops every record not in `keep`, which is sorted by offset, and shrinks `reservation` by the bytes freed.
    ///
    /// Kept ranges and all blobs stay valid; reading a dropped record becomes an error. `reservation` may cover
    /// more than this message. The pass-through store only checks `keep`: it frees nothing and changes nothing.
    pub(crate) fn retain_records(
        &mut self,
        keep: &[WireByteRange],
        reservation: &mut MemoryReservation,
    ) -> DesignResult<()> {
        let _ = reservation;
        if !keep.is_sorted_by_key(|range| range.offset) {
            return Err(DesignError::Internal(
                "records to retain are not sorted by offset".to_owned(),
            ));
        }
        for &range in keep {
            self.bytes_at(range, "record")?;
        }
        Ok(())
    }

    /// Heap bytes charged for the message.
    pub(crate) fn retained_bytes(&self) -> usize {
        self.0.capacity()
    }

    fn bytes_at(&self, range: WireByteRange, what: &str) -> DesignResult<&[u8]> {
        range
            .as_range()
            .and_then(|bytes| self.0.get(bytes))
            .ok_or_else(|| {
                let WireByteRange { offset, len } = range;
                codec(format!(
                    "{what} range {offset}..+{len} is out of bounds of the render-only message"
                ))
            })
    }
}

/// Reads the records of a [`RenderOnlyMessage`], from any number of threads.
#[allow(dead_code, reason = "lanes B3 and B4 connect the scoped import")]
#[derive(Debug)]
pub(crate) struct RetainedRecordReader {
    message: RenderOnlyMessage,
    _cache_reservation: MemoryReservation,
}

#[allow(dead_code, reason = "lanes B3 and B4 connect the scoped import")]
impl RetainedRecordReader {
    /// Lends the record at `range` to `read`; a range outside the message is an error and never calls `read`.
    pub(crate) fn with_record<T>(
        &self,
        range: WireByteRange,
        read: impl FnOnce(&[u8]) -> DesignResult<T>,
    ) -> DesignResult<T> {
        read(self.message.bytes_at(range, "record")?)
    }
}

/// What a [`RetainedMessageBuilder`] made.
#[allow(dead_code, reason = "lane B4 connects the scoped import")]
#[derive(Debug)]
pub(crate) struct RetainedMessage {
    pub(crate) message: RenderOnlyMessage,
    /// One entry per pushed or skipped blob, by blob index; `entry_range` is always [`PRUNED_RANGE`].
    pub(crate) blob_slices: Vec<WireBlobSlice>,
    /// Covers `message` and `blob_slices`, and must live as long as they do.
    pub(crate) reservation: MemoryReservation,
}

/// Collects the records and blobs that a scoped render-only import keeps.
#[allow(dead_code, reason = "lane B4 connects the scoped import")]
#[derive(Debug)]
pub(crate) struct RetainedMessageBuilder<'a> {
    budget: &'a RequestMemoryBudget,
    message: Vec<u8>,
    blob_slices: Vec<WireBlobSlice>,
    reservation: MemoryReservation,
}

#[allow(dead_code, reason = "lane B4 connects the scoped import")]
impl<'a> RetainedMessageBuilder<'a> {
    pub(crate) fn new(budget: &'a RequestMemoryBudget) -> DesignResult<Self> {
        Ok(Self {
            budget,
            message: Vec::new(),
            blob_slices: Vec::new(),
            reservation: budget.try_reserve(0)?,
        })
    }

    /// Returns the place of the record in the retained message, for its `WireNodeSlice`.
    pub(crate) fn push_record(&mut self, bytes: &[u8]) -> DesignResult<WireByteRange> {
        self.append(bytes)
    }

    /// Keeps the payload of the next blob index.
    pub(crate) fn push_blob(&mut self, payload: &[u8]) -> DesignResult<()> {
        let payload_range = self.append(payload)?;
        self.push_blob_slice(payload_range)
    }

    /// Uses up the next blob index without keeping its payload.
    pub(crate) fn skip_blob(&mut self) -> DesignResult<()> {
        self.push_blob_slice(PRUNED_RANGE)
    }

    pub(crate) fn finish(self) -> DesignResult<RetainedMessage> {
        let Self {
            mut message,
            mut blob_slices,
            mut reservation,
            ..
        } = self;
        message.shrink_to_fit();
        blob_slices.shrink_to_fit();
        let slice_bytes = blob_slices.capacity() * size_of::<WireBlobSlice>();
        reservation.resize(message.capacity() + slice_bytes)?;
        Ok(RetainedMessage {
            message: RenderOnlyMessage::new(message),
            blob_slices,
            reservation,
        })
    }

    fn append(&mut self, bytes: &[u8]) -> DesignResult<WireByteRange> {
        let range = next_range(self.message.len(), bytes.len())?;
        reserve_charged(
            &mut self.message,
            bytes.len(),
            self.budget,
            &mut self.reservation,
        )?;
        self.message.extend_from_slice(bytes);
        Ok(range)
    }

    fn push_blob_slice(&mut self, payload_range: WireByteRange) -> DesignResult<()> {
        reserve_charged(&mut self.blob_slices, 1, self.budget, &mut self.reservation)?;
        self.blob_slices.push(WireBlobSlice {
            entry_range: PRUNED_RANGE,
            payload_range,
        });
        Ok(())
    }
}

/// The range of `len` bytes at `offset`, which must end before [`PRUNED_RANGE`].
#[allow(dead_code, reason = "lane B4 connects the scoped import")]
fn next_range(offset: usize, len: usize) -> DesignResult<WireByteRange> {
    let fits = |offset: u32, len: u32| {
        offset
            .checked_add(len)
            .is_some_and(|end| end < PRUNED_RANGE.offset)
    };
    match (u32::try_from(offset), u32::try_from(len)) {
        (Ok(offset), Ok(len)) if fits(offset, len) => Ok(WireByteRange::new(offset, len)),
        _ => Err(codec("render-only message exceeds u32 offsets")),
    }
}

/// Makes room for `additional` items, charging the new capacity to `reservation` before allocating it.
///
/// Growth is geometric while the budget allows it and exact once it does not.
#[allow(dead_code, reason = "lane B4 connects the scoped import")]
fn reserve_charged<T>(
    items: &mut Vec<T>,
    additional: usize,
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<()> {
    let capacity = items.capacity();
    let needed = items.len().saturating_add(additional);
    if needed <= capacity {
        return Ok(());
    }
    let charged = reservation.bytes();
    let mut charge = |target: usize| -> DesignResult<usize> {
        let total = target
            .checked_sub(capacity)
            .and_then(|slots| slots.checked_mul(size_of::<T>()))
            .and_then(|bytes| bytes.checked_add(charged))
            .ok_or(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                actual: u64::MAX,
                max: budget.limit_bytes() as u64,
            })?;
        reservation.resize(total).map(|()| target)
    };
    let target = charge(capacity.saturating_mul(2).max(needed))
        .or_else(|_| charge((capacity + capacity / 8).max(needed)))
        .or_else(|_| charge(needed))?;
    items.reserve_exact(target - items.len());
    charge(items.capacity()).map(|_| ())
}

#[allow(dead_code, reason = "lane B4 connects the scoped import")]
fn codec(message: impl Into<String>) -> DesignError {
    DesignError::Codec(message.into())
}

impl fmt::Debug for RenderOnlyMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RenderOnlyMessage({} bytes)", self.0.len())
    }
}

pub(super) fn refuse_to_serialize<S: Serializer>(
    _: &Option<RenderOnlyMessage>,
    _: S,
) -> Result<S::Ok, S::Error> {
    Err(serde::ser::Error::custom(REFUSAL))
}

impl CompactWireStore {
    pub(crate) fn is_render_only(&self) -> bool {
        self.render_only.is_some()
    }

    /// Every path that exports, saves or merges a document goes through this check.
    pub(crate) fn require_exportable(&self) -> DesignResult<()> {
        if self.is_render_only() {
            return Err(DesignError::UnsupportedFeature(REFUSAL.to_owned()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: usize = 1024 * 1024;

    fn read(reader: &RetainedRecordReader, range: WireByteRange) -> DesignResult<Vec<u8>> {
        reader.with_record(range, |bytes| Ok(bytes.to_vec()))
    }

    fn assert_codec_error<T: fmt::Debug>(result: DesignResult<T>, part: &str) {
        match result {
            Err(DesignError::Codec(message)) => assert!(message.contains(part), "{message}"),
            other => panic!("expected a codec error, got {other:?}"),
        }
    }

    #[test]
    fn new_and_share_hand_out_the_message_itself() {
        let message = RenderOnlyMessage::new(vec![1, 2, 3]);
        assert_eq!(*message.share(), [1, 2, 3]);
        assert!(Arc::ptr_eq(&message.share(), &message.clone().share()));
        assert_eq!(message, RenderOnlyMessage::new(vec![1, 2, 3]));
        assert_ne!(message, RenderOnlyMessage::new(vec![1, 2]));
        assert_eq!(format!("{message:?}"), "RenderOnlyMessage(3 bytes)");
    }

    #[test]
    fn records_and_blobs_round_trip_in_any_order() {
        let budget = RequestMemoryBudget::new(MIB);
        let mut builder = RetainedMessageBuilder::new(&budget).unwrap();
        let first = builder.push_record(b"first").unwrap();
        builder.push_blob(b"blob 0").unwrap();
        builder.skip_blob().unwrap();
        let second = builder.push_record(b"second record").unwrap();
        builder.push_blob(b"").unwrap();
        let retained = builder.finish().unwrap();

        let reader = retained.message.record_reader(&budget).unwrap();
        assert_eq!(read(&reader, first).unwrap(), b"first");
        assert_eq!(read(&reader, second).unwrap(), b"second record");

        let [kept, pruned, empty] = retained.blob_slices[..] else {
            panic!("expected three blobs, got {:?}", retained.blob_slices);
        };
        assert_eq!(retained.message.blob_payload(kept).unwrap(), b"blob 0");
        assert_eq!(retained.message.blob_payload(empty).unwrap(), b"");
        assert_codec_error(retained.message.blob_payload(pruned), "pruned");
        assert_eq!(pruned.payload_range, PRUNED_RANGE);
        assert!(
            retained
                .blob_slices
                .iter()
                .all(|s| s.entry_range == PRUNED_RANGE)
        );
    }

    #[test]
    fn ranges_outside_the_message_are_errors() {
        let budget = RequestMemoryBudget::new(MIB);
        let mut message = RenderOnlyMessage::new(vec![0; 8]);
        let reader = message.record_reader(&budget).unwrap();
        for range in [
            WireByteRange::new(4, 5),
            WireByteRange::new(9, 0),
            WireByteRange::new(u32::MAX, u32::MAX),
            PRUNED_RANGE,
        ] {
            let slice = WireBlobSlice {
                entry_range: PRUNED_RANGE,
                payload_range: range,
            };
            let mut reservation = budget.try_reserve(8).unwrap();
            assert_codec_error(read(&reader, range), "record range");
            assert_codec_error(message.blob_payload(slice), "blob");
            assert_codec_error(
                message.retain_records(&[range], &mut reservation),
                "record range",
            );
        }
    }

    #[test]
    fn retaining_records_checks_the_list_and_keeps_everything() {
        let budget = RequestMemoryBudget::new(MIB);
        let mut message = RenderOnlyMessage::new(b"onetwo".to_vec());
        let mut reservation = budget.try_reserve(100).unwrap();
        let (one, two) = (WireByteRange::new(0, 3), WireByteRange::new(3, 3));
        message
            .retain_records(&[one, two], &mut reservation)
            .unwrap();
        message.retain_records(&[two], &mut reservation).unwrap();
        assert_eq!(reservation.bytes(), 100);
        assert_eq!(*message.share(), *b"onetwo");
        assert!(matches!(
            message.retain_records(&[two, one], &mut reservation),
            Err(DesignError::Internal(_))
        ));
    }

    #[test]
    fn reservation_covers_what_is_held_and_ends_with_it() {
        let budget = RequestMemoryBudget::new(MIB);
        let mut builder = RetainedMessageBuilder::new(&budget).unwrap();
        for i in 0..200_usize {
            builder.push_record(&vec![7; i]).unwrap();
            builder.push_blob(&[9; 10]).unwrap();
            let slots = builder.blob_slices.capacity() * size_of::<WireBlobSlice>();
            assert_eq!(budget.current_bytes(), builder.message.capacity() + slots);
        }
        let retained = builder.finish().unwrap();
        let slots = retained.blob_slices.capacity() * size_of::<WireBlobSlice>();
        assert!(retained.message.retained_bytes() >= 200 * 199 / 2 + 2_000);
        assert_eq!(
            retained.reservation.bytes(),
            retained.message.retained_bytes() + slots
        );
        assert_eq!(budget.current_bytes(), retained.reservation.bytes());
        drop(retained);
        assert_eq!(budget.current_bytes(), 0);
    }

    #[test]
    fn a_budget_that_is_too_small_fails_and_keeps_what_was_pushed() {
        let budget = RequestMemoryBudget::new(100);
        let mut builder = RetainedMessageBuilder::new(&budget).unwrap();
        let kept = builder.push_record(&[1; 60]).unwrap();
        // Doubling would not fit here, an exact fit does.
        builder.push_record(&[2; 30]).unwrap();
        assert!(matches!(
            builder.push_record(&[3; 11]),
            Err(DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                ..
            })
        ));
        assert!(matches!(
            builder.skip_blob(),
            Err(DesignError::LimitExceeded { .. })
        ));
        assert!(budget.peak_bytes() <= 100);
        let retained = builder.finish().unwrap();
        let reader = retained.message.record_reader(&budget).unwrap();
        assert_eq!(read(&reader, kept).unwrap(), [1; 60]);
        drop((reader, retained));
        assert_eq!(budget.current_bytes(), 0);
    }

    #[test]
    fn offsets_stop_before_the_pruned_marker() {
        let max = u32::MAX as usize;
        assert_eq!(
            next_range(max - 2, 1).unwrap(),
            WireByteRange::new(u32::MAX - 2, 1)
        );
        for (offset, len) in [(max - 1, 1), (max, 0), (1, max), (usize::MAX, 1)] {
            assert_codec_error(next_range(offset, len), "u32 offsets");
        }
    }

    #[test]
    fn the_reader_can_be_shared_between_threads() {
        fn assert_shareable<T: Send + Sync + 'static>(_: &T) {}
        let budget = RequestMemoryBudget::new(MIB);
        let reader = RenderOnlyMessage::new(vec![5; 4])
            .record_reader(&budget)
            .unwrap();
        assert_shareable(&reader);
        assert_eq!(read(&reader, WireByteRange::new(1, 2)).unwrap(), [5, 5]);
    }
}
