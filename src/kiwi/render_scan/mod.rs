//! Scoped render-only import: one streamed pass indexes the message, a second one copies the records in scope.
pub(crate) mod closure;
mod layer_reach;
mod page_layers;
pub(crate) mod skeleton;
pub(crate) mod window;

use std::collections::{BTreeMap, BTreeSet};

use crate::error::{DesignError, DesignResult};
use crate::ir::wire_render_only::{RetainedMessage, RetainedMessageBuilder};
use crate::ir::{
    CompactWireStore, UnloadedLayers, WireBlobSlice, WireByteRange, WireGuid, WireNodeSlice,
};
use crate::kiwi::convert::semantic_id::SemanticId;
use crate::kiwi::schema_table::{KiwiSchema, alloc_exact_vec_budgeted};
use crate::kiwi::wire::reserve_additional;
use crate::kiwi::wire::stream_read::KiwiDataChunk;
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};

use closure::{KeptRecords, select_records};
use page_layers::LayerReader;
use skeleton::{Skeleton, SkeletonBuilder};
use window::scan_message_records;

/// Map overhead charged per entry, as in `CompactWireStore::estimated_heap_bytes`.
const MAP_ENTRY_BYTES: usize = 96;
/// Charged per slice in the store of a scoped import.
const SLICE_ENTRY_BYTES: usize = MAP_ENTRY_BYTES + size_of::<WireNodeSlice>();
/// Charged per GUID of a set that is built at once from sorted GUIDs.
const SET_ENTRY_BYTES: usize = 16;

/// What will be drawn, and so which records an import must keep.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum RenderScope<'a> {
    Document,
    /// `whole_pages` widens every target to all roots of its page.
    Targets {
        targets: &'a [&'a str],
        whole_pages: bool,
        /// The smallest export scale; a glass reads farther, in design px, the smaller it is. `None` when unknown.
        scale: Option<f32>,
    },
}

impl<'a> RenderScope<'a> {
    /// `None` is the whole document; `whole_pages` is true when a viewport is set, as in `roots_of_targets`.
    pub(crate) fn for_targets(
        targets: Option<&'a [&'a str]>,
        whole_pages: bool,
        scale: Option<f32>,
    ) -> Self {
        targets.map_or(Self::Document, |targets| Self::Targets {
            targets,
            whole_pages,
            scale,
        })
    }

    fn scale(self) -> Option<f32> {
        match self {
            Self::Document => None,
            Self::Targets { scale, .. } => scale,
        }
    }
}

/// Receives every record and blob of one walk over a message; both passes of an import are sinks.
///
/// Ranges are offsets in the decompressed message. `record_order` and `index` each count up from 0 without gaps.
pub(crate) trait RecordSink {
    /// `bytes` is one whole `NodeChange`, terminator included; REMOVED records are pushed too.
    fn push_record(
        &mut self,
        bytes: &[u8],
        range: WireByteRange,
        record_order: u32,
    ) -> DesignResult<()>;

    /// `payload` is the content of `Blob.bytes`, found at `slice.payload_range`.
    fn push_blob(&mut self, payload: &[u8], slice: WireBlobSlice, index: u32) -> DesignResult<()>;
}

/// The records and blobs a render needs, and what their import must know about the rest of the file.
#[derive(Debug)]
pub(crate) struct ScopedMessage {
    /// A render-only store: slices of the kept records, and every blob index with pruned ones marked.
    pub(crate) store: CompactWireStore,
    /// Covers `store`.
    pub(crate) store_reservation: MemoryReservation,
    pub(crate) file: FileIndex,
    /// The unkept layers below the targets with their charge; `None` unless a kept record has a background blur.
    pub(crate) layers_below: Option<(UnloadedLayers, MemoryReservation)>,
}

