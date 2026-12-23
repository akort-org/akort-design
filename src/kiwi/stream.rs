use std::collections::BTreeMap;
use std::io::Read as _;
use std::sync::Arc;

use flate2::bufread::DeflateDecoder;

use crate::error::{DesignError, DesignResult};
use crate::ir::hash::sha256_hex;
use crate::ir::wire_render_only::RetainedRecordReader;
use crate::ir::{CompactWireStore, WireBlobSlice, WireByteRange, WireGuid, WireNodeSlice};
use crate::kiwi::schema_table::{
    KiwiDefKind, KiwiFieldType, KiwiSchema, KiwiValue, MAX_KIWI_ARRAY_LEN, SchemaIndex, SchemaView,
    check_kiwi_depth as check_depth, decode_message_exact_with_limits,
    encode_message_strict_with_budget, encode_message_with_budget, skip_field, walk_def_fields,
};
use crate::kiwi::wire::{
    ByteReader, ByteWriter, DEFLATE_INFLATE_SCRATCH_BYTES, compress_raw_deflate_into_reservation,
    finalize_budgeted_vec, reserve_additional,
};
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};

const MAX_INITIAL_VEC_CAP: usize = 4_096;

#[derive(Debug)]
pub struct ScannedWireMessage {
    pub node_slices: BTreeMap<WireGuid, Vec<WireNodeSlice>>,
    pub blob_slices: Vec<WireBlobSlice>,
    pub header_field_ranges: Vec<WireByteRange>,
    pub total_node_changes: usize,
    pub has_node_changes_field: bool,
    pub reservation: MemoryReservation,
}

#[derive(Debug)]
pub struct WireStoreReader {
    raw_message: Arc<Vec<u8>>,
    /// Set for a render-only store, and then read in place of `raw_message`, which is empty.
    render_only: Option<RetainedRecordReader>,
    _reservation: MemoryReservation,
}

#[path = "stream_splicer.rs"]
mod splicer;
pub(crate) use splicer::is_known_blob_index_field;
pub use splicer::{WireMessageSplicer, rewrite_kiwi_blob_indices};

#[path = "stream_compose.rs"]
mod compose;
pub use compose::*;

fn codec(msg: impl Into<String>) -> DesignError {
    DesignError::Codec(msg.into())
}
fn limit_err(limit: &'static str, actual: u64, max: u64) -> DesignError {
    DesignError::LimitExceeded { limit, actual, max }
}
fn mul_bytes(count: usize, elem: usize, b: &RequestMemoryBudget) -> DesignResult<usize> {
    count
        .checked_mul(elem)
        .ok_or_else(|| limit_err("MAX_PEAK_REQUEST_BYTES", u64::MAX, b.limit_bytes() as u64))
}

const fn btree_first_leaf_bytes<K, V>() -> usize {
    let leaf = 32 + 11 * (std::mem::size_of::<K>() + std::mem::size_of::<V>());
    leaf + 12 * std::mem::size_of::<usize>()
}

const fn btree_entry_bytes<K, V>() -> usize {
    btree_first_leaf_bytes::<K, V>().div_ceil(5)
}

fn push_vec_budgeted<T>(
    vec: &mut Vec<T>,
    val: T,
    hint: Option<usize>,
    b: &RequestMemoryBudget,
    res: &mut MemoryReservation,
) -> DesignResult<()> {
    if vec.len() == vec.capacity() {
        let cur = vec.capacity();
        let elem = std::mem::size_of::<T>();
        let needed = cur.saturating_add(1);
        let mut target = match hint {
            Some(h) if cur == 0 => h.clamp(1, MAX_INITIAL_VEC_CAP),
            Some(h) => cur.saturating_mul(2).min(h.max(needed)),
            None if cur == 0 => 1,
            None => {
                let max_cap = b
                    .remaining_bytes()
                    .checked_div(elem)
                    .map_or(usize::MAX, |extra| cur.saturating_add(extra));
                if needed > max_cap {
                    needed
                } else {
                    cur.saturating_mul(2).max(needed).min(max_cap)
                }
            }
        };
        let delta = mul_bytes(target.saturating_sub(cur), elem, b)?;
        if let Err(err) = reserve_additional(b, res, delta) {
            if hint.is_none() && target > needed {
                reserve_additional(b, res, mul_bytes(needed.saturating_sub(cur), elem, b)?)?;
                target = needed;
            } else {
                return Err(err);
            }
        }
        vec.reserve_exact(target.saturating_sub(vec.len()));
        if vec.capacity() > target {
            reserve_additional(b, res, mul_bytes(vec.capacity() - target, elem, b)?)?;
        }
    }
    vec.push(val);
    Ok(())
}

