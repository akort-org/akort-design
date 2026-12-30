use std::collections::{BTreeMap, BTreeSet};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use sha2::{Digest, Sha256};

use crate::error::{DesignError, DesignResult};
use crate::ir::hash::sha256_hex;
use crate::ir::{
    CompactWireStore, DerivedSymbolText, DerivedTextData, NodeId, PluginDataRecord,
    PreservedFigData, ProjectProvenance, RawBlobRef, RawWireField, WireGuid,
};
use crate::kiwi::convert::settled_level;
use crate::kiwi::schema_table::{
    KiwiDefKind, KiwiFieldType, KiwiSchema, KiwiValue, SchemaTranscodeError,
    SchemaTranscodeErrorKind, decode_field_exact_with_limits, decode_message_exact_with_limits,
    encode_field_with_budget, encode_message_strict_with_budget,
    try_transcode_value_between_schemas_with_budget,
};
use crate::limits::{DesignLimits, RequestMemoryBudget};

use super::conflict_values::MergeState;
use super::guid_reconcile::{
    BranchWireCtx, SurvivingEntityMeta, clone_wire_store_budgeted, drop_guid_digests,
    filter_wire_store_for_guid_remap, push_transcode_conflict, remap_wire_guid_map, resolve_schema,
};
use super::index::EntityOrigin;
use super::preserved_wire::{BlobBranch, PreservedMergeContext};

fn remap_provenance(
    prov: &ProjectProvenance,
    remap: &BTreeMap<NodeId, NodeId>,
    surviving_node_ids: &BTreeSet<NodeId>,
) -> ProjectProvenance {
    let mut node_sources = BTreeMap::new();
    for (id, span) in &prov.node_sources {
        let mapped = remap.get(id).cloned().unwrap_or_else(|| id.clone());
        if surviving_node_ids.contains(&mapped) {
            node_sources.insert(mapped, span.clone());
        }
    }
    ProjectProvenance {
        root_manifest: prov.root_manifest.clone(),
        module_files: prov.module_files.clone(),
        node_sources,
    }
}

pub(super) fn merge_provenance(
    base: &Option<ProjectProvenance>,
    ours: &Option<ProjectProvenance>,
    theirs: &Option<ProjectProvenance>,
    ours_remap: &BTreeMap<NodeId, NodeId>,
    theirs_remap: &BTreeMap<NodeId, NodeId>,
    surviving_node_ids: &BTreeSet<NodeId>,
) -> Option<ProjectProvenance> {
    if ours == theirs || theirs == base {
        return ours
            .as_ref()
            .map(|p| remap_provenance(p, ours_remap, surviving_node_ids));
    }
    if ours == base {
        return theirs
            .as_ref()
            .map(|p| remap_provenance(p, theirs_remap, surviving_node_ids));
    }
    match (ours, theirs) {
        (Some(o), Some(t)) => {
            let mut merged = remap_provenance(t, theirs_remap, surviving_node_ids);
            let o_remapped = remap_provenance(o, ours_remap, surviving_node_ids);
            merged.root_manifest = o_remapped.root_manifest.or(merged.root_manifest);
            merged.module_files.extend(o_remapped.module_files);
            merged.node_sources.extend(o_remapped.node_sources);
            Some(merged)
        }
        (Some(o), None) => Some(remap_provenance(o, ours_remap, surviving_node_ids)),
        (None, Some(t)) => Some(remap_provenance(t, theirs_remap, surviving_node_ids)),
        (None, None) => None,
    }
}

pub(super) fn merge_preserved_map<K: Clone + Ord, V: Clone + PartialEq>(
    base: Option<&BTreeMap<K, V>>,
    ours: &BTreeMap<K, V>,
    theirs: &BTreeMap<K, V>,
) -> BTreeMap<K, V> {
    let mut keys: BTreeSet<&K> = ours.keys().chain(theirs.keys()).collect();
    if let Some(b) = base {
        keys.extend(b.keys());
    }
    let mut out = BTreeMap::new();
    for key in keys {
        let (b_val, o_val, t_val) = (
            base.and_then(|m| m.get(key)),
            ours.get(key),
            theirs.get(key),
        );
        let chosen = if o_val == t_val || t_val == b_val {
            o_val
        } else if o_val == b_val {
            t_val
        } else {
            o_val.or(t_val)
        };
        if let Some(v) = chosen {
            out.insert(key.clone(), v.clone());
        }
    }
    out
}