/// Facts about the whole file that the kept records alone cannot tell.
#[derive(Debug)]
pub(crate) struct FileIndex {
    /// Ids of the kept nodes that have one, disambiguated over the whole file.
    pub(crate) semantic_ids: BTreeMap<WireGuid, SemanticId>,
    /// Every GUID that a full import would read and this one left out.
    pub(crate) pruned_guids: BTreeSet<WireGuid>,
    /// The target that made the import keep the whole file, because no page root holds it.
    pub(crate) unplaced_target: Option<String>,
    _reservation: MemoryReservation,
}

/// Reads what `scope` needs, and the page layers that a background blur of a target may show.
///
/// The scan caps bound what is read, `max_node_changes` bounds what is kept. Where these layers do not fit into the caps they are left out, and the recorder names those that a blur meets.
pub(crate) fn read_scoped_message(
    data: KiwiDataChunk<'_>,
    schema: &KiwiSchema,
    scope: RenderScope<'_>,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<ScopedMessage> {
    let (message, met) = read_targets(data, schema, scope, budget, limits)?;
    let RenderScope::Targets {
        targets,
        whole_pages,
        scale,
    } = scope
    else {
        return Ok(message);
    };
    if met.is_empty() {
        return Ok(message);
    }
    drop(message);
    let met: Vec<String> = met.iter().map(WireGuid::to_string).collect();
    let with_layers: Vec<&str> = targets
        .iter()
        .copied()
        .chain(met.iter().map(String::as_str))
        .collect();
    let wider = RenderScope::Targets {
        targets: &with_layers,
        whole_pages,
        scale,
    };
    let read = match read_targets(data, schema, wider, budget, limits) {
        Err(DesignError::LimitExceeded { .. }) => {
            read_targets(data, schema, scope, budget, limits)?
        }
        read => read?,
    };
    Ok(read.0)
}

/// Streams the message twice: once to index it, and once to copy what `scope` needs; also returns the unkept layers that a target with a background blur overlaps.
fn read_targets(
    data: KiwiDataChunk<'_>,
    schema: &KiwiSchema,
    scope: RenderScope<'_>,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<(ScopedMessage, Vec<WireGuid>)> {
    let mut builder = SkeletonBuilder::new(schema, budget)?;
    let totals = scan_message_records(data.open(budget)?, schema, limits, budget, &mut builder)?;
    check_count(totals.blobs as usize, limits.max_kiwi_scan_records)?;
    let skeleton = builder.finish()?;
    let mut kept = select_records(&skeleton, scope, budget)?;
    check_count(kept.records.len(), limits.max_node_changes)?;
    check_count(kept.blobs.len(), limits.max_node_changes)?;

    let mut heads_res = budget.try_reserve(0)?;
    let mut heads = alloc_exact_vec_budgeted(kept.records.len(), budget, &mut heads_res)?;
    heads.extend(kept.records.iter().map(|&record_order| {
        let node = skeleton.node(record_order);
        KeptHead {
            record_order,
            guid: node.guid,
            is_removed: node.is_removed,
        }
    }));
    let layers = LayerReader::new(
        schema,
        &skeleton,
        &mut kept,
        scope.scale(),
        (budget, limits),
    )?;
    let file = FileIndex::new(skeleton, &kept, scope, budget)?;

    let mut copier = RecordCopier {
        heads: heads.iter(),
        kept: &kept,
        message: RetainedMessageBuilder::new(budget)?,
        node_slices: BTreeMap::new(),
        budget,
        slices_res: budget.try_reserve(0)?,
        layers,
    };
    let copied = scan_message_records(data.open(budget)?, schema, limits, budget, &mut copier)?;
    let found = copier.layers.take().map(LayerReader::finish).transpose()?;
    let missing = found.as_ref().map_or(0, |found| found.missing);
    let unmatched = copier.heads.len();
    if copied != totals || unmatched != 0 || missing != 0 {
        return Err(DesignError::Internal(format!(
            "the second pass over the message read {copied:?} after {totals:?}, without {unmatched} of the kept records and {missing} of the layers around a background blur"
        )));
    }
    let (store, store_reservation) = copier.finish()?;
    let (layers_below, met) = found.map(|found| (found.layers, found.met)).unzip();
    let message = ScopedMessage {
        store,
        store_reservation,
        file,
        layers_below,
    };
    Ok((message, met.unwrap_or_default()))
}