fn reserve_buf(
    buf: &mut Vec<u8>,
    add: usize,
    b: &RequestMemoryBudget,
    res: &mut MemoryReservation,
) -> DesignResult<()> {
    let needed = buf
        .len()
        .checked_add(add)
        .ok_or_else(|| limit_err("MAX_PEAK_REQUEST_BYTES", u64::MAX, b.limit_bytes() as u64))?;
    if add == 0 || needed <= buf.capacity() {
        return Ok(());
    }
    let cur = buf.capacity();
    let max_cap = cur.saturating_add(b.remaining_bytes());
    let mut target = if needed > max_cap {
        needed
    } else {
        cur.saturating_mul(2).max(needed).min(max_cap)
    };
    if let Err(err) = reserve_additional(b, res, target.saturating_sub(cur)) {
        if target > needed {
            reserve_additional(b, res, needed.saturating_sub(cur))?;
            target = needed;
        } else {
            return Err(err);
        }
    }
    buf.reserve_exact(target.saturating_sub(buf.len()));
    if buf.capacity() > target {
        reserve_additional(b, res, buf.capacity() - target)?;
    }
    Ok(())
}

fn reserve_btree_entry<K, V>(
    is_empty: bool,
    extra_heap_bytes: usize,
    b: &RequestMemoryBudget,
    res: &mut MemoryReservation,
) -> DesignResult<()> {
    let base = if is_empty {
        btree_first_leaf_bytes::<K, V>().saturating_add(btree_entry_bytes::<K, V>())
    } else {
        btree_entry_bytes::<K, V>()
    };
    reserve_additional(b, res, base.saturating_add(extra_heap_bytes))
}

fn check_node_limit(actual: usize, limits: &DesignLimits) -> DesignResult<()> {
    if actual > limits.max_node_changes {
        Err(limit_err(
            "MAX_NODE_CHANGES",
            actual as u64,
            limits.max_node_changes as u64,
        ))
    } else {
        Ok(())
    }
}

fn read_guid_zero_alloc<'s, V: SchemaView<'s>>(
    view: V,
    def: V::Def,
    r: &mut ByteReader<'_>,
    d: usize,
) -> DesignResult<WireGuid> {
    check_depth(d)?;
    let (mut sid, mut lid) = (0_u32, 0_u32);
    walk_def_fields(view, def, r, |_, vf, r| {
        let f = view.kiwi_field(vf);
        if !f.is_array && matches!(f.field_type, Some(KiwiFieldType::Uint)) {
            if f.name == "sessionID" {
                sid = r.read_var_uint()?;
                return Ok(());
            }
            if f.name == "localID" {
                lid = r.read_var_uint()?;
                return Ok(());
            }
        }
        skip_field(view, vf, r, d)
    })?;
    Ok(WireGuid::new(sid, lid))
}

fn read_parent_index_zero_alloc<'s, V: SchemaView<'s>>(
    view: V,
    def: V::Def,
    r: &mut ByteReader<'_>,
    d: usize,
) -> DesignResult<(WireGuid, String)> {
    check_depth(d)?;
    let (mut guid, mut pos) = (WireGuid::default(), String::new());
    walk_def_fields(view, def, r, |_, vf, r| {
        let f = view.kiwi_field(vf);
        if !f.is_array
            && f.name == "guid"
            && let Some(KiwiFieldType::Named(gt)) = f.field_type.as_ref()
        {
            guid = read_guid_zero_alloc(view, view.target(vf, gt)?, r, d + 1)?;
            return Ok(());
        }
        if !f.is_array
            && f.name == "position"
            && matches!(f.field_type, Some(KiwiFieldType::String))
        {
            pos = r.read_string()?;
            return Ok(());
        }
        skip_field(view, vf, r, d)
    })?;
    Ok((guid, pos))
}

