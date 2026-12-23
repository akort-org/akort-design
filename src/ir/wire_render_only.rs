//! Marks a wire store that was imported only to render and must never be exported, saved or merged.
use std::fmt;
use std::io::{self, Read as _, Write as _};
use std::ops::Range;
use std::sync::{Arc, Mutex, PoisonError};

use flate2::Compression;
use flate2::bufread::DeflateDecoder;
use flate2::write::DeflateEncoder;
use serde::Serializer;

use crate::error::{DesignError, DesignResult};
use crate::ir::{CompactWireStore, RenderFacts, WireBlobSlice, WireByteRange};
use crate::kiwi::wire::{DEFLATE_ENCODE_SCRATCH_BYTES, DEFLATE_INFLATE_SCRATCH_BYTES};
use crate::limits::{MemoryReservation, RequestMemoryBudget};

const REFUSAL: &str =
    "this document was imported for rendering only and cannot be exported, saved or merged";

/// Stands for bytes a render-only import did not keep; no message can hold it, so reading it is an error.
pub(crate) const PRUNED_RANGE: WireByteRange = WireByteRange::new(u32::MAX, 0);

/// Records are compressed together up to this many bytes; a larger record gets a block of its own.
const BLOCK_BYTES: usize = 64 * 1024;

/// What a render-only import kept of the Kiwi message; only this crate can create one.
#[derive(Clone, PartialEq, Eq)]
pub struct RenderOnlyMessage(Arc<BlockMessage>);

/// Compressed records, blobs in an offset space of their own, and stored geometry.
struct BlockMessage {
    records: RecordBlocks,
    blob_data: Vec<u8>,
    facts: RenderFacts,
    compiled_from_akdesign: bool,
    /// Pays for a compaction.
    budget: RequestMemoryBudget,
}

impl PartialEq for BlockMessage {
    fn eq(&self, other: &Self) -> bool {
        self.records == other.records
            && self.blob_data == other.blob_data
            && self.facts == other.facts
            && self.compiled_from_akdesign == other.compiled_from_akdesign
    }
}

impl Eq for BlockMessage {}

