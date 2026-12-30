use std::collections::{BTreeMap, BTreeSet};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;

use crate::error::{DesignError, DesignResult};
use crate::ir::hash::sha256_hex;
use crate::ir::{
    AkDesignDocument, CompactWireStore, DerivedTextData, DiffValue, NodeId, NodeKind, NodeRecord,
    PageMeta, PreservedFigData, RawBlobRef, RawWireField, WireGuid, WireNodeSlice,
};
use crate::kiwi::schema_table::{
    KiwiDefKind, KiwiFieldType, KiwiSchema, KiwiValue, MAX_KIWI_DEPTH, SchemaTranscodeError,
    decode_binary_schema_with_limits, decode_message_exact_with_limits, try_default_fig_schema,
    try_transcode_value_between_schemas_with_budget,
};
use crate::kiwi::stream::{
    WireMessageSplicer, WireStoreReader, remap_derived_text_blobs, remap_raw_wire_field_blobs,
};
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};
use crate::scene::mint_wire_guid;
use crate::vcs::MergeEntityKey;

use super::conflict_values::MergeState;
use super::index::{EntityOrigin, MergeDocIndex, MergedNodeEntry};

pub(super) enum ResolvedSchema {
    Static(&'static KiwiSchema),
    Owned {
        schema: KiwiSchema,
        _reservation: MemoryReservation,
    },
}

impl ResolvedSchema {
    pub(super) fn as_schema(&self) -> &KiwiSchema {
        match self {
            Self::Static(s) => s,
            Self::Owned { schema, .. } => schema,
        }
    }
}

pub(super) fn resolve_schema(
    schema_blob: &[u8],
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<ResolvedSchema> {
    if schema_blob.is_empty() {
        Ok(ResolvedSchema::Static(try_default_fig_schema()?))
    } else {
        let (schema, _reservation) = decode_binary_schema_with_limits(schema_blob, budget, limits)?;
        Ok(ResolvedSchema::Owned {
            schema,
            _reservation,
        })
    }
}

pub(super) fn resolve_target_schema_blob(
    base: Option<&PreservedFigData>,
    ours: &PreservedFigData,
    theirs: &PreservedFigData,
) -> Option<Vec<u8>> {
    if ours.schema_blob == theirs.schema_blob {
        Some(ours.schema_blob.clone())
    } else if base.is_some_and(|b| ours.schema_blob == b.schema_blob) {
        Some(theirs.schema_blob.clone())
    } else if base.is_some_and(|b| theirs.schema_blob == b.schema_blob) {
        Some(ours.schema_blob.clone())
    } else if ours.schema_blob.is_empty() {
        Some(theirs.schema_blob.clone())
    } else if theirs.schema_blob.is_empty() {
        Some(ours.schema_blob.clone())
    } else {
        None
    }
}

pub(super) fn resolve_target_container_version(
    base: Option<&PreservedFigData>,
    ours: &PreservedFigData,
    theirs: &PreservedFigData,
) -> Option<u32> {
    if ours.container_version == theirs.container_version {
        Some(ours.container_version)
    } else if base.is_some_and(|b| ours.container_version == b.container_version) {
        Some(theirs.container_version)
    } else if base.is_some_and(|b| theirs.container_version == b.container_version) {
        Some(ours.container_version)
    } else if ours.container_version == 0 {
        Some(theirs.container_version)
    } else if theirs.container_version == 0 {
        Some(ours.container_version)
    } else {
        None
    }
}

pub(super) fn is_ambiguous_blob_error(err: &DesignError) -> bool {
    matches!(err, DesignError::Codec(msg) if msg.contains("ambiguous blob-index field"))
}

pub(super) struct BranchWireCtx<'a> {
    pub(super) preserved: &'a PreservedFigData,
    schema: Option<ResolvedSchema>,
    reader: Option<WireStoreReader>,
    dropped_guids: BTreeSet<WireGuid>,
}

impl<'a> BranchWireCtx<'a> {
    pub(super) fn open(
        preserved: &'a PreservedFigData,
        guid_remap: &BTreeMap<WireGuid, WireGuid>,
        budget: &RequestMemoryBudget,
        limits: &DesignLimits,
    ) -> DesignResult<Self> {
        if preserved.wire_store.is_empty() {
            return Ok(Self {
                preserved,
                schema: None,
                reader: None,
                dropped_guids: BTreeSet::new(),
            });
        }
        let resolved = resolve_schema(&preserved.schema_blob, budget, limits)?;
        let reader =
            WireStoreReader::open(resolved.as_schema(), &preserved.wire_store, budget, limits)?;
        let dropped_guids = find_guid_remap_dropped_nodes(
            resolved.as_schema(),
            &preserved.wire_store,
            &reader,
            guid_remap,
            budget,
            limits,
        )?;
        Ok(Self {
            preserved,
            schema: Some(resolved),
            reader: Some(reader),
            dropped_guids,
        })
    }

