use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use sha2::{Digest, Sha256};

use crate::error::DesignResult;
use crate::ir::hash::sha256_hex;
use crate::ir::{CompactWireStore, DerivedTextData, PreservedFigData, RawBlobRef, RawWireField};
use crate::kiwi::schema_table::{
    KiwiDefKind, KiwiFieldType, KiwiSchema, KiwiValue, decode_binary_schema_with_limits,
    decode_field_exact_with_limits, decode_message_exact_with_limits, encode_field_with_budget,
    encode_message_strict_with_budget, encode_message_with_budget,
    transcode_value_between_schemas_with_budget, try_default_fig_schema,
};
use crate::kiwi::wire::{ByteWriter, reserve_additional};
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};

use super::splicer::{
    collect_ordered_slices, insert_blob_hash_budgeted, is_ambiguous_blob_numeric_field,
    is_known_blob_index_field, rewrite_field_blob_indices,
};
use super::{
    MAX_KIWI_ARRAY_LEN, WireMessageSplicer, WireStoreReader, check_node_limit, codec, limit_err,
    reserve_btree_entry, rewrite_kiwi_blob_indices,
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WireComposeResult {
    pub blob_index_remap: BTreeMap<u32, u32>,
    pub appended_nodes: usize,
}

enum ResolvedSchema {
    Static(&'static KiwiSchema),
    Owned {
        schema: KiwiSchema,
        _reservation: MemoryReservation,
    },
}

impl ResolvedSchema {
    fn as_schema(&self) -> &KiwiSchema {
        match self {
            Self::Static(s) => s,
            Self::Owned { schema, .. } => schema,
        }
    }
}

fn resolve_schema(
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

fn decode_base64_budgeted(
    b64: &str,
    budget: &RequestMemoryBudget,
    idx: u32,
) -> DesignResult<(Vec<u8>, MemoryReservation)> {
    let est = (b64.len() / 4).saturating_mul(3).saturating_add(3);
    let mut res = budget.try_reserve(est)?;
    let bytes = BASE64_STANDARD
        .decode(b64)
        .map_err(|e| codec(format!("invalid preserved extra blob {idx} base64: {e}")))?;
    if bytes.capacity() > est {
        reserve_additional(budget, &mut res, bytes.capacity() - est)?;
    } else {
        res.resize(bytes.capacity())?;
    }
    Ok((bytes, res))
}

fn blob_payload_entry_sha256(schema: &KiwiSchema, payload: &[u8]) -> DesignResult<String> {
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
    let mut hasher = Sha256::new();
    hasher.update(hdr.as_slice());
    hasher.update(payload);
    if has_term {
        hasher.update([0]);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn derived_text_type_name(schema: &KiwiSchema) -> DesignResult<&str> {
    match schema.field_of("NodeChange", "derivedTextData") {
        Some(f) if !f.is_array => match f.field_type.as_ref() {
            Some(KiwiFieldType::Named(name)) => Ok(name.as_str()),
            _ => Err(codec(
                "`NodeChange.derivedTextData` must be a named message/struct type",
            )),
        },
        Some(_) => Err(codec("`NodeChange.derivedTextData` cannot be an array")),
        None => Ok("DerivedTextData"),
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
    compose_wire_stores_inner(
        dst_schema,
        dst,
        None,
        src_schema,
        src,
        None,
        same_schema,
        budget,
        limits,
    )
}

#[allow(clippy::too_many_arguments)]
fn compose_wire_stores_inner(
    dst_schema: &KiwiSchema,
    dst: &mut CompactWireStore,
    dst_extra: Option<&mut BTreeMap<u32, RawBlobRef>>,
    src_schema: &KiwiSchema,
    src: &CompactWireStore,
    src_extra: Option<&BTreeMap<u32, RawBlobRef>>,
    same_schema: bool,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<WireComposeResult> {
    let src_extra_non_empty = src_extra.is_some_and(|m| !m.is_empty());
    if src.is_empty() && !src_extra_non_empty {
        return Ok(WireComposeResult::default());
    }
    if src.is_empty() {
        let mut remap = BTreeMap::new();
        if let (Some(de), Some(se)) = (dst_extra, src_extra) {
            merge_extra_blobs(dst.blob_count(), de, se, &mut remap, budget)?;
        }
        return Ok(WireComposeResult {
            blob_index_remap: remap,
            appended_nodes: 0,
        });
    }
    let dst_extra_empty = dst_extra.as_deref().is_none_or(BTreeMap::is_empty);
    let src_extra_disjoint =
        src_extra.is_none_or(|se| se.keys().all(|&k| (k as usize) >= src.blob_slices.len()));
    if dst.is_empty() && same_schema && dst_extra_empty && src_extra_disjoint {
        drop(WireStoreReader::open(src_schema, src, budget, limits)?);
        let appended_nodes: usize = src.node_slices.values().map(Vec::len).sum();
        check_node_limit(appended_nodes, limits)?;
        let mut clone_res = budget.try_reserve(src.estimated_heap_bytes())?;
        let cloned = src.clone();
        let actual = cloned.estimated_heap_bytes();
        let reserved = clone_res.bytes();
        if actual > reserved {
            reserve_additional(budget, &mut clone_res, actual - reserved)?;
        }
        if let (Some(de), Some(se)) = (dst_extra, src_extra)
            && !se.is_empty()
        {
            let mut extra_res = budget.try_reserve(0)?;
            let mut staged = BTreeMap::new();
            for (&k, blob) in se {
                let extra_bytes = blob.sha256.len().saturating_add(blob.bytes_b64.len());
                reserve_btree_entry::<u32, RawBlobRef>(
                    staged.is_empty(),
                    extra_bytes,
                    budget,
                    &mut extra_res,
                )?;
                staged.insert(k, blob.clone());
            }
            *dst = cloned;
            *de = staged;
            drop(extra_res);
        } else {
            *dst = cloned;
        }
        drop(clone_res);
        return Ok(WireComposeResult {
            blob_index_remap: BTreeMap::new(),
            appended_nodes,
        });
    }
    let dst_reader = WireStoreReader::open(dst_schema, dst, budget, limits)?;
    let src_reader = WireStoreReader::open(src_schema, src, budget, limits)?;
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
    let dst_wire_len =
        u32::try_from(dst.blob_slices.len()).map_err(|_| codec("dst blob index overflow"))?;
    let has_src_blobs = !src.blob_slices.is_empty() || src_extra_non_empty;
    let mut materialized_dst_extra = false;
    if has_src_blobs
        && let Some(de) = dst_extra.as_deref()
        && !de.is_empty()
    {
        for (&k, raw) in de {
            if k < dst_wire_len {
                continue;
            }
            if (k as usize) >= MAX_KIWI_ARRAY_LEN {
                return Err(limit_err(
                    "MAX_KIWI_ARRAY_LEN",
                    u64::from(k) + 1,
                    MAX_KIWI_ARRAY_LEN as u64,
                ));
            }
            while splicer.blob_count() < k {
                let _ = splicer.push_blob_payload(dst_schema, &[])?;
            }
            let (bytes, bres) = decode_base64_budgeted(&raw.bytes_b64, budget, k)?;
            let digest = blob_payload_entry_sha256(dst_schema, &bytes)?;
            let assigned = splicer.push_blob_payload(dst_schema, &bytes)?;
            drop((bytes, bres));
            insert_blob_hash_budgeted(&mut blob_by_hash, digest, assigned, budget, &mut hash_res)?;
            materialized_dst_extra = true;
        }
    }
    for (sidx, b) in src.blob_slices.iter().enumerate() {
        let su32 = u32::try_from(sidx).map_err(|_| codec("src blob index overflow"))?;
        let src_entry = src_reader.slice(b.entry_range)?;
        let (encoded_owned, enc_res) = if same_schema {
            (None, None)
        } else {
            let (bval, bres) =
                decode_message_exact_with_limits(src_schema, "Blob", src_entry, budget, limits)?;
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
                reserve_btree_entry::<u32, u32>(
                    blob_index_remap.is_empty(),
                    0,
                    budget,
                    &mut remap_res,
                )?;
            }
            blob_index_remap.insert(su32, didx);
        }
    }
    if let Some(se) = src_extra {
        let src_wire_len =
            u32::try_from(src.blob_slices.len()).map_err(|_| codec("src blob index overflow"))?;
        for (&src_extra_idx, raw) in se {
            if src_extra_idx < src_wire_len {
                continue;
            }
            let (bytes, bres) = decode_base64_budgeted(&raw.bytes_b64, budget, src_extra_idx)?;
            let digest = blob_payload_entry_sha256(dst_schema, &bytes)?;
            let assigned = if let Some(&existing) = blob_by_hash.get(&digest) {
                existing
            } else {
                let idx = splicer.push_blob_payload(dst_schema, &bytes)?;
                insert_blob_hash_budgeted(&mut blob_by_hash, digest, idx, budget, &mut hash_res)?;
                idx
            };
            drop((bytes, bres));
            if src_extra_idx != assigned {
                if !blob_index_remap.contains_key(&src_extra_idx) {
                    reserve_btree_entry::<u32, u32>(
                        blob_index_remap.is_empty(),
                        0,
                        budget,
                        &mut remap_res,
                    )?;
                }
                blob_index_remap.insert(src_extra_idx, assigned);
            }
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
    if materialized_dst_extra && let Some(de) = dst_extra {
        de.retain(|&k, _| k < dst_wire_len);
    }
    drop((built_res, remap_res));
    Ok(WireComposeResult {
        blob_index_remap,
        appended_nodes,
    })
}

fn merge_extra_blobs(
    dst_wire_blob_count: usize,
    dst_extra: &mut BTreeMap<u32, RawBlobRef>,
    src_extra: &BTreeMap<u32, RawBlobRef>,
    blob_index_remap: &mut BTreeMap<u32, u32>,
    budget: &RequestMemoryBudget,
) -> DesignResult<()> {
    if src_extra.is_empty() {
        return Ok(());
    }
    let wire_count =
        u32::try_from(dst_wire_blob_count).map_err(|_| codec("dst blob index overflow"))?;
    let mut extra_by_sha = BTreeMap::<String, u32>::new();
    let mut hash_res = budget.try_reserve(0)?;
    for (&idx, blob) in dst_extra.iter() {
        if !blob.sha256.is_empty() {
            insert_blob_hash_budgeted(
                &mut extra_by_sha,
                blob.sha256.clone(),
                idx,
                budget,
                &mut hash_res,
            )?;
        }
    }
    let mut staged_inserts = BTreeMap::<u32, RawBlobRef>::new();
    let mut staged_remaps = BTreeMap::<u32, u32>::new();
    let mut insert_res = budget.try_reserve(0)?;
    let mut remap_res = budget.try_reserve(0)?;
    let mut next_free = wire_count;

    for (&src_idx, blob) in src_extra {
        let dedup_idx = if !blob.sha256.is_empty() {
            extra_by_sha.get(&blob.sha256).copied().filter(|&existing| {
                dst_extra
                    .get(&existing)
                    .or_else(|| staged_inserts.get(&existing))
                    .is_some_and(|e| e.bytes_b64 == blob.bytes_b64)
            })
        } else if src_idx >= wire_count
            && dst_extra
                .get(&src_idx)
                .is_some_and(|e| e.sha256.is_empty() && e.bytes_b64 == blob.bytes_b64)
        {
            Some(src_idx)
        } else {
            None
        };
        let assigned = if let Some(existing) = dedup_idx {
            existing
        } else {
            let collides = src_idx < wire_count
                || dst_extra.contains_key(&src_idx)
                || staged_inserts.contains_key(&src_idx);
            let target = if collides {
                while dst_extra.contains_key(&next_free) || staged_inserts.contains_key(&next_free)
                {
                    next_free = next_free
                        .checked_add(1)
                        .ok_or_else(|| codec("extra blob index space exhausted"))?;
                }
                let fresh = next_free;
                next_free = next_free.saturating_add(1);
                fresh
            } else {
                src_idx
            };
            let extra_bytes = blob.sha256.len().saturating_add(blob.bytes_b64.len());
            reserve_btree_entry::<u32, RawBlobRef>(
                staged_inserts.is_empty(),
                extra_bytes,
                budget,
                &mut insert_res,
            )?;
            let mut cloned = blob.clone();
            cloned.index = target;
            if !cloned.sha256.is_empty() {
                insert_blob_hash_budgeted(
                    &mut extra_by_sha,
                    cloned.sha256.clone(),
                    target,
                    budget,
                    &mut hash_res,
                )?;
            }
            staged_inserts.insert(target, cloned);
            target
        };
        if src_idx != assigned {
            if let Some(&prev) = blob_index_remap.get(&src_idx)
                && prev != assigned
            {
                return Err(codec(format!(
                    "conflicting blob remap for index {src_idx}: {prev} vs {assigned}"
                )));
            }
            if !staged_remaps.contains_key(&src_idx) {
                reserve_btree_entry::<u32, u32>(
                    staged_remaps.is_empty(),
                    0,
                    budget,
                    &mut remap_res,
                )?;
            }
            staged_remaps.insert(src_idx, assigned);
        }
    }
    dst_extra.extend(staged_inserts);
    blob_index_remap.extend(staged_remaps);
    drop((extra_by_sha, hash_res, insert_res, remap_res));
    Ok(())
}

pub fn compose_preserved_wire_stores(
    dst: &mut PreservedFigData,
    src: &PreservedFigData,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<WireComposeResult> {
    let adopt_src_schema = dst.wire_store.is_empty()
        && dst.schema_blob.is_empty()
        && dst.derived_text.is_empty()
        && dst.node_unmodeled_fields.is_empty()
        && !src.schema_blob.is_empty();
    if adopt_src_schema {
        let src_schema = resolve_schema(&src.schema_blob, budget, limits)?;
        let schema_res = budget.try_reserve(src.schema_blob.len())?;
        let mut adopted = Vec::new();
        adopted.reserve_exact(src.schema_blob.len());
        adopted.extend_from_slice(&src.schema_blob);
        let res = compose_wire_stores_inner(
            src_schema.as_schema(),
            &mut dst.wire_store,
            Some(&mut dst.extra_blobs),
            src_schema.as_schema(),
            &src.wire_store,
            Some(&src.extra_blobs),
            true,
            budget,
            limits,
        )?;
        drop(src_schema);
        dst.schema_blob = adopted;
        dst.container_version = src.container_version;
        drop(schema_res);
        return Ok(res);
    }
    let same_schema = dst.schema_blob == src.schema_blob
        || (dst.schema_blob.is_empty() && src.schema_blob.is_empty());
    if same_schema {
        let schema = resolve_schema(&dst.schema_blob, budget, limits)?;
        compose_wire_stores_inner(
            schema.as_schema(),
            &mut dst.wire_store,
            Some(&mut dst.extra_blobs),
            schema.as_schema(),
            &src.wire_store,
            Some(&src.extra_blobs),
            true,
            budget,
            limits,
        )
    } else {
        let dst_schema = resolve_schema(&dst.schema_blob, budget, limits)?;
        let src_schema = resolve_schema(&src.schema_blob, budget, limits)?;
        compose_wire_stores_inner(
            dst_schema.as_schema(),
            &mut dst.wire_store,
            Some(&mut dst.extra_blobs),
            src_schema.as_schema(),
            &src.wire_store,
            Some(&src.extra_blobs),
            false,
            budget,
            limits,
        )
    }
}

pub fn transcode_and_remap_derived_text(
    src_schema: &KiwiSchema,
    dst_schema: &KiwiSchema,
    same_schema: bool,
    dt: &mut DerivedTextData,
    remap: &BTreeMap<u32, u32>,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<bool> {
    if same_schema && remap.is_empty() {
        return Ok(false);
    }
    let reencoded_raw = if !dt.raw_kiwi_bytes.is_empty() {
        let src_type = derived_text_type_name(src_schema)?;
        let dst_type = derived_text_type_name(dst_schema)?;
        let (mut val, dres) = decode_message_exact_with_limits(
            src_schema,
            src_type,
            &dt.raw_kiwi_bytes,
            budget,
            limits,
        )?;
        let raw_changed = if !remap.is_empty() {
            rewrite_kiwi_blob_indices(src_schema, src_type, &mut val, remap)?
        } else {
            false
        };
        if !same_schema {
            let mut wrap_res = budget.try_reserve(0)?;
            reserve_btree_entry::<String, KiwiValue>(
                true,
                "derivedTextData".len(),
                budget,
                &mut wrap_res,
            )?;
            let wrapped = KiwiValue::Object(BTreeMap::from([("derivedTextData".to_owned(), val)]));
            let (mut tw, tw_res) = transcode_value_between_schemas_with_budget(
                src_schema,
                dst_schema,
                "NodeChange",
                &wrapped,
                budget,
            )?;
            drop((wrapped, wrap_res, dres));
            let transcoded = match &mut tw {
                KiwiValue::Object(m) => m.remove("derivedTextData"),
                _ => None,
            }
            .ok_or_else(|| codec("transcoded `NodeChange` missing `derivedTextData`"))?;
            drop(tw);
            let (encoded, eres) =
                encode_message_strict_with_budget(dst_schema, dst_type, &transcoded, budget)?;
            drop((transcoded, tw_res, eres));
            Some(encoded)
        } else if raw_changed {
            let (encoded, eres) = encode_message_with_budget(dst_schema, dst_type, &val, budget)?;
            drop((val, dres, eres));
            Some(encoded)
        } else {
            drop((val, dres));
            None
        }
    } else {
        None
    };
    let mut changed = false;
    for glyph in &mut dt.glyphs {
        if let Some(&mapped) = remap.get(&glyph.commands_blob)
            && glyph.commands_blob != mapped
        {
            glyph.commands_blob = mapped;
            changed = true;
        }
    }
    for idx in &mut dt.glyph_blobs {
        if let Some(&mapped) = remap.get(idx)
            && *idx != mapped
        {
            *idx = mapped;
            changed = true;
        }
    }
    if let Some(encoded) = reencoded_raw {
        if dt.raw_kiwi_bytes != encoded {
            changed = true;
        }
        dt.raw_kiwi_bytes = encoded;
    }
    Ok(changed)
}

pub fn remap_derived_text_blobs(
    schema: &KiwiSchema,
    dt: &mut DerivedTextData,
    remap: &BTreeMap<u32, u32>,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<bool> {
    transcode_and_remap_derived_text(schema, schema, true, dt, remap, budget, limits)
}

#[allow(clippy::too_many_arguments)]
pub fn transcode_and_remap_raw_wire_field(
    src_schema: &KiwiSchema,
    dst_schema: &KiwiSchema,
    same_schema: bool,
    field_name: &str,
    raw: &mut RawWireField,
    remap: &BTreeMap<u32, u32>,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<bool> {
    if raw.kiwi_bytes.is_empty() || (same_schema && remap.is_empty()) {
        return Ok(false);
    }
    let src_field = src_schema
        .field_of("NodeChange", field_name)
        .ok_or_else(|| {
            codec(format!(
                "unknown `NodeChange` field `{field_name}` while remapping blob indices"
            ))
        })?;
    if same_schema {
        let may_contain_blobs = match src_field.field_type.as_ref() {
            Some(KiwiFieldType::Named(child)) => matches!(
                src_schema.definition(child)?.kind,
                KiwiDefKind::Struct | KiwiDefKind::Message
            ),
            _ => {
                is_known_blob_index_field("NodeChange", src_field)
                    || is_ambiguous_blob_numeric_field("NodeChange", src_field)
            }
        };
        if !may_contain_blobs {
            return Ok(false);
        }
    }
    let (mut val, dres) =
        decode_field_exact_with_limits(src_schema, src_field, &raw.kiwi_bytes, budget, limits)?;
    let blob_changed = if !remap.is_empty() {
        rewrite_field_blob_indices(src_schema, "NodeChange", src_field, &mut val, remap, 0)?
    } else {
        false
    };
    if !same_schema {
        let mut wrap_res = budget.try_reserve(0)?;
        reserve_btree_entry::<String, KiwiValue>(true, field_name.len(), budget, &mut wrap_res)?;
        let wrapped = KiwiValue::Object(BTreeMap::from([(field_name.to_owned(), val)]));
        let (mut transcoded, tres) = transcode_value_between_schemas_with_budget(
            src_schema,
            dst_schema,
            "NodeChange",
            &wrapped,
            budget,
        )?;
        drop((wrapped, wrap_res, dres));
        let dst_val = match &mut transcoded {
            KiwiValue::Object(map) => map.remove(field_name),
            _ => None,
        }
        .ok_or_else(|| {
            codec(format!(
                "transcoded `NodeChange` missing field `{field_name}`"
            ))
        })?;
        let dst_field = dst_schema
            .field_of("NodeChange", field_name)
            .ok_or_else(|| codec(format!("target `NodeChange` missing field `{field_name}`")))?;
        let (encoded, eres) = encode_field_with_budget(dst_schema, dst_field, &dst_val, budget)?;
        drop((dst_val, transcoded, tres, eres));
        let changed = raw.kiwi_bytes != encoded;
        raw.kiwi_bytes = encoded;
        Ok(changed)
    } else if blob_changed {
        let (encoded, eres) = encode_field_with_budget(dst_schema, src_field, &val, budget)?;
        drop((val, dres, eres));
        raw.kiwi_bytes = encoded;
        Ok(true)
    } else {
        drop((val, dres));
        Ok(false)
    }
}

pub fn remap_raw_wire_field_blobs(
    schema: &KiwiSchema,
    field_name: &str,
    raw: &mut RawWireField,
    remap: &BTreeMap<u32, u32>,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<bool> {
    transcode_and_remap_raw_wire_field(schema, schema, true, field_name, raw, remap, budget, limits)
}