impl RenderOnlyMessage {
    /// A reader of records that shares this message; `budget` pays for what the reader caches.
    pub(crate) fn record_reader(
        &self,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<RetainedRecordReader> {
        Ok(RetainedRecordReader {
            message: self.clone(),
            budget: budget.clone(),
            cached: Mutex::new(None),
        })
    }

    /// The payload that `slice.payload_range` names; a pruned or out-of-range slice is an error.
    pub(crate) fn blob_payload(&self, slice: WireBlobSlice) -> DesignResult<&[u8]> {
        if slice.payload_range == PRUNED_RANGE {
            return Err(codec("blob was pruned from this render-only import"));
        }
        let range = slice.payload_range;
        range
            .as_range()
            .and_then(|at| self.0.blob_data.get(at))
            .ok_or_else(|| out_of_bounds(range, "blob"))
    }

    /// Drops every record not in `keep`, which is sorted by offset, and shrinks `reservation` by the bytes freed.
    ///
    /// Kept ranges and all blobs stay valid; reading a dropped record becomes an error. `reservation` may cover
    /// more than this message. An error changes nothing; a clone or a live reader of the message is one, because
    /// it would keep the old records alive.
    pub(crate) fn retain_records(
        &mut self,
        keep: &[WireByteRange],
        reservation: &mut MemoryReservation,
    ) -> DesignResult<()> {
        if !keep.is_sorted_by_key(|range| range.offset) {
            return Err(internal("records to retain are not sorted by offset"));
        }
        self.0.records.check_kept(keep)?;
        self.check_covered(reservation)?;
        let message = Arc::get_mut(&mut self.0)
            .ok_or_else(|| internal("render-only message is shared and cannot drop records"))?;

        let mut charge = message.budget.try_reserve(0)?;
        let records = message
            .records
            .compacted(keep, &message.budget, &mut charge)?;
        charge.resize(records.heap_bytes())?;
        let uncharged = reservation.bytes() - message.records.heap_bytes();
        message.records = records;
        reservation.resize(uncharged)?;
        reservation.absorb(charge);
        Ok(())
    }

    /// The stored geometry; empty until the import attaches it.
    pub fn render_facts(&self) -> &RenderFacts {
        &self.0.facts
    }

    /// Whether this render-only import came from compiling an `.akdesign` document.
    pub fn is_compiled_from_akdesign(&self) -> bool {
        self.0.compiled_from_akdesign
    }

    /// Marks this uniquely owned message as compiled from `.akdesign` so layout runs through the engine.
    pub(crate) fn mark_compiled_from_akdesign(&mut self) {
        if let Some(message) = Arc::get_mut(&mut self.0) {
            message.compiled_from_akdesign = true;
        }
    }

    /// Shrinks `facts`, shrinks `charge` to their heap bytes and moves it into `reservation`, which covers this message.
    ///
    /// An error changes nothing; a shared message, a second attachment and a charge or reservation that covers
    /// too little are errors.
    pub(crate) fn attach_render_facts(
        &mut self,
        mut facts: RenderFacts,
        mut charge: MemoryReservation,
        reservation: &mut MemoryReservation,
    ) -> DesignResult<()> {
        self.check_covered(reservation)?;
        let message = Arc::get_mut(&mut self.0)
            .ok_or_else(|| internal("render-only message is shared and cannot take facts"))?;
        if !message.facts.is_empty() {
            return Err(internal("render-only message already has facts"));
        }
        facts.shrink_to_fit();
        let held = facts.heap_bytes();
        if charge.bytes() < held {
            return Err(internal("charge does not cover the render facts"));
        }
        charge.resize(held)?;
        message.facts = facts;
        reservation.absorb(charge);
        Ok(())
    }

    fn check_covered(&self, reservation: &MemoryReservation) -> DesignResult<()> {
        if reservation.bytes() < self.retained_bytes() {
            return Err(internal(
                "reservation does not cover the render-only message",
            ));
        }
        Ok(())
    }

    /// Heap bytes charged for the message.
    pub(crate) fn retained_bytes(&self) -> usize {
        self.0.records.heap_bytes() + self.0.blob_data.capacity() + self.0.facts.heap_bytes()
    }
}

/// Records of a message, compressed in blocks that each hold whole records.
#[derive(Debug, Default, PartialEq, Eq)]
struct RecordBlocks {
    blocks: Vec<Block>,
    /// Sorted by `offset` and without overlaps.
    extents: Vec<Extent>,
}

#[derive(Debug, PartialEq, Eq)]
struct Block {
    deflated: Box<[u8]>,
    raw_len: u32,
}

/// Neighbouring records: `len` bytes at `offset` in the record stream, found at `at` in the inflated `block`.
#[derive(Debug, PartialEq, Eq)]
struct Extent {
    offset: u32,
    len: u32,
    block: u32,
    at: u32,
}

impl RecordBlocks {
    /// The block that holds all of `range`, and its place there; no record is empty, so an empty range has none.
    fn locate(&self, range: WireByteRange) -> DesignResult<(usize, Range<usize>)> {
        let after = self
            .extents
            .partition_point(|extent| extent.offset <= range.offset);
        after
            .checked_sub(1)
            .and_then(|index| {
                let extent = &self.extents[index];
                let skipped = range.offset - extent.offset;
                let left = extent.len.checked_sub(skipped)?;
                let at = (extent.at + skipped) as usize;
                (range.len > 0 && range.len <= left)
                    .then(|| (extent.block as usize, at..at + range.len as usize))
            })
            .ok_or_else(|| out_of_bounds(range, "record"))
    }

