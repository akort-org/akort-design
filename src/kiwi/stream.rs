use std::collections::BTreeMap;
use std::io::Read as _;

use flate2::bufread::DeflateDecoder;

use crate::error::{DesignError, DesignResult};
use crate::ir::hash::sha256_hex;
use crate::ir::{CompactWireStore, WireBlobSlice, WireByteRange, WireGuid, WireNodeSlice};
use crate::kiwi::schema_table::{
    KiwiDef, KiwiDefKind, KiwiField, KiwiFieldType, KiwiSchema, KiwiValue, MAX_KIWI_DEPTH,
    decode_message_with_limits, encode_message_strict_with_budget, encode_message_with_budget,
    transcode_value_between_schemas_with_budget,
};
use crate::kiwi::wire::{
    ByteReader, ByteWriter, DEFLATE_INFLATE_SCRATCH_BYTES, compress_raw_deflate_into_reservation,
    finalize_budgeted_vec, reserve_additional,
};
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};

const MAX_INITIAL_VEC_CAP: usize = 4_096;
const MAX_KIWI_ARRAY_LEN: usize = 1_048_576;
const BTREE_FIRST_LEAF_BYTES: usize = 640;
const BTREE_ENTRY_OVERHEAD_BYTES: usize = 48;

#[derive(Debug)]
pub struct ScannedWireMessage {
    pub node_slices: BTreeMap<WireGuid, Vec<WireNodeSlice>>,
    pub blob_slices: Vec<WireBlobSlice>,
    pub header_field_ranges: Vec<WireByteRange>,
    pub total_node_changes: usize,
    pub reservation: MemoryReservation,
}

#[derive(Debug)]
pub struct WireStoreReader {
    raw_message: Vec<u8>,
    _reservation: MemoryReservation,
}

#[path = "stream_splicer.rs"]
mod splicer;
pub use splicer::{WireMessageSplicer, rewrite_kiwi_blob_indices};
use splicer::{collect_ordered_slices, insert_blob_hash_budgeted};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WireComposeResult {
    pub blob_index_remap: BTreeMap<u32, u32>,
    pub appended_nodes: usize,
}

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
fn check_depth(d: usize) -> DesignResult<()> {
    if d > MAX_KIWI_DEPTH {
        Err(limit_err("MAX_KIWI_DEPTH", d as u64, MAX_KIWI_DEPTH as u64))
    } else {
        Ok(())
    }
}

