use std::collections::{BTreeMap, BTreeSet};

use crate::error::{DesignError, DesignResult};
use crate::ir::hash::sha256_hex;
use crate::ir::{
    DiffValue, DocumentColorProfile, NodeId, NodeRecord, PreservedFigData, RawBlobRef,
    RawWireField, WireGuid,
};
use crate::kiwi::convert::settled_level;
use crate::kiwi::schema_table::{
    KiwiSchema, SchemaTranscodeError, decode_message_exact_with_limits,
    encode_message_strict_with_budget, try_transcode_value_between_schemas_with_budget,
};
use crate::kiwi::stream::WireStoreReader;
use crate::limits::{DesignLimits, RequestMemoryBudget};

use super::conflict_values::MergeState;
use super::guid_reconcile::{
    BranchWireCtx, ResolvedSchema, SurvivingEntityMeta, WireGuidReconcilePlan,
    allocate_fresh_blob_index, collect_required_blobs, push_transcode_conflict,
    read_wire_blob_as_raw_ref, remap_wire_guid_map, resolve_schema,
    resolve_target_container_version, resolve_target_schema_blob,
};
use super::preserved_baselines::{
    canonical_bare_blob_entry_sha256, collect_stale_wire_guids, merge_preserved_baselines,
    merge_preserved_guid_map, merge_preserved_guid_nested_map, merge_preserved_guid_nested2_map,
    merge_preserved_map, merge_preserved_plugin_data, remap_single_preserved,
    remap_symbol_text_map, transcode_merged_sidecars,
};
use super::preserved_wire_store::{WireStoreMergeArgs, merge_wire_stores};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BlobBranch {
    Base,
    Ours,
    Theirs,
}

#[derive(Debug, Clone)]
pub(super) enum PlannedBlob {
    WireRef {
        branch: BlobBranch,
        src_index: u32,
        dedup_sha256: Option<String>,
        raw_entry_sha256: String,
        transcode_error: Option<SchemaTranscodeError>,
    },
    Extra {
        raw: RawBlobRef,
        canonical_entry_sha256: Option<String>,
    },
}

#[derive(Debug, Clone, Default)]
pub(super) struct MergedBlobPlan {
    pub(super) blobs: BTreeMap<u32, PlannedBlob>,
}