    fn inflate(&self, index: usize, budget: &RequestMemoryBudget) -> DesignResult<InflatedBlock> {
        let Block { deflated, raw_len } = &self.blocks[index];
        let raw_len = *raw_len as usize;
        let corrupt = |err: io::Error| codec(format!("render-only block inflate failed: {err}"));
        let _scratch = budget.try_reserve(DEFLATE_INFLATE_SCRATCH_BYTES)?;
        let reservation = budget.try_reserve(raw_len)?;
        let mut bytes = vec![0_u8; raw_len];
        let mut decoder = DeflateDecoder::new(&deflated[..]);
        decoder.read_exact(&mut bytes).map_err(corrupt)?;
        if decoder.read(&mut [0_u8]).map_err(corrupt)? != 0 {
            return Err(codec("render-only block inflates past its recorded length"));
        }
        Ok(InflatedBlock {
            index,
            bytes,
            _reservation: reservation,
        })
    }

    /// Compresses `raw` as the next block; an error leaves the blocks as they were.
    fn push_block(
        &mut self,
        raw: &[u8],
        budget: &RequestMemoryBudget,
        reservation: &mut MemoryReservation,
    ) -> DesignResult<()> {
        reserve_charged(&mut self.blocks, 1, budget, reservation)?;
        let block = deflate(raw, budget, reservation)?;
        self.blocks.push(block);
        Ok(())
    }

    /// Checks that every range of the sorted `keep` can be read and that none overlap, duplicates aside.
    fn check_kept(&self, keep: &[WireByteRange]) -> DesignResult<()> {
        for &range in keep {
            self.locate(range)?;
        }
        let overlap = |pair: &[WireByteRange]| {
            pair[0] != pair[1] && pair[1].offset - pair[0].offset < pair[0].len
        };
        if keep.windows(2).any(overlap) {
            return Err(internal("records to retain overlap"));
        }
        Ok(())
    }

    /// A copy of only the records in `keep`, which [`Self::check_kept`] accepted; `charge` covers at least the copy.
    fn compacted(
        &self,
        keep: &[WireByteRange],
        budget: &RequestMemoryBudget,
        charge: &mut MemoryReservation,
    ) -> DesignResult<Self> {
        let mut writer = BlockWriter::default();
        let mut source: Option<InflatedBlock> = None;
        let mut previous = None;
        for &range in keep {
            if previous.replace(range) == Some(range) {
                continue;
            }
            let (index, at) = self.locate(range)?;
            let block = match source.take().filter(|block| block.index == index) {
                Some(block) => block,
                None => self.inflate(index, budget)?,
            };
            writer.push(range, &block.bytes[at], budget, charge)?;
            source = Some(block);
        }
        drop(source);
        writer.finish(budget, charge)
    }

    fn heap_bytes(&self) -> usize {
        let deflated: usize = self.blocks.iter().map(|block| block.deflated.len()).sum();
        deflated
            + self.blocks.capacity() * size_of::<Block>()
            + self.extents.capacity() * size_of::<Extent>()
    }
}

/// Fills [`RecordBlocks`]; its reservation covers the blocks, the extents and the pending buffer.
#[derive(Debug, Default)]
struct BlockWriter {
    records: RecordBlocks,
    /// Whole records of the block that comes after `records.blocks`; their extents are already recorded.
    pending: Vec<u8>,
}

impl BlockWriter {
    /// Adds the record at `range`, which starts at or after the end of the one before; an error does not add it.
    fn push(
        &mut self,
        range: WireByteRange,
        bytes: &[u8],
        budget: &RequestMemoryBudget,
        reservation: &mut MemoryReservation,
    ) -> DesignResult<()> {
        if self.pending.len().saturating_add(bytes.len()) > BLOCK_BYTES {
            self.seal(budget, reservation)?;
        }
        reserve_charged(&mut self.records.extents, 1, budget, reservation)?;
        // Every block holds at least one byte of a stream with u32 offsets, so its index fits too.
        let block = self.records.blocks.len() as u32;
        let at = self.pending.len();
        if bytes.len() > BLOCK_BYTES {
            self.records.push_block(bytes, budget, reservation)?;
        } else {
            reserve_charged(&mut self.pending, BLOCK_BYTES - at, budget, reservation)?;
            self.pending.extend_from_slice(bytes);
        }
        let WireByteRange { offset, len } = range;
        match self.records.extents.last_mut() {
            Some(last) if last.block == block && last.offset + last.len == offset => {
                last.len += len;
            }
            _ => self.records.extents.push(Extent {
                offset,
                len,
                block,
                at: at as u32,
            }),
        }
        Ok(())
    }