pub(crate) fn scan_node_change_meta<'s, V: SchemaView<'s>>(
    view: V,
    nc_def: V::Def,
    removed: Option<u32>,
    r: &mut ByteReader<'_>,
) -> DesignResult<(WireGuid, bool)> {
    let (mut guid, mut phase) = (WireGuid::default(), None);
    walk_def_fields(view, nc_def, r, |_, vf, r| {
        let f = view.kiwi_field(vf);
        if !f.is_array
            && f.name == "guid"
            && let Some(KiwiFieldType::Named(gt)) = f.field_type.as_ref()
        {
            guid = read_guid_zero_alloc(view, view.target(vf, gt)?, r, 2)?;
            return Ok(());
        }
        if !f.is_array && f.name == "phase" {
            let ok = match f.field_type.as_ref() {
                Some(KiwiFieldType::Uint) => true,
                Some(KiwiFieldType::Named(e)) => {
                    view.kiwi_def(view.target(vf, e)?).kind == KiwiDefKind::Enum
                }
                _ => false,
            };
            if ok {
                phase = Some(r.read_var_uint()?);
                return Ok(());
            }
        }
        skip_field(view, vf, r, 1)
    })?;
    Ok((guid, removed.is_some_and(|rp| phase == Some(rp))))
}

pub(crate) fn scan_blob_entry<'s, V: SchemaView<'s>>(
    view: V,
    blob_def: V::Def,
    r: &mut ByteReader<'_>,
) -> DesignResult<WireBlobSlice> {
    let entry_start = r.offset();
    let mut payload_range = WireByteRange::new(entry_start as u32, 0);
    walk_def_fields(view, blob_def, r, |_, vf, r| {
        let f = view.kiwi_field(vf);
        if f.name == "bytes" && f.is_array && matches!(f.field_type, Some(KiwiFieldType::Byte)) {
            let len = r.read_var_uint()? as usize;
            let pstart = r.offset();
            r.skip_bytes(len)?;
            payload_range = WireByteRange::new(pstart as u32, len as u32);
            return Ok(());
        }
        skip_field(view, vf, r, 1)
    })?;
    Ok(WireBlobSlice {
        entry_range: WireByteRange::new(entry_start as u32, (r.offset() - entry_start) as u32),
        payload_range,
    })
}

enum WireEvent {
    Node(WireGuid, WireNodeSlice),
    Blob {
        index: usize,
        slice: WireBlobSlice,
        target_len: usize,
    },
    Header {
        index: usize,
        range: WireByteRange,
    },
}

