use std::collections::{BTreeMap, BTreeSet};

use crate::ir::{NodeId, PluginDataRecord, PreservedFigData, ProjectProvenance, WireGuid};

use super::guid_reconcile::{
    SurvivingEntityMeta, remap_wire_guid_map, remap_wire_guid_raw_changes,
};
use super::index::EntityOrigin;
use super::preserved_wire::PreservedMergeContext;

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
    if ours == theirs {
        return ours
            .as_ref()
            .map(|p| remap_provenance(p, ours_remap, surviving_node_ids));
    }
    if ours == base {
        return theirs
            .as_ref()
            .map(|p| remap_provenance(p, theirs_remap, surviving_node_ids));
    }
    if theirs == base {
        return ours
            .as_ref()
            .map(|p| remap_provenance(p, ours_remap, surviving_node_ids));
    }
    match (ours, theirs) {
        (Some(o), Some(t)) => {
            let mut module_files = t.module_files.clone();
            for (k, v) in &o.module_files {
                module_files.insert(k.clone(), v.clone());
            }
            let mut node_sources = BTreeMap::new();
            for (id, span) in &t.node_sources {
                let mapped = theirs_remap.get(id).cloned().unwrap_or_else(|| id.clone());
                if surviving_node_ids.contains(&mapped) {
                    node_sources.insert(mapped, span.clone());
                }
            }
            for (id, span) in &o.node_sources {
                let mapped = ours_remap.get(id).cloned().unwrap_or_else(|| id.clone());
                if surviving_node_ids.contains(&mapped) {
                    node_sources.insert(mapped, span.clone());
                }
            }
            Some(ProjectProvenance {
                root_manifest: o.root_manifest.clone().or_else(|| t.root_manifest.clone()),
                module_files,
                node_sources,
            })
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
        let b_val = base.and_then(|m| m.get(key));
        let o_val = ours.get(key);
        let t_val = theirs.get(key);
        let chosen = if o_val == t_val {
            o_val
        } else if o_val == b_val {
            t_val
        } else if t_val == b_val {
            o_val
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
        let b_inner = base.and_then(|m| m.get(key));
        let o_inner = ours.get(key);
        let t_inner = theirs.get(key);
        let merged = match (o_inner, t_inner) {
            (Some(o), Some(t)) => merge_preserved_map(b_inner, o, t),
            (Some(o), None) => {
                if b_inner == Some(o) {
                    continue;
                }
                o.clone()
            }
            (None, Some(t)) => {
                if b_inner == Some(t) {
                    continue;
                }
                t.clone()
            }
            (None, None) => continue,
        };
        if !merged.is_empty() {
            out.insert(key.clone(), merged);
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
) -> (BTreeMap<WireGuid, V>, BTreeSet<WireGuid>) {
    let mut keys: BTreeSet<&WireGuid> = ours.keys().chain(theirs.keys()).collect();
    if let Some(b) = base {
        keys.extend(b.keys());
    }
    let mut out = BTreeMap::new();
    let mut from_theirs = BTreeSet::new();
    for &key in keys {
        let b_val = base.and_then(|m| m.get(&key));
        let o_val = ours.get(&key);
        let t_val = theirs.get(&key);
        let (chosen, took_theirs) = if ours_only.contains(&key) {
            (o_val, false)
        } else if theirs_only.contains(&key) {
            (t_val, t_val.is_some())
        } else if o_val == t_val {
            (o_val, false)
        } else if o_val == b_val {
            (t_val, t_val.is_some())
        } else if t_val == b_val || o_val.is_some() {
            (o_val, false)
        } else {
            (t_val, t_val.is_some())
        };
        if let Some(v) = chosen {
            out.insert(key, v.clone());
            if took_theirs {
                from_theirs.insert(key);
            }
        }
    }
    (out, from_theirs)
}

pub(super) fn merge_preserved_guid_nested_map<K2: Clone + Ord, V: Clone + PartialEq>(
    base: Option<&BTreeMap<WireGuid, BTreeMap<K2, V>>>,
    ours: &BTreeMap<WireGuid, BTreeMap<K2, V>>,
    theirs: &BTreeMap<WireGuid, BTreeMap<K2, V>>,
    ours_only: &BTreeSet<WireGuid>,
    theirs_only: &BTreeSet<WireGuid>,
) -> (BTreeMap<WireGuid, BTreeMap<K2, V>>, BTreeSet<WireGuid>) {
    let mut keys: BTreeSet<&WireGuid> = ours.keys().chain(theirs.keys()).collect();
    if let Some(b) = base {
        keys.extend(b.keys());
    }
    let mut out = BTreeMap::new();
    let mut from_theirs = BTreeSet::new();
    for &key in keys {
        let b_inner = base.and_then(|m| m.get(&key));
        let o_inner = ours.get(&key);
        let t_inner = theirs.get(&key);
        let (merged, took_theirs) = if ours_only.contains(&key) {
            match o_inner {
                Some(m) => (m.clone(), false),
                None => continue,
            }
        } else if theirs_only.contains(&key) {
            match t_inner {
                Some(m) => (m.clone(), true),
                None => continue,
            }
        } else {
            match (o_inner, t_inner) {
                (Some(o), Some(t)) => {
                    let merged_inner = merge_preserved_map(b_inner, o, t);
                    let took = t
                        .iter()
                        .any(|(k, v)| merged_inner.get(k) == Some(v) && o.get(k) != Some(v));
                    (merged_inner, took)
                }
                (Some(o), None) => {
                    if b_inner == Some(o) {
                        continue;
                    }
                    (o.clone(), false)
                }
                (None, Some(t)) => {
                    if b_inner == Some(t) {
                        continue;
                    }
                    (t.clone(), true)
                }
                (None, None) => continue,
            }
        };
        if !merged.is_empty() {
            out.insert(key, merged);
            if took_theirs {
                from_theirs.insert(key);
            }
        }
    }
    (out, from_theirs)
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
    let mut keys: BTreeSet<&WireGuid> = ours.keys().chain(theirs.keys()).collect();
    if let Some(b) = base {
        keys.extend(b.keys());
    }
    let mut out = BTreeMap::new();
    for &key in keys {
        let b_inner = base.and_then(|m| m.get(&key));
        let o_inner = ours.get(&key);
        let t_inner = theirs.get(&key);
        let merged = if ours_only.contains(&key) {
            match o_inner {
                Some(m) => m.clone(),
                None => continue,
            }
        } else if theirs_only.contains(&key) {
            match t_inner {
                Some(m) => m.clone(),
                None => continue,
            }
        } else {
            match (o_inner, t_inner) {
                (Some(o), Some(t)) => merge_preserved_nested_map(b_inner, o, t),
                (Some(o), None) => {
                    if b_inner == Some(o) {
                        continue;
                    }
                    o.clone()
                }
                (None, Some(t)) => {
                    if b_inner == Some(t) {
                        continue;
                    }
                    t.clone()
                }
                (None, None) => continue,
            }
        };
        if !merged.is_empty() {
            out.insert(key, merged);
        }
    }
    out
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
    for rec in ours {
        let k = (rec.plugin_id.clone(), rec.key.clone());
        if let Some(value) = merged.remove(&k) {
            out.push(PluginDataRecord {
                plugin_id: k.0,
                key: k.1,
                value,
            });
        }
    }
    for rec in theirs {
        let k = (rec.plugin_id.clone(), rec.key.clone());
        if let Some(value) = merged.remove(&k) {
            out.push(PluginDataRecord {
                plugin_id: k.0,
                key: k.1,
                value,
            });
        }
    }
    for ((plugin_id, key), value) in merged {
        out.push(PluginDataRecord {
            plugin_id,
            key,
            value,
        });
    }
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
        let b_recs = base.and_then(|m| m.get(&key)).map(Vec::as_slice);
        let o_recs = ours.get(&key).map(Vec::as_slice);
        let t_recs = theirs.get(&key).map(Vec::as_slice);
        let merged = if ours_only.contains(&key) {
            match o_recs {
                Some(r) => r.to_vec(),
                None => continue,
            }
        } else if theirs_only.contains(&key) {
            match t_recs {
                Some(r) => r.to_vec(),
                None => continue,
            }
        } else {
            merge_plugin_data_records(b_recs, o_recs.unwrap_or(&[]), t_recs.unwrap_or(&[]))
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
) -> PreservedFigData {
    let mut out = src.clone();
    out.node_unmodeled_fields = remap_wire_guid_map(&src.node_unmodeled_fields, guid_remap);
    out.node_field_presence = remap_wire_guid_map(&src.node_field_presence, guid_remap);
    out.derived_text = remap_wire_guid_map(&src.derived_text, guid_remap);
    out.saved_geometry = remap_wire_guid_map(&src.saved_geometry, guid_remap);
    out.plugin_data = remap_wire_guid_map(&src.plugin_data, guid_remap);
    out.shared_plugin_data = remap_wire_guid_map(&src.shared_plugin_data, guid_remap);
    out.raw_node_changes = remap_wire_guid_raw_changes(&src.raw_node_changes, guid_remap);

    out.source_to_wire = remap_node_id_map(&src.source_to_wire, remap);
    for g in out.source_to_wire.values_mut() {
        if let Some(&mapped) = guid_remap.get(g) {
            *g = mapped;
        }
    }
    for (page_id, &wg) in page_guids {
        out.source_to_wire.insert(page_id.clone(), wg);
    }
    for (id, meta) in surviving_meta {
        if let Some(wg) = meta.wire_guid {
            out.source_to_wire.insert(id.clone(), wg);
        }
    }
    out.source_to_wire
        .retain(|id, _| surviving_ids.contains(id));

    out.baseline_node_digests = remap_node_id_map(&src.baseline_node_digests, remap);
    out.baseline_node_digests
        .retain(|id, _| surviving_ids.contains(id));
    out.baseline_collection_digests
        .retain(|k, _| surviving_collections.contains(k));
    out.baseline_style_digests
        .retain(|k, _| surviving_styles.contains(k));
    out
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
    let b_s2w = base.map(|b| {
        let mut m = remap_node_id_map(&b.source_to_wire, ctx.base_remap);
        for g in m.values_mut() {
            if let Some(&mapped) = ctx.guid_plan.base_guid_remap.get(g) {
                *g = mapped;
            }
        }
        m
    });
    let mut o_s2w = remap_node_id_map(&ours.source_to_wire, ctx.ours_remap);
    for g in o_s2w.values_mut() {
        if let Some(&mapped) = ctx.guid_plan.ours_guid_remap.get(g) {
            *g = mapped;
        }
    }
    let mut t_s2w = remap_node_id_map(&theirs.source_to_wire, ctx.theirs_remap);
    for g in t_s2w.values_mut() {
        if let Some(&mapped) = ctx.guid_plan.theirs_guid_remap.get(g) {
            *g = mapped;
        }
    }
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
    for (id, meta) in ctx.surviving_meta {
        let chosen_digest = match meta.origin {
            EntityOrigin::Ours => meta
                .ours_old_id
                .as_ref()
                .and_then(|old| ours.baseline_node_digests.get(old))
                .or_else(|| {
                    meta.base_old_id
                        .as_ref()
                        .and_then(|old| base.and_then(|b| b.baseline_node_digests.get(old)))
                })
                .cloned(),
            EntityOrigin::Theirs => meta
                .theirs_old_id
                .as_ref()
                .and_then(|old| theirs.baseline_node_digests.get(old))
                .or_else(|| {
                    meta.base_old_id
                        .as_ref()
                        .and_then(|old| base.and_then(|b| b.baseline_node_digests.get(old)))
                })
                .cloned(),
            EntityOrigin::Base => meta
                .base_old_id
                .as_ref()
                .and_then(|old| base.and_then(|b| b.baseline_node_digests.get(old)))
                .cloned(),
            EntityOrigin::Merged => baseline_node_digests.get(id).cloned().or_else(|| {
                o_nd.get(id)
                    .or_else(|| t_nd.get(id))
                    .or_else(|| b_nd.as_ref().and_then(|m| m.get(id)))
                    .cloned()
            }),
        };
        if let Some(digest) = chosen_digest {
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