    fn seal(
        &mut self,
        budget: &RequestMemoryBudget,
        reservation: &mut MemoryReservation,
    ) -> DesignResult<()> {
        if !self.pending.is_empty() {
            self.records
                .push_block(&self.pending, budget, reservation)?;
            self.pending.clear();
        }
        Ok(())
    }

    /// Leaves `reservation` too large by what this frees; the caller resizes it to what it holds.
    fn finish(
        mut self,
        budget: &RequestMemoryBudget,
        reservation: &mut MemoryReservation,
    ) -> DesignResult<RecordBlocks> {
        self.seal(budget, reservation)?;
        let mut records = self.records;
        records.blocks.shrink_to_fit();
        records.extents.shrink_to_fit();
        Ok(records)
    }
}

/// Compresses `raw` and charges the result to `reservation`; an error leaves `reservation` as it was.
fn deflate(
    raw: &[u8],
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<Block> {
    let raw_len =
        u32::try_from(raw.len()).map_err(|_| codec("render-only block exceeds u32 lengths"))?;
    // The bound of miniz: a tenth more and 128 bytes, plus one stored-block header.
    let bound = raw.len().saturating_add(raw.len() / 10).saturating_add(133);
    let _scratch = budget.try_reserve(DEFLATE_ENCODE_SCRATCH_BYTES)?;
    let mut charge = budget.try_reserve(bound)?;
    let mut output = vec![0_u8; bound];
    let mut encoder = DeflateEncoder::new(&mut output[..], Compression::fast());
    let unused = encoder
        .write_all(raw)
        .and_then(|()| encoder.finish())
        .map_err(|err| codec(format!("render-only block deflate failed: {err}")))?
        .len();
    output.truncate(bound - unused);
    let deflated = output.into_boxed_slice();
    charge.resize(deflated.len())?;
    reservation.absorb(charge);
    Ok(Block { deflated, raw_len })
}

/// One uncompressed block, charged for as long as anyone uses it.
#[derive(Debug)]
struct InflatedBlock {
    index: usize,
    bytes: Vec<u8>,
    _reservation: MemoryReservation,
}

/// Reads the records of a [`RenderOnlyMessage`], from any number of threads.
#[derive(Debug)]
pub(crate) struct RetainedRecordReader {
    message: RenderOnlyMessage,
    budget: RequestMemoryBudget,
    /// The block inflated last.
    cached: Mutex<Option<Arc<InflatedBlock>>>,
}

impl RetainedRecordReader {
    pub(crate) fn message(&self) -> &RenderOnlyMessage {
        &self.message
    }

    /// Lends the record at `range` to `read`; a range outside the message is an error and never calls `read`.
    pub(crate) fn with_record<T>(
        &self,
        range: WireByteRange,
        read: impl FnOnce(&[u8]) -> DesignResult<T>,
    ) -> DesignResult<T> {
        let records = &self.message.0.records;
        let (index, at) = records.locate(range)?;
        // The cache lock is free again here, so `read` may read other records.
        let block = self.block(records, index)?;
        read(&block.bytes[at])
    }

    fn block(&self, records: &RecordBlocks, index: usize) -> DesignResult<Arc<InflatedBlock>> {
        // A panic cannot leave the slot half written, so a poisoned lock is still good.
        let mut cached = self.cached.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(block) = &*cached
            && block.index == index
        {
            return Ok(Arc::clone(block));
        }
        *cached = None;
        let block = Arc::new(records.inflate(index, &self.budget)?);
        *cached = Some(Arc::clone(&block));
        Ok(block)
    }
}

/// What a [`RetainedMessageBuilder`] made.
#[derive(Debug)]
pub(crate) struct RetainedMessage {
    pub(crate) message: RenderOnlyMessage,
    /// One entry per pushed or skipped blob, by blob index; `entry_range` is always [`PRUNED_RANGE`].
    pub(crate) blob_slices: Vec<WireBlobSlice>,
    /// Covers `message` and `blob_slices`, and must live as long as they do.
    pub(crate) reservation: MemoryReservation,
}

/// Collects the records and blobs that a scoped render-only import keeps.
#[derive(Debug)]
pub(crate) struct RetainedMessageBuilder<'a> {
    budget: &'a RequestMemoryBudget,
    writer: BlockWriter,
    /// Uncompressed length of all records so far, which is the offset of the next one.
    record_bytes: usize,
    blob_data: Vec<u8>,
    blob_slices: Vec<WireBlobSlice>,
    reservation: MemoryReservation,
}

impl<'a> RetainedMessageBuilder<'a> {
    pub(crate) fn new(budget: &'a RequestMemoryBudget) -> DesignResult<Self> {
        Ok(Self {
            budget,
            writer: BlockWriter::default(),
            record_bytes: 0,
            blob_data: Vec::new(),
            blob_slices: Vec::new(),
            reservation: budget.try_reserve(0)?,
        })
    }