fn walk_message_wire<F>(
    schema: &KiwiSchema,
    message_bytes: &[u8],
    limits: &DesignLimits,
    mut on_event: F,
) -> DesignResult<(usize, usize, usize, bool)>
where
    F: FnMut(WireEvent) -> DesignResult<()>,
{
    let _ =
        u32::try_from(message_bytes.len()).map_err(|_| codec("Kiwi message exceeds u32::MAX"))?;
    let index = &SchemaIndex::new(schema);
    let msg_def = index.def_named("Message")?;
    if index.kiwi_def(msg_def).kind != KiwiDefKind::Message {
        return Err(codec("Kiwi `Message` must be a message"));
    }
    let mut reader = ByteReader::new(message_bytes);
    let (mut matched_nodes, mut matched_blobs, mut matched_headers) = (0_usize, 0_usize, 0_usize);
    let mut has_node_changes_field = false;

    walk_def_fields(index, msg_def, &mut reader, |field_start, view_field, r| {
        let field = index.kiwi_field(view_field);
        if field.name == "nodeChanges" && field.is_array {
            has_node_changes_field = true;
            let Some(KiwiFieldType::Named(nc_name)) = field.field_type.as_ref() else {
                return Err(codec("`nodeChanges` not named"));
            };
            let nc_view = index.target(view_field, nc_name)?;
            let nc_def = index.kiwi_def(nc_view);
            let removed = nc_def.fields_by_name.get("phase").and_then(|&i| {
                match nc_def.fields[i].field_type.as_ref() {
                    Some(KiwiFieldType::Named(en)) => schema.enum_value(en, "REMOVED"),
                    _ => None,
                }
            });
            let len = r.read_var_uint()? as usize;
            check_node_limit(matched_nodes.saturating_add(len), limits)?;
            if len > r.remaining() {
                return Err(codec(format!(
                    "`nodeChanges` len {len} > remaining {}",
                    r.remaining()
                )));
            }
            for _ in 0..len {
                let start = r.offset();
                let (guid, is_removed) = scan_node_change_meta(index, nc_view, removed, r)?;
                let range = WireByteRange::new(start as u32, (r.offset() - start) as u32);
                let order =
                    u32::try_from(matched_nodes).map_err(|_| codec("node index overflow"))?;
                on_event(WireEvent::Node(
                    guid,
                    WireNodeSlice {
                        range,
                        record_order: order,
                        is_removed,
                    },
                ))?;
                matched_nodes += 1;
            }
        } else if field.name == "blobs" && field.is_array {
            let Some(KiwiFieldType::Named(bname)) = field.field_type.as_ref() else {
                return Err(codec("`blobs` not named"));
            };
            let blob_view = index.target(view_field, bname)?;
            let blob_def = index.kiwi_def(blob_view);
            let len = r.read_var_uint()? as usize;
            if len > MAX_KIWI_ARRAY_LEN {
                return Err(limit_err(
                    "MAX_KIWI_ARRAY_LEN",
                    len as u64,
                    MAX_KIWI_ARRAY_LEN as u64,
                ));
            }
            if !(blob_def.kind == KiwiDefKind::Struct && blob_def.fields.is_empty())
                && len > r.remaining()
            {
                return Err(codec(format!(
                    "`blobs` len {len} > remaining {}",
                    r.remaining()
                )));
            }
            let target_len = matched_blobs.saturating_add(len);
            for _ in 0..len {
                let slice = scan_blob_entry(index, blob_view, r)?;
                on_event(WireEvent::Blob {
                    index: matched_blobs,
                    slice,
                    target_len,
                })?;
                matched_blobs += 1;
            }
        } else {
            skip_field(index, view_field, r, 0)?;
            let range = WireByteRange::new(field_start as u32, (r.offset() - field_start) as u32);
            on_event(WireEvent::Header {
                index: matched_headers,
                range,
            })?;
            matched_headers += 1;
        }
        Ok(())
    })?;
    if reader.remaining() != 0 {
        return Err(codec(format!(
            "trailing {} bytes after Kiwi `Message`",
            reader.remaining()
        )));
    }
    Ok((
        matched_nodes,
        matched_blobs,
        matched_headers,
        has_node_changes_field,
    ))
}

