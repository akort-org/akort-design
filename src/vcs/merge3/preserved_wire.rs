use std::collections::{BTreeMap, BTreeSet};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, DerivedTextSnapshot, DocumentColorProfile, NodeId, NodeRecord,
    PreservedFigData, RawBlobRef, WireGuid,
};

use super::conflict_values::MergeState;
use super::guid_reconcile::{
    SurvivingEntityMeta, WireGuidReconcilePlan, remap_wire_guid_map, remap_wire_guid_raw_changes,
};
use super::preserved_baselines::{
    merge_preserved_baselines, merge_preserved_guid_map, merge_preserved_guid_nested_map,
    merge_preserved_guid_nested2_map, merge_preserved_map, merge_preserved_plugin_data,
    remap_single_preserved,
};

fn rewrite_json_known_blob_refs(value: &mut serde_json::Value, remap: &BTreeMap<u32, u32>) -> bool {
    let mut has_unknown_collision = false;
    match value {
        serde_json::Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                if k == "commandsBlob" || k == "vectorNetworkBlob" {
                    if let Some(raw_idx) = v.as_u64().and_then(|n| u32::try_from(n).ok())
                        && let Some(&mapped) = remap.get(&raw_idx)
                    {
                        *v = serde_json::Value::from(mapped);
                    }
                } else {
                    if k.to_ascii_lowercase().contains("blob")
                        && let Some(raw_idx) = v.as_u64().and_then(|n| u32::try_from(n).ok())
                        && remap.contains_key(&raw_idx)
                    {
                        has_unknown_collision = true;
                    }
                    if rewrite_json_known_blob_refs(v, remap) {
                        has_unknown_collision = true;
                    }
                }
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                if rewrite_json_known_blob_refs(item, remap) {
                    has_unknown_collision = true;
                }
            }
        }
        _ => {}
    }
    has_unknown_collision
}

fn allocate_fresh_blob_index(used_indices: &mut BTreeSet<u32>) -> DesignResult<u32> {
    if let Some(candidate) = used_indices
        .last()
        .copied()
        .map_or(Some(0u32), |m| m.checked_add(1))
    {
        used_indices.insert(candidate);
        return Ok(candidate);
    }
    let mut expected = 0u32;
    let mut gap = None;
    for &existing in used_indices.iter() {
        if existing > expected {
            gap = Some(expected);
            break;
        }
        expected = existing.checked_add(1).ok_or_else(|| {
            DesignError::Merge(
                "blob index space exhausted while reconciling colliding blobs".to_owned(),
            )
        })?;
    }
    if let Some(found) = gap {
        used_indices.insert(found);
        return Ok(found);
    }
    Err(DesignError::Merge(
        "blob index space exhausted while reconciling colliding blobs".to_owned(),
    ))
}

pub(super) fn merge_preserved_blobs_with_remap(
    base: Option<&BTreeMap<u32, RawBlobRef>>,
    ours: &BTreeMap<u32, RawBlobRef>,
    theirs: &BTreeMap<u32, RawBlobRef>,
) -> DesignResult<(BTreeMap<u32, RawBlobRef>, BTreeMap<u32, u32>)> {
    let mut used_indices: BTreeSet<u32> = ours.keys().chain(theirs.keys()).copied().collect();
    if let Some(b) = base {
        used_indices.extend(b.keys().copied());
    }
    let all_keys: Vec<u32> = used_indices.iter().copied().collect();
    let mut out = BTreeMap::new();
    let mut theirs_blob_remap = BTreeMap::new();

    for idx in all_keys {
        let b_val = base.and_then(|m| m.get(&idx));
        let o_val = ours.get(&idx);
        let t_val = theirs.get(&idx);
        if o_val == t_val {
            if let Some(v) = o_val {
                out.insert(idx, v.clone());
            }
        } else if o_val == b_val {
            if let Some(v) = t_val {
                out.insert(idx, v.clone());
            }
        } else if t_val == b_val {
            if let Some(v) = o_val {
                out.insert(idx, v.clone());
            }
        } else {
            match (o_val, t_val) {
                (Some(ov), Some(tv)) => {
                    out.insert(idx, ov.clone());
                    if ov.sha256 != tv.sha256 || ov.bytes_b64 != tv.bytes_b64 {
                        let fresh = allocate_fresh_blob_index(&mut used_indices)?;
                        let mut remapped_blob = tv.clone();
                        remapped_blob.index = fresh;
                        out.insert(fresh, remapped_blob);
                        theirs_blob_remap.insert(idx, fresh);
                    }
                }
                (Some(ov), None) => {
                    out.insert(idx, ov.clone());
                }
                (None, Some(tv)) => {
                    out.insert(idx, tv.clone());
                }
                (None, None) => {}
            }
        }
    }

    Ok((out, theirs_blob_remap))
}

