use super::*;
use crate::kiwi::schema_table::KiwiField;

#[derive(Debug)]
pub struct WireMessageSplicer<'a> {
    budget: &'a RequestMemoryBudget,
    reservation: MemoryReservation,
    header_buf: Vec<u8>,
    nodes_buf: Vec<u8>,
    node_count: u32,
    blobs_buf: Vec<u8>,
    blob_count: u32,
}

impl<'a> WireMessageSplicer<'a> {
    pub fn new(budget: &'a RequestMemoryBudget) -> DesignResult<Self> {
        Ok(Self {
            budget,
            reservation: budget.try_reserve(0)?,
            header_buf: Vec::new(),
            nodes_buf: Vec::new(),
            node_count: 0,
            blobs_buf: Vec::new(),
            blob_count: 0,
        })
    }
    pub fn push_header_field_raw(&mut self, raw: &[u8]) -> DesignResult<()> {
        reserve_buf(
            &mut self.header_buf,
            raw.len(),
            self.budget,
            &mut self.reservation,
        )?;
        self.header_buf.extend_from_slice(raw);
        Ok(())
    }
    pub fn push_node_change_raw(&mut self, raw: &[u8]) -> DesignResult<()> {
        let next = self
            .node_count
            .checked_add(1)
            .ok_or_else(|| codec("nodeChanges overflow"))?;
        reserve_buf(
            &mut self.nodes_buf,
            raw.len(),
            self.budget,
            &mut self.reservation,
        )?;
        self.nodes_buf.extend_from_slice(raw);
        self.node_count = next;
        Ok(())
    }
    pub fn push_node_change_value(
        &mut self,
        schema: &KiwiSchema,
        value: &KiwiValue,
    ) -> DesignResult<()> {
        let (encoded, eres) = encode_message_with_budget(schema, "NodeChange", value, self.budget)?;
        let res = self.push_node_change_raw(&encoded);
        drop((encoded, eres));
        res
    }
    pub fn push_node_change_strict(
        &mut self,
        schema: &KiwiSchema,
        value: &KiwiValue,
    ) -> DesignResult<()> {
        let (encoded, eres) =
            encode_message_strict_with_budget(schema, "NodeChange", value, self.budget)?;
        let res = self.push_node_change_raw(&encoded);
        drop((encoded, eres));
        res
    }
    pub fn push_blob_entry_raw(&mut self, raw: &[u8]) -> DesignResult<()> {
        let next = self
            .blob_count
            .checked_add(1)
            .ok_or_else(|| codec("blobs overflow"))?;
        reserve_buf(
            &mut self.blobs_buf,
            raw.len(),
            self.budget,
            &mut self.reservation,
        )?;
        self.blobs_buf.extend_from_slice(raw);
        self.blob_count = next;
        Ok(())
    }
    pub fn push_blob_value_strict(
        &mut self,
        schema: &KiwiSchema,
        value: &KiwiValue,
    ) -> DesignResult<u32> {
        let idx = self.blob_count;
        let (encoded, eres) =
            encode_message_strict_with_budget(schema, "Blob", value, self.budget)?;
        let res = self.push_blob_entry_raw(&encoded);
        drop((encoded, eres));
        res.map(|()| idx)
    }
    pub fn push_blob_payload(&mut self, schema: &KiwiSchema, payload: &[u8]) -> DesignResult<u32> {
        let idx = self.blob_count;
        let next = idx.checked_add(1).ok_or_else(|| codec("blobs overflow"))?;
        let plen = u32::try_from(payload.len()).map_err(|_| codec("blob payload > u32::MAX"))?;
        let def = schema.definition("Blob")?;
        let mut hdr = ByteWriter::with_capacity(10);
        let has_term = match def.kind {
            KiwiDefKind::Struct => {
                let ok = def.fields.len() == 1
                    && def.fields[0].name == "bytes"
                    && def.fields[0].is_array
                    && matches!(def.fields[0].field_type, Some(KiwiFieldType::Byte));
                if !ok {
                    return Err(codec("unsupported `Blob` struct layout"));
                }
                hdr.write_var_uint(plen);
                false
            }
            KiwiDefKind::Message => {
                let bf = schema
                    .field_of("Blob", "bytes")
                    .ok_or_else(|| codec("`Blob` missing `bytes`"))?;
                hdr.write_var_uint(bf.value);
                hdr.write_var_uint(plen);
                true
            }
            KiwiDefKind::Enum => return Err(codec("`Blob` cannot be an enum")),
        };
        let entry_len = hdr
            .len()
            .checked_add(payload.len())
            .and_then(|n| n.checked_add(usize::from(has_term)))
            .ok_or_else(|| {
                limit_err(
                    "MAX_PEAK_REQUEST_BYTES",
                    u64::MAX,
                    self.budget.limit_bytes() as u64,
                )
            })?;
        reserve_buf(
            &mut self.blobs_buf,
            entry_len,
            self.budget,
            &mut self.reservation,
        )?;
        self.blobs_buf.extend_from_slice(hdr.as_slice());
        self.blobs_buf.extend_from_slice(payload);
        if has_term {
            self.blobs_buf.push(0);
        }
        self.blob_count = next;
        Ok(idx)
    }
    pub fn node_count(&self) -> u32 {
        self.node_count
    }
    pub fn blob_count(&self) -> u32 {
        self.blob_count
    }