fn merge_preserved_nested_map<K1: Clone + Ord, K2: Clone + Ord, V: Clone + PartialEq>(
    base: Option<&BTreeMap<K1, BTreeMap<K2, V>>>,
    ours: &BTreeMap<K1, BTreeMap<K2, V>>,
    theirs: &BTreeMap<K1, BTreeMap<K2, V>>,
) -> BTreeMap<K1, BTreeMap<K2, V>> {
    let mut keys: BTreeSet<&K1> = ours.keys().chain(theirs.keys()).collect();
    if let Some(b) = base {
        keys.extend(b.keys());
    }
    let mut out = BTreeMap::new();
    for key in keys {
        let (b_in, o_in, t_in) = (
            base.and_then(|m| m.get(key)),
            ours.get(key),
            theirs.get(key),
        );
        let merged = match (o_in, t_in) {
            (Some(o), Some(t)) => merge_preserved_map(b_in, o, t),
            (Some(o), None) if b_in != Some(o) => o.clone(),
            (None, Some(t)) if b_in != Some(t) => t.clone(),
            _ => continue,
        };
        if !merged.is_empty() {
            out.insert(key.clone(), merged);
        }
    }
    out
}

fn merge_guid_inner_map<M: Clone + PartialEq>(
    base: Option<&BTreeMap<WireGuid, M>>,
    ours: &BTreeMap<WireGuid, M>,
    theirs: &BTreeMap<WireGuid, M>,
    ours_only: &BTreeSet<WireGuid>,
    theirs_only: &BTreeSet<WireGuid>,
    is_empty: impl Fn(&M) -> bool,
    merge_both: impl Fn(Option<&M>, &M, &M) -> M,
) -> BTreeMap<WireGuid, M> {
    let mut keys: BTreeSet<&WireGuid> = ours.keys().chain(theirs.keys()).collect();
    if let Some(b) = base {
        keys.extend(b.keys());
    }
    let mut out = BTreeMap::new();
    for &key in keys {
        let (b_in, o_in, t_in) = (
            base.and_then(|m| m.get(&key)),
            ours.get(&key),
            theirs.get(&key),
        );
        let merged = if ours_only.contains(&key) {
            match o_in {
                Some(m) => m.clone(),
                None => continue,
            }
        } else if theirs_only.contains(&key) {
            match t_in {
                Some(m) => m.clone(),
                None => continue,
            }
        } else {
            match (o_in, t_in) {
                (Some(o), Some(t)) => merge_both(b_in, o, t),
                (Some(o), None) if b_in != Some(o) => o.clone(),
                (None, Some(t)) if b_in != Some(t) => t.clone(),
                _ => continue,
            }
        };
        if !is_empty(&merged) {
            out.insert(key, merged);
        }
    }
    out
}

pub(super) fn merge_preserved_guid_map<V: Clone + PartialEq>(
    base: Option<&BTreeMap<WireGuid, V>>,
    ours: &BTreeMap<WireGuid, V>,
    theirs: &BTreeMap<WireGuid, V>,
    ours_only: &BTreeSet<WireGuid>,
    theirs_only: &BTreeSet<WireGuid>,
) -> BTreeMap<WireGuid, V> {
    let mut keys: BTreeSet<&WireGuid> = ours.keys().chain(theirs.keys()).collect();
    if let Some(b) = base {
        keys.extend(b.keys());
    }
    let mut out = BTreeMap::new();
    for &key in keys {
        let (b_val, o_val, t_val) = (
            base.and_then(|m| m.get(&key)),
            ours.get(&key),
            theirs.get(&key),
        );
        let chosen = if ours_only.contains(&key) {
            o_val
        } else if theirs_only.contains(&key) {
            t_val
        } else if o_val == t_val {
            o_val
        } else if o_val == b_val {
            t_val
        } else if t_val == b_val || o_val.is_some() {
            o_val
        } else {
            t_val
        };
        if let Some(v) = chosen {
            out.insert(key, v.clone());
        }
    }
    out
}

pub(super) fn merge_preserved_guid_nested_map<K2: Clone + Ord, V: Clone + PartialEq>(
    base: Option<&BTreeMap<WireGuid, BTreeMap<K2, V>>>,
    ours: &BTreeMap<WireGuid, BTreeMap<K2, V>>,
    theirs: &BTreeMap<WireGuid, BTreeMap<K2, V>>,
    ours_only: &BTreeSet<WireGuid>,
    theirs_only: &BTreeSet<WireGuid>,
) -> BTreeMap<WireGuid, BTreeMap<K2, V>> {
    merge_guid_inner_map(
        base,
        ours,
        theirs,
        ours_only,
        theirs_only,
        BTreeMap::is_empty,
        merge_preserved_map,
    )
}

pub(super) type Nested2GuidMap<K2, K3, V> = BTreeMap<WireGuid, BTreeMap<K2, BTreeMap<K3, V>>>;

pub(super) fn merge_preserved_guid_nested2_map<
    K2: Clone + Ord,
    K3: Clone + Ord,
    V: Clone + PartialEq,