pub(super) fn remap_theirs_branch_blobs(
    theirs: &mut AkDesignDocument,
    theirs_blob_remap: &BTreeMap<u32, u32>,
) -> BTreeMap<(WireGuid, String), serde_json::Value> {
    let mut opaque_unmodeled_conflicts = BTreeMap::new();
    if theirs_blob_remap.is_empty() {
        return opaque_unmodeled_conflicts;
    }

    for node in theirs.nodes.values_mut() {
        if let Some(vec_data) = &mut node.vector {
            if let Some(idx) = &mut vec_data.network_blob_index
                && let Some(&mapped) = theirs_blob_remap.get(idx)
            {
                *idx = mapped;
            }
            for idx in &mut vec_data.fill_geometry_blobs {
                if let Some(&mapped) = theirs_blob_remap.get(idx) {
                    *idx = mapped;
                }
            }
            for idx in &mut vec_data.stroke_geometry_blobs {
                if let Some(&mapped) = theirs_blob_remap.get(idx) {
                    *idx = mapped;
                }
            }
        }
    }

    if let Some(preserved) = &mut theirs.preserved {
        for dt in preserved.derived_text.values_mut() {
            for idx in &mut dt.glyph_blobs {
                if let Some(&mapped) = theirs_blob_remap.get(idx) {
                    *idx = mapped;
                }
            }
            let _ = rewrite_json_known_blob_refs(&mut dt.raw_json, theirs_blob_remap);
        }

        let mut drop_raw_guids = Vec::new();
        for (&guid, raw_val) in &mut preserved.raw_node_changes {
            if rewrite_json_known_blob_refs(raw_val, theirs_blob_remap) {
                drop_raw_guids.push(guid);
            }
        }
        for guid in drop_raw_guids {
            preserved.raw_node_changes.remove(&guid);
        }

        for (&guid, fields) in &mut preserved.node_unmodeled_fields {
            for (field_name, field_val) in fields.iter_mut() {
                if rewrite_json_known_blob_refs(field_val, theirs_blob_remap) {
                    opaque_unmodeled_conflicts
                        .insert((guid, field_name.clone()), field_val.clone());
                }
            }
        }
    }

    opaque_unmodeled_conflicts
}

fn ensure_required_blobs_or_conflict(
    blobs: &mut BTreeMap<u32, RawBlobRef>,
    nodes: &BTreeMap<NodeId, NodeRecord>,
    derived_text: &BTreeMap<WireGuid, DerivedTextSnapshot>,
    base: Option<&PreservedFigData>,
    ours: Option<&PreservedFigData>,
    theirs: Option<&PreservedFigData>,
    state: &mut MergeState,
) {
    let mut required_blobs: BTreeSet<u32> = BTreeSet::new();
    for node in nodes.values() {
        if let Some(vec_data) = &node.vector {
            if let Some(idx) = vec_data.network_blob_index {
                required_blobs.insert(idx);
            }
            required_blobs.extend(vec_data.fill_geometry_blobs.iter().copied());
            required_blobs.extend(vec_data.stroke_geometry_blobs.iter().copied());
        }
    }
    for dt in derived_text.values() {
        required_blobs.extend(dt.glyph_blobs.iter().copied());
    }
    for blob_idx in required_blobs {
        if blobs.contains_key(&blob_idx) {
            continue;
        }
        if let Some(raw_blob) = ours
            .and_then(|o| o.blobs.get(&blob_idx))
            .or_else(|| theirs.and_then(|t| t.blobs.get(&blob_idx)))
            .or_else(|| base.and_then(|b| b.blobs.get(&blob_idx)))
        {
            blobs.insert(blob_idx, raw_blob.clone());
        } else {
            state.push_opt_serializable_conflict(
                format!("blob:{blob_idx}"),
                "existence",
                base.and_then(|b| b.blobs.get(&blob_idx)),
                ours.and_then(|o| o.blobs.get(&blob_idx)),
                theirs.and_then(|t| t.blobs.get(&blob_idx)),
            );
        }
    }
}