impl ScopedMessage {
    /// Frees every record of `store` whose range is not in `keep`, with its slice; all blobs stay.
    ///
    /// `reservation` is the one [`read_scoped_message`] returned. No reader of the records may be alive.
    pub(crate) fn retain_records(
        store: &mut CompactWireStore,
        mut keep: Vec<WireByteRange>,
        reservation: &mut MemoryReservation,
    ) -> DesignResult<()> {
        let Some(message) = &mut store.render_only else {
            return Err(DesignError::Internal(
                "only a scoped import can drop its records".to_owned(),
            ));
        };
        keep.sort_unstable();
        message.retain_records(&keep, reservation)?;
        let mut dropped = 0_usize;
        store.node_slices.retain(|_, slices| {
            let before = slices.len();
            slices.retain(|slice| keep.binary_search(&slice.range).is_ok());
            dropped += before - slices.len();
            !slices.is_empty()
        });
        let freed = dropped.saturating_mul(SLICE_ENTRY_BYTES);
        reservation.resize(reservation.bytes().saturating_sub(freed))
    }
}

fn check_count(actual: usize, max: usize) -> DesignResult<()> {
    if actual > max {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_NODE_CHANGES",
            actual: actual as u64,
            max: max as u64,
        });
    }
    Ok(())
}

impl FileIndex {
    /// Frees the skeleton, which the second pass has no room for in a large file.
    fn new(
        mut skeleton: Skeleton,
        kept: &KeptRecords,
        scope: RenderScope<'_>,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<Self> {
        let live = skeleton.live_records().iter().copied();
        let pruned = live.filter(|&record| !kept.contains_record(record));
        let count = pruned.clone().count();
        let _sort_buffer = budget.try_reserve(count.saturating_mul(size_of::<WireGuid>()))?;
        let mut reservation = budget.try_reserve(count.saturating_mul(SET_ENTRY_BYTES))?;
        let pruned_guids: BTreeSet<WireGuid> =
            pruned.map(|record| skeleton.node(record).guid).collect();

        let mut semantic_ids = std::mem::take(&mut skeleton.semantic_ids);
        semantic_ids.retain(|guid, _| !pruned_guids.contains(guid));
        let id_bytes = semantic_ids.values().fold(0_usize, |sum, id| {
            sum.saturating_add(MAP_ENTRY_BYTES + id.heap_bytes())
        });
        drop(skeleton);
        reserve_additional(budget, &mut reservation, id_bytes)?;

        let unplaced_target = match scope {
            RenderScope::Targets { targets, .. } => kept
                .unplaced_target
                .and_then(|index| targets.get(index))
                .map(|target| (*target).to_owned()),
            RenderScope::Document => None,
        };
        Ok(Self {
            semantic_ids,
            pruned_guids,
            unplaced_target,
            _reservation: reservation,
        })
    }
}

/// What the second pass needs of a kept record besides its bytes.
#[derive(Debug, Clone, Copy)]
struct KeptHead {
    record_order: u32,
    guid: WireGuid,
    is_removed: bool,
}

/// The sink of the second pass.
struct RecordCopier<'a> {
    /// The kept records not copied yet, in record order.
    heads: std::slice::Iter<'a, KeptHead>,
    kept: &'a KeptRecords,
    message: RetainedMessageBuilder<'a>,
    node_slices: BTreeMap<WireGuid, Vec<WireNodeSlice>>,
    budget: &'a RequestMemoryBudget,
    slices_res: MemoryReservation,
    layers: Option<LayerReader<'a>>,
}

impl RecordCopier<'_> {
    fn finish(self) -> DesignResult<(CompactWireStore, MemoryReservation)> {
        let RetainedMessage {
            message,
            blob_slices,
            mut reservation,
        } = self.message.finish()?;
        reservation.absorb(self.slices_res);
        let store = CompactWireStore {
            node_slices: self.node_slices,
            blob_slices,
            render_only: Some(message),
            ..CompactWireStore::default()
        };
        Ok((store, reservation))
    }
}