>(
    base: Option<&Nested2GuidMap<K2, K3, V>>,
    ours: &Nested2GuidMap<K2, K3, V>,
    theirs: &Nested2GuidMap<K2, K3, V>,
    ours_only: &BTreeSet<WireGuid>,
    theirs_only: &BTreeSet<WireGuid>,
) -> Nested2GuidMap<K2, K3, V> {
    merge_guid_inner_map(
        base,
        ours,
        theirs,
        ours_only,
        theirs_only,
        BTreeMap::is_empty,
        merge_preserved_nested_map,
    )
}

fn has_duplicate_plugin_keys(records: &[PluginDataRecord]) -> bool {
    let mut seen: BTreeSet<(&str, &str)> = BTreeSet::new();
    records
        .iter()
        .any(|r| !seen.insert((r.plugin_id.as_str(), r.key.as_str())))
}

fn count_plugin_records(records: &[PluginDataRecord]) -> BTreeMap<(&str, &str, &str), usize> {
    let mut counts = BTreeMap::new();
    for r in records {
        *counts
            .entry((r.plugin_id.as_str(), r.key.as_str(), r.value.as_str()))
            .or_insert(0) += 1;
    }
    counts
}

fn merge_plugin_data_records<'a>(
    base: Option<&'a [PluginDataRecord]>,
    ours: &'a [PluginDataRecord],
    theirs: &'a [PluginDataRecord],
) -> Vec<PluginDataRecord> {
    if ours == theirs {
        return ours.to_vec();
    }
    if base.is_some_and(|b| ours == b) {
        return theirs.to_vec();
    }
    if base.is_some_and(|b| theirs == b) {
        return ours.to_vec();
    }

    let dup_keys = base.is_some_and(has_duplicate_plugin_keys)
        || has_duplicate_plugin_keys(ours)
        || has_duplicate_plugin_keys(theirs);

    if dup_keys {
        let b_counts = base.map(count_plugin_records).unwrap_or_default();
        let o_counts = count_plugin_records(ours);
        let t_counts = count_plugin_records(theirs);

        let mut out = Vec::new();
        let mut emitted: BTreeMap<(&'a str, &'a str, &'a str), usize> = BTreeMap::new();
        for rec in ours.iter().chain(theirs.iter()) {
            let k = (rec.plugin_id.as_str(), rec.key.as_str(), rec.value.as_str());
            let bc = b_counts.get(&k).copied().unwrap_or(0);
            let oc = o_counts.get(&k).copied().unwrap_or(0);
            let tc = t_counts.get(&k).copied().unwrap_or(0);
            let limit = if oc == bc {
                tc
            } else if tc == bc {
                oc
            } else {
                oc.max(tc)
            };
            let cur = emitted.entry(k).or_insert(0);
            if *cur < limit {
                *cur += 1;
                out.push(rec.clone());
            }
        }
        return out;
    }

    let to_map = |records: &[PluginDataRecord]| -> BTreeMap<(String, String), String> {
        records
            .iter()
            .map(|r| ((r.plugin_id.clone(), r.key.clone()), r.value.clone()))
            .collect()
    };
    let b_map = base.map(to_map);
    let o_map = to_map(ours);
    let t_map = to_map(theirs);
    let mut merged = merge_preserved_map(b_map.as_ref(), &o_map, &t_map);

    let mut out = Vec::with_capacity(merged.len());
    for rec in ours.iter().chain(theirs.iter()) {
        let k = (rec.plugin_id.clone(), rec.key.clone());
        if let Some(value) = merged.remove(&k) {
            out.push(PluginDataRecord {
                plugin_id: k.0,
                key: k.1,
                value,
            });
        }
    }
    out.extend(
        merged
            .into_iter()
            .map(|((plugin_id, key), value)| PluginDataRecord {
                plugin_id,
                key,
                value,
            }),
    );
    out
}

pub(super) fn merge_preserved_plugin_data(
    base: Option<&BTreeMap<WireGuid, Vec<PluginDataRecord>>>,
    ours: &BTreeMap<WireGuid, Vec<PluginDataRecord>>,
    theirs: &BTreeMap<WireGuid, Vec<PluginDataRecord>>,
    ours_only: &BTreeSet<WireGuid>,
    theirs_only: &BTreeSet<WireGuid>,
) -> BTreeMap<WireGuid, Vec<PluginDataRecord>> {
    let mut keys: BTreeSet<&WireGuid> = ours.keys().chain(theirs.keys()).collect();
    if let Some(b) = base {
        keys.extend(b.keys());
    }
    let mut out = BTreeMap::new();
    for &key in keys {
        let (b, o, t) = (
            base.and_then(|m| m.get(&key)).map(Vec::as_slice),
            ours.get(&key).map(Vec::as_slice),
            theirs.get(&key).map(Vec::as_slice),
        );
        let merged = if ours_only.contains(&key) {
            o.map_or_else(Vec::new, <[PluginDataRecord]>::to_vec)
        } else if theirs_only.contains(&key) {
            t.map_or_else(Vec::new, <[PluginDataRecord]>::to_vec)
        } else {
            merge_plugin_data_records(b, o.unwrap_or(&[]), t.unwrap_or(&[]))
        };
        if !merged.is_empty() {
            out.insert(key, merged);
        }
    }
    out
}

pub(super) fn remap_node_id_map<V: Clone>(
    map: &BTreeMap<NodeId, V>,
    remap: &BTreeMap<NodeId, NodeId>,
) -> BTreeMap<NodeId, V> {
    map.iter()
        .map(|(id, v)| {
            let mapped = remap.get(id).cloned().unwrap_or_else(|| id.clone());
            (mapped, v.clone())
        })
        .collect()
}

pub(super) fn remap_symbol_text_map(
    src: &BTreeMap<String, DerivedSymbolText>,
    guid_remap: &BTreeMap<WireGuid, WireGuid>,
) -> BTreeMap<String, DerivedSymbolText> {
    if guid_remap.is_empty() || src.is_empty() {
        return src.clone();
    }
    let remap_seg = |seg: &str| {
        seg.split_once(':')
            .and_then(|(s, l)| Some(WireGuid::new(s.parse().ok()?, l.parse().ok()?)))
            .and_then(|g| guid_remap.get(&g))
            .map_or_else(|| seg.to_owned(), ToString::to_string)
    };
    src.iter()
        .map(|(k, v)| {
            (
                k.split('/').map(remap_seg).collect::<Vec<_>>().join("/"),
                v.clone(),
            )
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn remap_single_preserved(
    src: &PreservedFigData,
    remap: &BTreeMap<NodeId, NodeId>,
    guid_remap: &BTreeMap<WireGuid, WireGuid>,
    page_guids: &BTreeMap<NodeId, WireGuid>,
    surviving_ids: &BTreeSet<NodeId>,
    surviving_collections: &BTreeSet<String>,
    surviving_styles: &BTreeSet<String>,
    surviving_meta: &BTreeMap<NodeId, SurvivingEntityMeta>,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<PreservedFigData> {
    let wire_store = if guid_remap.is_empty() || src.wire_store.is_empty() {
        clone_wire_store_budgeted(&src.wire_store, budget)?
    } else {
        filter_wire_store_for_guid_remap(
            &src.schema_blob,
            &src.wire_store,
            guid_remap,
            budget,
            limits,
        )?
    };
    let mut source_to_wire = remap_node_id_map(&src.source_to_wire, remap);
    for g in source_to_wire.values_mut() {
        if let Some(&mapped) = guid_remap.get(g) {
            *g = mapped;
        }
    }
    for (page_id, &wg) in page_guids {
        source_to_wire.insert(page_id.clone(), wg);
    }
    for (id, meta) in surviving_meta {
        if let Some(wg) = meta.wire_guid {
            source_to_wire.insert(id.clone(), wg);
        }
    }
    source_to_wire.retain(|id, _| surviving_ids.contains(id));

    let mut baseline_node_digests = remap_node_id_map(&src.baseline_node_digests, remap);
    baseline_node_digests.retain(|id, _| surviving_ids.contains(id));
    let mut baseline_collection_digests = src.baseline_collection_digests.clone();
    baseline_collection_digests.retain(|k, _| surviving_collections.contains(k));
    let mut baseline_style_digests = src.baseline_style_digests.clone();
    baseline_style_digests.retain(|k, _| surviving_styles.contains(k));

    Ok(PreservedFigData {
        schema_blob: src.schema_blob.clone(),
        container_version: src.container_version,
        color_profile: src.color_profile,
        wire_store,
        node_unmodeled_fields: remap_wire_guid_map(&src.node_unmodeled_fields, guid_remap),
        node_field_presence: remap_wire_guid_map(&src.node_field_presence, guid_remap),
        derived_text: remap_wire_guid_map(&src.derived_text, guid_remap),
        derived_symbol_text: remap_symbol_text_map(&src.derived_symbol_text, guid_remap),
        saved_geometry: remap_wire_guid_map(&src.saved_geometry, guid_remap),
        extra_blobs: src.extra_blobs.clone(),
        resource_guids: src.resource_guids.clone(),
        mode_order: src.mode_order.clone(),
        plugin_data: remap_wire_guid_map(&src.plugin_data, guid_remap),
        shared_plugin_data: remap_wire_guid_map(&src.shared_plugin_data, guid_remap),
        preserved_videos: src.preserved_videos.clone(),
        asset_wire_to_sha256: src.asset_wire_to_sha256.clone(),
        image_thumbnails: src.image_thumbnails.clone(),
        source_to_wire,
        baseline_node_digests,
        baseline_collection_digests,
        baseline_variable_digests: src.baseline_variable_digests.clone(),
        baseline_style_digests,
        text_level: settled_level(src.text_level),
    })
}

pub(super) struct PreservedBaselines {
    pub(super) source_to_wire: BTreeMap<NodeId, WireGuid>,
    pub(super) baseline_node_digests: BTreeMap<NodeId, String>,
    pub(super) baseline_collection_digests: BTreeMap<String, String>,
    pub(super) baseline_variable_digests: BTreeMap<String, String>,
    pub(super) baseline_style_digests: BTreeMap<String, String>,
}

pub(super) fn merge_preserved_baselines(
    base: Option<&PreservedFigData>,
    ours: &PreservedFigData,
    theirs: &PreservedFigData,
    ctx: &PreservedMergeContext<'_>,
) -> PreservedBaselines {
    let remap_s2w = |m: &BTreeMap<NodeId, WireGuid>,
                     id_rm: &BTreeMap<NodeId, NodeId>,
                     g_rm: &BTreeMap<WireGuid, WireGuid>| {
        let mut out = remap_node_id_map(m, id_rm);
        for g in out.values_mut() {
            if let Some(&mapped) = g_rm.get(g) {
                *g = mapped;
            }
        }
        out
    };
    let b_s2w = base.map(|b| {
        remap_s2w(
            &b.source_to_wire,
            ctx.base_remap,
            &ctx.guid_plan.base_guid_remap,
        )
    });
    let o_s2w = remap_s2w(
        &ours.source_to_wire,
        ctx.ours_remap,
        &ctx.guid_plan.ours_guid_remap,
    );
    let t_s2w = remap_s2w(
        &theirs.source_to_wire,
        ctx.theirs_remap,
        &ctx.guid_plan.theirs_guid_remap,
    );
    let mut source_to_wire = merge_preserved_map(b_s2w.as_ref(), &o_s2w, &t_s2w);
    for (page_id, &wg) in &ctx.guid_plan.page_guids {
        source_to_wire.insert(page_id.clone(), wg);
    }
    for (id, meta) in ctx.surviving_meta {
        if let Some(wg) = meta.wire_guid {
            source_to_wire.insert(id.clone(), wg);
        }
    }
    source_to_wire.retain(|id, _| ctx.surviving_ids.contains(id));

    let b_nd = base.map(|b| remap_node_id_map(&b.baseline_node_digests, ctx.base_remap));
    let o_nd = remap_node_id_map(&ours.baseline_node_digests, ctx.ours_remap);
    let t_nd = remap_node_id_map(&theirs.baseline_node_digests, ctx.theirs_remap);
    let mut baseline_node_digests = merge_preserved_map(b_nd.as_ref(), &o_nd, &t_nd);
    let get_base = |old: &Option<NodeId>| {
        old.as_ref()
            .and_then(|o| base.and_then(|b| b.baseline_node_digests.get(o)))
    };
    for (id, meta) in ctx.surviving_meta {
        let chosen = match meta.origin {
            EntityOrigin::Ours => meta
                .ours_old_id
                .as_ref()
                .and_then(|o| ours.baseline_node_digests.get(o))
                .or_else(|| get_base(&meta.base_old_id)),
            EntityOrigin::Theirs => meta
                .theirs_old_id
                .as_ref()
                .and_then(|o| theirs.baseline_node_digests.get(o))
                .or_else(|| get_base(&meta.base_old_id)),
            EntityOrigin::Base => get_base(&meta.base_old_id),
            EntityOrigin::Merged => baseline_node_digests
                .get(id)
                .or_else(|| o_nd.get(id))
                .or_else(|| t_nd.get(id))
                .or_else(|| b_nd.as_ref().and_then(|m| m.get(id))),
        };
        if let Some(digest) = chosen.cloned() {
            baseline_node_digests.insert(id.clone(), digest);
        }
    }
    baseline_node_digests.retain(|id, _| ctx.surviving_ids.contains(id));

    let mut baseline_collection_digests = merge_preserved_map(
        base.map(|b| &b.baseline_collection_digests),
        &ours.baseline_collection_digests,
        &theirs.baseline_collection_digests,
    );
    baseline_collection_digests.retain(|k, _| ctx.surviving_collections.contains(k));

    let baseline_variable_digests = merge_preserved_map(
        base.map(|b| &b.baseline_variable_digests),
        &ours.baseline_variable_digests,
        &theirs.baseline_variable_digests,
    );

    let mut baseline_style_digests = merge_preserved_map(
        base.map(|b| &b.baseline_style_digests),
        &ours.baseline_style_digests,
        &theirs.baseline_style_digests,
    );
    baseline_style_digests.retain(|k, _| ctx.surviving_styles.contains(k));

    PreservedBaselines {
        source_to_wire,
        baseline_node_digests,
        baseline_collection_digests,
        baseline_variable_digests,
        baseline_style_digests,
    }
}

pub(super) fn canonical_bare_blob_entry_sha256(
    target_schema: &KiwiSchema,
    raw: &RawBlobRef,
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<String>> {
    if raw.sha256.is_empty() && raw.bytes_b64.is_empty() {
        return Ok(None);
    }
    let def = target_schema.definition("Blob")?;
    if def.kind == KiwiDefKind::Struct && def.fields.len() != 1 {
        return Ok(None);
    }
    let Ok(payload) = BASE64_STANDARD.decode(&raw.bytes_b64) else {
        return Ok(None);
    };
    let val = KiwiValue::Object(BTreeMap::from([(
        "bytes".to_owned(),
        KiwiValue::Bytes(payload),
    )]));
    let (enc, res) = encode_message_strict_with_budget(target_schema, "Blob", &val, budget)?;
    let sha = sha256_hex(&enc);
    drop((enc, res));
    Ok(Some(sha))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn collect_stale_wire_guids(
    store: &CompactWireStore,
    merged_plug: &BTreeMap<WireGuid, Vec<PluginDataRecord>>,
    branch_plug: &BTreeMap<WireGuid, Vec<PluginDataRecord>>,
    merged_sh: &Nested2GuidMap<String, String, String>,
    branch_sh: &Nested2GuidMap<String, String, String>,
    merged_dt: &BTreeMap<WireGuid, DerivedTextData>,
    branch_dt: &BTreeMap<WireGuid, DerivedTextData>,
    merged_unm: &BTreeMap<WireGuid, BTreeMap<String, RawWireField>>,
    branch_unm: &BTreeMap<WireGuid, BTreeMap<String, RawWireField>>,
) -> BTreeSet<WireGuid> {
    store
        .node_slices
        .keys()
        .copied()
        .filter(|g| {
            merged_plug.get(g) != branch_plug.get(g)
                || merged_sh.get(g) != branch_sh.get(g)
                || merged_dt.get(g) != branch_dt.get(g)
                || merged_unm.get(g) != branch_unm.get(g)
        })
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum SliceAnchor {
    Single(WireGuid),
    Content(WireGuid, [u8; 32], bool, usize),
}

fn anchored_record_sequence(
    ctx: Option<&BranchWireCtx<'_>>,
    single_guids: &BTreeSet<WireGuid>,
) -> DesignResult<Vec<(WireGuid, usize, SliceAnchor)>> {
    let Some(ctx) = ctx.filter(|c| !c.preserved.wire_store.is_empty()) else {
        return Ok(Vec::new());
    };
    let reader = ctx.reader()?;
    let mut seq: Vec<_> = ctx
        .preserved
        .wire_store
        .node_slices
        .iter()
        .flat_map(|(&g, sl)| {
            sl.iter()
                .enumerate()
                .map(move |(i, &s)| (s.record_order, g, i, s))
        })
        .collect();
    seq.sort_unstable_by_key(|&(ord, g, i, _)| (ord, g, i));
    let mut dup_counts: BTreeMap<(WireGuid, [u8; 32], bool), usize> = BTreeMap::new();
    let mut out = Vec::with_capacity(seq.len());
    for (_, g, i, s) in seq {
        let anchor = if single_guids.contains(&g) {
            SliceAnchor::Single(g)
        } else {
            let digest = Sha256::digest(reader.slice(s.range)?);
            let mut hash = [0u8; 32];
            hash.copy_from_slice(&digest);
            let nth = dup_counts.entry((g, hash, s.is_removed)).or_insert(0);
            let occ = *nth;
            *nth += 1;
            SliceAnchor::Content(g, hash, s.is_removed, occ)
        };
        out.push((g, i, anchor));
    }
    Ok(out)
}

pub(super) fn merge_wire_record_order(
    base: Option<&BranchWireCtx<'_>>,
    ours: &BranchWireCtx<'_>,
    theirs: &BranchWireCtx<'_>,
    staged_branches: &BTreeMap<WireGuid, BlobBranch>,
    surviving: &BTreeSet<(WireGuid, usize)>,
) -> DesignResult<Vec<(WireGuid, usize)>> {
    let single_guids: BTreeSet<WireGuid> = ours
        .preserved
        .wire_store
        .node_slices
        .iter()
        .filter(|(g, s)| {
            s.len() == 1
                && theirs
                    .preserved
                    .wire_store
                    .node_slices
                    .get(g)
                    .is_some_and(|ts| ts.len() == 1)
        })
        .map(|(&g, _)| g)
        .collect();
    let ours_seq = anchored_record_sequence(Some(ours), &single_guids)?;
    let theirs_seq = anchored_record_sequence(Some(theirs), &single_guids)?;
    let base_anchors = base
        .map(|b| {
            Ok::<_, DesignError>(
                anchored_record_sequence(Some(b), &single_guids)?
                    .into_iter()
                    .map(|(_, _, a)| a)
                    .collect::<Vec<_>>(),
            )
        })
        .transpose()?;
    let mut surviving_by_anchor = BTreeMap::new();
    for (branch, seq) in [
        (BlobBranch::Ours, &ours_seq),
        (BlobBranch::Theirs, &theirs_seq),
    ] {
        for &(g, i, a) in seq {
            if staged_branches.get(&g) == Some(&branch) && surviving.contains(&(g, i)) {
                surviving_by_anchor.insert(a, (g, i));
            }
        }
    }
    let ours_anchors: Vec<SliceAnchor> = ours_seq.into_iter().map(|(_, _, a)| a).collect();
    let theirs_anchors: Vec<SliceAnchor> = theirs_seq.into_iter().map(|(_, _, a)| a).collect();
    let use_theirs_primary =
        base_anchors.as_deref() == Some(ours_anchors.as_slice()) && theirs_anchors != ours_anchors;
    let (primary_full, secondary_full) = if use_theirs_primary {
        (theirs_anchors, ours_anchors)
    } else {
        (ours_anchors, theirs_anchors)
    };
    let primary: Vec<SliceAnchor> = primary_full
        .into_iter()
        .filter(|a| surviving_by_anchor.contains_key(a))
        .collect();
    let secondary: Vec<SliceAnchor> = secondary_full
        .into_iter()
        .filter(|a| surviving_by_anchor.contains_key(a))
        .collect();
    if primary.is_empty() {
        return Ok(secondary
            .into_iter()
            .filter_map(|a| surviving_by_anchor.get(&a).copied())
            .collect());
    }
    let primary_pos: BTreeMap<SliceAnchor, usize> =
        primary.iter().enumerate().map(|(i, &a)| (a, i)).collect();
    let (mut before, mut after) = (
        vec![Vec::new(); primary.len()],
        vec![Vec::new(); primary.len()],
    );
    let (mut last_anchor, mut leading) = (None, Vec::new());
    for anchor in secondary {
        if let Some(&pos) = primary_pos.get(&anchor) {
            if !leading.is_empty() {
                before[pos].append(&mut leading);
            }
            last_anchor = Some(pos);
        } else if let Some(pos) = last_anchor {
            after[pos].push(anchor);
        } else {
            leading.push(anchor);
        }
    }
    if !leading.is_empty() {
        before[0].append(&mut leading);
    }
    let mut merged = Vec::with_capacity(surviving.len());
    for (pos, anchor) in primary.into_iter().enumerate() {
        for a in before[pos]
            .iter()
            .copied()
            .chain([anchor])
            .chain(after[pos].iter().copied())
        {
            if let Some(&k) = surviving_by_anchor.get(&a) {
                merged.push(k);
            }
        }
    }
    Ok(merged)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn transcode_merged_sidecars(
    src_schema_blob: &[u8],
    target_schema_blob: &[u8],
    dst_unm: &BTreeMap<WireGuid, BTreeMap<String, RawWireField>>,
    dst_dt: &BTreeMap<WireGuid, DerivedTextData>,
    node_unmodeled_fields: &mut BTreeMap<WireGuid, BTreeMap<String, RawWireField>>,
    derived_text: &mut BTreeMap<WireGuid, DerivedTextData>,
    source_to_wire: &BTreeMap<NodeId, WireGuid>,
    baseline_node_digests: &mut BTreeMap<NodeId, String>,
    state: &mut MergeState,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<BTreeSet<WireGuid>> {
    let mut unm_targets: Vec<(WireGuid, String)> = Vec::new();
    for (&guid, fields) in node_unmodeled_fields.iter() {
        for (field_name, raw) in fields {
            if !raw.kiwi_bytes.is_empty()
                && dst_unm.get(&guid).and_then(|m| m.get(field_name)) != Some(raw)
            {
                unm_targets.push((guid, field_name.clone()));
            }
        }
    }
    let dt_targets: Vec<WireGuid> = derived_text
        .iter()
        .filter(|&(g, dt)| !dt.raw_kiwi_bytes.is_empty() && dst_dt.get(g) != Some(dt))
        .map(|(&g, _)| g)
        .collect();
    if unm_targets.is_empty() && dt_targets.is_empty() {
        return Ok(BTreeSet::new());
    }
    let src_res = resolve_schema(src_schema_blob, budget, limits)?;
    let dst_res = resolve_schema(target_schema_blob, budget, limits)?;
    let (src_sc, dst_sc) = (src_res.as_schema(), dst_res.as_schema());
    let wire_to_source: BTreeMap<WireGuid, NodeId> = source_to_wire
        .iter()
        .map(|(id, &g)| (g, id.clone()))
        .collect();
    let conflict_id = |g: WireGuid| -> String {
        wire_to_source
            .get(&g)
            .map(|id| id.as_str().to_owned())
            .unwrap_or_else(|| format!("preserved:{}:{}", g.session_id, g.local_id))
    };
    let mut failed_guids = BTreeSet::new();

    for (guid, field_name) in unm_targets {
        let Some(raw) = node_unmodeled_fields
            .get(&guid)
            .and_then(|m| m.get(&field_name))
        else {
            continue;
        };
        let src_field = src_sc.field_of("NodeChange", &field_name).ok_or_else(|| {
            DesignError::Codec(format!(
                "unknown `NodeChange` field `{field_name}` while transcoding sidecar"
            ))
        })?;
        let (val, dres) =
            decode_field_exact_with_limits(src_sc, src_field, &raw.kiwi_bytes, budget, limits)?;
        let wrapped = KiwiValue::Object(BTreeMap::from([(field_name.clone(), val)]));
        match try_transcode_value_between_schemas_with_budget(
            src_sc,
            dst_sc,
            "NodeChange",
            &wrapped,
            budget,
        )? {
            Ok((tc, tres)) => {
                let dst_field = dst_sc.field_of("NodeChange", &field_name).ok_or_else(|| {
                    DesignError::Codec(format!("missing transcoded `NodeChange.{field_name}`"))
                })?;
                let dst_val = tc.field(&field_name).ok_or_else(|| {
                    DesignError::Codec(format!("missing transcoded value for `{field_name}`"))
                })?;
                let (enc, eres) = encode_field_with_budget(dst_sc, dst_field, dst_val, budget)?;
                drop((wrapped, dres, tc, tres, eres));
                if let Some(m) = node_unmodeled_fields.get_mut(&guid) {
                    m.insert(field_name, RawWireField { kiwi_bytes: enc });
                }
            }
            Err(tc_err) => {
                drop((wrapped, dres));
                push_transcode_conflict(&conflict_id(guid), None, &tc_err, state);
                drop_guid_digests(guid, source_to_wire, baseline_node_digests);
                failed_guids.insert(guid);
                if let Some(fb) = dst_unm.get(&guid).and_then(|m| m.get(&field_name)) {
                    node_unmodeled_fields
                        .entry(guid)
                        .or_default()
                        .insert(field_name, fb.clone());
                } else if let Some(m) = node_unmodeled_fields.get_mut(&guid) {
                    m.remove(&field_name);
                    if m.is_empty() {
                        node_unmodeled_fields.remove(&guid);
                    }
                }
            }
        }
    }

    fn dt_named(sc: &KiwiSchema) -> Option<&str> {
        sc.field_of("NodeChange", "derivedTextData")
            .filter(|f| !f.is_array)
            .and_then(|f| match f.field_type.as_ref() {
                Some(KiwiFieldType::Named(n)) => Some(n.as_str()),
                _ => None,
            })
    }
    let (src_dt_type, dst_dt_type) = (dt_named(src_sc), dt_named(dst_sc));
    for guid in dt_targets {
        let Some(dt) = derived_text.get(&guid) else {
            continue;
        };
        let tc_res = if let (Some(src_dt), Some(dst_dt_name)) = (src_dt_type, dst_dt_type) {
            let (val, dres) = decode_message_exact_with_limits(
                src_sc,
                src_dt,
                &dt.raw_kiwi_bytes,
                budget,
                limits,
            )?;
            let wrapped = KiwiValue::Object(BTreeMap::from([("derivedTextData".to_owned(), val)]));
            let res = try_transcode_value_between_schemas_with_budget(
                src_sc,
                dst_sc,
                "NodeChange",
                &wrapped,
                budget,
            )?;
            match res {
                Ok((tc, tres)) => {
                    let dst_val = tc.field("derivedTextData").ok_or_else(|| {
                        DesignError::Codec(
                            "missing transcoded `NodeChange.derivedTextData`".to_owned(),
                        )
                    })?;
                    let (enc, eres) =
                        encode_message_strict_with_budget(dst_sc, dst_dt_name, dst_val, budget)?;
                    drop((wrapped, dres, tc, tres, eres));
                    Ok(enc)
                }
                Err(tc_err) => {
                    drop((wrapped, dres));
                    Err(tc_err)
                }
            }
        } else {
            Err(SchemaTranscodeError {
                kind: SchemaTranscodeErrorKind::IncompatibleFieldType,
                field_path: "derivedTextData".to_owned(),
                message: "NodeChange.derivedTextData missing or non-named in schema".to_owned(),
            })
        };
        match tc_res {
            Ok(enc) => {
                if let Some(entry) = derived_text.get_mut(&guid) {
                    entry.raw_kiwi_bytes = enc;
                }
            }
            Err(tc_err) => {
                push_transcode_conflict(&conflict_id(guid), None, &tc_err, state);
                drop_guid_digests(guid, source_to_wire, baseline_node_digests);
                failed_guids.insert(guid);
                match dst_dt.get(&guid) {
                    Some(fb) => {
                        derived_text.insert(guid, fb.clone());
                    }
                    None => {
                        derived_text.remove(&guid);
                    }
                }
            }
        }
    }
    Ok(failed_guids)
}