pub(super) struct PreservedMergeContext<'a> {
    pub(super) base_remap: &'a BTreeMap<NodeId, NodeId>,
    pub(super) ours_remap: &'a BTreeMap<NodeId, NodeId>,
    pub(super) theirs_remap: &'a BTreeMap<NodeId, NodeId>,
    pub(super) guid_plan: &'a WireGuidReconcilePlan,
    pub(super) merged_color_profile: DocumentColorProfile,
    pub(super) premerged_blobs: Option<BTreeMap<u32, RawBlobRef>>,
    pub(super) theirs_opaque_blob_conflicts: &'a BTreeMap<(WireGuid, String), serde_json::Value>,
    pub(super) surviving_ids: &'a BTreeSet<NodeId>,
    pub(super) surviving_collections: &'a BTreeSet<String>,
    pub(super) surviving_styles: &'a BTreeSet<String>,
    pub(super) surviving_meta: &'a BTreeMap<NodeId, SurvivingEntityMeta>,
}

pub(super) fn merge_preserved(
    base: Option<&PreservedFigData>,
    ours: Option<&PreservedFigData>,
    theirs: Option<&PreservedFigData>,
    mut ctx: PreservedMergeContext<'_>,
    nodes: &BTreeMap<NodeId, NodeRecord>,
    state: &mut MergeState,
) -> Option<PreservedFigData> {
    let mut merged_out = match (base, ours, theirs) {
        (None, None, None) | (Some(_), None, None) => None,
        (None, Some(o), None) => Some(remap_single_preserved(
            o,
            ctx.ours_remap,
            &ctx.guid_plan.ours_guid_remap,
            &ctx.guid_plan.page_guids,
            ctx.surviving_ids,
            ctx.surviving_collections,
            ctx.surviving_styles,
            ctx.surviving_meta,
        )),
        (None, None, Some(t)) => Some(remap_single_preserved(
            t,
            ctx.theirs_remap,
            &ctx.guid_plan.theirs_guid_remap,
            &ctx.guid_plan.page_guids,
            ctx.surviving_ids,
            ctx.surviving_collections,
            ctx.surviving_styles,
            ctx.surviving_meta,
        )),
        (Some(b), Some(o), None) => {
            if o == b && ctx.guid_plan.surviving_ours_only_guids.is_empty() {
                None
            } else {
                Some(remap_single_preserved(
                    o,
                    ctx.ours_remap,
                    &ctx.guid_plan.ours_guid_remap,
                    &ctx.guid_plan.page_guids,
                    ctx.surviving_ids,
                    ctx.surviving_collections,
                    ctx.surviving_styles,
                    ctx.surviving_meta,
                ))
            }
        }
        (Some(b), None, Some(t)) => {
            if t == b && ctx.guid_plan.surviving_theirs_only_guids.is_empty() {
                None
            } else {
                Some(remap_single_preserved(
                    t,
                    ctx.theirs_remap,
                    &ctx.guid_plan.theirs_guid_remap,
                    &ctx.guid_plan.page_guids,
                    ctx.surviving_ids,
                    ctx.surviving_collections,
                    ctx.surviving_styles,
                    ctx.surviving_meta,
                ))
            }
        }
        (b_opt, Some(o), Some(t)) => {
            let schema_blob = if o.schema_blob == t.schema_blob {
                Some(o.schema_blob.clone())
            } else if b_opt.is_some_and(|b| o.schema_blob == b.schema_blob) {
                Some(t.schema_blob.clone())
            } else if b_opt.is_some_and(|b| t.schema_blob == b.schema_blob) {
                Some(o.schema_blob.clone())
            } else if o.schema_blob.is_empty() {
                Some(t.schema_blob.clone())
            } else if t.schema_blob.is_empty() {
                Some(o.schema_blob.clone())
            } else {
                None
            };

            let container_version = if o.container_version == t.container_version {
                Some(o.container_version)
            } else if b_opt.is_some_and(|b| o.container_version == b.container_version) {
                Some(t.container_version)
            } else if b_opt.is_some_and(|b| t.container_version == b.container_version) {
                Some(o.container_version)
            } else if o.container_version == 0 {
                Some(t.container_version)
            } else if t.container_version == 0 {
                Some(o.container_version)
            } else {
                None
            };

            // Keep ours remapped if binary schemas/versions diverged incompatibly, while retaining premerged blobs.
            let (Some(schema_blob), Some(container_version)) = (schema_blob, container_version)
            else {
                let mut fallback = remap_single_preserved(
                    o,
                    ctx.ours_remap,
                    &ctx.guid_plan.ours_guid_remap,
                    &ctx.guid_plan.page_guids,
                    ctx.surviving_ids,
                    ctx.surviving_collections,
                    ctx.surviving_styles,
                    ctx.surviving_meta,
                );
                if let Some(merged_blobs) = ctx.premerged_blobs.take() {
                    fallback.blobs = merged_blobs;
                }
                ensure_required_blobs_or_conflict(
                    &mut fallback.blobs,
                    nodes,
                    &fallback.derived_text,
                    b_opt,
                    Some(o),
                    Some(t),
                    state,
                );
                return Some(fallback);
            };

            let color_profile = if o.color_profile == t.color_profile {
                o.color_profile
            } else if b_opt.is_some_and(|b| o.color_profile == b.color_profile) {
                t.color_profile
            } else if b_opt.is_some_and(|b| t.color_profile == b.color_profile) {
                o.color_profile
            } else {
                ctx.merged_color_profile
            };

            let blobs = ctx.premerged_blobs.take().unwrap_or_else(|| {
                merge_preserved_map(b_opt.map(|b| &b.blobs), &o.blobs, &t.blobs)
            });

            let b_unmodeled = b_opt.map(|b| {
                remap_wire_guid_map(&b.node_unmodeled_fields, &ctx.guid_plan.base_guid_remap)
            });
            let o_unmodeled =
                remap_wire_guid_map(&o.node_unmodeled_fields, &ctx.guid_plan.ours_guid_remap);
            let t_unmodeled =
                remap_wire_guid_map(&t.node_unmodeled_fields, &ctx.guid_plan.theirs_guid_remap);
            let (node_unmodeled_fields, _) = merge_preserved_guid_nested_map(
                b_unmodeled.as_ref(),
                &o_unmodeled,
                &t_unmodeled,
                &ctx.guid_plan.surviving_ours_only_guids,
                &ctx.guid_plan.surviving_theirs_only_guids,
            );

            for ((raw_guid, field_name), conflict_val) in ctx.theirs_opaque_blob_conflicts {
                let mapped_guid = ctx
                    .guid_plan
                    .theirs_guid_remap
                    .get(raw_guid)
                    .copied()
                    .unwrap_or(*raw_guid);
                if node_unmodeled_fields
                    .get(&mapped_guid)
                    .and_then(|fields| fields.get(field_name))
                    == Some(conflict_val)
                {
                    state.push_opt_serializable_conflict(
                        format!("preserved:{mapped_guid}"),
                        format!("node_unmodeled_fields.{field_name}"),
                        None::<&serde_json::Value>,
                        None::<&serde_json::Value>,
                        Some(conflict_val),
                    );
                }
            }

            let b_presence = b_opt.map(|b| {
                remap_wire_guid_map(&b.node_field_presence, &ctx.guid_plan.base_guid_remap)
            });
            let o_presence =
                remap_wire_guid_map(&o.node_field_presence, &ctx.guid_plan.ours_guid_remap);
            let t_presence =
                remap_wire_guid_map(&t.node_field_presence, &ctx.guid_plan.theirs_guid_remap);
            let (node_field_presence, _) = merge_preserved_guid_map(
                b_presence.as_ref(),
                &o_presence,
                &t_presence,
                &ctx.guid_plan.surviving_ours_only_guids,
                &ctx.guid_plan.surviving_theirs_only_guids,
            );

            let b_dt =
                b_opt.map(|b| remap_wire_guid_map(&b.derived_text, &ctx.guid_plan.base_guid_remap));
            let o_dt = remap_wire_guid_map(&o.derived_text, &ctx.guid_plan.ours_guid_remap);
            let t_dt = remap_wire_guid_map(&t.derived_text, &ctx.guid_plan.theirs_guid_remap);
            let (derived_text, _) = merge_preserved_guid_map(
                b_dt.as_ref(),
                &o_dt,
                &t_dt,
                &ctx.guid_plan.surviving_ours_only_guids,
                &ctx.guid_plan.surviving_theirs_only_guids,
            );

            let b_geom = b_opt
                .map(|b| remap_wire_guid_map(&b.saved_geometry, &ctx.guid_plan.base_guid_remap));
            let o_geom = remap_wire_guid_map(&o.saved_geometry, &ctx.guid_plan.ours_guid_remap);
            let t_geom = remap_wire_guid_map(&t.saved_geometry, &ctx.guid_plan.theirs_guid_remap);
            let (saved_geometry, _) = merge_preserved_guid_map(
                b_geom.as_ref(),
                &o_geom,
                &t_geom,
                &ctx.guid_plan.surviving_ours_only_guids,
                &ctx.guid_plan.surviving_theirs_only_guids,
            );

            let b_plugin =
                b_opt.map(|b| remap_wire_guid_map(&b.plugin_data, &ctx.guid_plan.base_guid_remap));
            let o_plugin = remap_wire_guid_map(&o.plugin_data, &ctx.guid_plan.ours_guid_remap);
            let t_plugin = remap_wire_guid_map(&t.plugin_data, &ctx.guid_plan.theirs_guid_remap);
            let plugin_data = merge_preserved_plugin_data(
                b_plugin.as_ref(),
                &o_plugin,
                &t_plugin,
                &ctx.guid_plan.surviving_ours_only_guids,
                &ctx.guid_plan.surviving_theirs_only_guids,
            );

            let b_shared_plugin = b_opt.map(|b| {
                remap_wire_guid_map(&b.shared_plugin_data, &ctx.guid_plan.base_guid_remap)
            });
            let o_shared_plugin =
                remap_wire_guid_map(&o.shared_plugin_data, &ctx.guid_plan.ours_guid_remap);
            let t_shared_plugin =
                remap_wire_guid_map(&t.shared_plugin_data, &ctx.guid_plan.theirs_guid_remap);
            let shared_plugin_data = merge_preserved_guid_nested2_map(
                b_shared_plugin.as_ref(),
                &o_shared_plugin,
                &t_shared_plugin,
                &ctx.guid_plan.surviving_ours_only_guids,
                &ctx.guid_plan.surviving_theirs_only_guids,
            );

            let b_raw = b_opt.map(|b| {
                remap_wire_guid_raw_changes(&b.raw_node_changes, &ctx.guid_plan.base_guid_remap)
            });
            let o_raw =
                remap_wire_guid_raw_changes(&o.raw_node_changes, &ctx.guid_plan.ours_guid_remap);
            let t_raw =
                remap_wire_guid_raw_changes(&t.raw_node_changes, &ctx.guid_plan.theirs_guid_remap);
            let (mut raw_node_changes, raw_from_theirs) = merge_preserved_guid_map(
                b_raw.as_ref(),
                &o_raw,
                &t_raw,
                &ctx.guid_plan.surviving_ours_only_guids,
                &ctx.guid_plan.surviving_theirs_only_guids,
            );
            for reminted in &ctx.guid_plan.reminted_guids {
                raw_node_changes.remove(reminted);
            }

            // Drop stale raw_node_changes whenever merged sidecars diverge from the kept raw side.
            let stale_raw_guids: Vec<WireGuid> = raw_node_changes
                .keys()
                .copied()
                .filter(|guid| {
                    if raw_from_theirs.contains(guid) {
                        plugin_data.get(guid) != t_plugin.get(guid)
                            || shared_plugin_data.get(guid) != t_shared_plugin.get(guid)
                            || derived_text.get(guid) != t_dt.get(guid)
                            || node_unmodeled_fields.get(guid) != t_unmodeled.get(guid)
                    } else {
                        plugin_data.get(guid) != o_plugin.get(guid)
                            || shared_plugin_data.get(guid) != o_shared_plugin.get(guid)
                            || derived_text.get(guid) != o_dt.get(guid)
                            || node_unmodeled_fields.get(guid) != o_unmodeled.get(guid)
                    }
                })
                .collect();
            for guid in stale_raw_guids {
                raw_node_changes.remove(&guid);
            }

            let baselines = merge_preserved_baselines(b_opt, o, t, &ctx);

            Some(PreservedFigData {
                schema_blob,
                container_version,
                color_profile,
                node_unmodeled_fields,
                node_field_presence,
                derived_text,
                saved_geometry,
                blobs,
                resource_guids: merge_preserved_map(
                    b_opt.map(|b| &b.resource_guids),
                    &o.resource_guids,
                    &t.resource_guids,
                ),
                mode_order: merge_preserved_map(
                    b_opt.map(|b| &b.mode_order),
                    &o.mode_order,
                    &t.mode_order,
                ),
                plugin_data,
                shared_plugin_data,
                raw_node_changes,
                preserved_videos: merge_preserved_map(
                    b_opt.map(|b| &b.preserved_videos),
                    &o.preserved_videos,
                    &t.preserved_videos,
                ),
                asset_wire_to_sha256: merge_preserved_map(
                    b_opt.map(|b| &b.asset_wire_to_sha256),
                    &o.asset_wire_to_sha256,
                    &t.asset_wire_to_sha256,
                ),
                source_to_wire: baselines.source_to_wire,
                baseline_node_digests: baselines.baseline_node_digests,
                baseline_collection_digests: baselines.baseline_collection_digests,
                baseline_variable_digests: baselines.baseline_variable_digests,
                baseline_style_digests: baselines.baseline_style_digests,
            })
        }
    };
    if let Some(p) = &mut merged_out {
        ensure_required_blobs_or_conflict(
            &mut p.blobs,
            nodes,
            &p.derived_text,
            base,
            ours,
            theirs,
            state,
        );
    }
    merged_out
}