    /// Returns the place of the record in the retained message, for its `WireNodeSlice`; an empty one is an error.
    pub(crate) fn push_record(&mut self, bytes: &[u8]) -> DesignResult<WireByteRange> {
        if bytes.is_empty() {
            return Err(codec("a render-only record cannot be empty"));
        }
        let range = next_range(self.record_bytes, bytes.len())?;
        self.writer
            .push(range, bytes, self.budget, &mut self.reservation)?;
        self.record_bytes += bytes.len();
        Ok(range)
    }

    /// Keeps the payload of the next blob index.
    pub(crate) fn push_blob(&mut self, payload: &[u8]) -> DesignResult<()> {
        let payload_range = next_range(self.blob_data.len(), payload.len())?;
        // The slot comes first, so an error cannot leave a payload without one.
        reserve_charged(&mut self.blob_slices, 1, self.budget, &mut self.reservation)?;
        reserve_charged(
            &mut self.blob_data,
            payload.len(),
            self.budget,
            &mut self.reservation,
        )?;
        self.blob_data.extend_from_slice(payload);
        self.push_blob_slice(payload_range)
    }

    /// Uses up the next blob index without keeping its payload.
    pub(crate) fn skip_blob(&mut self) -> DesignResult<()> {
        self.push_blob_slice(PRUNED_RANGE)
    }

    pub(crate) fn finish(self) -> DesignResult<RetainedMessage> {
        let Self {
            budget,
            writer,
            mut blob_data,
            mut blob_slices,
            mut reservation,
            ..
        } = self;
        let records = writer.finish(budget, &mut reservation)?;
        blob_data.shrink_to_fit();
        blob_slices.shrink_to_fit();
        let message = RenderOnlyMessage(Arc::new(BlockMessage {
            records,
            blob_data,
            facts: RenderFacts::default(),
            compiled_from_akdesign: false,
            budget: budget.clone(),
        }));
        let slice_bytes = blob_slices.capacity() * size_of::<WireBlobSlice>();
        reservation.resize(message.retained_bytes() + slice_bytes)?;
        Ok(RetainedMessage {
            message,
            blob_slices,
            reservation,
        })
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
pub(super) fn reserve_charged<T>(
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

fn out_of_bounds(range: WireByteRange, what: &str) -> DesignError {
    let WireByteRange { offset, len } = range;
    codec(format!(
        "{what} range {offset}..+{len} is out of bounds of the render-only message"
    ))
}

fn codec(message: impl Into<String>) -> DesignError {
    DesignError::Codec(message.into())
}

fn internal(message: &str) -> DesignError {
    DesignError::Internal(message.to_owned())
}

impl fmt::Debug for RenderOnlyMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (blocks, blob_bytes) = (self.0.records.blocks.len(), self.0.blob_data.len());
        write!(
            f,
            "RenderOnlyMessage({blocks} record blocks, {blob_bytes} blob bytes)"
        )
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
#[path = "wire_render_only_tests.rs"]
mod tests;