    pub(super) fn eligible_slices(&self, guid: WireGuid) -> Option<&[WireNodeSlice]> {
        (!self.dropped_guids.contains(&guid))
            .then(|| {
                self.preserved
                    .wire_store
                    .node_slices
                    .get(&guid)
                    .map(Vec::as_slice)
            })
            .flatten()
    }

    pub(super) fn schema(&self) -> DesignResult<&KiwiSchema> {
        self.schema
            .as_ref()
            .map(ResolvedSchema::as_schema)
            .ok_or_else(|| DesignError::Codec("missing wire schema".to_owned()))
    }

    pub(super) fn reader(&self) -> DesignResult<&WireStoreReader> {
        self.reader
            .as_ref()
            .ok_or_else(|| DesignError::Codec("missing wire reader".to_owned()))
    }
}

pub(super) fn kiwi_values_semantically_equal(a: &KiwiValue, b: &KiwiValue, depth: usize) -> bool {
    if depth > MAX_KIWI_DEPTH {
        return false;
    }
    match (a, b) {
        (KiwiValue::Null, KiwiValue::Null) => true,
        (KiwiValue::Bool(x), KiwiValue::Bool(y)) => x == y,
        (KiwiValue::Byte(x), KiwiValue::Byte(y)) => x == y,
        (KiwiValue::Int(x), KiwiValue::Int(y)) => x == y,
        (KiwiValue::Uint(x), KiwiValue::Uint(y)) => x == y,
        (KiwiValue::Int64(x), KiwiValue::Int64(y)) => x == y,
        (KiwiValue::Uint64(x), KiwiValue::Uint64(y)) => x == y,
        (KiwiValue::Float(x), KiwiValue::Float(y)) => x.to_bits() == y.to_bits(),
        (KiwiValue::String(x), KiwiValue::String(y)) => x == y,
        (KiwiValue::Bytes(x), KiwiValue::Bytes(y)) => x == y,
        (KiwiValue::Enum(na, da), KiwiValue::Enum(nb, db)) => {
            if !na.starts_with("UNKNOWN_") && !nb.starts_with("UNKNOWN_") {
                na == nb
            } else {
                na == nb && da == db
            }
        }
        (KiwiValue::Array(xa), KiwiValue::Array(xb)) => {
            xa.len() == xb.len()
                && xa
                    .iter()
                    .zip(xb)
                    .all(|(x, y)| kiwi_values_semantically_equal(x, y, depth + 1))
        }
        (KiwiValue::Object(ma), KiwiValue::Object(mb)) => {
            ma.len() == mb.len()
                && ma.iter().zip(mb).all(|((ka, va), (kb, vb))| {
                    ka == kb && kiwi_values_semantically_equal(va, vb, depth + 1)
                })
        }
        _ => false,
    }
}

pub(super) fn slice_seq_equal(
    a_ctx: Option<&BranchWireCtx<'_>>,
    a_slices: Option<&[WireNodeSlice]>,
    b_ctx: Option<&BranchWireCtx<'_>>,
    b_slices: Option<&[WireNodeSlice]>,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<bool> {
    match (a_slices, b_slices) {
        (None, None) => Ok(true),
        (Some(as_), Some(bs_)) => {
            if as_.len() != bs_.len() {
                return Ok(false);
            }
            let (Some(a_ctx), Some(b_ctx)) = (a_ctx, b_ctx) else {
                return Ok(false);
            };
            let (a_reader, b_reader) = (a_ctx.reader()?, b_ctx.reader()?);
            let same_schema = a_ctx.preserved.schema_blob == b_ctx.preserved.schema_blob;
            for (&sa, &sb) in as_.iter().zip(bs_) {
                if sa.is_removed != sb.is_removed {
                    return Ok(false);
                }
                if same_schema && a_reader.slice(sa.range)? == b_reader.slice(sb.range)? {
                    continue;
                }
                let (va, ra) = a_reader.decode_node_slice(a_ctx.schema()?, sa, budget, limits)?;
                let (vb, rb) = b_reader.decode_node_slice(b_ctx.schema()?, sb, budget, limits)?;
                let eq = kiwi_values_semantically_equal(&va, &vb, 0);
                drop((va, ra, vb, rb));
                if !eq {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

pub(super) struct SurvivingEntityMeta {
    pub(super) origin: EntityOrigin,
    pub(super) wire_guid: Option<WireGuid>,
    pub(super) ours_old_id: Option<NodeId>,
    pub(super) theirs_old_id: Option<NodeId>,
    pub(super) base_old_id: Option<NodeId>,
}

pub(super) struct WireGuidReconcilePlan {
    pub(super) base_guid_remap: BTreeMap<WireGuid, WireGuid>,
    pub(super) ours_guid_remap: BTreeMap<WireGuid, WireGuid>,
    pub(super) theirs_guid_remap: BTreeMap<WireGuid, WireGuid>,
    pub(super) reminted_guids: BTreeSet<WireGuid>,
    pub(super) surviving_ours_only_guids: BTreeSet<WireGuid>,
    pub(super) surviving_theirs_only_guids: BTreeSet<WireGuid>,
    pub(super) page_guids: BTreeMap<NodeId, WireGuid>,
}

fn kiwi_object_as_wire_guid(map: &BTreeMap<String, KiwiValue>) -> Option<WireGuid> {
    let session_id = map.get("sessionID").and_then(KiwiValue::as_u32)?;
    let local_id = map.get("localID").and_then(KiwiValue::as_u32)?;
    Some(WireGuid::new(session_id, local_id))
}

pub(super) fn kiwi_references_any_guid(
    schema: &KiwiSchema,
    def_name: &str,
    value: &KiwiValue,
    guids: &BTreeSet<WireGuid>,
    depth: usize,
) -> DesignResult<bool> {
    if depth > MAX_KIWI_DEPTH {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_KIWI_DEPTH",
            actual: depth as u64,
            max: MAX_KIWI_DEPTH as u64,
        });
    }
    if guids.is_empty() {
        return Ok(false);
    }
    let KiwiValue::Object(map) = value else {
        return Ok(false);
    };
    let def = schema.definition(def_name)?;
    if !matches!(def.kind, KiwiDefKind::Struct | KiwiDefKind::Message) {
        return Ok(false);
    }
    if (def_name == "GUID"
        || (def.fields_by_name.contains_key("sessionID")
            && def.fields_by_name.contains_key("localID")))
        && let Some(g) = kiwi_object_as_wire_guid(map)
        && guids.contains(&g)
    {
        return Ok(true);
    }
    for (k, v) in map {
        let Some(&idx) = def.fields_by_name.get(k) else {
            continue;
        };
        let field = &def.fields[idx];
        let Some(KiwiFieldType::Named(child_def)) = field.field_type.as_ref() else {
            continue;
        };
        if field.is_array {
            if let KiwiValue::Array(items) = v {
                for item in items {
                    if kiwi_references_any_guid(schema, child_def, item, guids, depth + 1)? {
                        return Ok(true);
                    }
                }
            }
        } else if kiwi_references_any_guid(schema, child_def, v, guids, depth + 1)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn find_guid_remap_dropped_nodes(
    schema: &KiwiSchema,
    store: &CompactWireStore,
    reader: &WireStoreReader,
    guid_remap: &BTreeMap<WireGuid, WireGuid>,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<BTreeSet<WireGuid>> {
    let mut dropped = BTreeSet::new();
    if guid_remap.is_empty() {
        return Ok(dropped);
    }
    let remapped_old: BTreeSet<WireGuid> = guid_remap.keys().copied().collect();
    for (&guid, slices) in &store.node_slices {
        if guid_remap.contains_key(&guid) {
            dropped.insert(guid);
            continue;
        }
        for &s in slices {
            let (val, dres) = reader.decode_node_slice(schema, s, budget, limits)?;
            let found = kiwi_references_any_guid(schema, "NodeChange", &val, &remapped_old, 0)?;
            drop((val, dres));
            if found {
                dropped.insert(guid);
                break;
            }
        }
    }
    Ok(dropped)
}

pub(super) fn clone_wire_store_budgeted(
    store: &CompactWireStore,
    budget: &RequestMemoryBudget,
) -> DesignResult<CompactWireStore> {
    if store.is_empty() {
        return Ok(CompactWireStore::default());
    }
    let mut clone_res = budget.try_reserve(store.estimated_heap_bytes())?;
    let cloned = store.clone();
    let actual = cloned.estimated_heap_bytes();
    if actual > clone_res.bytes() {
        clone_res.resize(actual)?;
    }
    drop(clone_res);
    Ok(cloned)
}

pub(super) fn push_transcode_conflict(
    node_id: &str,
    prefix: Option<&str>,
    err: &SchemaTranscodeError,
    state: &mut MergeState,
) {
    let field_path = match (prefix, err.field_path.is_empty()) {
        (Some(p), true) => p.to_owned(),
        (Some(p), false) => format!("{p}.{}", err.field_path),
        (None, true) => String::new(),
        (None, false) => err.field_path.clone(),
    };
    let prop = if field_path.is_empty() {
        "preserved.wire_schema".to_owned()
    } else {
        format!("preserved.wire_schema.{field_path}")
    };
    if state
        .conflicts
        .iter()
        .any(|c| c.node_id == node_id && c.property == prop)
    {
        return;
    }
    let ours_msg = if field_path.is_empty() {
        "target schema cannot represent wire record".to_owned()
    } else {
        format!("target schema cannot represent {field_path}")
    };
    state.push_conflict(
        node_id,
        prop,
        DiffValue::Null,
        DiffValue::String(ours_msg),
        DiffValue::String(err.to_string()),
    );
}

pub(super) fn drop_guid_digests(
    guid: WireGuid,
    source_to_wire: &BTreeMap<NodeId, WireGuid>,
    digests: &mut BTreeMap<NodeId, String>,
) {
    for (id, &mapped) in source_to_wire {
        if mapped == guid {
            digests.remove(id);
        }
    }
}

pub(super) fn allocate_fresh_blob_index(used: &mut BTreeSet<u32>) -> DesignResult<u32> {
    if let Some(cand) = used
        .last()
        .copied()
        .map_or(Some(0u32), |m| m.checked_add(1))
    {
        used.insert(cand);
        return Ok(cand);
    }
    let mut expected = 0u32;
    for &existing in used.iter() {
        if existing > expected {
            used.insert(expected);
            return Ok(expected);
        }
        expected = existing
            .checked_add(1)
            .ok_or_else(|| DesignError::Merge("blob index space exhausted".to_owned()))?;
    }
    Err(DesignError::Merge("blob index space exhausted".to_owned()))
}

pub(super) fn collect_required_blobs(
    nodes: &BTreeMap<NodeId, NodeRecord>,
    derived_text: &BTreeMap<WireGuid, DerivedTextData>,
) -> BTreeSet<u32> {
    let mut required = BTreeSet::new();
    for node in nodes.values() {
        if let Some(v) = &node.vector {
            required.extend(v.network_blob_index);
            required.extend(v.fill_geometry_blobs.iter().copied());
            required.extend(v.stroke_geometry_blobs.iter().copied());
        }
    }
    for dt in derived_text.values() {
        required.extend(dt.glyph_blobs.iter().copied());
        required.extend(dt.glyphs.iter().map(|g| g.commands_blob));
    }
    required
}

pub(super) fn read_wire_blob_as_raw_ref(
    preserved: &PreservedFigData,
    src_index: u32,
    dst_index: u32,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<Option<RawBlobRef>> {
    if !preserved.wire_store.has_blob(src_index) {
        return Ok(None);
    }
    let schema = resolve_schema(&preserved.schema_blob, budget, limits)?;
    let reader = WireStoreReader::open(schema.as_schema(), &preserved.wire_store, budget, limits)?;
    let Some(payload) = reader.blob_payload(&preserved.wire_store, src_index)? else {
        return Ok(None);
    };
    Ok(Some(RawBlobRef {
        index: dst_index,
        sha256: sha256_hex(payload),
        bytes_b64: BASE64_STANDARD.encode(payload),
    }))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn validate_branch_slices_transcode(
    guid: WireGuid,
    ctx: &BranchWireCtx<'_>,
    slices: &[WireNodeSlice],
    target_schema_blob: &[u8],
    dst_sc: &KiwiSchema,
    node_id: &str,
    source_to_wire: &BTreeMap<NodeId, WireGuid>,
    digests: &mut BTreeMap<NodeId, String>,
    state: &mut MergeState,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<bool> {
    if ctx.preserved.schema_blob == target_schema_blob {
        return Ok(true);
    }
    let (src_sc, src_rd) = (ctx.schema()?, ctx.reader()?);
    for &s in slices {
        let (val, dres) = src_rd.decode_node_slice(src_sc, s, budget, limits)?;
        match try_transcode_value_between_schemas_with_budget(
            src_sc,
            dst_sc,
            "NodeChange",
            &val,
            budget,
        )? {
            Ok((tc, tres)) => drop((val, dres, tc, tres)),
            Err(tc_err) => {
                drop((val, dres));
                push_transcode_conflict(node_id, None, &tc_err, state);
                drop_guid_digests(guid, source_to_wire, digests);
                return Ok(false);
            }
        }
    }
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn splice_wire_blob_entry(
    splicer: &mut WireMessageSplicer<'_>,
    idx: u32,
    src_index: u32,
    ctx: &BranchWireCtx<'_>,
    target_schema_blob: &[u8],
    dst_sc: &KiwiSchema,
    transcode_error: Option<&SchemaTranscodeError>,
    state: &mut MergeState,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<()> {
    let reader = ctx.reader()?;
    if let Some(tc_err) = transcode_error {
        push_transcode_conflict(&format!("blob:{idx}"), None, tc_err, state);
        let payload = reader
            .blob_payload(&ctx.preserved.wire_store, src_index)?
            .unwrap_or(&[]);
        let _ = splicer.push_blob_payload(dst_sc, payload)?;
        return Ok(());
    }
    let entry = reader
        .blob_entry_bytes(&ctx.preserved.wire_store, src_index)?
        .ok_or_else(|| DesignError::Codec(format!("missing wire blob {src_index}")))?;
    if ctx.preserved.schema_blob == target_schema_blob {
        return splicer.push_blob_entry_raw(entry);
    }
    let src_sc = ctx.schema()?;
    let (bval, bres) = decode_message_exact_with_limits(src_sc, "Blob", entry, budget, limits)?;
    match try_transcode_value_between_schemas_with_budget(src_sc, dst_sc, "Blob", &bval, budget)? {
        Ok((tc, tres)) => {
            let _ = splicer.push_blob_value_strict(dst_sc, &tc)?;
            drop((bval, bres, tc, tres));
        }
        Err(tc_err) => {
            drop((bval, bres));
            push_transcode_conflict(&format!("blob:{idx}"), None, &tc_err, state);
            let payload = reader
                .blob_payload(&ctx.preserved.wire_store, src_index)?
                .unwrap_or(&[]);
            let _ = splicer.push_blob_payload(dst_sc, payload)?;
        }
    }
    Ok(())
}

pub(super) fn remap_theirs_branch_blobs(
    theirs: &mut AkDesignDocument,
    theirs_blob_remap: &BTreeMap<u32, u32>,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<BTreeMap<(WireGuid, String), RawWireField>> {
    let mut opaque_conflicts = BTreeMap::new();
    if theirs_blob_remap.is_empty() {
        return Ok(opaque_conflicts);
    }
    for node in theirs.nodes.values_mut() {
        if let Some(vec_data) = &mut node.vector {
            if let Some(idx) = &mut vec_data.network_blob_index
                && let Some(&mapped) = theirs_blob_remap.get(idx)
            {
                *idx = mapped;
            }
            for idx in vec_data
                .fill_geometry_blobs
                .iter_mut()
                .chain(vec_data.stroke_geometry_blobs.iter_mut())
            {
                if let Some(&mapped) = theirs_blob_remap.get(idx) {
                    *idx = mapped;
                }
            }
        }
    }
    if let Some(preserved) = theirs.preserved.as_mut() {
        let need_schema = preserved
            .derived_text
            .values()
            .any(|dt| !dt.raw_kiwi_bytes.is_empty())
            || preserved
                .node_unmodeled_fields
                .values()
                .flat_map(BTreeMap::values)
                .any(|raw| !raw.kiwi_bytes.is_empty());
        let resolved_schema = need_schema
            .then(|| resolve_schema(&preserved.schema_blob, budget, limits))
            .transpose()?;
        let schema = match resolved_schema.as_ref() {
            Some(s) => s.as_schema(),
            None => try_default_fig_schema()?,
        };
        for dt in preserved.derived_text.values_mut() {
            let _ = remap_derived_text_blobs(schema, dt, theirs_blob_remap, budget, limits)?;
        }
        for (&guid, fields) in &mut preserved.node_unmodeled_fields {
            for (field_name, raw_field) in fields.iter_mut() {
                if raw_field.kiwi_bytes.is_empty() {
                    continue;
                }
                match remap_raw_wire_field_blobs(
                    schema,
                    field_name,
                    raw_field,
                    theirs_blob_remap,
                    budget,
                    limits,
                ) {
                    Ok(_) => {}
                    Err(err) if is_ambiguous_blob_error(&err) => {
                        opaque_conflicts.insert((guid, field_name.clone()), raw_field.clone());
                    }
                    Err(err) => return Err(err),
                }
            }
        }
    }
    Ok(opaque_conflicts)
}

pub(super) fn filter_wire_store_for_guid_remap(
    schema_blob: &[u8],
    store: &CompactWireStore,
    guid_remap: &BTreeMap<WireGuid, WireGuid>,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<CompactWireStore> {
    if guid_remap.is_empty() || store.is_empty() {
        return clone_wire_store_budgeted(store, budget);
    }
    let resolved = resolve_schema(schema_blob, budget, limits)?;
    let schema = resolved.as_schema();
    let reader = WireStoreReader::open(schema, store, budget, limits)?;
    let dropped =
        find_guid_remap_dropped_nodes(schema, store, &reader, guid_remap, budget, limits)?;
    if dropped.is_empty() {
        return clone_wire_store_budgeted(store, budget);
    }
    let mut surviving: Vec<WireNodeSlice> = store
        .node_slices
        .iter()
        .filter(|(g, _)| !dropped.contains(*g))
        .flat_map(|(_, slices)| slices.iter().copied())
        .collect();
    surviving.sort_unstable_by_key(|s| (s.record_order, s.range.offset));
    if store.header_field_ranges.is_empty() && store.blob_slices.is_empty() && surviving.is_empty()
    {
        return Ok(CompactWireStore::default());
    }
    let mut splicer = WireMessageSplicer::new(budget)?;
    for &r in &store.header_field_ranges {
        splicer.push_header_field_raw(reader.slice(r)?)?;
    }
    for b in &store.blob_slices {
        splicer.push_blob_entry_raw(reader.slice(b.entry_range)?)?;
    }
    for s in surviving {
        splicer.push_node_change_raw(reader.slice(s.range)?)?;
    }
    let (built, _res) = splicer.finish_compact_store(schema, limits)?;
    Ok(built)
}

pub(super) fn remap_wire_guid_map<V: Clone>(
    map: &BTreeMap<WireGuid, V>,
    remap: &BTreeMap<WireGuid, WireGuid>,
) -> BTreeMap<WireGuid, V> {
    if remap.is_empty() {
        return map.clone();
    }
    let mut out = BTreeMap::new();
    for (guid, val) in map {
        let target = remap.get(guid).copied().unwrap_or(*guid);
        out.insert(target, val.clone());
    }
    out
}

fn collect_all_known_wire_guids(docs: [&AkDesignDocument; 3]) -> BTreeSet<WireGuid> {
    let mut guids = BTreeSet::new();
    for doc in docs {
        for node in doc.nodes.values() {
            if let Some(g) = node.wire_guid {
                guids.insert(g);
            }
        }
        if let Some(p) = &doc.preserved {
            guids.extend(p.node_unmodeled_fields.keys().copied());
            guids.extend(p.node_field_presence.keys().copied());
            guids.extend(p.derived_text.keys().copied());
            guids.extend(p.saved_geometry.keys().copied());
            guids.extend(p.resource_guids.values().copied());
            guids.extend(p.plugin_data.keys().copied());
            guids.extend(p.shared_plugin_data.keys().copied());
            guids.extend(p.wire_store.node_slices.keys().copied());
            guids.extend(p.source_to_wire.values().copied());
        }
    }
    guids
}

fn lookup_branch_wire_guid(
    doc: &AkDesignDocument,
    node: Option<&NodeRecord>,
    canon_to_orig: &BTreeMap<NodeId, NodeId>,
) -> Option<WireGuid> {
    let n = node?;
    let orig_id = canon_to_orig.get(&n.id).unwrap_or(&n.id);
    n.wire_guid.or_else(|| {
        doc.preserved
            .as_deref()
            .and_then(|p| p.source_to_wire.get(orig_id).copied())
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn reconcile_wire_guids(
    merged_nodes: &mut BTreeMap<MergeEntityKey, MergedNodeEntry>,
    pages: &[PageMeta],
    base_n: &AkDesignDocument,
    ours_n: &AkDesignDocument,
    theirs_n: &AkDesignDocument,
    base_idx: &MergeDocIndex<'_>,
    ours_idx: &MergeDocIndex<'_>,
    theirs_idx: &MergeDocIndex<'_>,
    [base_canon_to_orig, ours_canon_to_orig, theirs_canon_to_orig]: [&BTreeMap<NodeId, NodeId>; 3],
) -> (WireGuidReconcilePlan, BTreeMap<NodeId, SurvivingEntityMeta>) {
    let mut all_known_guids = collect_all_known_wire_guids([base_n, ours_n, theirs_n]);
    let mut used_guids: BTreeSet<WireGuid> = BTreeSet::new();

    let mut plan = WireGuidReconcilePlan {
        base_guid_remap: BTreeMap::new(),
        ours_guid_remap: BTreeMap::new(),
        theirs_guid_remap: BTreeMap::new(),
        reminted_guids: BTreeSet::new(),
        surviving_ours_only_guids: BTreeSet::new(),
        surviving_theirs_only_guids: BTreeSet::new(),
        page_guids: BTreeMap::new(),
    };

    let ours_page_ids: BTreeSet<&NodeId> = ours_n.pages.iter().map(|p| &p.id).collect();
    let theirs_page_ids: BTreeSet<&NodeId> = theirs_n.pages.iter().map(|p| &p.id).collect();

    // Reconcile PageMeta GUIDs (non-theirs-only pages first so colliding theirs pages take fresh GUIDs).
    let ordered_pages: Vec<&PageMeta> = pages
        .iter()
        .filter(|p| ours_page_ids.contains(&p.id) || !theirs_page_ids.contains(&p.id))
        .chain(
            pages
                .iter()
                .filter(|p| !ours_page_ids.contains(&p.id) && theirs_page_ids.contains(&p.id)),
        )
        .collect();

    for page in ordered_pages {
        let in_ours = ours_page_ids.contains(&page.id);
        let in_theirs = theirs_page_ids.contains(&page.id);
        let b_pg = base_n.preserved.as_deref().and_then(|p| {
            let orig = base_canon_to_orig.get(&page.id).unwrap_or(&page.id);
            p.source_to_wire.get(orig).copied()
        });
        let o_pg = ours_n.preserved.as_deref().and_then(|p| {
            let orig = ours_canon_to_orig.get(&page.id).unwrap_or(&page.id);
            p.source_to_wire.get(orig).copied()
        });
        let t_pg = theirs_n.preserved.as_deref().and_then(|p| {
            let orig = theirs_canon_to_orig.get(&page.id).unwrap_or(&page.id);
            p.source_to_wire.get(orig).copied()
        });

        let candidate_guid = if in_ours {
            o_pg.or(t_pg).or(b_pg)
        } else if in_theirs {
            t_pg.or(b_pg)
        } else {
            b_pg
        };

        if let Some(cand) = candidate_guid {
            let final_guid = if used_guids.insert(cand) {
                cand
            } else {
                let fresh = mint_wire_guid(
                    &format!("vcs-merge:page:{}", page.id.as_str()),
                    &all_known_guids,
                );
                used_guids.insert(fresh);
                all_known_guids.insert(fresh);
                plan.reminted_guids.insert(fresh);
                fresh
            };

            if let Some(bg) = b_pg
                && bg != final_guid
            {
                plan.base_guid_remap.insert(bg, final_guid);
            }
            if let Some(og) = o_pg
                && og != final_guid
            {
                plan.ours_guid_remap.insert(og, final_guid);
            }
            if let Some(tg) = t_pg
                && tg != final_guid
            {
                plan.theirs_guid_remap.insert(tg, final_guid);
            }
            if in_ours && !in_theirs {
                plan.surviving_ours_only_guids.insert(final_guid);
            } else if in_theirs && !in_ours {
                plan.surviving_theirs_only_guids.insert(final_guid);
            }
            plan.page_guids.insert(page.id.clone(), final_guid);
        }
    }

    let mut surviving_meta: BTreeMap<NodeId, SurvivingEntityMeta> = BTreeMap::new();

    // Process Merged/Ours/Base nodes first so newly added colliding Theirs nodes take fresh GUIDs.
    let ordered_keys: Vec<MergeEntityKey> = merged_nodes
        .iter()
        .filter(|(_, e)| e.origin != EntityOrigin::Theirs)
        .map(|(k, _)| k.clone())
        .chain(
            merged_nodes
                .iter()
                .filter(|(_, e)| e.origin == EntityOrigin::Theirs)
                .map(|(k, _)| k.clone()),
        )
        .collect();

    for key in ordered_keys {
        let Some(entry) = merged_nodes.get_mut(&key) else {
            continue;
        };
        let b_node = base_idx.by_key.get(&key).copied();
        let o_node = ours_idx.by_key.get(&key).copied();
        let t_node = theirs_idx.by_key.get(&key).copied();
        let b_guid = lookup_branch_wire_guid(base_n, b_node, base_canon_to_orig);
        let o_guid = lookup_branch_wire_guid(ours_n, o_node, ours_canon_to_orig);
        let t_guid = lookup_branch_wire_guid(theirs_n, t_node, theirs_canon_to_orig);

        let final_guid = if entry.record.kind == NodeKind::Canvas
            && let Some(&page_guid) = plan.page_guids.get(&entry.record.id)
        {
            Some(page_guid)
        } else {
            let candidate_guid = match entry.origin {
                EntityOrigin::Ours => o_guid.or(b_guid),
                EntityOrigin::Theirs => t_guid.or(b_guid),
                EntityOrigin::Base => b_guid,
                EntityOrigin::Merged => o_guid.or(t_guid).or(b_guid),
            };
            candidate_guid.map(|cand| {
                if used_guids.insert(cand) {
                    cand
                } else {
                    let fresh = mint_wire_guid(
                        &format!("vcs-merge:{}", entry.record.id.as_str()),
                        &all_known_guids,
                    );
                    used_guids.insert(fresh);
                    all_known_guids.insert(fresh);
                    plan.reminted_guids.insert(fresh);
                    fresh
                }
            })
        };

        if let Some(fg) = final_guid {
            entry.record.wire_guid = Some(fg);
            if let Some(bg) = b_guid
                && bg != fg
            {
                plan.base_guid_remap.insert(bg, fg);
            }
            if let Some(og) = o_guid
                && og != fg
            {
                plan.ours_guid_remap.insert(og, fg);
            }
            if let Some(tg) = t_guid
                && tg != fg
            {
                plan.theirs_guid_remap.insert(tg, fg);
            }
            if entry.origin == EntityOrigin::Ours && t_node.is_none() {
                plan.surviving_ours_only_guids.insert(fg);
            } else if entry.origin == EntityOrigin::Theirs && o_node.is_none() {
                plan.surviving_theirs_only_guids.insert(fg);
            }
        }

        let orig_node_id = |node: Option<&NodeRecord>, inv: &BTreeMap<NodeId, NodeId>| {
            node.map(|n| inv.get(&n.id).unwrap_or(&n.id).clone())
        };
        surviving_meta.insert(
            entry.record.id.clone(),
            SurvivingEntityMeta {
                origin: entry.origin,
                wire_guid: final_guid,
                ours_old_id: orig_node_id(o_node, ours_canon_to_orig),
                theirs_old_id: orig_node_id(t_node, theirs_canon_to_orig),
                base_old_id: orig_node_id(b_node, base_canon_to_orig),
            },
        );
    }

    (plan, surviving_meta)
}