pub fn scan_message_wire(
    schema: &KiwiSchema,
    message_bytes: &[u8],
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<ScannedWireMessage> {
    let mut res = budget.try_reserve(0)?;
    let (mut node_slices, mut blob_slices, mut header_field_ranges) = (
        BTreeMap::<WireGuid, Vec<WireNodeSlice>>::new(),
        Vec::new(),
        Vec::new(),
    );
    let (total_node_changes, _, _, has_node_changes_field) =
        walk_message_wire(schema, message_bytes, limits, |ev| match ev {
            WireEvent::Node(guid, slice) => {
                if !node_slices.contains_key(&guid) {
                    reserve_btree_entry::<WireGuid, Vec<WireNodeSlice>>(
                        node_slices.is_empty(),
                        0,
                        budget,
                        &mut res,
                    )?;
                }
                push_vec_budgeted(
                    node_slices.entry(guid).or_default(),
                    slice,
                    None,
                    budget,
                    &mut res,
                )
            }
            WireEvent::Blob {
                slice, target_len, ..
            } => push_vec_budgeted(&mut blob_slices, slice, Some(target_len), budget, &mut res),
            WireEvent::Header { range, .. } => {
                push_vec_budgeted(&mut header_field_ranges, range, None, budget, &mut res)
            }
        })?;
    Ok(ScannedWireMessage {
        node_slices,
        blob_slices,
        header_field_ranges,
        total_node_changes,
        has_node_changes_field,
        reservation: res,
    })
}

fn scan_required_message(
    schema: &KiwiSchema,
    message_bytes: &[u8],
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
    require_node_changes: bool,
) -> DesignResult<ScannedWireMessage> {
    if message_bytes.len() > limits.max_kiwi_decompressed_bytes {
        return Err(limit_err(
            "MAX_KIWI_DECOMPRESSED_BYTES",
            message_bytes.len() as u64,
            limits.max_kiwi_decompressed_bytes as u64,
        ));
    }
    let scanned = scan_message_wire(schema, message_bytes, budget, limits)?;
    if require_node_changes && !scanned.has_node_changes_field {
        return Err(codec("Kiwi Message missing `nodeChanges` field"));
    }
    Ok(scanned)
}

fn build_compact_wire_store_inner(
    schema: &KiwiSchema,
    message_bytes: &[u8],
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
    require_node_changes: bool,
) -> DesignResult<(CompactWireStore, MemoryReservation)> {
    let scanned =
        scan_required_message(schema, message_bytes, budget, limits, require_node_changes)?;
    let message_uncompressed_len =
        u32::try_from(message_bytes.len()).map_err(|_| codec("message > u32::MAX"))?;
    let mut res = scanned.reservation;
    let message_deflated = compress_raw_deflate_into_reservation(message_bytes, budget, &mut res)?;
    let data_sha256 = sha256_hex(message_bytes);
    reserve_additional(budget, &mut res, data_sha256.capacity())?;
    let store = CompactWireStore {
        message_deflated,
        message_uncompressed_len,
        data_sha256,
        node_slices: scanned.node_slices,
        blob_slices: scanned.blob_slices,
        header_field_ranges: scanned.header_field_ranges,
        render_only: None,
    };
    Ok((store, res))
}

/// Slices of a message that the caller keeps uncompressed, checked like those of an exportable store.
pub(crate) fn build_render_only_slices(
    schema: &KiwiSchema,
    message_bytes: &[u8],
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<(CompactWireStore, MemoryReservation)> {
    let scanned = scan_required_message(schema, message_bytes, budget, limits, true)?;
    let store = CompactWireStore {
        node_slices: scanned.node_slices,
        blob_slices: scanned.blob_slices,
        header_field_ranges: scanned.header_field_ranges,
        ..CompactWireStore::default()
    };
    Ok((store, scanned.reservation))
}

pub fn build_compact_wire_store(
    schema: &KiwiSchema,
    message_bytes: &[u8],
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<(CompactWireStore, MemoryReservation)> {
    build_compact_wire_store_inner(schema, message_bytes, budget, limits, false)
}

pub(crate) fn build_compact_wire_store_requiring_node_changes(
    schema: &KiwiSchema,
    message_bytes: &[u8],
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<(CompactWireStore, MemoryReservation)> {
    build_compact_wire_store_inner(schema, message_bytes, budget, limits, true)
}

pub fn scan_parent_index(
    schema: &KiwiSchema,
    node_change_bytes: &[u8],
) -> DesignResult<Option<(WireGuid, String)>> {
    let mut reader = ByteReader::new(node_change_bytes);
    let mut result = None;
    walk_def_fields(
        schema,
        schema.definition("NodeChange")?,
        &mut reader,
        |_, f, r| {
            if !f.is_array
                && f.name == "parentIndex"
                && let Some(KiwiFieldType::Named(pi)) = f.field_type.as_ref()
            {
                result = Some(read_parent_index_zero_alloc(
                    schema,
                    schema.definition(pi)?,
                    r,
                    2,
                )?);
                return Ok(());
            }
            skip_field(schema, f, r, 1)
        },
    )?;
    Ok(result)
}

fn verify_wire_store_index(
    schema: &KiwiSchema,
    store: &CompactWireStore,
    inflated: &[u8],
    limits: &DesignLimits,
) -> DesignResult<()> {
    let mut stored_node_total = 0_usize;
    for slices in store.node_slices.values() {
        if slices.is_empty() {
            return Err(codec("wire store contains empty node slice list"));
        }
        for pair in slices.windows(2) {
            if pair[0].record_order >= pair[1].record_order {
                return Err(codec(
                    "wire store node slices are not strictly ascending by record_order",
                ));
            }
        }
        stored_node_total = stored_node_total
            .checked_add(slices.len())
            .ok_or_else(|| codec("wire store node slice count overflow"))?;
    }
    let (matched_nodes, matched_blobs, matched_headers, _) =
        walk_message_wire(schema, inflated, limits, |ev| match ev {
            WireEvent::Node(guid, expected) => {
                let slices = store.node_slices.get(&guid).ok_or_else(|| {
                    codec(format!(
                        "wire store missing node slice for guid {}:{}",
                        guid.session_id, guid.local_id
                    ))
                })?;
                let idx = slices
                    .binary_search_by_key(&expected.record_order, |s| s.record_order)
                    .map_err(|_| codec("wire store missing node slice record_order"))?;
                if slices[idx] != expected {
                    return Err(codec("wire store node slice metadata mismatch"));
                }
                Ok(())
            }
            WireEvent::Blob { index, slice, .. } => {
                if store.blob_slices.get(index) != Some(&slice) {
                    return Err(codec("wire store blob slice metadata mismatch"));
                }
                Ok(())
            }
            WireEvent::Header { index, range } => {
                if store.header_field_ranges.get(index) != Some(&range) {
                    return Err(codec("wire store header field range metadata mismatch"));
                }
                Ok(())
            }
        })?;
    if matched_nodes != stored_node_total {
        return Err(codec("wire store node slice count mismatch"));
    }
    if matched_blobs != store.blob_slices.len() {
        return Err(codec("wire store blob slice count mismatch"));
    }
    if matched_headers != store.header_field_ranges.len() {
        return Err(codec("wire store header field count mismatch"));
    }
    Ok(())
}

fn primary_node_slice(store: &CompactWireStore, guid: WireGuid) -> Option<WireNodeSlice> {
    let slices = store.node_slices.get(&guid)?;
    slices
        .iter()
        .rev()
        .find(|s| !s.is_removed)
        .or_else(|| slices.last())
        .copied()
}

impl WireStoreReader {
    /// Like [`Self::open`], but also reads the message that a render-only import kept and already checked.
    pub(crate) fn open_for_render(
        schema: &KiwiSchema,
        store: &CompactWireStore,
        budget: &RequestMemoryBudget,
        limits: &DesignLimits,
    ) -> DesignResult<Self> {
        let Some(message) = &store.render_only else {
            return Self::open(schema, store, budget, limits);
        };
        Ok(Self {
            raw_message: Arc::default(),
            render_only: Some(message.record_reader(budget)?),
            _reservation: budget.try_reserve(0)?,
        })
    }

    pub fn open(
        schema: &KiwiSchema,
        store: &CompactWireStore,
        budget: &RequestMemoryBudget,
        limits: &DesignLimits,
    ) -> DesignResult<Self> {
        store.require_exportable()?;
        if store.message_deflated.is_empty()
            && store.message_uncompressed_len == 0
            && store.data_sha256.is_empty()
        {
            if !store.node_slices.is_empty()
                || !store.blob_slices.is_empty()
                || !store.header_field_ranges.is_empty()
            {
                return Err(codec("empty wire store has non-empty slice metadata"));
            }
            return Ok(Self {
                raw_message: Arc::default(),
                render_only: None,
                _reservation: budget.try_reserve(0)?,
            });
        }
        let expected_len = store.message_uncompressed_len as usize;
        if expected_len > limits.max_kiwi_decompressed_bytes {
            return Err(limit_err(
                "MAX_KIWI_DECOMPRESSED_BYTES",
                expected_len as u64,
                limits.max_kiwi_decompressed_bytes as u64,
            ));
        }
        // Pre-reserve inflate scratch and exact output capacity before allocating either.
        let scratch_res = budget.try_reserve(DEFLATE_INFLATE_SCRATCH_BYTES)?;
        let mut out_res = budget.try_reserve(expected_len)?;
        let mut inflated = Vec::new();
        inflated.reserve_exact(expected_len);
        if inflated.capacity() > expected_len {
            reserve_additional(budget, &mut out_res, inflated.capacity() - expected_len)?;
        }
        {
            let mut dec = DeflateDecoder::new(&store.message_deflated[..])
                .take(u64::from(store.message_uncompressed_len) + 1);
            let mut chunk = [0_u8; 16 * 1024];
            loop {
                let n = dec
                    .read(&mut chunk)
                    .map_err(|e| codec(format!("wire store inflate failed: {e}")))?;
                if n == 0 {
                    break;
                }
                if inflated.len().saturating_add(n) > expected_len {
                    return Err(codec("wire store inflate exceeded declared length"));
                }
                inflated.extend_from_slice(&chunk[..n]);
            }
            let dec = dec.into_inner();
            let remaining = dec.into_inner();
            if !remaining.is_empty() {
                return Err(codec(format!(
                    "trailing {} byte(s) after compressed wire store stream",
                    remaining.len()
                )));
            }
        }
        drop(scratch_res);
        if inflated.len() != expected_len {
            return Err(codec(format!(
                "wire store inflated {} != {expected_len}",
                inflated.len()
            )));
        }
        if sha256_hex(&inflated) != store.data_sha256 {
            return Err(codec("wire store SHA-256 mismatch"));
        }
        finalize_budgeted_vec(&mut inflated, 0, budget, &mut out_res)?;
        verify_wire_store_index(schema, store, &inflated, limits)?;
        Ok(Self {
            raw_message: Arc::new(inflated),
            render_only: None,
            _reservation: out_res,
        })
    }

    /// The whole message, where the store has one; render-only blocks are an error.
    fn whole_message(&self) -> DesignResult<&[u8]> {
        match &self.render_only {
            Some(records) => records.message().whole().map(|message| message.as_slice()),
            None => Ok(&self.raw_message),
        }
    }

    /// The whole uncompressed message.
    ///
    /// # Panics
    ///
    /// On a reader of a render-only import that holds compressed blocks; [`Self::open`] never returns one.
    pub fn raw_bytes(&self) -> &[u8] {
        match self.whole_message() {
            Ok(bytes) => bytes,
            Err(err) => unreachable!("raw_bytes of a render-only import: {err}"),
        }
    }
    pub fn slice(&self, range: WireByteRange) -> DesignResult<&[u8]> {
        let r = range
            .as_range()
            .ok_or_else(|| codec("wire byte range overflow"))?;
        self.whole_message()?.get(r).ok_or_else(|| {
            codec(format!(
                "wire range {}..+{} out of bounds",
                range.offset, range.len
            ))
        })
    }
    pub fn node_slice_bytes<'a>(
        &'a self,
        store: &'a CompactWireStore,
        guid: WireGuid,
    ) -> impl DoubleEndedIterator<Item = DesignResult<&'a [u8]>> + ExactSizeIterator + 'a {
        let slices = store.node_slices.get(&guid).map_or(&[][..], Vec::as_slice);
        slices.iter().map(move |s| self.slice(s.range))
    }
    pub fn primary_node_slice_bytes(
        &self,
        store: &CompactWireStore,
        guid: WireGuid,
    ) -> DesignResult<Option<&[u8]>> {
        primary_node_slice(store, guid)
            .map(|chosen| self.slice(chosen.range))
            .transpose()
    }
    pub fn blob_entry_bytes(
        &self,
        store: &CompactWireStore,
        idx: u32,
    ) -> DesignResult<Option<&[u8]>> {
        usize::try_from(idx)
            .ok()
            .and_then(|i| store.blob_slices.get(i))
            .map(|b| self.slice(b.entry_range))
            .transpose()
    }
    pub fn blob_payload(&self, store: &CompactWireStore, idx: u32) -> DesignResult<Option<&[u8]>> {
        usize::try_from(idx)
            .ok()
            .and_then(|i| store.blob_slices.get(i))
            .map(|b| match &self.render_only {
                Some(records) => records.message().blob_payload(*b),
                None => self.slice(b.payload_range),
            })
            .transpose()
    }
    pub fn decode_node_slice(
        &self,
        schema: &KiwiSchema,
        slice: WireNodeSlice,
        budget: &RequestMemoryBudget,
        limits: &DesignLimits,
    ) -> DesignResult<(KiwiValue, MemoryReservation)> {
        let decode = |bytes: &[u8]| {
            decode_message_exact_with_limits(schema, "NodeChange", bytes, budget, limits)
        };
        match &self.render_only {
            Some(records) => records.with_record(slice.range, decode),
            None => decode(self.slice(slice.range)?),
        }
    }
    pub fn decode_primary_node_change(
        &self,
        schema: &KiwiSchema,
        store: &CompactWireStore,
        guid: WireGuid,
        budget: &RequestMemoryBudget,
        limits: &DesignLimits,
    ) -> DesignResult<Option<(KiwiValue, MemoryReservation)>> {
        primary_node_slice(store, guid)
            .map(|chosen| self.decode_node_slice(schema, chosen, budget, limits))
            .transpose()
    }
}

#[cfg(test)]
#[path = "stream_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "stream_compose_tests.rs"]
mod compose_tests;