    pub fn finish_message_bytes(
        self,
        schema: &KiwiSchema,
        limits: &DesignLimits,
    ) -> DesignResult<(Vec<u8>, MemoryReservation)> {
        if self.node_count as usize > limits.max_node_changes {
            return Err(limit_err(
                "MAX_NODE_CHANGES",
                u64::from(self.node_count),
                limits.max_node_changes as u64,
            ));
        }
        let mk_hdr = |name: &str, count: u32| -> DesignResult<ByteWriter> {
            let mut w = ByteWriter::with_capacity(10);
            if count > 0 {
                let f = schema
                    .field_of("Message", name)
                    .ok_or_else(|| codec(format!("missing `{name}`")))?;
                w.write_var_uint(f.value);
                w.write_var_uint(count);
            }
            Ok(w)
        };
        let (nc_hdr, blobs_hdr) = (
            mk_hdr("nodeChanges", self.node_count)?,
            mk_hdr("blobs", self.blob_count)?,
        );
        let total = [
            self.header_buf.len(),
            nc_hdr.len(),
            self.nodes_buf.len(),
            blobs_hdr.len(),
            self.blobs_buf.len(),
            1,
        ]
        .into_iter()
        .try_fold(0_usize, usize::checked_add)
        .ok_or_else(|| {
            limit_err(
                "MAX_KIWI_DECOMPRESSED_BYTES",
                u64::MAX,
                limits.max_kiwi_decompressed_bytes as u64,
            )
        })?;
        if total > limits.max_kiwi_decompressed_bytes {
            return Err(limit_err(
                "MAX_KIWI_DECOMPRESSED_BYTES",
                total as u64,
                limits.max_kiwi_decompressed_bytes as u64,
            ));
        }
        let budget = self.budget;
        let mut out_res = budget.try_reserve(total)?;
        let mut w = ByteWriter::new();
        w.reserve_exact(total);
        if w.capacity() > total {
            reserve_additional(budget, &mut out_res, w.capacity() - total)?;
        }
        w.write_raw_bytes(&self.header_buf);
        if self.node_count > 0 {
            w.write_raw_bytes(nc_hdr.as_slice());
            w.write_raw_bytes(&self.nodes_buf);
        }
        if self.blob_count > 0 {
            w.write_raw_bytes(blobs_hdr.as_slice());
            w.write_raw_bytes(&self.blobs_buf);
        }
        w.write_var_uint(0);
        drop((
            self.header_buf,
            self.nodes_buf,
            self.blobs_buf,
            self.reservation,
        ));
        let mut out = w.into_vec();
        finalize_budgeted_vec(&mut out, 0, budget, &mut out_res)?;
        Ok((out, out_res))
    }

