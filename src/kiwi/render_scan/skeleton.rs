//! The index of a whole message: hierarchy, references and ids of every record, without their content.
use std::collections::BTreeMap;

use crate::error::{DesignError, DesignResult};
use crate::ir::{SourceId, WireBlobSlice, WireByteRange, WireGuid};
use crate::kiwi::schema_table::KiwiSchema;
use crate::limits::{MemoryReservation, RequestMemoryBudget};

use super::RecordSink;

/// How pass 1 of the import sorts a record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum RecordClass {
    /// `DOCUMENT`.
    Document,
    /// `CANVAS` without `internalOnly`; pass 1 takes one with a `styleType` for a `Style`.
    Canvas,
    /// `CANVAS` with `internalOnly`.
    InternalCanvas,
    /// `VARIABLE_SET`.
    VariableSet,
    /// `VARIABLE`.
    Variable,
    /// Any type not above, or `CANVAS`, with a `styleType` of `FILL`, `TEXT`, `EFFECT` or `GRID`.
    Style,
    /// Every other record with a `guid`.
    Scene,
    /// A record without a `guid`, which pass 1 skips.
    Other,
}

/// One `NodeChange`, REMOVED and superseded ones included.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SkeletonNode {
    pub(crate) guid: WireGuid,
    pub(crate) parent: Option<WireGuid>,
    /// Place of the record in the decompressed message.
    pub(crate) range: WireByteRange,
    pub(crate) record_order: u32,
    pub(crate) class: RecordClass,
    /// The record itself uses a variable or a shared style.
    pub(crate) binds: bool,
    pub(crate) is_removed: bool,
}

const _: () = assert!(std::mem::size_of::<SkeletonNode>() == 36);

/// Where the lists of one node end; each starts where that of the previous node ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct NodeSpan {
    /// End in [`Skeleton::refs`].
    pub(crate) refs_end: u32,
    /// End in [`Skeleton::blob_refs`].
    pub(crate) blob_refs_end: u32,
    /// End in [`Skeleton::positions`], in bytes.
    pub(crate) position_end: u32,
}

/// Everything [`super::select_records`] needs to know about a message.
#[derive(Debug)]
pub(crate) struct Skeleton {
    /// `nodes[i].record_order == i`.
    pub(crate) nodes: Vec<SkeletonNode>,
    /// Only the GUIDs the closure follows; those under fields it must not follow are already left out.
    pub(crate) refs: Vec<WireGuid>,
    /// Every blob index in a record, including those under `derivedTextData`.
    pub(crate) blob_refs: Vec<u32>,
    /// One entry per node.
    pub(crate) ref_spans: Vec<NodeSpan>,
    /// `parentIndex.position` of every node, joined.
    pub(crate) positions: String,
    /// Final ids over the whole file, disambiguated as a full import does; nodes without one are absent.
    pub(crate) semantic_ids: BTreeMap<WireGuid, SourceId>,
    /// Payload ranges in the decompressed message, by blob index.
    pub(crate) blob_ranges: Vec<WireByteRange>,
    pub(crate) reservation: MemoryReservation,
}

impl Skeleton {
    /// GUIDs the closure follows from `node`; empty when `node` is out of range.
    pub(crate) fn refs_of(&self, node: u32) -> &[WireGuid] {
        let (start, end) = self.spans_around(node);
        between(&self.refs, start.refs_end, end.refs_end)
    }

    /// Blob indices used by `node`; empty when `node` is out of range.
    pub(crate) fn blob_refs_of(&self, node: u32) -> &[u32] {
        let (start, end) = self.spans_around(node);
        between(&self.blob_refs, start.blob_refs_end, end.blob_refs_end)
    }

    /// `parentIndex.position` of `node`; empty when it has none or `node` is out of range.
    pub(crate) fn position_of(&self, node: u32) -> &str {
        let (start, end) = self.spans_around(node);
        self.positions
            .get(start.position_end as usize..end.position_end as usize)
            .unwrap_or_default()
    }

    /// Whether the file has this GUID, kept or not; false once its last record is REMOVED, as in a full import.
    ///
    /// A linear scan until B2 indexes it.
    pub(crate) fn contains_guid(&self, guid: WireGuid) -> bool {
        self.nodes
            .iter()
            .rfind(|node| node.guid == guid && node.class != RecordClass::Other)
            .is_some_and(|node| !node.is_removed)
    }

    fn spans_around(&self, node: u32) -> (NodeSpan, NodeSpan) {
        let at = node as usize;
        let Some(&end) = self.ref_spans.get(at) else {
            return (NodeSpan::default(), NodeSpan::default());
        };
        let previous = at.checked_sub(1).and_then(|i| self.ref_spans.get(i));
        (previous.copied().unwrap_or_default(), end)
    }
}

fn between<T>(items: &[T], start: u32, end: u32) -> &[T] {
    items.get(start as usize..end as usize).unwrap_or_default()
}