fn push_vec_budgeted<T>(
    vec: &mut Vec<T>,
    val: T,
    hint: usize,
    b: &RequestMemoryBudget,
    res: &mut MemoryReservation,
) -> DesignResult<()> {
    if vec.len() == vec.capacity() {
        let cur = vec.capacity();
        let target = if cur == 0 {
            hint.clamp(1, MAX_INITIAL_VEC_CAP)
        } else {
            cur.saturating_mul(2).min(hint.max(cur.saturating_add(1)))
        };
        reserve_additional(
            b,
            res,
            mul_bytes(target.saturating_sub(cur), std::mem::size_of::<T>(), b)?,
        )?;
        vec.reserve_exact(target.saturating_sub(vec.len()));
        if vec.capacity() > target {
            reserve_additional(
                b,
                res,
                mul_bytes(vec.capacity() - target, std::mem::size_of::<T>(), b)?,
            )?;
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

fn reserve_btree_entry(
    is_empty: bool,
    extra: usize,
    b: &RequestMemoryBudget,
    res: &mut MemoryReservation,
) -> DesignResult<()> {
    let base = if is_empty {
        BTREE_FIRST_LEAF_BYTES.saturating_add(BTREE_ENTRY_OVERHEAD_BYTES)
    } else {
        BTREE_ENTRY_OVERHEAD_BYTES
    };
    reserve_additional(b, res, base.saturating_add(extra))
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

fn walk_def_fields<F>(def: &KiwiDef, r: &mut ByteReader<'_>, mut f: F) -> DesignResult<()>
where
    F: FnMut(usize, &KiwiField, &mut ByteReader<'_>) -> DesignResult<()>,
{
    match def.kind {
        KiwiDefKind::Struct => {
            for field in &def.fields {
                f(r.offset(), field, r)?;
            }
            Ok(())
        }
        KiwiDefKind::Message => loop {
            let start = r.offset();
            let fid = r.read_var_uint()?;
            if fid == 0 {
                return Ok(());
            }
            let &idx = def
                .fields_by_id
                .get(&fid)
                .ok_or_else(|| codec(format!("unknown Kiwi field id {fid} on `{}`", def.name)))?;
            f(start, &def.fields[idx], r)?;
        },
        KiwiDefKind::Enum => Err(codec(format!("expected struct/message for `{}`", def.name))),
    }
}

fn skip_type(
    schema: &KiwiSchema,
    ft: &KiwiFieldType,
    r: &mut ByteReader<'_>,
    d: usize,
) -> DesignResult<()> {
    check_depth(d)?;
    match ft {
        KiwiFieldType::Bool | KiwiFieldType::Byte => r.skip_bytes(1),
        KiwiFieldType::Int | KiwiFieldType::Uint => r.read_var_uint().map(|_| ()),
        KiwiFieldType::Float => {
            if r.read_byte()? != 0 {
                r.skip_bytes(3)?;
            }
            Ok(())
        }
        KiwiFieldType::String => r.read_str().map(|_| ()),
        KiwiFieldType::Int64 | KiwiFieldType::Uint64 => r.read_var_uint64().map(|_| ()),
        KiwiFieldType::Named(name) => {
            check_depth(d + 1)?;
            let def = schema.definition(name)?;
            if def.kind == KiwiDefKind::Enum {
                return r.read_var_uint().map(|_| ());
            }
            walk_def_fields(def, r, |_, field, r| skip_field(schema, field, r, d + 1))
        }
    }
}

fn skip_field(
    schema: &KiwiSchema,
    field: &KiwiField,
    r: &mut ByteReader<'_>,
    d: usize,
) -> DesignResult<()> {
    check_depth(d)?;
    let ft = field
        .field_type
        .as_ref()
        .ok_or_else(|| codec(format!("field `{}` has no type", field.name)))?;
    if !field.is_array {
        return skip_type(schema, ft, r, d);
    }
    let len = r.read_var_uint()? as usize;
    if matches!(ft, KiwiFieldType::Byte) {
        return r.skip_bytes(len);
    }
    if len > MAX_KIWI_ARRAY_LEN {
        return Err(limit_err(
            "MAX_KIWI_ARRAY_LEN",
            len as u64,
            MAX_KIWI_ARRAY_LEN as u64,
        ));
    }
    let zero_struct = matches!(ft, KiwiFieldType::Named(n) if schema.definition(n).is_ok_and(|x| x.kind == KiwiDefKind::Struct && x.fields.is_empty()));
    if zero_struct {
        return if len > 0 { check_depth(d + 1) } else { Ok(()) };
    }
    if len > r.remaining() {
        return Err(codec(format!(
            "array `{}` len {len} > remaining {}",
            field.name,
            r.remaining()
        )));
    }
    if matches!(ft, KiwiFieldType::Bool) {
        return r.skip_bytes(len);
    }
    for _ in 0..len {
        skip_type(schema, ft, r, d)?;
    }
    Ok(())
}

fn read_guid_zero_alloc(
    schema: &KiwiSchema,
    name: &str,
    r: &mut ByteReader<'_>,
    d: usize,
) -> DesignResult<WireGuid> {
    check_depth(d)?;
    let (mut sid, mut lid) = (0_u32, 0_u32);
    walk_def_fields(schema.definition(name)?, r, |_, f, r| {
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
        skip_field(schema, f, r, d)
    })?;
    Ok(WireGuid::new(sid, lid))
}

fn read_parent_index_zero_alloc(
    schema: &KiwiSchema,
    name: &str,
    r: &mut ByteReader<'_>,
    d: usize,
) -> DesignResult<(WireGuid, String)> {
    check_depth(d)?;
    let (mut guid, mut pos) = (WireGuid::default(), String::new());
    walk_def_fields(schema.definition(name)?, r, |_, f, r| {
        if !f.is_array
            && f.name == "guid"
            && let Some(KiwiFieldType::Named(gt)) = f.field_type.as_ref()
        {
            guid = read_guid_zero_alloc(schema, gt, r, d + 1)?;
            return Ok(());
        }
        if !f.is_array
            && f.name == "position"
            && matches!(f.field_type, Some(KiwiFieldType::String))
        {
            pos = r.read_string()?;
            return Ok(());
        }
        skip_field(schema, f, r, d)
    })?;
    Ok((guid, pos))
}

fn scan_node_change_meta(
    schema: &KiwiSchema,
    nc_def: &KiwiDef,
    removed: Option<u32>,
    r: &mut ByteReader<'_>,
) -> DesignResult<(WireGuid, bool)> {
    let (mut guid, mut phase) = (WireGuid::default(), None);
    walk_def_fields(nc_def, r, |_, f, r| {
        if !f.is_array
            && f.name == "guid"
            && let Some(KiwiFieldType::Named(gt)) = f.field_type.as_ref()
        {
            guid = read_guid_zero_alloc(schema, gt, r, 2)?;
            return Ok(());
        }
        if !f.is_array && f.name == "phase" {
            let ok = match f.field_type.as_ref() {
                Some(KiwiFieldType::Uint) => true,
                Some(KiwiFieldType::Named(e)) => schema.definition(e)?.kind == KiwiDefKind::Enum,
                _ => false,
            };
            if ok {
                phase = Some(r.read_var_uint()?);
                return Ok(());
            }
        }
        skip_field(schema, f, r, 1)
    })?;
    Ok((guid, removed.is_some_and(|rp| phase == Some(rp))))
}

fn scan_blob_entry(
    schema: &KiwiSchema,
    blob_def: &KiwiDef,
    r: &mut ByteReader<'_>,
) -> DesignResult<WireBlobSlice> {
    let entry_start = r.offset();
    let mut payload_range = WireByteRange::new(entry_start as u32, 0);
    walk_def_fields(blob_def, r, |_, f, r| {
        if f.name == "bytes" && f.is_array && matches!(f.field_type, Some(KiwiFieldType::Byte)) {
            let len = r.read_var_uint()? as usize;
            let pstart = r.offset();
            r.skip_bytes(len)?;
            payload_range = WireByteRange::new(pstart as u32, len as u32);
            return Ok(());
        }
        skip_field(schema, f, r, 1)
    })?;
    Ok(WireBlobSlice {
        entry_range: WireByteRange::new(entry_start as u32, (r.offset() - entry_start) as u32),
        payload_range,
    })
}

pub fn scan_message_wire(
    schema: &KiwiSchema,
    message_bytes: &[u8],
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<ScannedWireMessage> {
    let _ =
        u32::try_from(message_bytes.len()).map_err(|_| codec("Kiwi message exceeds u32::MAX"))?;
    let msg_def = schema.definition("Message")?;
    if msg_def.kind != KiwiDefKind::Message {
        return Err(codec("Kiwi `Message` must be a message"));
    }
    let mut reader = ByteReader::new(message_bytes);
    let mut res = budget.try_reserve(0)?;
    let (mut node_slices, mut blob_slices, mut header_field_ranges) = (
        BTreeMap::<WireGuid, Vec<WireNodeSlice>>::new(),
        Vec::new(),
        Vec::new(),
    );
    let mut total_node_changes = 0_usize;

    walk_def_fields(msg_def, &mut reader, |field_start, field, r| {
        if field.name == "nodeChanges" && field.is_array {
            let Some(KiwiFieldType::Named(nc_name)) = field.field_type.as_ref() else {
                return Err(codec("`nodeChanges` not named"));
            };
            let nc_def = schema.definition(nc_name)?;
            let removed = nc_def.fields_by_name.get("phase").and_then(|&i| {
                match nc_def.fields[i].field_type.as_ref() {
                    Some(KiwiFieldType::Named(en)) => schema.enum_value(en, "REMOVED"),
                    _ => None,
                }
            });
            let len = r.read_var_uint()? as usize;
            check_node_limit(total_node_changes.saturating_add(len), limits)?;
            if len > r.remaining() {
                return Err(codec(format!(
                    "`nodeChanges` len {len} > remaining {}",
                    r.remaining()
                )));
            }
            for _ in 0..len {
                let start = r.offset();
                let (guid, is_removed) = scan_node_change_meta(schema, nc_def, removed, r)?;
                let range = WireByteRange::new(start as u32, (r.offset() - start) as u32);
                let order =
                    u32::try_from(total_node_changes).map_err(|_| codec("node index overflow"))?;
                if !node_slices.contains_key(&guid) {
                    reserve_btree_entry(node_slices.is_empty(), 0, budget, &mut res)?;
                }
                push_vec_budgeted(
                    node_slices.entry(guid).or_default(),
                    WireNodeSlice {
                        range,
                        record_order: order,
                        is_removed,
                    },
                    1,
                    budget,
                    &mut res,
                )?;
                total_node_changes += 1;
            }
        } else if field.name == "blobs" && field.is_array {
            let Some(KiwiFieldType::Named(bname)) = field.field_type.as_ref() else {
                return Err(codec("`blobs` not named"));
            };
            let blob_def = schema.definition(bname)?;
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
            let target = blob_slices.len().saturating_add(len);
            for _ in 0..len {
                push_vec_budgeted(
                    &mut blob_slices,
                    scan_blob_entry(schema, blob_def, r)?,
                    target,
                    budget,
                    &mut res,
                )?;
            }
        } else {
            skip_field(schema, field, r, 0)?;
            let range = WireByteRange::new(field_start as u32, (r.offset() - field_start) as u32);
            let next_len = header_field_ranges.len().saturating_add(1);
            push_vec_budgeted(&mut header_field_ranges, range, next_len, budget, &mut res)?;
        }
        Ok(())
    })?;
    Ok(ScannedWireMessage {
        node_slices,
        blob_slices,
        header_field_ranges,
        total_node_changes,
        reservation: res,
    })
}

pub fn build_compact_wire_store(
    schema: &KiwiSchema,
    message_bytes: &[u8],
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<(CompactWireStore, MemoryReservation)> {
    if message_bytes.len() > limits.max_kiwi_decompressed_bytes {
        return Err(limit_err(
            "MAX_KIWI_DECOMPRESSED_BYTES",
            message_bytes.len() as u64,
            limits.max_kiwi_decompressed_bytes as u64,
        ));
    }
    let message_uncompressed_len =
        u32::try_from(message_bytes.len()).map_err(|_| codec("message > u32::MAX"))?;
    let scanned = scan_message_wire(schema, message_bytes, budget, limits)?;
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
    };
    Ok((store, res))
}

pub fn scan_parent_index(
    schema: &KiwiSchema,
    node_change_bytes: &[u8],
) -> DesignResult<Option<(WireGuid, String)>> {
    let mut reader = ByteReader::new(node_change_bytes);
    let mut result = None;
    walk_def_fields(schema.definition("NodeChange")?, &mut reader, |_, f, r| {
        if !f.is_array
            && f.name == "parentIndex"
            && let Some(KiwiFieldType::Named(pi)) = f.field_type.as_ref()
        {
            result = Some(read_parent_index_zero_alloc(schema, pi, r, 2)?);
            return Ok(());
        }
        skip_field(schema, f, r, 1)
    })?;
    Ok(result)
}

fn validate_range(range: WireByteRange, total: usize, label: &str) -> DesignResult<()> {
    let r = range
        .as_range()
        .ok_or_else(|| codec(format!("wire store {label} range overflow")))?;
    if r.end > total {
        return Err(codec(format!(
            "wire store {label} range {}..+{} > {total}",
            range.offset, range.len
        )));
    }
    Ok(())
}

impl WireStoreReader {
    pub fn open(
        store: &CompactWireStore,
        budget: &RequestMemoryBudget,
        limits: &DesignLimits,
    ) -> DesignResult<Self> {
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
                raw_message: Vec::new(),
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
        let total = inflated.len();
        for s in store.node_slices.values().flatten() {
            validate_range(s.range, total, "node")?;
        }
        for b in &store.blob_slices {
            validate_range(b.entry_range, total, "blob entry")?;
            validate_range(b.payload_range, total, "blob payload")?;
            if let (Some(er), Some(pr)) = (b.entry_range.as_range(), b.payload_range.as_range())
                && (pr.start < er.start || pr.end > er.end)
            {
                return Err(codec("blob payload outside entry range"));
            }
        }
        for &r in &store.header_field_ranges {
            validate_range(r, total, "header field")?;
        }
        Ok(Self {
            raw_message: inflated,
            _reservation: out_res,
        })
    }

    pub fn raw_bytes(&self) -> &[u8] {
        &self.raw_message
    }
    pub fn slice(&self, range: WireByteRange) -> DesignResult<&[u8]> {
        let r = range
            .as_range()
            .ok_or_else(|| codec("wire byte range overflow"))?;
        self.raw_message.get(r).ok_or_else(|| {
            codec(format!(
                "wire range {}..+{} out of bounds",
                range.offset, range.len
            ))
        })
    }
    pub fn node_slice_bytes(
        &self,
        store: &CompactWireStore,
        guid: WireGuid,
    ) -> DesignResult<Vec<&[u8]>> {
        store.node_slices.get(&guid).map_or_else(
            || Ok(Vec::new()),
            |v| v.iter().map(|s| self.slice(s.range)).collect(),
        )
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
            .map(|b| self.slice(b.payload_range))
            .transpose()
    }
    pub fn decode_node_slice(
        &self,
        schema: &KiwiSchema,
        slice: WireNodeSlice,
        budget: &RequestMemoryBudget,
        limits: &DesignLimits,
    ) -> DesignResult<(KiwiValue, MemoryReservation)> {
        decode_message_with_limits(
            schema,
            "NodeChange",
            self.slice(slice.range)?,
            budget,
            limits,
        )
    }
    pub fn decode_primary_node_change(
        &self,
        schema: &KiwiSchema,
        store: &CompactWireStore,
        guid: WireGuid,
        budget: &RequestMemoryBudget,
        limits: &DesignLimits,
    ) -> DesignResult<Option<(KiwiValue, MemoryReservation)>> {
        let Some(slices) = store.node_slices.get(&guid) else {
            return Ok(None);
        };
        let Some(&chosen) = slices
            .iter()
            .rev()
            .find(|s| !s.is_removed)
            .or_else(|| slices.last())
        else {
            return Ok(None);
        };
        self.decode_node_slice(schema, chosen, budget, limits)
            .map(Some)
    }
}

pub fn compose_wire_stores(
    dst_schema: &KiwiSchema,
    dst: &mut CompactWireStore,
    src_schema: &KiwiSchema,
    src: &CompactWireStore,
    same_schema: bool,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<WireComposeResult> {
    if src.is_empty() {
        return Ok(WireComposeResult::default());
    }
    if dst.is_empty() && same_schema {
        drop(WireStoreReader::open(src, budget, limits)?);
        let appended_nodes: usize = src.node_slices.values().map(Vec::len).sum();
        check_node_limit(appended_nodes, limits)?;
        let mut clone_res = budget.try_reserve(src.estimated_heap_bytes())?;
        let cloned = src.clone();
        let actual = cloned.estimated_heap_bytes();
        let reserved = clone_res.bytes();
        if actual > reserved {
            reserve_additional(budget, &mut clone_res, actual - reserved)?;
        }
        *dst = cloned;
        drop(clone_res);
        return Ok(WireComposeResult {
            blob_index_remap: BTreeMap::new(),
            appended_nodes,
        });
    }
    let dst_reader = WireStoreReader::open(dst, budget, limits)?;
    let src_reader = WireStoreReader::open(src, budget, limits)?;
    let mut splicer = WireMessageSplicer::new(budget)?;
    for &r in &dst.header_field_ranges {
        splicer.push_header_field_raw(dst_reader.slice(r)?)?;
    }
    let (mut blob_by_hash, mut blob_index_remap) =
        (BTreeMap::<String, u32>::new(), BTreeMap::<u32, u32>::new());
    let (mut hash_res, mut remap_res) = (budget.try_reserve(0)?, budget.try_reserve(0)?);
    for (idx, b) in dst.blob_slices.iter().enumerate() {
        let idx_u32 = u32::try_from(idx).map_err(|_| codec("dst blob index overflow"))?;
        let entry = dst_reader.slice(b.entry_range)?;
        splicer.push_blob_entry_raw(entry)?;
        insert_blob_hash_budgeted(
            &mut blob_by_hash,
            sha256_hex(entry),
            idx_u32,
            budget,
            &mut hash_res,
        )?;
    }
    for (sidx, b) in src.blob_slices.iter().enumerate() {
        let su32 = u32::try_from(sidx).map_err(|_| codec("src blob index overflow"))?;
        let src_entry = src_reader.slice(b.entry_range)?;
        let (encoded_owned, enc_res) = if same_schema {
            (None, None)
        } else {
            let (bval, bres) =
                decode_message_with_limits(src_schema, "Blob", src_entry, budget, limits)?;
            let (transcoded, tres) = transcode_value_between_schemas_with_budget(
                src_schema, dst_schema, "Blob", &bval, budget,
            )?;
            drop((bval, bres));
            let (enc, eres) =
                encode_message_strict_with_budget(dst_schema, "Blob", &transcoded, budget)?;
            drop((transcoded, tres));
            (Some(enc), Some(eres))
        };
        let entry_bytes = encoded_owned.as_deref().unwrap_or(src_entry);
        let digest = sha256_hex(entry_bytes);
        let didx = if let Some(&existing) = blob_by_hash.get(&digest) {
            existing
        } else {
            let assigned = splicer.blob_count();
            splicer.push_blob_entry_raw(entry_bytes)?;
            insert_blob_hash_budgeted(&mut blob_by_hash, digest, assigned, budget, &mut hash_res)?;
            assigned
        };
        drop((encoded_owned, enc_res));
        if su32 != didx {
            if !blob_index_remap.contains_key(&su32) {
                reserve_btree_entry(
                    blob_index_remap.is_empty(),
                    std::mem::size_of::<(u32, u32)>(),
                    budget,
                    &mut remap_res,
                )?;
            }
            blob_index_remap.insert(su32, didx);
        }
    }
    drop((blob_by_hash, hash_res));
    let dst_total: usize = dst.node_slices.values().map(Vec::len).sum();
    let src_total: usize = src
        .node_slices
        .iter()
        .filter(|(g, _)| !dst.node_slices.contains_key(*g))
        .map(|(_, v)| v.len())
        .sum();
    check_node_limit(dst_total.saturating_add(src_total), limits)?;
    let (dst_ordered, dst_ord_res) =
        collect_ordered_slices(dst.node_slices.values().flatten(), dst_total, budget)?;
    for s in dst_ordered {
        splicer.push_node_change_raw(dst_reader.slice(s.range)?)?;
    }
    drop((dst_ord_res, dst_reader));
    let (src_ordered, src_ord_res) = collect_ordered_slices(
        src.node_slices
            .iter()
            .filter(|(g, _)| !dst.node_slices.contains_key(*g))
            .flat_map(|(_, v)| v.iter()),
        src_total,
        budget,
    )?;
    let appended_nodes = src_ordered.len();
    for s in src_ordered {
        if same_schema && blob_index_remap.is_empty() {
            splicer.push_node_change_raw(src_reader.slice(s.range)?)?;
        } else {
            let (mut val, dres) = src_reader.decode_node_slice(src_schema, s, budget, limits)?;
            let changed = if !blob_index_remap.is_empty() {
                rewrite_kiwi_blob_indices(src_schema, "NodeChange", &mut val, &blob_index_remap)?
            } else {
                false
            };
            if same_schema {
                if changed {
                    splicer.push_node_change_value(dst_schema, &val)?;
                    drop((val, dres));
                } else {
                    drop((val, dres));
                    splicer.push_node_change_raw(src_reader.slice(s.range)?)?;
                }
            } else {
                let (transcoded, tres) = transcode_value_between_schemas_with_budget(
                    src_schema,
                    dst_schema,
                    "NodeChange",
                    &val,
                    budget,
                )?;
                drop((val, dres));
                splicer.push_node_change_strict(dst_schema, &transcoded)?;
                drop((transcoded, tres));
            }
        }
    }
    drop((src_ord_res, src_reader));
    let (built, built_res) = splicer.finish_compact_store(dst_schema, limits)?;
    *dst = built;
    drop((built_res, remap_res));
    Ok(WireComposeResult {
        blob_index_remap,
        appended_nodes,
    })
}

#[cfg(test)]
#[path = "stream_tests.rs"]
mod tests;