    pub fn finish_compact_store(
        self,
        schema: &KiwiSchema,
        limits: &DesignLimits,
    ) -> DesignResult<(CompactWireStore, MemoryReservation)> {
        let budget = self.budget;
        let (msg, msg_res) = self.finish_message_bytes(schema, limits)?;
        let built = build_compact_wire_store(schema, &msg, budget, limits);
        drop((msg, msg_res));
        built
    }
}

const KNOWN_BLOB_INDEX_FIELDS: &[(&str, &str)] = &[
    ("Image", "dataBlob"),
    ("Glyph", "commandsBlob"),
    ("VectorData", "vectorNetworkBlob"),
    ("Path", "commandsBlob"),
];

fn is_numeric_blob_type(field: &KiwiField) -> bool {
    matches!(
        field.field_type,
        Some(
            KiwiFieldType::Uint | KiwiFieldType::Int | KiwiFieldType::Uint64 | KiwiFieldType::Int64
        )
    )
}

pub(crate) fn is_known_blob_index_field(def_name: &str, field: &KiwiField) -> bool {
    is_numeric_blob_type(field)
        && KNOWN_BLOB_INDEX_FIELDS.contains(&(def_name, field.name.as_str()))
}

pub(super) fn is_ambiguous_blob_numeric_field(def_name: &str, field: &KiwiField) -> bool {
    is_numeric_blob_type(field)
        && !KNOWN_BLOB_INDEX_FIELDS.contains(&(def_name, field.name.as_str()))
        && field
            .name
            .as_bytes()
            .windows(4)
            .any(|w| w.eq_ignore_ascii_case(b"blob"))
}

fn check_ambiguous_blob_scalar(
    def_name: &str,
    field_name: &str,
    val: &KiwiValue,
    remap: &BTreeMap<u32, u32>,
) -> DesignResult<()> {
    let idx = match val {
        KiwiValue::Uint(u) => Some(*u),
        KiwiValue::Int(i) => u32::try_from(*i).ok(),
        KiwiValue::Uint64(u) => u32::try_from(*u).ok(),
        KiwiValue::Int64(i) => u32::try_from(*i).ok(),
        _ => None,
    };
    if let Some(idx) = idx
        && remap.get(&idx).is_some_and(|&mapped| mapped != idx)
    {
        return Err(codec(format!(
            "ambiguous blob-index field `{def_name}.{field_name}` references moved blob index {idx}"
        )));
    }
    Ok(())
}

fn remap_blob_scalar(val: &mut KiwiValue, remap: &BTreeMap<u32, u32>) -> DesignResult<bool> {
    match val {
        KiwiValue::Uint(idx) => {
            if let Some(&mapped) = remap.get(idx)
                && *idx != mapped
            {
                *idx = mapped;
                return Ok(true);
            }
            Ok(false)
        }
        KiwiValue::Int(idx) => {
            if let Ok(u) = u32::try_from(*idx)
                && let Some(&mapped) = remap.get(&u)
            {
                let mapped_i = i32::try_from(mapped)
                    .map_err(|_| codec(format!("remapped blob index {mapped} overflows i32")))?;
                if *idx != mapped_i {
                    *idx = mapped_i;
                    return Ok(true);
                }
            }
            Ok(false)
        }
        KiwiValue::Uint64(idx) => {
            if let Ok(u) = u32::try_from(*idx)
                && let Some(&mapped) = remap.get(&u)
            {
                let mapped_u64 = u64::from(mapped);
                if *idx != mapped_u64 {
                    *idx = mapped_u64;
                    return Ok(true);
                }
            }
            Ok(false)
        }
        KiwiValue::Int64(idx) => {
            if let Ok(u) = u32::try_from(*idx)
                && let Some(&mapped) = remap.get(&u)
            {
                let mapped_i64 = i64::from(mapped);
                if *idx != mapped_i64 {
                    *idx = mapped_i64;
                    return Ok(true);
                }
            }
            Ok(false)
        }
        _ => Ok(false),
    }
}