/// Builds a [`Skeleton`] from the first walk over a message.
#[derive(Debug)]
pub(crate) struct SkeletonBuilder<'a> {
    schema: &'a KiwiSchema,
    budget: &'a RequestMemoryBudget,
    reservation: MemoryReservation,
}

impl<'a> SkeletonBuilder<'a> {
    pub(crate) fn new(
        schema: &'a KiwiSchema,
        budget: &'a RequestMemoryBudget,
    ) -> DesignResult<Self> {
        Ok(Self {
            schema,
            budget,
            reservation: budget.try_reserve(0)?,
        })
    }

    /// Records must come in `record_order`, starting at 0.
    pub(crate) fn push_record(
        &mut self,
        bytes: &[u8],
        range: WireByteRange,
        record_order: u32,
    ) -> DesignResult<()> {
        let _ = (bytes, range, record_order);
        Err(unwritten("push_record"))
    }

    /// Payload ranges must come in blob order, starting at 0.
    pub(crate) fn push_blob_range(&mut self, range: WireByteRange, index: u32) -> DesignResult<()> {
        let _ = (range, index);
        Err(unwritten("push_blob_range"))
    }

    /// Assigns the semantic ids, which need the whole file.
    pub(crate) fn finish(self) -> DesignResult<Skeleton> {
        Err(unwritten("finish"))
    }
}

impl RecordSink for SkeletonBuilder<'_> {
    fn push_record(
        &mut self,
        bytes: &[u8],
        range: WireByteRange,
        record_order: u32,
    ) -> DesignResult<()> {
        SkeletonBuilder::push_record(self, bytes, range, record_order)
    }

    fn push_blob(&mut self, _payload: &[u8], slice: WireBlobSlice, index: u32) -> DesignResult<()> {
        self.push_blob_range(slice.payload_range, index)
    }
}

fn unwritten(method: &str) -> DesignError {
    DesignError::Internal(format!(
        "SkeletonBuilder::{method} is not written yet (lane B2)"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(record_order: u32, class: RecordClass) -> SkeletonNode {
        SkeletonNode {
            guid: WireGuid::new(1, record_order),
            parent: None,
            range: WireByteRange::default(),
            record_order,
            class,
            binds: false,
            is_removed: false,
        }
    }

    fn span(refs_end: u32, blob_refs_end: u32, position_end: u32) -> NodeSpan {
        NodeSpan {
            refs_end,
            blob_refs_end,
            position_end,
        }
    }

    #[test]
    fn a_guid_counts_only_while_its_last_record_is_live() {
        let record = |record_order, local_id, is_removed| SkeletonNode {
            guid: WireGuid::new(1, local_id),
            is_removed,
            ..node(record_order, RecordClass::Scene)
        };
        let skeleton = Skeleton {
            nodes: vec![
                record(0, 8, false),
                record(1, 9, true),
                record(2, 8, true),
                record(3, 9, false),
            ],
            refs: Vec::new(),
            blob_refs: Vec::new(),
            ref_spans: vec![NodeSpan::default(); 4],
            positions: String::new(),
            semantic_ids: BTreeMap::new(),
            blob_ranges: Vec::new(),
            reservation: RequestMemoryBudget::new(0).try_reserve(0).unwrap(),
        };
        assert!(!skeleton.contains_guid(WireGuid::new(1, 8)));
        assert!(skeleton.contains_guid(WireGuid::new(1, 9)));
    }

    #[test]
    fn accessors_split_the_shared_lists_by_node() {
        let (a, b, c) = (
            WireGuid::new(7, 1),
            WireGuid::new(7, 2),
            WireGuid::new(7, 3),
        );
        let skeleton = Skeleton {
            nodes: vec![
                node(0, RecordClass::Scene),
                node(1, RecordClass::Scene),
                node(2, RecordClass::Other),
            ],
            refs: vec![a, b, c],
            blob_refs: vec![5, 6],
            ref_spans: vec![span(2, 0, 1), span(2, 2, 1), span(3, 2, 3)],
            positions: "!ab".to_owned(),
            semantic_ids: BTreeMap::new(),
            blob_ranges: Vec::new(),
            reservation: RequestMemoryBudget::new(0).try_reserve(0).unwrap(),
        };
        let refs: Vec<_> = (0..4).map(|i| skeleton.refs_of(i)).collect();
        let none: &[WireGuid] = &[];
        assert_eq!(refs, [&[a, b][..], none, &[c], none]);
        let blobs: Vec<_> = (0..4).map(|i| skeleton.blob_refs_of(i)).collect();
        let none: &[u32] = &[];
        assert_eq!(blobs, [none, &[5, 6], none, none]);
        let positions: Vec<_> = (0..4).map(|i| skeleton.position_of(i)).collect();
        assert_eq!(positions, ["!", "", "ab", ""]);
        assert!(skeleton.refs_of(u32::MAX).is_empty());
        assert!(skeleton.contains_guid(WireGuid::new(1, 1)));
        assert!(!skeleton.contains_guid(WireGuid::new(1, 2)));
        assert!(!skeleton.contains_guid(a));
    }
}
