//! The index of a whole message: hierarchy, references and ids of every record, without their content.
use std::collections::BTreeMap;

use crate::error::{DesignError, DesignResult};
use crate::ir::{WireBlobSlice, WireByteRange, WireGuid};
use crate::kiwi::convert::semantic_id::SemanticId;
use crate::kiwi::schema_table::{
    FieldSelection, KiwiSchema, SchemaIndex, alloc_exact_vec_budgeted, push_budgeted,
};
use crate::limits::{MemoryReservation, RequestMemoryBudget};

use super::RecordSink;
use identity::Identities;
use walk::RecordPlan;

mod identity;
#[cfg(test)]
pub(super) mod tests;
mod walk;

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
    /// An effect in the record, of the node or of an override, is a background blur, shown or not.
    pub(crate) blurs_backdrop: bool,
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
    /// Only the GUIDs the closure follows; those under fields it must not follow, and those of no live record,
    /// are already left out.
    pub(crate) refs: Vec<WireGuid>,
    /// Every blob index in a record, including those under `derivedTextData`.
    pub(crate) blob_refs: Vec<u32>,
    /// One entry per node.
    pub(crate) ref_spans: Vec<NodeSpan>,
    /// `parentIndex.position` of every node, joined.
    pub(crate) positions: String,
    /// Final ids over the whole file, disambiguated as a full import does; nodes without one are absent.
    pub(crate) semantic_ids: BTreeMap<WireGuid, SemanticId>,
    /// Payload ranges in the decompressed message, by blob index.
    pub(crate) blob_ranges: Vec<WireByteRange>,
    /// The last record of every GUID unless it is REMOVED, sorted by GUID: the records a full import reads.
    live: Vec<u32>,
    /// The live records that have a parent, sorted by parent and then in record order.
    children: Vec<u32>,
    /// Hidden duplicates on an internal canvas, mapped to the visible master they repeat.
    twins: BTreeMap<u32, u32>,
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

    /// The record a full import reads for `guid`; none once its last record is REMOVED.
    pub(super) fn live_record(&self, guid: WireGuid) -> Option<u32> {
        find_live(&self.nodes, &self.live, guid)
    }

    /// Every record a full import reads, sorted by GUID.
    pub(super) fn live_records(&self) -> &[u32] {
        &self.live
    }

    pub(super) fn node(&self, record: u32) -> &SkeletonNode {
        &self.nodes[record as usize]
    }

    pub(super) fn parent_of(&self, record: u32) -> Option<u32> {
        self.live_record(self.node(record).parent?)
    }

    /// Live children in record order.
    pub(super) fn children_of(&self, record: u32) -> &[u32] {
        let guid = Some(self.node(record).guid);
        let start = self
            .children
            .partition_point(|&c| self.node(c).parent < guid);
        let rest = &self.children[start..];
        let len = rest.partition_point(|&c| self.node(c).parent == guid);
        &rest[..len]
    }

    /// The visible master that `record`, a hidden duplicate on an internal canvas, repeats.
    pub(super) fn visible_twin(&self, record: u32) -> Option<u32> {
        self.twins.get(&record).copied()
    }

    /// A live `CANVAS` that the import turns into a page.
    pub(super) fn is_page(&self, record: u32) -> bool {
        self.node(record).class == RecordClass::Canvas && !self.is_on_internal_canvas(record)
    }

    fn is_on_internal_canvas(&self, record: u32) -> bool {
        self.parent_of(record)
            .is_some_and(|parent| self.node(parent).class == RecordClass::InternalCanvas)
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

/// Nodes that the lists of a [`SkeletonBuilder`] grow by at least.
const MIN_GROWTH: usize = 1024;

fn between<T>(items: &[T], start: u32, end: u32) -> &[T] {
    items.get(start as usize..end as usize).unwrap_or_default()
}

fn codec(message: impl Into<String>) -> DesignError {
    DesignError::Codec(message.into())
}

fn to_u32(len: usize) -> DesignResult<u32> {
    u32::try_from(len).map_err(|_| codec("skeleton list exceeds u32::MAX"))
}

/// Sorts what one record added after `start` and drops repeats.
fn sort_and_dedup_tail<T: Copy + Ord>(items: &mut Vec<T>, start: usize) {
    items[start..].sort_unstable();
    let mut len = start;
    for at in start..items.len() {
        if len == start || items[at] != items[len - 1] {
            items[len] = items[at];
            len += 1;
        }
    }
    items.truncate(len);
}

fn shrink<T>(items: &mut Vec<T>, reservation: &mut MemoryReservation) -> DesignResult<()> {
    let before = items.capacity();
    items.shrink_to_fit();
    let freed = (before - items.capacity()).saturating_mul(size_of::<T>());
    reservation.resize(reservation.bytes().saturating_sub(freed))
}

fn find_live(nodes: &[SkeletonNode], live: &[u32], guid: WireGuid) -> Option<u32> {
    let at = live.binary_search_by_key(&guid, |&record| nodes[record as usize].guid);
    at.ok().map(|at| live[at])
}

/// The last record of every GUID, without those that are REMOVED, sorted by GUID.
fn live_by_guid(
    nodes: &[SkeletonNode],
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<Vec<u32>> {
    let mut live: Vec<u32> = alloc_exact_vec_budgeted(nodes.len(), budget, reservation)?;
    let with_guid = nodes.iter().filter(|node| node.class != RecordClass::Other);
    live.extend(with_guid.map(|node| node.record_order));
    live.sort_unstable_by_key(|&record| (nodes[record as usize].guid, record));
    let mut kept = 0;
    for at in 0..live.len() {
        let node = &nodes[live[at] as usize];
        let is_last = live
            .get(at + 1)
            .is_none_or(|&next| nodes[next as usize].guid != node.guid);
        if is_last && !node.is_removed {
            live[kept] = live[at];
            kept += 1;
        }
    }
    live.truncate(kept);
    shrink(&mut live, reservation)?;
    Ok(live)
}

fn children_by_parent(
    nodes: &[SkeletonNode],
    live: &[u32],
    budget: &RequestMemoryBudget,
    reservation: &mut MemoryReservation,
) -> DesignResult<Vec<u32>> {
    let parent = |record: u32| nodes[record as usize].parent;
    let mut children: Vec<u32> = alloc_exact_vec_budgeted(live.len(), budget, reservation)?;
    children.extend(
        live.iter()
            .copied()
            .filter(|&record| parent(record).is_some()),
    );
    children.sort_unstable_by_key(|&record| (parent(record), record));
    shrink(&mut children, reservation)?;
    Ok(children)
}

/// Builds a [`Skeleton`] from the first walk over a message.
#[derive(Debug)]
pub(crate) struct SkeletonBuilder<'a> {
    index: SchemaIndex<'a>,
    plan: RecordPlan,
    plugin_data: FieldSelection,
    _schema_reservation: MemoryReservation,
    budget: &'a RequestMemoryBudget,
    nodes: Vec<SkeletonNode>,
    refs: Vec<WireGuid>,
    blob_refs: Vec<u32>,
    ref_spans: Vec<NodeSpan>,
    positions: String,
    blob_ranges: Vec<WireByteRange>,
    identities: Identities,
    reservation: MemoryReservation,
}

impl<'a> SkeletonBuilder<'a> {
    pub(crate) fn new(
        schema: &'a KiwiSchema,
        budget: &'a RequestMemoryBudget,
    ) -> DesignResult<Self> {
        let schema_bytes = SchemaIndex::estimated_bytes(schema)
            .saturating_add(RecordPlan::estimated_bytes(schema));
        let _schema_reservation = budget.try_reserve(schema_bytes)?;
        Ok(Self {
            index: SchemaIndex::new(schema),
            plan: RecordPlan::new(schema)?,
            plugin_data: FieldSelection::new(schema, "NodeChange", &["pluginData"])?,
            _schema_reservation,
            budget,
            nodes: Vec::new(),
            refs: Vec::new(),
            blob_refs: Vec::new(),
            ref_spans: Vec::new(),
            positions: String::new(),
            blob_ranges: Vec::new(),
            identities: Identities {
                raw_ids: BTreeMap::new(),
                masters: Vec::new(),
                reservation: budget.try_reserve(0)?,
            },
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
        if record_order as usize != self.nodes.len() {
            return Err(DesignError::Internal(format!(
                "record {record_order} pushed after {} records",
                self.nodes.len()
            )));
        }
        let (first_ref, first_blob_ref) = (self.refs.len(), self.blob_refs.len());
        let (head, binds) = self.scan(bytes)?;
        sort_and_dedup_tail(&mut self.refs, first_ref);
        sort_and_dedup_tail(&mut self.blob_refs, first_blob_ref);

        let node = SkeletonNode {
            guid: head.guid.unwrap_or_default(),
            parent: head.parent,
            range,
            record_order,
            class: self.plan.class_of(&head),
            binds,
            is_removed: head.phase.is_some() && head.phase == self.plan.removed,
            blurs_backdrop: head.blurs_backdrop,
        };
        let span = NodeSpan {
            refs_end: to_u32(self.refs.len())?,
            blob_refs_end: to_u32(self.blob_refs.len())?,
            position_end: to_u32(self.positions.len())?,
        };
        self.identify_record(bytes, &head, &node)?;
        let (budget, reservation) = (self.budget, &mut self.reservation);
        // Doubling would hold up to twice the largest lists during the pass that has the least room.
        let target_len = self.nodes.len() + self.nodes.len() / 8 + MIN_GROWTH;
        push_budgeted(&mut self.nodes, node, target_len, budget, reservation)?;
        push_budgeted(&mut self.ref_spans, span, target_len, budget, reservation)
    }

    /// Payload ranges must come in blob order, starting at 0.
    pub(crate) fn push_blob_range(&mut self, range: WireByteRange, index: u32) -> DesignResult<()> {
        if index as usize != self.blob_ranges.len() {
            return Err(DesignError::Internal(format!(
                "blob {index} pushed after {} blobs",
                self.blob_ranges.len()
            )));
        }
        push_budgeted(
            &mut self.blob_ranges,
            range,
            usize::MAX,
            self.budget,
            &mut self.reservation,
        )
    }

    /// Assigns the semantic ids, which need the whole file.
    pub(crate) fn finish(self) -> DesignResult<Skeleton> {
        let Self {
            index,
            plan,
            _schema_reservation: schema_reservation,
            budget,
            mut nodes,
            mut refs,
            mut blob_refs,
            mut ref_spans,
            mut positions,
            mut blob_ranges,
            identities,
            mut reservation,
            ..
        } = self;
        drop((index, plan, schema_reservation));
        shrink(&mut nodes, &mut reservation)?;
        shrink(&mut ref_spans, &mut reservation)?;
        shrink(&mut blob_refs, &mut reservation)?;
        shrink(&mut blob_ranges, &mut reservation)?;
        let spare = positions.capacity();
        positions.shrink_to_fit();
        let spare = spare - positions.capacity();
        reservation.resize(reservation.bytes().saturating_sub(spare))?;

        let live = live_by_guid(&nodes, budget, &mut reservation)?;
        let (mut start, mut kept) = (0, 0);
        for (node, span) in nodes.iter().zip(&mut ref_spans) {
            let end = span.refs_end as usize;
            for at in start..end {
                let guid = refs[at];
                if guid != node.guid && find_live(&nodes, &live, guid).is_some() {
                    refs[kept] = guid;
                    kept += 1;
                }
            }
            start = end;
            span.refs_end = to_u32(kept)?;
        }
        refs.truncate(kept);
        shrink(&mut refs, &mut reservation)?;

        let children = children_by_parent(&nodes, &live, budget, &mut reservation)?;
        let mut skeleton = Skeleton {
            nodes,
            refs,
            blob_refs,
            ref_spans,
            positions,
            semantic_ids: BTreeMap::new(),
            blob_ranges,
            live,
            children,
            twins: BTreeMap::new(),
            reservation,
        };
        skeleton.identify(&identities, budget)?;
        Ok(skeleton)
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