pub(super) fn rewrite_field_blob_indices(
    schema: &KiwiSchema,
    def_name: &str,
    field: &KiwiField,
    v: &mut KiwiValue,
    remap: &BTreeMap<u32, u32>,
    depth: usize,
) -> DesignResult<bool> {
    let mut changed = false;
    if is_known_blob_index_field(def_name, field) {
        if field.is_array {
            if let KiwiValue::Array(items) = v {
                for item in items.iter_mut() {
                    changed |= remap_blob_scalar(item, remap)?;
                }
            }
        } else {
            changed |= remap_blob_scalar(v, remap)?;
        }
    } else if is_ambiguous_blob_numeric_field(def_name, field) {
        if field.is_array {
            if let KiwiValue::Array(items) = v {
                for item in items.iter() {
                    check_ambiguous_blob_scalar(def_name, &field.name, item, remap)?;
                }
            }
        } else {
            check_ambiguous_blob_scalar(def_name, &field.name, v, remap)?;
        }
    } else if let Some(KiwiFieldType::Named(child)) = field.field_type.as_ref() {
        if field.is_array {
            if let KiwiValue::Array(items) = v {
                for item in items.iter_mut() {
                    changed |=
                        rewrite_kiwi_blob_indices_inner(schema, child, item, remap, depth + 1)?;
                }
            }
        } else {
            changed |= rewrite_kiwi_blob_indices_inner(schema, child, v, remap, depth + 1)?;
        }
    }
    Ok(changed)
}

fn rewrite_kiwi_blob_indices_inner(
    schema: &KiwiSchema,
    def_name: &str,
    value: &mut KiwiValue,
    remap: &BTreeMap<u32, u32>,
    depth: usize,
) -> DesignResult<bool> {
    check_depth(depth)?;
    let def = schema.definition(def_name)?;
    if !matches!(def.kind, KiwiDefKind::Struct | KiwiDefKind::Message) {
        return Ok(false);
    }
    let KiwiValue::Object(map) = value else {
        return Ok(false);
    };
    let mut changed = false;
    for (k, v) in map.iter_mut() {
        let Some(&idx) = def.fields_by_name.get(k) else {
            continue;
        };
        changed |= rewrite_field_blob_indices(schema, def_name, &def.fields[idx], v, remap, depth)?;
    }
    Ok(changed)
}

pub fn rewrite_kiwi_blob_indices(
    schema: &KiwiSchema,
    def_name: &str,
    value: &mut KiwiValue,
    remap: &BTreeMap<u32, u32>,
) -> DesignResult<bool> {
    rewrite_kiwi_blob_indices_inner(schema, def_name, value, remap, 0)
}

pub(super) fn insert_blob_hash_budgeted(
    map: &mut BTreeMap<String, u32>,
    digest: String,
    idx: u32,
    b: &RequestMemoryBudget,
    res: &mut MemoryReservation,
) -> DesignResult<()> {
    if map.contains_key(&digest) {
        return Ok(());
    }
    reserve_btree_entry::<String, u32>(map.is_empty(), digest.capacity(), b, res)?;
    map.insert(digest, idx);
    Ok(())
}

pub(super) fn collect_ordered_slices<'a>(
    iter: impl Iterator<Item = &'a WireNodeSlice>,
    hint: usize,
    budget: &RequestMemoryBudget,
) -> DesignResult<(Vec<WireNodeSlice>, MemoryReservation)> {
    let mut res = budget.try_reserve(0)?;
    let mut out = Vec::new();
    for &s in iter {
        push_vec_budgeted(&mut out, s, Some(hint), budget, &mut res)?;
    }
    out.sort_unstable_by_key(|s| (s.record_order, s.range.offset));
    Ok((out, res))
}