pub(super) fn rescue_required_wire_blobs(
    branches: [(BlobBranch, Option<&BranchWireCtx<'_>>); 3],
    target_schema_blob: &[u8],
    blob_plan: &mut MergedBlobPlan,
    required: BTreeSet<u32>,
    state: &mut MergeState,
) -> DesignResult<()> {
    for idx in required {
        if blob_plan.blobs.contains_key(&idx) {
            continue;
        }
        let mut found = None;
        for (branch, ctx_opt) in branches {
            let Some(ctx) = ctx_opt else {
                continue;
            };
            if ctx.preserved.wire_store.has_blob(idx) {
                let rd = ctx.reader()?;
                let entry = rd
                    .blob_entry_bytes(&ctx.preserved.wire_store, idx)?
                    .unwrap_or(&[]);
                let raw_entry_sha256 = sha256_hex(entry);
                found = Some(PlannedBlob::WireRef {
                    branch,
                    src_index: idx,
                    dedup_sha256: (ctx.preserved.schema_blob == target_schema_blob)
                        .then(|| raw_entry_sha256.clone()),
                    raw_entry_sha256,
                    transcode_error: None,
                });
                break;
            }
            if let Some(raw) = ctx.preserved.extra_blobs.get(&idx) {
                found = Some(PlannedBlob::Extra {
                    raw: raw.clone(),
                    canonical_entry_sha256: None,
                });
                break;
            }
        }
        if let Some(planned) = found {
            blob_plan.blobs.insert(idx, planned);
        } else {
            state.push_conflict(
                format!("blob:{idx}"),
                "existence",
                DiffValue::Null,
                DiffValue::Null,
                DiffValue::Null,
            );
        }
    }
    Ok(())
}

fn collect_branch_blobs(
    branch: BlobBranch,
    preserved: &PreservedFigData,
    target: Option<(&[u8], &KiwiSchema)>,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<BTreeMap<u32, PlannedBlob>> {
    let mut out = BTreeMap::new();
    if !preserved.wire_store.blob_slices.is_empty() {
        let src_resolved = resolve_schema(&preserved.schema_blob, budget, limits)?;
        let src_sc = src_resolved.as_schema();
        let reader = WireStoreReader::open(src_sc, &preserved.wire_store, budget, limits)?;
        for i in 0..preserved.wire_store.blob_slices.len() {
            let idx = u32::try_from(i)
                .map_err(|_| DesignError::Codec("wire blob index overflow".to_owned()))?;
            let entry = reader
                .blob_entry_bytes(&preserved.wire_store, idx)?
                .unwrap_or(&[]);
            let raw_entry_sha256 = sha256_hex(entry);
            let (dedup_sha256, transcode_error) = match target {
                Some((target_blob, _)) if preserved.schema_blob == target_blob => {
                    (Some(raw_entry_sha256.clone()), None)
                }
                Some((_, dst_sc)) => {
                    let (bval, bres) =
                        decode_message_exact_with_limits(src_sc, "Blob", entry, budget, limits)?;
                    match try_transcode_value_between_schemas_with_budget(
                        src_sc, dst_sc, "Blob", &bval, budget,
                    )? {
                        Ok((tc, tres)) => {
                            let (enc, eres) =
                                encode_message_strict_with_budget(dst_sc, "Blob", &tc, budget)?;
                            let sha = sha256_hex(&enc);
                            drop((bval, bres, tc, tres, enc, eres));
                            (Some(sha), None)
                        }
                        Err(tc_err) => {
                            drop((bval, bres));
                            (None, Some(tc_err))
                        }
                    }
                }
                None => (None, None),
            };
            out.insert(
                idx,
                PlannedBlob::WireRef {
                    branch,
                    src_index: idx,
                    dedup_sha256,
                    raw_entry_sha256,
                    transcode_error,
                },
            );
        }
    }
    for (&idx, raw) in &preserved.extra_blobs {
        if let std::collections::btree_map::Entry::Vacant(e) = out.entry(idx) {
            let canonical_entry_sha256 = match target {
                Some((_, dst_sc)) => canonical_bare_blob_entry_sha256(dst_sc, raw, budget)?,
                None => None,
            };
            e.insert(PlannedBlob::Extra {
                raw: raw.clone(),
                canonical_entry_sha256,
            });
        }
    }
    Ok(out)
}

fn planned_blob_equal(
    a: Option<&PlannedBlob>,
    b: Option<&PlannedBlob>,
    schemas_match: bool,
) -> bool {
    match (a, b) {
        (None, None) => true,
        (
            Some(PlannedBlob::WireRef {
                dedup_sha256: Some(sa),
                ..
            }),
            Some(PlannedBlob::WireRef {
                dedup_sha256: Some(sb),
                ..
            }),
        ) => sa == sb,
        (
            Some(PlannedBlob::WireRef {
                dedup_sha256: None,
                raw_entry_sha256: ra,
                ..
            }),
            Some(PlannedBlob::WireRef {
                dedup_sha256: None,
                raw_entry_sha256: rb,
                ..
            }),
        ) => schemas_match && ra == rb,
        (Some(PlannedBlob::Extra { raw: ea, .. }), Some(PlannedBlob::Extra { raw: eb, .. })) => {
            ea.sha256 == eb.sha256 && ea.bytes_b64 == eb.bytes_b64
        }
        (
            Some(PlannedBlob::WireRef {
                dedup_sha256: Some(ws),
                ..
            }),
            Some(PlannedBlob::Extra {
                canonical_entry_sha256: Some(cs),
                ..
            }),
        )
        | (
            Some(PlannedBlob::Extra {
                canonical_entry_sha256: Some(cs),
                ..
            }),
            Some(PlannedBlob::WireRef {
                dedup_sha256: Some(ws),
                ..
            }),
        ) => ws == cs,
        _ => false,
    }
}

fn planned_blob_sha(blob: &PlannedBlob) -> Option<&str> {
    match blob {
        PlannedBlob::WireRef { dedup_sha256, .. } => dedup_sha256.as_deref(),
        PlannedBlob::Extra {
            canonical_entry_sha256: Some(sha),
            ..
        } => Some(sha.as_str()),
        PlannedBlob::Extra { raw, .. } if !raw.sha256.is_empty() => Some(raw.sha256.as_str()),
        PlannedBlob::Extra { .. } => None,
    }
}

fn find_dedup_index(
    by_sha: &BTreeMap<String, u32>,
    out: &BTreeMap<u32, PlannedBlob>,
    cand: &PlannedBlob,
) -> Option<u32> {
    let &existing = by_sha.get(planned_blob_sha(cand)?)?;
    planned_blob_equal(out.get(&existing), Some(cand), false).then_some(existing)
}

fn place_planned_blob(
    idx: u32,
    v: PlannedBlob,
    by_sha: &mut BTreeMap<String, u32>,
    reserved_indices: &mut BTreeSet<u32>,
    out: &mut BTreeMap<u32, PlannedBlob>,
) {
    if let Some(sha) = planned_blob_sha(&v) {
        by_sha.entry(sha.to_owned()).or_insert(idx);
    }
    reserved_indices.insert(idx);
    out.insert(idx, v);
}

pub(super) fn merge_preserved_blobs_with_remap(
    base: Option<&PreservedFigData>,
    ours: &PreservedFigData,
    theirs: &PreservedFigData,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<(MergedBlobPlan, BTreeMap<u32, u32>)> {
    let any_wire_blobs = !ours.wire_store.blob_slices.is_empty()
        || !theirs.wire_store.blob_slices.is_empty()
        || base.is_some_and(|b| !b.wire_store.blob_slices.is_empty());
    let target_blob = resolve_target_schema_blob(base, ours, theirs);
    let target_resolved = if any_wire_blobs {
        target_blob
            .as_deref()
            .map(|tb| resolve_schema(tb, budget, limits))
            .transpose()?
    } else {
        None
    };
    let target_ref = target_blob
        .as_deref()
        .zip(target_resolved.as_ref().map(ResolvedSchema::as_schema));
    let b_map = base
        .map(|b| collect_branch_blobs(BlobBranch::Base, b, target_ref, budget, limits))
        .transpose()?;
    let o_map = collect_branch_blobs(BlobBranch::Ours, ours, target_ref, budget, limits)?;
    let t_map = collect_branch_blobs(BlobBranch::Theirs, theirs, target_ref, budget, limits)?;

    let mut all_keys: BTreeSet<u32> = o_map.keys().chain(t_map.keys()).copied().collect();
    let mut reserved_indices: BTreeSet<u32> = o_map.keys().copied().collect();
    if let Some(b) = &b_map {
        all_keys.extend(b.keys().copied());
        reserved_indices.extend(b.keys().copied());
    }
    let prefer_theirs_on_eq = target_blob
        .as_deref()
        .is_some_and(|target| ours.schema_blob != target && theirs.schema_blob == target);
    let o_t_same_sc = ours.schema_blob == theirs.schema_blob;
    let o_b_same_sc = base.is_some_and(|b| ours.schema_blob == b.schema_blob);
    let t_b_same_sc = base.is_some_and(|b| theirs.schema_blob == b.schema_blob);

    let (mut out, mut by_sha, mut theirs_remap, mut deferred) = (
        BTreeMap::new(),
        BTreeMap::new(),
        BTreeMap::new(),
        Vec::new(),
    );

    for idx in all_keys {
        let b_val = b_map.as_ref().and_then(|m| m.get(&idx));
        let (o_val, t_val) = (o_map.get(&idx), t_map.get(&idx));
        if planned_blob_equal(o_val, t_val, o_t_same_sc) {
            if let Some(v) = if prefer_theirs_on_eq {
                t_val.or(o_val)
            } else {
                o_val
            } {
                place_planned_blob(idx, v.clone(), &mut by_sha, &mut reserved_indices, &mut out);
            }
        } else if planned_blob_equal(o_val, b_val, o_b_same_sc) {
            if let Some(tv) = t_val {
                if b_val.is_none()
                    && let Some(existing) = find_dedup_index(&by_sha, &out, tv)
                {
                    if existing != idx {
                        theirs_remap.insert(idx, existing);
                    }
                } else {
                    place_planned_blob(
                        idx,
                        tv.clone(),
                        &mut by_sha,
                        &mut reserved_indices,
                        &mut out,
                    );
                }
            }
        } else if planned_blob_equal(t_val, b_val, t_b_same_sc) {
            if let Some(ov) = o_val {
                place_planned_blob(
                    idx,
                    ov.clone(),
                    &mut by_sha,
                    &mut reserved_indices,
                    &mut out,
                );
            }
        } else if let (Some(ov), Some(tv)) = (o_val, t_val) {
            place_planned_blob(
                idx,
                ov.clone(),
                &mut by_sha,
                &mut reserved_indices,
                &mut out,
            );
            deferred.push((idx, tv.clone()));
        } else if let Some(v) = o_val.or(t_val) {
            place_planned_blob(idx, v.clone(), &mut by_sha, &mut reserved_indices, &mut out);
        }
    }

    for (idx, tv) in deferred {
        if let Some(existing) = find_dedup_index(&by_sha, &out, &tv) {
            if existing != idx {
                theirs_remap.insert(idx, existing);
            }
            continue;
        }
        let fresh = allocate_fresh_blob_index(&mut reserved_indices)?;
        let placed = match tv {
            PlannedBlob::Extra {
                mut raw,
                canonical_entry_sha256,
            } => {
                raw.index = fresh;
                PlannedBlob::Extra {
                    raw,
                    canonical_entry_sha256,
                }
            }
            wire @ PlannedBlob::WireRef { .. } => wire,
        };
        place_planned_blob(fresh, placed, &mut by_sha, &mut reserved_indices, &mut out);
        theirs_remap.insert(idx, fresh);
    }
    Ok((MergedBlobPlan { blobs: out }, theirs_remap))
}

#[allow(clippy::too_many_arguments)]
fn materialize_plan_into_fallback(
    fallback: &mut PreservedFigData,
    plan: &MergedBlobPlan,
    base: Option<&PreservedFigData>,
    ours: &PreservedFigData,
    theirs: &PreservedFigData,
    emit_transcode_conflicts: bool,
    state: &mut MergeState,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<()> {
    let mut new_extra = BTreeMap::new();
    for (&idx, planned) in &plan.blobs {
        if emit_transcode_conflicts
            && let PlannedBlob::WireRef {
                transcode_error: Some(tc_err),
                ..
            } = planned
        {
            push_transcode_conflict(&format!("blob:{idx}"), None, tc_err, state);
        }
        if fallback.wire_store.has_blob(idx) {
            continue;
        }
        match planned {
            PlannedBlob::Extra { raw, .. } => {
                let mut cloned = raw.clone();
                cloned.index = idx;
                new_extra.insert(idx, cloned);
            }
            PlannedBlob::WireRef {
                branch,
                src_index,
                raw_entry_sha256,
                transcode_error,
                ..
            } => {
                let src = match branch {
                    BlobBranch::Base => base,
                    BlobBranch::Ours => Some(ours),
                    BlobBranch::Theirs => Some(theirs),
                };
                if let Some(p) = src
                    && let Some(raw) =
                        read_wire_blob_as_raw_ref(p, *src_index, idx, budget, limits)?
                {
                    if (!emit_transcode_conflicts || transcode_error.is_none())
                        && let Ok(sc) = resolve_schema(&p.schema_blob, budget, limits)
                        && canonical_bare_blob_entry_sha256(sc.as_schema(), &raw, budget)?
                            .as_deref()
                            != Some(raw_entry_sha256.as_str())
                    {
                        state.push_conflict(
                            format!("blob:{idx}"),
                            "preserved.wire_schema",
                            DiffValue::Null,
                            DiffValue::String(
                                "fallback extra_blobs cannot represent Blob metadata".to_owned(),
                            ),
                            DiffValue::String(raw_entry_sha256.clone()),
                        );
                    }
                    new_extra.insert(idx, raw);
                }
            }
        }
    }
    fallback.extra_blobs = new_extra;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn ensure_required_blobs_on_preserved(
    preserved: &mut PreservedFigData,
    nodes: &BTreeMap<NodeId, NodeRecord>,
    base: Option<&PreservedFigData>,
    ours: Option<&PreservedFigData>,
    theirs: Option<&PreservedFigData>,
    state: &mut MergeState,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<()> {
    for blob_idx in collect_required_blobs(nodes, &preserved.derived_text) {
        if preserved.has_blob(blob_idx) {
            continue;
        }
        let mut rescued = None;
        for src in [ours, theirs, base].into_iter().flatten() {
            if let Some(raw) = src.extra_blobs.get(&blob_idx) {
                rescued = Some(raw.clone());
                break;
            }
            if let Some(raw) = read_wire_blob_as_raw_ref(src, blob_idx, blob_idx, budget, limits)? {
                rescued = Some(raw);
                break;
            }
        }
        if let Some(raw) = rescued {
            preserved.extra_blobs.insert(blob_idx, raw);
        } else {
            state.push_conflict(
                format!("blob:{blob_idx}"),
                "existence",
                DiffValue::Null,
                DiffValue::Null,
                DiffValue::Null,
            );
        }
    }
    Ok(())
}

pub(super) struct PreservedMergeContext<'a> {
    pub(super) base_remap: &'a BTreeMap<NodeId, NodeId>,
    pub(super) ours_remap: &'a BTreeMap<NodeId, NodeId>,
    pub(super) theirs_remap: &'a BTreeMap<NodeId, NodeId>,
    pub(super) guid_plan: &'a WireGuidReconcilePlan,
    pub(super) merged_color_profile: DocumentColorProfile,
    pub(super) premerged_blobs: Option<MergedBlobPlan>,
    pub(super) theirs_blob_remap: &'a BTreeMap<u32, u32>,
    pub(super) theirs_opaque_blob_conflicts: &'a BTreeMap<(WireGuid, String), RawWireField>,
    pub(super) surviving_ids: &'a BTreeSet<NodeId>,
    pub(super) surviving_collections: &'a BTreeSet<String>,
    pub(super) surviving_styles: &'a BTreeSet<String>,
    pub(super) surviving_meta: &'a BTreeMap<NodeId, SurvivingEntityMeta>,
}

type RemappedGuidMaps<V> = (
    Option<BTreeMap<WireGuid, V>>,
    BTreeMap<WireGuid, V>,
    BTreeMap<WireGuid, V>,
);

fn remap_branch_guid_maps<V: Clone>(
    base: Option<&BTreeMap<WireGuid, V>>,
    ours: &BTreeMap<WireGuid, V>,
    theirs: &BTreeMap<WireGuid, V>,
    gp: &WireGuidReconcilePlan,
) -> RemappedGuidMaps<V> {
    (
        base.map(|b| remap_wire_guid_map(b, &gp.base_guid_remap)),
        remap_wire_guid_map(ours, &gp.ours_guid_remap),
        remap_wire_guid_map(theirs, &gp.theirs_guid_remap),
    )
}

#[allow(clippy::too_many_arguments)]
fn finalize_single_preserved(
    src: &PreservedFigData,
    remap: &BTreeMap<NodeId, NodeId>,
    guid_remap: &BTreeMap<WireGuid, WireGuid>,
    ctx: &PreservedMergeContext<'_>,
    nodes: &BTreeMap<NodeId, NodeRecord>,
    base: Option<&PreservedFigData>,
    ours: Option<&PreservedFigData>,
    theirs: Option<&PreservedFigData>,
    state: &mut MergeState,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<Option<PreservedFigData>> {
    let mut out = remap_single_preserved(
        src,
        remap,
        guid_remap,
        &ctx.guid_plan.page_guids,
        ctx.surviving_ids,
        ctx.surviving_collections,
        ctx.surviving_styles,
        ctx.surviving_meta,
        budget,
        limits,
    )?;
    ensure_required_blobs_on_preserved(&mut out, nodes, base, ours, theirs, state, budget, limits)?;
    Ok(Some(out))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn merge_preserved(
    base: Option<&PreservedFigData>,
    ours: Option<&PreservedFigData>,
    theirs: Option<&PreservedFigData>,
    mut ctx: PreservedMergeContext<'_>,
    nodes: &BTreeMap<NodeId, NodeRecord>,
    state: &mut MergeState,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<Option<PreservedFigData>> {
    match (base, ours, theirs) {
        (None, None, None) | (Some(_), None, None) => Ok(None),
        (None, Some(o), None) => finalize_single_preserved(
            o,
            ctx.ours_remap,
            &ctx.guid_plan.ours_guid_remap,
            &ctx,
            nodes,
            base,
            ours,
            theirs,
            state,
            budget,
            limits,
        ),
        (None, None, Some(t)) => finalize_single_preserved(
            t,
            ctx.theirs_remap,
            &ctx.guid_plan.theirs_guid_remap,
            &ctx,
            nodes,
            base,
            ours,
            theirs,
            state,
            budget,
            limits,
        ),
        (Some(b), Some(o), None) => {
            if o == b && ctx.guid_plan.surviving_ours_only_guids.is_empty() {
                return Ok(None);
            }
            finalize_single_preserved(
                o,
                ctx.ours_remap,
                &ctx.guid_plan.ours_guid_remap,
                &ctx,
                nodes,
                base,
                ours,
                theirs,
                state,
                budget,
                limits,
            )
        }
        (Some(b), None, Some(t)) => {
            if t == b && ctx.guid_plan.surviving_theirs_only_guids.is_empty() {
                return Ok(None);
            }
            finalize_single_preserved(
                t,
                ctx.theirs_remap,
                &ctx.guid_plan.theirs_guid_remap,
                &ctx,
                nodes,
                base,
                ours,
                theirs,
                state,
                budget,
                limits,
            )
        }
        (b_opt, Some(o), Some(t)) => {
            let schema_blob = resolve_target_schema_blob(b_opt, o, t);
            let container_version = resolve_target_container_version(b_opt, o, t);

            // Retain remapped ours + premerged blobs when binary schemas or container versions diverge incompatibly.
            let schema_compatible = schema_blob.is_some();
            let (Some(schema_blob), Some(container_version)) = (schema_blob, container_version)
            else {
                if !schema_compatible {
                    state.push_conflict(
                        "preserved:schema",
                        "preserved.wire_schema",
                        b_opt.map_or(DiffValue::Null, |b| {
                            DiffValue::String(sha256_hex(&b.schema_blob))
                        }),
                        DiffValue::String(sha256_hex(&o.schema_blob)),
                        DiffValue::String(sha256_hex(&t.schema_blob)),
                    );
                }
                let mut fallback = remap_single_preserved(
                    o,
                    ctx.ours_remap,
                    &ctx.guid_plan.ours_guid_remap,
                    &ctx.guid_plan.page_guids,
                    ctx.surviving_ids,
                    ctx.surviving_collections,
                    ctx.surviving_styles,
                    ctx.surviving_meta,
                    budget,
                    limits,
                )?;
                if let Some(plan) = ctx.premerged_blobs.take() {
                    materialize_plan_into_fallback(
                        &mut fallback,
                        &plan,
                        b_opt,
                        o,
                        t,
                        schema_compatible,
                        state,
                        budget,
                        limits,
                    )?;
                }
                ensure_required_blobs_on_preserved(
                    &mut fallback,
                    nodes,
                    b_opt,
                    Some(o),
                    Some(t),
                    state,
                    budget,
                    limits,
                )?;
                return Ok(Some(fallback));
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

            let gp = ctx.guid_plan;
            let (b_unm, o_unm, t_unm) = remap_branch_guid_maps(
                b_opt.map(|b| &b.node_unmodeled_fields),
                &o.node_unmodeled_fields,
                &t.node_unmodeled_fields,
                gp,
            );
            let mut node_unmodeled_fields = merge_preserved_guid_nested_map(
                b_unm.as_ref(),
                &o_unm,
                &t_unm,
                &gp.surviving_ours_only_guids,
                &gp.surviving_theirs_only_guids,
            );
            for ((raw_guid, field_name), conflict_val) in ctx.theirs_opaque_blob_conflicts {
                let mapped_guid = gp
                    .theirs_guid_remap
                    .get(raw_guid)
                    .copied()
                    .unwrap_or(*raw_guid);
                if node_unmodeled_fields
                    .get(&mapped_guid)
                    .and_then(|fields| fields.get(field_name))
                    == Some(conflict_val)
                {
                    state.push_conflict(
                        format!("preserved:{mapped_guid}"),
                        format!("node_unmodeled_fields.{field_name}"),
                        DiffValue::Null,
                        DiffValue::Null,
                        DiffValue::from_serializable(conflict_val),
                    );
                }
            }

            let (b_pres, o_pres, t_pres) = remap_branch_guid_maps(
                b_opt.map(|b| &b.node_field_presence),
                &o.node_field_presence,
                &t.node_field_presence,
                gp,
            );
            let node_field_presence = merge_preserved_guid_map(
                b_pres.as_ref(),
                &o_pres,
                &t_pres,
                &gp.surviving_ours_only_guids,
                &gp.surviving_theirs_only_guids,
            );

            let (b_dt, o_dt, t_dt) = remap_branch_guid_maps(
                b_opt.map(|b| &b.derived_text),
                &o.derived_text,
                &t.derived_text,
                gp,
            );
            let mut derived_text = merge_preserved_guid_map(
                b_dt.as_ref(),
                &o_dt,
                &t_dt,
                &gp.surviving_ours_only_guids,
                &gp.surviving_theirs_only_guids,
            );

            let (b_geom, o_geom, t_geom) = remap_branch_guid_maps(
                b_opt.map(|b| &b.saved_geometry),
                &o.saved_geometry,
                &t.saved_geometry,
                gp,
            );
            let saved_geometry = merge_preserved_guid_map(
                b_geom.as_ref(),
                &o_geom,
                &t_geom,
                &gp.surviving_ours_only_guids,
                &gp.surviving_theirs_only_guids,
            );

            let (b_plug, o_plug, t_plug) = remap_branch_guid_maps(
                b_opt.map(|b| &b.plugin_data),
                &o.plugin_data,
                &t.plugin_data,
                gp,
            );
            let plugin_data = merge_preserved_plugin_data(
                b_plug.as_ref(),
                &o_plug,
                &t_plug,
                &gp.surviving_ours_only_guids,
                &gp.surviving_theirs_only_guids,
            );

            let (b_sh, o_sh, t_sh) = remap_branch_guid_maps(
                b_opt.map(|b| &b.shared_plugin_data),
                &o.shared_plugin_data,
                &t.shared_plugin_data,
                gp,
            );
            let shared_plugin_data = merge_preserved_guid_nested2_map(
                b_sh.as_ref(),
                &o_sh,
                &t_sh,
                &gp.surviving_ours_only_guids,
                &gp.surviving_theirs_only_guids,
            );

            let mut baselines = merge_preserved_baselines(b_opt, o, t, &ctx);
            let (mut tc_failed_ours, mut tc_failed_theirs) = (BTreeSet::new(), BTreeSet::new());
            if let Some((src_sc, dst_unm, dst_dt, is_theirs)) = (t.schema_blob != schema_blob)
                .then_some((&t.schema_blob, &o_unm, &o_dt, true))
                .or_else(|| {
                    (o.schema_blob != schema_blob).then_some((&o.schema_blob, &t_unm, &t_dt, false))
                })
            {
                let failed = transcode_merged_sidecars(
                    src_sc,
                    &schema_blob,
                    dst_unm,
                    dst_dt,
                    &mut node_unmodeled_fields,
                    &mut derived_text,
                    &baselines.source_to_wire,
                    &mut baselines.baseline_node_digests,
                    state,
                    budget,
                    limits,
                )?;
                if is_theirs {
                    tc_failed_theirs = failed;
                } else {
                    tc_failed_ours = failed;
                }
            }
            let mut stale_ours = collect_stale_wire_guids(
                &o.wire_store,
                &plugin_data,
                &o_plug,
                &shared_plugin_data,
                &o_sh,
                &derived_text,
                &o_dt,
                &node_unmodeled_fields,
                &o_unm,
            );
            stale_ours.extend(tc_failed_ours);
            let mut stale_theirs = collect_stale_wire_guids(
                &t.wire_store,
                &plugin_data,
                &t_plug,
                &shared_plugin_data,
                &t_sh,
                &derived_text,
                &t_dt,
                &node_unmodeled_fields,
                &t_unm,
            );
            stale_theirs.extend(tc_failed_theirs);
            let blob_plan = ctx.premerged_blobs.take().unwrap_or_default();
            let is_stale = |guid: WireGuid, from_theirs: bool| -> bool {
                if from_theirs {
                    stale_theirs.contains(&guid)
                } else {
                    stale_ours.contains(&guid)
                }
            };

            let (wire_store, extra_blobs) = merge_wire_stores(
                WireStoreMergeArgs {
                    base: b_opt,
                    ours: o,
                    theirs: t,
                    target_schema_blob: &schema_blob,
                    guid_plan: gp,
                    theirs_blob_remap: ctx.theirs_blob_remap,
                    blob_plan,
                    nodes,
                    merged_derived_text: &derived_text,
                    source_to_wire: &baselines.source_to_wire,
                },
                is_stale,
                &mut baselines.baseline_node_digests,
                state,
                budget,
                limits,
            )?;

            let b_sym_dt =
                b_opt.map(|b| remap_symbol_text_map(&b.derived_symbol_text, &gp.base_guid_remap));
            let o_sym_dt = remap_symbol_text_map(&o.derived_symbol_text, &gp.ours_guid_remap);
            let mut t_sym_dt = remap_symbol_text_map(&t.derived_symbol_text, &gp.theirs_guid_remap);
            if !ctx.theirs_blob_remap.is_empty() {
                for dt in t_sym_dt.values_mut() {
                    for g in &mut dt.glyphs {
                        if let Some(&mapped) = ctx.theirs_blob_remap.get(&g.commands_blob) {
                            g.commands_blob = mapped;
                        }
                    }
                }
            }
            let derived_symbol_text = merge_preserved_map(b_sym_dt.as_ref(), &o_sym_dt, &t_sym_dt);

            let mut out = PreservedFigData {
                schema_blob,
                container_version,
                color_profile,
                wire_store,
                node_unmodeled_fields,
                node_field_presence,
                derived_text,
                derived_symbol_text,
                saved_geometry,
                extra_blobs,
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
                image_thumbnails: merge_preserved_map(
                    b_opt.map(|b| &b.image_thumbnails),
                    &o.image_thumbnails,
                    &t.image_thumbnails,
                ),
                source_to_wire: baselines.source_to_wire,
                baseline_node_digests: baselines.baseline_node_digests,
                baseline_collection_digests: baselines.baseline_collection_digests,
                baseline_variable_digests: baselines.baseline_variable_digests,
                baseline_style_digests: baselines.baseline_style_digests,
                text_level: settled_level(o.text_level.min(t.text_level)),
            };
            if out.wire_store.is_empty() {
                ensure_required_blobs_on_preserved(
                    &mut out,
                    nodes,
                    b_opt,
                    Some(o),
                    Some(t),
                    state,
                    budget,
                    limits,
                )?;
            }
            Ok(Some(out))
        }
    }
}