impl RecordSink for RecordCopier<'_> {
    fn push_record(
        &mut self,
        bytes: &[u8],
        _range: WireByteRange,
        record_order: u32,
    ) -> DesignResult<()> {
        if let Some(layers) = &mut self.layers {
            layers.push_record(bytes, record_order)?;
        }
        let next = self.heads.as_slice().first().copied();
        let Some(head) = next.filter(|head| head.record_order == record_order) else {
            return Ok(());
        };
        self.heads.next();
        let slice = WireNodeSlice {
            range: self.message.push_record(bytes)?,
            record_order,
            is_removed: head.is_removed,
        };
        reserve_additional(self.budget, &mut self.slices_res, SLICE_ENTRY_BYTES)?;
        let slices = self.node_slices.entry(head.guid).or_default();
        slices.reserve_exact(1);
        slices.push(slice);
        Ok(())
    }

    fn push_blob(&mut self, payload: &[u8], _: WireBlobSlice, index: u32) -> DesignResult<()> {
        if self.kept.contains_blob(index) {
            self.message.push_blob(payload)
        } else {
            self.message.skip_blob()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::skeleton::tests::fixture::{BLOBS, Record, list, message, object};
    use super::*;
    use crate::ir::wire_render_only::PRUNED_RANGE;
    use crate::kiwi::schema_table::{KiwiValue, try_default_fig_schema};
    use crate::kiwi::wire::compress_raw_deflate;

    /// Root `1:10` with one layer, and root `1:20` with the same semantic id on that layer; seven records.
    fn records() -> Vec<Record> {
        vec![
            Record::new(0, "DOCUMENT"),
            Record::new(1, "CANVAS").under(0, "!"),
            Record::new(10, "VECTOR").under(1, "!").drawn_with(2),
            Record::new(11, "FRAME").under(10, "!").named("layer"),
            Record::new(20, "VECTOR").under(1, "\"").drawn_with(5),
            Record::new(21, "FRAME").under(20, "!").named("layer"),
            Record::new(30, "FRAME").under(1, "#").removed(),
        ]
    }

    fn import(
        scope: RenderScope<'_>,
        limits: &DesignLimits,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<ScopedMessage> {
        import_of(records(), scope, limits, budget)
    }

    fn import_of(
        records: Vec<Record>,
        scope: RenderScope<'_>,
        limits: &DesignLimits,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<ScopedMessage> {
        let deflated = compress_raw_deflate(&message(records)).unwrap();
        let data = KiwiDataChunk::preflight(&deflated, limits).unwrap();
        let schema = try_default_fig_schema().unwrap();
        read_scoped_message(data, schema, scope, budget, limits)
    }

    fn only<'a>(targets: &'a [&'a str]) -> RenderScope<'a> {
        RenderScope::Targets {
            targets,
            whole_pages: false,
            scale: Some(1.0),
        }
    }

    fn guids(ids: &[u32]) -> Vec<WireGuid> {
        ids.iter().map(|&id| WireGuid::new(1, id)).collect()
    }

    fn assert_too_many(result: DesignResult<ScopedMessage>, want: (u64, u64)) {
        match result {
            Err(DesignError::LimitExceeded {
                limit: "MAX_NODE_CHANGES",
                actual,
                max,
            }) => assert_eq!((actual, max), want),
            other => panic!("expected a record limit, got {other:?}"),
        }
    }

    #[test]
    fn the_second_pass_copies_exactly_what_the_scope_needs() {
        let (budget, limits) = (RequestMemoryBudget::default(), DesignLimits::default());
        let scoped = import(only(&["1:20"]), &limits, &budget).unwrap();
        let (store, file) = (&scoped.store, &scoped.file);
        let kept: Vec<_> = store.node_slices.keys().copied().collect();
        assert_eq!(kept, guids(&[0, 1, 20, 21]));
        let orders: Vec<_> = store
            .node_slices
            .values()
            .map(|s| s[0].record_order)
            .collect();
        assert_eq!(orders, [0, 1, 4, 5]);
        // The pruned `1:11` came first, so `1:21` is not the plain "layer".
        let ids: Vec<_> = file
            .semantic_ids
            .iter()
            .map(|(g, id)| (*g, id.as_str()))
            .collect();
        assert_eq!(ids, [(WireGuid::new(1, 21), "layer-g1-21")]);
        assert_eq!(
            Vec::from_iter(file.pruned_guids.iter().copied()),
            guids(&[10, 11])
        );
        assert_eq!(file.unplaced_target, None);

        let message = store.render_only.as_ref().unwrap();
        assert_eq!(store.blob_slices.len(), BLOBS as usize);
        for (index, slice) in store.blob_slices.iter().enumerate() {
            if index == 5 {
                assert_eq!(message.blob_payload(*slice).unwrap(), [5; 6]);
            } else {
                assert_eq!(slice.payload_range, PRUNED_RANGE);
                assert!(message.blob_payload(*slice).is_err());
            }
        }
        let held = scoped.store_reservation.bytes() + scoped.file._reservation.bytes();
        assert_eq!(budget.current_bytes(), held);
        drop(scoped);
        assert_eq!(budget.current_bytes(), 0);
    }

    #[test]
    fn a_document_keeps_everything_and_an_unplaced_target_is_named() {
        let (budget, limits) = (RequestMemoryBudget::default(), DesignLimits::default());
        for (scope, unplaced) in [
            (RenderScope::Document, None),
            (only(&["1:10", "nope", "1:99"]), Some("nope")),
        ] {
            let scoped = import(scope, &limits, &budget).unwrap();
            assert_eq!(scoped.store.node_slices.len(), records().len());
            assert!(scoped.store.node_slices[&WireGuid::new(1, 30)][0].is_removed);
            assert!(scoped.file.pruned_guids.is_empty());
            assert_eq!(scoped.file.unplaced_target.as_deref(), unplaced);
        }
    }

    #[test]
    fn the_scan_cap_counts_what_is_read_and_the_node_cap_what_is_kept() {
        let budget = RequestMemoryBudget::default();
        let caps = |max_kiwi_scan_records, max_node_changes| DesignLimits {
            max_kiwi_scan_records,
            max_node_changes,
            ..DesignLimits::default()
        };
        let one = only(&["1:10"]);
        assert!(import(one, &caps(8, 4), &budget).is_ok());
        // Seven records pass a cap of seven, but eight blobs do not.
        assert_too_many(import(one, &caps(7, 4), &budget), (8, 7));
        assert_too_many(import(one, &caps(6, 4), &budget), (7, 6));
        assert_too_many(import(one, &caps(8, 3), &budget), (4, 3));
        assert_too_many(import(RenderScope::Document, &caps(8, 6), &budget), (7, 6));
        assert_too_many(import(RenderScope::Document, &caps(8, 7), &budget), (8, 7));
        assert_eq!(budget.current_bytes(), 0);
    }

    #[test]
    fn dropped_records_leave_no_slice_and_no_charge() {
        let (budget, limits) = (RequestMemoryBudget::default(), DesignLimits::default());
        let ScopedMessage {
            mut store,
            store_reservation: mut held,
            ..
        } = import(RenderScope::Document, &limits, &budget).unwrap();
        let (vector, frame) = (WireGuid::new(1, 20), WireGuid::new(1, 21));
        let (kept, dropped) = (store.node_slices[&vector][0], store.node_slices[&frame][0]);
        let before = held.bytes();
        ScopedMessage::retain_records(&mut store, vec![kept.range], &mut held).unwrap();
        assert_eq!(Vec::from_iter(store.node_slices.keys().copied()), [vector]);
        assert!(held.bytes() <= before - (records().len() - 1) * SLICE_ENTRY_BYTES);
        assert_eq!(budget.current_bytes(), held.bytes());

        let message = store.render_only.as_ref().unwrap();
        let reader = message.record_reader(&budget).unwrap();
        assert!(reader.with_record(kept.range, |_| Ok(())).is_ok());
        assert!(reader.with_record(dropped.range, |_| Ok(())).is_err());
        assert_eq!(message.blob_payload(store.blob_slices[7]).unwrap(), [7; 8]);

        let mut exportable = CompactWireStore::default();
        let refused = ScopedMessage::retain_records(&mut exportable, Vec::new(), &mut held);
        assert!(matches!(refused, Err(DesignError::Internal(_))));
    }

    /// The layer `1:10` with `1:11` in it, and over it the glass `1:20` with `1:21` and `1:22` in it.
    fn glass_over_a_layer() -> Vec<Record> {
        let sized = |record: Record| {
            let float = KiwiValue::Float;
            let [one, none] = [1.0, 0.0].map(|value| move || float(value));
            let across = [("m00", one()), ("m01", none()), ("m02", none())];
            let down = [("m10", none()), ("m11", one()), ("m12", none())];
            let [[a, b, c], [d, e, f]] = [across, down];
            record
                .with("size", object([("x", float(50.0)), ("y", float(50.0))]))
                .with("transform", object([a, b, c, d, e, f]))
        };
        let blur = [
            ("type", KiwiValue::enum_named("BACKGROUND_BLUR")),
            ("visible", KiwiValue::Bool(true)),
        ];
        let glass = Record::new(20, "FRAME").under(1, "\"");
        vec![
            Record::new(0, "DOCUMENT"),
            Record::new(1, "CANVAS").under(0, "!"),
            sized(Record::new(10, "FRAME").under(1, "!")),
            sized(Record::new(11, "FRAME").under(10, "!")),
            sized(glass).with("effects", list([object(blur)])),
            sized(Record::new(21, "FRAME").under(20, "!")),
            sized(Record::new(22, "FRAME").under(20, "\"")),
        ]
    }

    /// The kept nodes, and whether no layer below a glass was left out.
    fn kept_below_a_glass(targets: &[&str], max_node_changes: usize) -> (Vec<WireGuid>, bool) {
        let limits = DesignLimits {
            max_node_changes,
            ..DesignLimits::default()
        };
        let budget = RequestMemoryBudget::default();
        let scoped = import_of(glass_over_a_layer(), only(targets), &limits, &budget).unwrap();
        let left_out = scoped.layers_below.as_ref();
        let is_complete = left_out.is_none_or(|(layers, _)| layers.is_empty());
        let kept = scoped.store.node_slices.keys().copied().collect();
        (kept, is_complete)
    }

    #[test]
    fn a_layer_below_a_glass_that_does_not_fit_into_the_limits_is_left_out_and_known() {
        let kept = |most| kept_below_a_glass(&["1:20"], most);
        let glass = guids(&[0, 1, 20, 21, 22]);
        assert_eq!(kept(7), (guids(&[0, 1, 10, 11, 20, 21, 22]), true));
        assert_eq!(kept(6), (glass.clone(), false));
        assert_eq!(kept(5), (glass, false));
    }

    #[test]
    fn targets_that_share_a_root_or_lie_below_the_glass_of_another_are_read_once() {
        let all = (guids(&[0, 1, 10, 11, 20, 21, 22]), true);
        for targets in [
            &["1:21", "1:22"][..],
            &["1:20", "1:20"],
            &["1:20", "1:21", "1:10"],
            &["1:11", "1:22", "1:10", "1:21"],
        ] {
            assert_eq!(kept_below_a_glass(targets, 7), all, "{targets:?}");
            // Two scans without the layer leave it out, unless it is a target itself.
            if !targets.iter().any(|target| target.starts_with("1:1")) {
                let without = (guids(&[0, 1, 20, 21, 22]), false);
                assert_eq!(kept_below_a_glass(targets, 6), without, "{targets:?}");
            }
        }
    }

    #[test]
    fn no_targets_means_the_document() {
        let targets = ["1:2"];
        assert_eq!(
            RenderScope::for_targets(None, true, None),
            RenderScope::Document
        );
        assert_eq!(
            RenderScope::for_targets(Some(&targets), true, Some(0.5)),
            RenderScope::Targets {
                targets: &targets,
                whole_pages: true,
                scale: Some(0.5),
            }
        );
    }

    #[test]
    fn scoped_import_keeps_page_sibling_read_by_glass_inside_clipping_frame() {
        let placed = |record: Record, x: f32, y: f32, w: f32, h: f32, scale: f32| {
            let f = KiwiValue::Float;
            record
                .with("size", object([("x", f(w)), ("y", f(h))]))
                .with(
                    "transform",
                    object([
                        ("m00", f(scale)),
                        ("m01", f(0.0)),
                        ("m02", f(x)),
                        ("m10", f(0.0)),
                        ("m11", f(scale)),
                        ("m12", f(y)),
                    ]),
                )
        };
        let glass_fx = object([
            ("type", KiwiValue::enum_named("GLASS")),
            ("visible", KiwiValue::Bool(true)),
            ("refractionRadius", KiwiValue::Float(40.0)),
            ("refractionIntensity", KiwiValue::Float(1.0)),
            ("specularIntensity", KiwiValue::Float(0.0)),
            ("specularAngle", KiwiValue::Float(45.0)),
            ("chromaticAberration", KiwiValue::Float(0.0)),
            ("radius", KiwiValue::Float(4.0)),
        ]);
        // Clipping target 1:20 at [0,0,100,100] has glass child 1:21 (reach 44px -> reads up to x=144),
        // clipped-out plain child 1:22 at x=500..600, and clipped-out glass child 1:23 at x=500..600.
        // Sibling 1:10 at x=120..180 is read by 1:21; sibling 1:12 at x=500..600 is not read.
        let records = vec![
            Record::new(0, "DOCUMENT"),
            Record::new(1, "CANVAS").under(0, "!"),
            placed(
                Record::new(10, "FRAME").under(1, "!"),
                120.0,
                0.0,
                60.0,
                100.0,
                1.0,
            ),
            placed(
                Record::new(12, "FRAME").under(1, "\""),
                500.0,
                0.0,
                100.0,
                100.0,
                1.0,
            ),
            placed(
                Record::new(20, "FRAME").under(1, "#"),
                0.0,
                0.0,
                100.0,
                100.0,
                1.0,
            )
            .with("frameMaskDisabled", KiwiValue::Bool(false)),
            placed(
                Record::new(21, "FRAME").under(20, "!"),
                0.0,
                0.0,
                100.0,
                100.0,
                1.0,
            )
            .with("effects", list([glass_fx.clone()])),
            placed(
                Record::new(22, "RECTANGLE").under(20, "\""),
                500.0,
                0.0,
                100.0,
                100.0,
                1.0,
            ),
            placed(
                Record::new(23, "FRAME").under(20, "#"),
                500.0,
                0.0,
                100.0,
                100.0,
                1.0,
            )
            .with("effects", list([glass_fx])),
        ];
        let kept_at = |scale: Option<f32>| -> BTreeSet<WireGuid> {
            let budget = RequestMemoryBudget::default();
            let scope = RenderScope::Targets {
                targets: &["1:20"],
                whole_pages: false,
                scale,
            };
            let limits = DesignLimits::default();
            let scoped = import_of(records.clone(), scope, &limits, &budget).unwrap();
            scoped.store.node_slices.keys().copied().collect()
        };
        let (near, far) = (WireGuid::new(1, 10), WireGuid::new(1, 12));
        for scale in [Some(1.0), Some(4.0), Some(0.5)] {
            let kept = kept_at(scale);
            assert!(
                kept.contains(&near),
                "the glass reads 1:10 at {scale:?}: {kept:?}"
            );
            assert!(
                !kept.contains(&far),
                "nothing reads 1:12 at {scale:?}: {kept:?}"
            );
        }
        // The lattice of the glass is made of canvas px, so a tiny export, or an unknown one, may read that far.
        for scale in [Some(1.0 / 128.0), None] {
            assert!(kept_at(scale).contains(&far), "1:12 left out at {scale:?}");
        }
    }
}
