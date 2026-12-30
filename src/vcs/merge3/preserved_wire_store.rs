use std::collections::{BTreeMap, BTreeSet};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    CompactWireStore, DerivedTextData, DiffValue, NodeId, NodeRecord, PreservedFigData, RawBlobRef,
    WireByteRange, WireGuid, WireNodeSlice,
};
use crate::kiwi::schema_table::{
    MAX_KIWI_ARRAY_LEN, encode_message_strict_with_budget, encode_message_with_budget,
    try_transcode_value_between_schemas_with_budget,
};
use crate::kiwi::stream::{WireMessageSplicer, rewrite_kiwi_blob_indices};
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};

use super::conflict_values::MergeState;
use super::guid_reconcile::{
    BranchWireCtx, ResolvedSchema, WireGuidReconcilePlan, collect_required_blobs,
    drop_guid_digests, is_ambiguous_blob_error, push_transcode_conflict, resolve_schema,
    slice_seq_equal, splice_wire_blob_entry, validate_branch_slices_transcode,
};
use super::preserved_baselines::merge_wire_record_order;
use super::preserved_wire::{BlobBranch, MergedBlobPlan, PlannedBlob, rescue_required_wire_blobs};

enum StagedPayload {
    RawSlice(BlobBranch, WireByteRange),
    OwnedBytes(Vec<u8>, MemoryReservation),
}

struct WireMergeSession<'a> {
    b_ctx: Option<BranchWireCtx<'a>>,
    o_ctx: BranchWireCtx<'a>,
    t_ctx: BranchWireCtx<'a>,
    target_schema_blob: &'a [u8],
    target_schema: ResolvedSchema,
    theirs_blob_remap: &'a BTreeMap<u32, u32>,
    source_to_wire: &'a BTreeMap<NodeId, WireGuid>,
    wire_to_source: BTreeMap<WireGuid, NodeId>,
    budget: &'a RequestMemoryBudget,
    limits: &'a DesignLimits,
}

impl<'a> WireMergeSession<'a> {
    fn branch_ctx(&self, branch: BlobBranch) -> Option<&BranchWireCtx<'a>> {
        match branch {
            BlobBranch::Base => self.b_ctx.as_ref(),
            BlobBranch::Ours => Some(&self.o_ctx),
            BlobBranch::Theirs => Some(&self.t_ctx),
        }
    }

    fn conflict_node_id(&self, guid: WireGuid) -> NodeId {
        self.wire_to_source.get(&guid).cloned().unwrap_or_else(|| {
            NodeId::new(format!("preserved:{}:{}", guid.session_id, guid.local_id))
        })
    }

    fn drop_guid_digests(&self, guid: WireGuid, digests: &mut BTreeMap<NodeId, String>) {
        drop_guid_digests(guid, self.source_to_wire, digests);
    }

    fn select_winner(
        &self,
        guid: WireGuid,
        o_el: Option<&[WireNodeSlice]>,
        t_el: Option<&[WireNodeSlice]>,
        b_el: Option<&[WireNodeSlice]>,
        gp: &WireGuidReconcilePlan,
        prefer_theirs_on_eq: bool,
    ) -> DesignResult<Option<BlobBranch>> {
        let eq = |a_c, a_s, b_c, b_s| slice_seq_equal(a_c, a_s, b_c, b_s, self.budget, self.limits);
        Ok(if gp.surviving_ours_only_guids.contains(&guid) {
            o_el.map(|_| BlobBranch::Ours)
        } else if gp.surviving_theirs_only_guids.contains(&guid) {
            t_el.map(|_| BlobBranch::Theirs)
        } else if eq(Some(&self.o_ctx), o_el, Some(&self.t_ctx), t_el)? {
            if prefer_theirs_on_eq {
                t_el.map(|_| BlobBranch::Theirs)
                    .or_else(|| o_el.map(|_| BlobBranch::Ours))
            } else {
                o_el.map(|_| BlobBranch::Ours)
            }
        } else if eq(Some(&self.o_ctx), o_el, self.b_ctx.as_ref(), b_el)? {
            t_el.map(|_| BlobBranch::Theirs)
        } else if eq(Some(&self.t_ctx), t_el, self.b_ctx.as_ref(), b_el)? || o_el.is_some() {
            o_el.map(|_| BlobBranch::Ours)
        } else {
            t_el.map(|_| BlobBranch::Theirs)
        })
    }

    fn stage_slices(
        &self,
        guid: WireGuid,
        branch: BlobBranch,
        slices: &[WireNodeSlice],
        target_fallback: Option<(BlobBranch, &[WireNodeSlice])>,
        digests: &mut BTreeMap<NodeId, String>,
        state: &mut MergeState,
    ) -> DesignResult<(BlobBranch, Vec<(usize, StagedPayload)>)> {
        let Some(ctx) = self.branch_ctx(branch) else {
            return Ok((branch, Vec::new()));
        };
        let needs_blob = branch == BlobBranch::Theirs && !self.theirs_blob_remap.is_empty();
        let needs_tc = ctx.preserved.schema_blob != self.target_schema_blob;
        if !needs_blob && !needs_tc {
            return Ok((
                branch,
                slices
                    .iter()
                    .enumerate()
                    .map(|(i, &s)| (i, StagedPayload::RawSlice(branch, s.range)))
                    .collect(),
            ));
        }
        let (src_sc, src_rd, dst_sc) =
            (ctx.schema()?, ctx.reader()?, self.target_schema.as_schema());
        let mut staged = Vec::with_capacity(slices.len());
        for (seq_idx, &s) in slices.iter().enumerate() {
            let (mut val, dres) = src_rd.decode_node_slice(src_sc, s, self.budget, self.limits)?;
            let mut blob_changed = false;
            if needs_blob {
                match rewrite_kiwi_blob_indices(
                    src_sc,
                    "NodeChange",
                    &mut val,
                    self.theirs_blob_remap,
                ) {
                    Ok(ch) => blob_changed = ch,
                    Err(err) if is_ambiguous_blob_error(&err) => {
                        drop((val, dres));
                        let nid = self.conflict_node_id(guid);
                        state.push_conflict(
                            nid.as_str(),
                            "preserved.wire_blobs",
                            DiffValue::Null,
                            DiffValue::Null,
                            DiffValue::String(err.to_string()),
                        );
                        self.drop_guid_digests(guid, digests);
                        return Ok((branch, Vec::new()));
                    }
                    Err(err) => return Err(err),
                }
            }
            let payload = if needs_tc {
                match try_transcode_value_between_schemas_with_budget(
                    src_sc,
                    dst_sc,
                    "NodeChange",
                    &val,
                    self.budget,
                )? {
                    Ok((tc, tres)) => {
                        let (enc, eres) = encode_message_strict_with_budget(
                            dst_sc,
                            "NodeChange",
                            &tc,
                            self.budget,
                        )?;
                        drop((val, dres, tc, tres));
                        StagedPayload::OwnedBytes(enc, eres)
                    }
                    Err(tc_err) => {
                        drop((val, dres));
                        push_transcode_conflict(
                            self.conflict_node_id(guid).as_str(),
                            None,
                            &tc_err,
                            state,
                        );
                        self.drop_guid_digests(guid, digests);
                        return match target_fallback {
                            Some((fb, fb_slices)) => {
                                self.stage_slices(guid, fb, fb_slices, None, digests, state)
                            }
                            None => Ok((branch, Vec::new())),
                        };
                    }
                }
            } else if blob_changed {
                let (enc, eres) =
                    encode_message_with_budget(src_sc, "NodeChange", &val, self.budget)?;
                drop((val, dres));
                StagedPayload::OwnedBytes(enc, eres)
            } else {
                drop((val, dres));
                StagedPayload::RawSlice(branch, s.range)
            };
            staged.push((seq_idx, payload));
        }
        Ok((branch, staged))
    }

    fn splice_blobs(
        &self,
        splicer: &mut WireMessageSplicer<'_>,
        blob_plan: &MergedBlobPlan,
        state: &mut MergeState,
    ) -> DesignResult<BTreeMap<u32, RawBlobRef>> {
        let dst_sc = self.target_schema.as_schema();
        let max_wire_idx = blob_plan
            .blobs
            .iter()
            .rev()
            .find_map(|(&idx, p)| matches!(p, PlannedBlob::WireRef { .. }).then_some(idx));
        if let Some(max_idx) = max_wire_idx
            && (max_idx as usize) >= MAX_KIWI_ARRAY_LEN
        {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_KIWI_ARRAY_LEN",
                actual: u64::from(max_idx) + 1,
                max: MAX_KIWI_ARRAY_LEN as u64,
            });
        }
        let mut out_extra = BTreeMap::new();
        for (&idx, planned) in &blob_plan.blobs {
            let within_wire = max_wire_idx.is_some_and(|m| idx <= m);
            if within_wire {
                while splicer.blob_count() < idx {
                    let _ = splicer.push_blob_payload(dst_sc, &[])?;
                }
            }
            match planned {
                PlannedBlob::WireRef {
                    branch,
                    src_index,
                    transcode_error,
                    ..
                } => {
                    let ctx = self.branch_ctx(*branch).ok_or_else(|| {
                        DesignError::Codec(format!("missing branch context for wire blob {idx}"))
                    })?;
                    splice_wire_blob_entry(
                        splicer,
                        idx,
                        *src_index,
                        ctx,
                        self.target_schema_blob,
                        dst_sc,
                        transcode_error.as_ref(),
                        state,
                        self.budget,
                        self.limits,
                    )?;
                }
                PlannedBlob::Extra { raw, .. } if within_wire => {
                    let _res = self.budget.try_reserve(raw.bytes_b64.len())?;
                    let payload = BASE64_STANDARD.decode(&raw.bytes_b64).map_err(|e| {
                        DesignError::Codec(format!("invalid extra blob {idx} base64: {e}"))
                    })?;
                    let _ = splicer.push_blob_payload(dst_sc, &payload)?;
                }
                PlannedBlob::Extra { raw, .. } => {
                    let mut c = raw.clone();
                    c.index = idx;
                    out_extra.insert(idx, c);
                }
            }
        }
        Ok(out_extra)
    }
}

pub(super) struct WireStoreMergeArgs<'a> {
    pub(super) base: Option<&'a PreservedFigData>,
    pub(super) ours: &'a PreservedFigData,
    pub(super) theirs: &'a PreservedFigData,
    pub(super) target_schema_blob: &'a [u8],
    pub(super) guid_plan: &'a WireGuidReconcilePlan,
    pub(super) theirs_blob_remap: &'a BTreeMap<u32, u32>,
    pub(super) blob_plan: MergedBlobPlan,
    pub(super) nodes: &'a BTreeMap<NodeId, NodeRecord>,
    pub(super) merged_derived_text: &'a BTreeMap<WireGuid, DerivedTextData>,
    pub(super) source_to_wire: &'a BTreeMap<NodeId, WireGuid>,
}

pub(super) fn merge_wire_stores<F>(
    mut args: WireStoreMergeArgs<'_>,
    is_stale: F,
    baseline_node_digests: &mut BTreeMap<NodeId, String>,
    state: &mut MergeState,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<(CompactWireStore, BTreeMap<u32, RawBlobRef>)>
where
    F: Fn(WireGuid, bool) -> bool,
{
    let has_wire = !args.ours.wire_store.is_empty()
        || !args.theirs.wire_store.is_empty()
        || args
            .blob_plan
            .blobs
            .values()
            .any(|b| matches!(b, PlannedBlob::WireRef { .. }));
    if !has_wire {
        let out_extra = args
            .blob_plan
            .blobs
            .into_iter()
            .filter_map(|(idx, p)| match p {
                PlannedBlob::Extra { mut raw, .. } => {
                    raw.index = idx;
                    Some((idx, raw))
                }
                PlannedBlob::WireRef { .. } => None,
            })
            .collect();
        return Ok((CompactWireStore::default(), out_extra));
    }

    let sess = WireMergeSession {
        b_ctx: args
            .base
            .map(|b| BranchWireCtx::open(b, &args.guid_plan.base_guid_remap, budget, limits))
            .transpose()?,
        o_ctx: BranchWireCtx::open(args.ours, &args.guid_plan.ours_guid_remap, budget, limits)?,
        t_ctx: BranchWireCtx::open(
            args.theirs,
            &args.guid_plan.theirs_guid_remap,
            budget,
            limits,
        )?,
        target_schema_blob: args.target_schema_blob,
        target_schema: resolve_schema(args.target_schema_blob, budget, limits)?,
        theirs_blob_remap: args.theirs_blob_remap,
        source_to_wire: args.source_to_wire,
        wire_to_source: args
            .source_to_wire
            .iter()
            .map(|(id, &g)| (g, id.clone()))
            .collect(),
        budget,
        limits,
    };
    rescue_required_wire_blobs(
        [
            (BlobBranch::Ours, Some(&sess.o_ctx)),
            (BlobBranch::Theirs, Some(&sess.t_ctx)),
            (BlobBranch::Base, sess.b_ctx.as_ref()),
        ],
        sess.target_schema_blob,
        &mut args.blob_plan,
        collect_required_blobs(args.nodes, args.merged_derived_text),
        state,
    )?;

    let mut all_guids: BTreeSet<WireGuid> = args
        .ours
        .wire_store
        .node_slices
        .keys()
        .chain(args.theirs.wire_store.node_slices.keys())
        .copied()
        .collect();
    if let Some(b) = args.base {
        all_guids.extend(b.wire_store.node_slices.keys().copied());
    }

    let prefer_theirs_on_eq = args.ours.schema_blob != args.target_schema_blob
        && args.theirs.schema_blob == args.target_schema_blob;
    let mut staged_by_key: BTreeMap<(WireGuid, usize), StagedPayload> = BTreeMap::new();
    let mut staged_branches: BTreeMap<WireGuid, BlobBranch> = BTreeMap::new();
    let mut stage_insert =
        |guid: WireGuid, actual_b: BlobBranch, payloads: Vec<(usize, StagedPayload)>| {
            if !payloads.is_empty() {
                staged_branches.insert(guid, actual_b);
                for (seq_idx, payload) in payloads {
                    staged_by_key.insert((guid, seq_idx), payload);
                }
            }
        };
    for guid in all_guids {
        if args.guid_plan.reminted_guids.contains(&guid) {
            continue;
        }
        let b_el = sess.b_ctx.as_ref().and_then(|c| c.eligible_slices(guid));
        let (o_el, t_el) = (
            sess.o_ctx.eligible_slices(guid),
            sess.t_ctx.eligible_slices(guid),
        );
        if o_el.is_none() && t_el.is_none() {
            continue;
        }
        let Some(winner) =
            sess.select_winner(guid, o_el, t_el, b_el, args.guid_plan, prefer_theirs_on_eq)?
        else {
            continue;
        };
        let win_slices = match winner {
            BlobBranch::Ours => o_el.unwrap_or(&[]),
            BlobBranch::Theirs => t_el.unwrap_or(&[]),
            BlobBranch::Base => continue,
        };
        let target_fb = if args.ours.schema_blob == args.target_schema_blob {
            o_el.filter(|_| !is_stale(guid, false))
                .map(|s| (BlobBranch::Ours, s))
        } else if args.theirs.schema_blob == args.target_schema_blob {
            t_el.filter(|_| !is_stale(guid, true))
                .map(|s| (BlobBranch::Theirs, s))
        } else {
            None
        };
        if is_stale(guid, winner == BlobBranch::Theirs) {
            let tc_ok = match sess.branch_ctx(winner) {
                Some(ctx) => validate_branch_slices_transcode(
                    guid,
                    ctx,
                    win_slices,
                    sess.target_schema_blob,
                    sess.target_schema.as_schema(),
                    sess.conflict_node_id(guid).as_str(),
                    sess.source_to_wire,
                    baseline_node_digests,
                    state,
                    budget,
                    limits,
                )?,
                None => true,
            };
            if !tc_ok && let Some((fb, fb_slices)) = target_fb {
                let (ab, ps) =
                    sess.stage_slices(guid, fb, fb_slices, None, baseline_node_digests, state)?;
                stage_insert(guid, ab, ps);
            }
            continue;
        }
        let (ab, ps) = sess.stage_slices(
            guid,
            winner,
            win_slices,
            target_fb,
            baseline_node_digests,
            state,
        )?;
        stage_insert(guid, ab, ps);
    }

    let surviving_keys: BTreeSet<(WireGuid, usize)> = staged_by_key.keys().copied().collect();
    let ordered_keys = merge_wire_record_order(
        sess.b_ctx.as_ref(),
        &sess.o_ctx,
        &sess.t_ctx,
        &staged_branches,
        &surviving_keys,
    )?;
    let mut splicer = WireMessageSplicer::new(budget)?;
    let mut header_count = 0usize;
    let header_src = if args.ours.schema_blob == args.target_schema_blob
        && !args.ours.wire_store.header_field_ranges.is_empty()
    {
        Some(&sess.o_ctx)
    } else if args.theirs.schema_blob == args.target_schema_blob
        && !args.theirs.wire_store.header_field_ranges.is_empty()
    {
        Some(&sess.t_ctx)
    } else {
        None
    };
    if let Some(h_ctx) = header_src {
        let h_reader = h_ctx.reader()?;
        for &r in &h_ctx.preserved.wire_store.header_field_ranges {
            splicer.push_header_field_raw(h_reader.slice(r)?)?;
            header_count += 1;
        }
    }

    let out_extra = sess.splice_blobs(&mut splicer, &args.blob_plan, state)?;
    let mut emit_order = ordered_keys;
    let seen: BTreeSet<(WireGuid, usize)> = emit_order.iter().copied().collect();
    emit_order.extend(staged_by_key.keys().copied().filter(|k| !seen.contains(k)));
    for key in emit_order {
        let Some(payload) = staged_by_key.remove(&key) else {
            continue;
        };
        match payload {
            StagedPayload::RawSlice(branch, range) => {
                if let Some(ctx) = sess.branch_ctx(branch) {
                    splicer.push_node_change_raw(ctx.reader()?.slice(range)?)?;
                }
            }
            StagedPayload::OwnedBytes(bytes, res) => {
                splicer.push_node_change_raw(&bytes)?;
                drop((bytes, res));
            }
        }
    }

    if header_count == 0 && splicer.blob_count() == 0 && splicer.node_count() == 0 {
        return Ok((CompactWireStore::default(), out_extra));
    }
    let (built, _res) = splicer.finish_compact_store(sess.target_schema.as_schema(), limits)?;
    Ok((built, out_extra))
}

#[cfg(test)]
mod tests {
    use std::slice::from_ref;

    use super::*;
    use crate::ir::{AkDesignDocument, PageMeta, PluginDataRecord, RawWireField, SourceId};
    use crate::kiwi::schema_table::{
        KiwiDefKind, KiwiField, KiwiFieldType, KiwiSchema, KiwiValue,
        decode_message_exact_with_limits, encode_binary_schema, encode_field_with_budget,
        try_default_fig_schema,
    };
    use crate::kiwi::stream::WireStoreReader;
    use crate::vcs::merge3::merge_scenes_with_budget_and_limits;

    fn add_str(sc: &mut KiwiSchema, def: &str, name: &str, id: u32) {
        let d = &mut sc.defs[sc.defs_by_name[def]];
        let i = d.fields.len();
        d.fields.push(KiwiField {
            name: name.into(),
            field_type: Some(KiwiFieldType::String),
            is_array: false,
            value: id,
        });
        d.fields_by_id.insert(id, i);
        d.fields_by_name.insert(name.into(), i);
    }

    fn set_enum(sc: &mut KiwiSchema, en: &str, var: &str, disc: u32) {
        let d = &mut sc.defs[sc.defs_by_name[en]];
        match d.fields_by_name.get(var).copied() {
            Some(i) => d.fields[i].value = disc,
            None => d.fields.push(KiwiField {
                name: var.into(),
                field_type: None,
                is_array: false,
                value: disc,
            }),
        }
        (d.fields_by_id, d.fields_by_name) = (BTreeMap::new(), BTreeMap::new());
        (d.enum_by_name, d.enum_by_value) = (BTreeMap::new(), BTreeMap::new());
        for (i, f) in d.fields.iter().enumerate() {
            d.fields_by_id.insert(f.value, i);
            d.fields_by_name.insert(f.name.clone(), i);
            d.enum_by_name.insert(f.name.clone(), f.value);
            d.enum_by_value.insert(f.value, f.name.clone());
        }
    }

    fn kv_nc(g: (u32, u32), ph: &str, ty: &str, nm: &str, par: (u32, u32)) -> KiwiValue {
        let gval = |s, l| {
            KiwiValue::Object(BTreeMap::from([
                ("sessionID".into(), KiwiValue::Uint(s)),
                ("localID".into(), KiwiValue::Uint(l)),
            ]))
        };
        let pi = KiwiValue::Object(BTreeMap::from([
            ("guid".into(), gval(par.0, par.1)),
            ("position".into(), KiwiValue::String("a0".into())),
        ]));
        KiwiValue::Object(BTreeMap::from([
            ("guid".into(), gval(g.0, g.1)),
            ("phase".into(), KiwiValue::enum_named(ph)),
            ("type".into(), KiwiValue::enum_named(ty)),
            ("name".into(), KiwiValue::String(nm.into())),
            ("parentIndex".into(), pi),
        ]))
    }

    fn frame(g: (u32, u32), nm: &str, par: (u32, u32)) -> KiwiValue {
        kv_nc(g, "CREATED", "FRAME", nm, par)
    }

    fn bare_blob(bytes: &[u8]) -> KiwiValue {
        KiwiValue::Object(BTreeMap::from([(
            "bytes".into(),
            KiwiValue::Bytes(bytes.to_vec()),
        )]))
    }

    fn with_str(mut nc: KiwiValue, k: &str, v: &str) -> KiwiValue {
        if let KiwiValue::Object(m) = &mut nc {
            m.insert(k.into(), KiwiValue::String(v.into()));
        }
        nc
    }

    type ExtraNodeSpec<'a> = (&'a str, Option<&'a str>, &'a str, (u32, u32));

    fn build_doc_blobs(
        sc: &KiwiSchema,
        ncs: &[KiwiValue],
        blobs: &[KiwiValue],
        extras: &[ExtraNodeSpec<'_>],
    ) -> AkDesignDocument {
        let (b, l) = (RequestMemoryBudget::default(), DesignLimits::default());
        let mut sp = WireMessageSplicer::new(&b).unwrap();
        for nc in ncs {
            sp.push_node_change_value(sc, nc).unwrap();
        }
        for bl in blobs {
            sp.push_blob_value_strict(sc, bl).unwrap();
        }
        let mk = |id: &str, par: Option<&str>, ok: &str, g: (u32, u32)| NodeRecord {
            id: NodeId::new(id),
            source_id: Some(SourceId::new(format!("root.{id}")).unwrap()),
            name: id.into(),
            parent: par.map(NodeId::new),
            width: 100.0,
            height: 80.0,
            order_key: ok.into(),
            wire_guid: Some(wg(g.0, g.1)),
            ..NodeRecord::default()
        };
        let (mut roots, mut nodes) = (
            vec![NodeId::new("n1")],
            BTreeMap::from([(NodeId::new("n1"), mk("n1", None, "a0", (1, 1)))]),
        );
        let mut s2w = BTreeMap::from([
            (NodeId::new("page-1"), wg(0, 1)),
            (NodeId::new("n1"), wg(1, 1)),
        ]);
        let mut digests = BTreeMap::from([(NodeId::new("n1"), "digest-n1".into())]);
        for &(id, par, ok, g) in extras {
            let nid = NodeId::new(id);
            match par {
                Some(pid) => nodes
                    .get_mut(&NodeId::new(pid))
                    .unwrap()
                    .children
                    .push(nid.clone()),
                None => roots.push(nid.clone()),
            }
            s2w.insert(nid.clone(), wg(g.0, g.1));
            digests.insert(nid.clone(), format!("digest-{id}"));
            nodes.insert(nid, mk(id, par, ok, g));
        }
        let preserved = PreservedFigData {
            schema_blob: encode_binary_schema(sc).unwrap(),
            container_version: 21,
            wire_store: sp.finish_compact_store(sc, &l).unwrap().0,
            source_to_wire: s2w,
            baseline_node_digests: digests,
            ..PreservedFigData::default()
        };
        AkDesignDocument {
            name: "t".into(),
            version: 1,
            pages: vec![PageMeta {
                id: NodeId::new("page-1"),
                name: "P1".into(),
                background: None,
                background_token: None,
                root_children: roots,
            }],
            nodes,
            preserved: Some(preserved.into()),
            ..AkDesignDocument::default()
        }
    }

    fn build_doc(
        sc: &KiwiSchema,
        ncs: &[KiwiValue],
        extras: &[ExtraNodeSpec<'_>],
    ) -> AkDesignDocument {
        build_doc_blobs(sc, ncs, &[], extras)
    }

    fn run_merge(
        b: &AkDesignDocument,
        o: &AkDesignDocument,
        t: &AkDesignDocument,
    ) -> super::super::MergeResult {
        let (bud, lim) = (RequestMemoryBudget::default(), DesignLimits::default());
        merge_scenes_with_budget_and_limits(b, o, t, &bud, &lim).unwrap()
    }

    fn decode_node(sc: &KiwiSchema, store: &CompactWireStore, g: (u32, u32)) -> Option<KiwiValue> {
        let (b, l) = (RequestMemoryBudget::default(), DesignLimits::default());
        WireStoreReader::open(sc, store, &b, &l)
            .unwrap()
            .decode_primary_node_change(sc, store, wg(g.0, g.1), &b, &l)
            .unwrap()
            .map(|(v, _)| v)
    }

    fn node_name(sc: &KiwiSchema, store: &CompactWireStore, g: (u32, u32)) -> Option<String> {
        decode_node(sc, store, g)?
            .field("name")
            .and_then(KiwiValue::as_str)
            .map(str::to_owned)
    }

    fn ordered_names(sc: &KiwiSchema, store: &CompactWireStore) -> Vec<String> {
        let (b, l) = (RequestMemoryBudget::default(), DesignLimits::default());
        let rd = WireStoreReader::open(sc, store, &b, &l).unwrap();
        let mut flat: Vec<_> = store.node_slices.values().flatten().copied().collect();
        flat.sort_unstable_by_key(|s| s.record_order);
        flat.into_iter()
            .map(|s| {
                let (v, _) = rd.decode_node_slice(sc, s, &b, &l).unwrap();
                v.field("name").and_then(KiwiValue::as_str).unwrap().into()
            })
            .collect()
    }

    fn has_c(m: &super::super::MergeResult, id: &str, prop: &str) -> bool {
        m.conflicts
            .iter()
            .any(|c| c.node_id == id && c.property == prop)
    }

    fn p_ref(m: &super::super::MergeResult) -> &PreservedFigData {
        m.document.preserved.as_ref().unwrap()
    }

    fn wg(s: u32, l: u32) -> WireGuid {
        WireGuid::new(s, l)
    }

    #[test]
    fn mixed_schema_source_only_field_emits_conflict_and_drops_digest() {
        let dst = try_default_fig_schema()
            .expect("embedded fig.kiwi.bin schema")
            .clone();
        let mut src = dst.clone();
        add_str(&mut src, "NodeChange", "srcOnlyNote", 9999);
        let n1 = frame((1, 1), "n1", (0, 1));
        let base = build_doc(&src, from_ref(&n1), &[]);
        let ours = build_doc(&dst, from_ref(&n1), &[]);
        let t1 = with_str(n1, "srcOnlyNote", "cannot-drop");
        let t2 = with_str(frame((1, 2), "n2", (0, 1)), "srcOnlyNote", "new");
        let e2 = [("n2", None, "a1", (1, 2))];
        let m = run_merge(&base, &ours, &build_doc(&src, &[t1, t2], &e2));
        assert!(has_c(&m, "n1", "preserved.wire_schema.srcOnlyNote"));
        assert!(has_c(&m, "n2", "preserved.wire_schema.srcOnlyNote"));
        let p = p_ref(&m);
        assert!(!p.baseline_node_digests.contains_key(&NodeId::new("n1")));
        assert!(!p.baseline_node_digests.contains_key(&NodeId::new("n2")));
        assert!(p.wire_store.has_node(wg(1, 1)) && !p.wire_store.has_node(wg(1, 2)));
        assert!(decode_node(&dst, &p.wire_store, (1, 1)).is_some());
    }

    #[test]
    fn mixed_schema_enum_discriminant_remaps_or_conflicts_without_id_reuse() {
        let dst = try_default_fig_schema()
            .expect("embedded fig.kiwi.bin schema")
            .clone();
        let dst_frame = dst.enum_value("NodeType", "FRAME").unwrap();
        let dst_ellipse = dst.enum_value("NodeType", "ELLIPSE").unwrap();
        let mut src = dst.clone();
        set_enum(&mut src, "NodeType", "FRAME", 999);
        set_enum(&mut src, "NodeType", "ELLIPSE", 997);
        set_enum(&mut src, "NodeType", "ONLY_IN_SRC", dst_ellipse);
        let n1 = frame((1, 1), "n1", (0, 1));
        let base = build_doc(&src, from_ref(&n1), &[]);
        let ours = build_doc(&dst, from_ref(&n1), &[]);
        let e2 = [("n2", None, "a1", (1, 2))];
        let t_ok = build_doc(&src, &[n1.clone(), frame((1, 2), "n2", (0, 1))], &e2);
        let m_ok = run_merge(&base, &ours, &t_ok);
        assert!(m_ok.conflicts.is_empty());
        let ty = decode_node(&dst, &p_ref(&m_ok).wire_store, (1, 2)).unwrap();
        assert_eq!(
            ty.field("type"),
            Some(&KiwiValue::Enum("FRAME".into(), dst_frame))
        );
        let e3 = [("n3", None, "a2", (1, 3))];
        let bad = kv_nc((1, 3), "CREATED", "ONLY_IN_SRC", "n3", (0, 1));
        let m_bad = run_merge(&base, &ours, &build_doc(&src, &[n1, bad], &e3));
        assert!(has_c(&m_bad, "n3", "preserved.wire_schema.type"));
        let p = p_ref(&m_bad);
        assert!(!p.baseline_node_digests.contains_key(&NodeId::new("n3")));
        assert!(!p.wire_store.has_node(wg(1, 3)));
    }

    #[test]
    fn guid_remint_binary_merge_drops_stale_records_without_corrupting_survivors() {
        let sc = try_default_fig_schema().expect("embedded fig.kiwi.bin schema");
        let n1 = frame((1, 1), "n1", (0, 1));
        let base = build_doc(sc, from_ref(&n1), &[]);
        let eo = [("ours-box", None, "a1", (1, 50))];
        let ours = build_doc(sc, &[n1.clone(), frame((1, 50), "ours-box", (0, 1))], &eo);
        let et = [
            ("theirs-box", None, "a2", (1, 50)),
            ("theirs-child", Some("theirs-box"), "a0", (1, 60)),
        ];
        let ts = [
            n1,
            frame((1, 50), "theirs-box", (0, 1)),
            frame((1, 60), "theirs-child", (1, 50)),
        ];
        let m = run_merge(&base, &ours, &build_doc(sc, &ts, &et));
        assert!(m.conflicts.is_empty());
        let p = p_ref(&m);
        let reminted = m.document.nodes[&NodeId::new("theirs-box")]
            .wire_guid
            .unwrap();
        assert_ne!(reminted, wg(1, 50));
        assert!(!p.wire_store.has_node(reminted) && !p.wire_store.has_node(wg(1, 60)));
        assert!(p.wire_store.has_node(wg(1, 1)) && p.wire_store.has_node(wg(1, 50)));
        assert_eq!(
            node_name(sc, &p.wire_store, (1, 50)).as_deref(),
            Some("ours-box")
        );
    }

    #[test]
    fn duplicate_guid_and_removed_tombstone_preserve_global_order() {
        let sc = try_default_fig_schema().expect("embedded fig.kiwi.bin schema");
        let n1 = frame((1, 1), "n1", (0, 1));
        let base = build_doc(sc, from_ref(&n1), &[]);
        let ours_ncs = [
            n1.clone(),
            frame((1, 2), "tmp", (0, 1)),
            frame((1, 2), "tmp2", (0, 1)),
            kv_nc((1, 2), "REMOVED", "FRAME", "tmp2", (0, 1)),
            frame((1, 3), "after", (0, 1)),
        ];
        let ours = build_doc(sc, &ours_ncs, &[("after", None, "a1", (1, 3))]);
        let et = [("theirs-node", None, "a2", (1, 4))];
        let theirs = build_doc(sc, &[n1, frame((1, 4), "theirs-node", (0, 1))], &et);
        let m = run_merge(&base, &ours, &theirs);
        assert!(m.conflicts.is_empty());
        let p = p_ref(&m);
        let seq = &p.wire_store.node_slices[&wg(1, 2)];
        let flags: Vec<bool> = seq.iter().map(|s| s.is_removed).collect();
        assert_eq!(flags, vec![false, false, true]);
        assert!(
            seq[0].record_order < seq[1].record_order && seq[1].record_order < seq[2].record_order
        );
        assert!(seq[2].record_order < p.wire_store.node_slices[&wg(1, 3)][0].record_order);
        assert!(decode_node(sc, &p.wire_store, (1, 4)).is_some());
    }

    #[test]
    fn wire_record_order_preserves_prepends_and_duplicate_guid_insertions() {
        let sc = try_default_fig_schema().expect("embedded fig.kiwi.bin schema");
        let (n1, n2, n3, n4) = (
            frame((1, 1), "n1", (0, 1)),
            frame((1, 2), "n2", (0, 1)),
            frame((1, 3), "n3", (0, 1)),
            frame((1, 4), "n4", (0, 1)),
        );
        let e2 = [("n2", None, "a1", (1, 2))];
        let e23 = [("n2", None, "a1", (1, 2)), ("n3", None, "a00", (1, 3))];
        let e24 = [("n2", None, "a1", (1, 2)), ("n4", None, "a2", (1, 4))];
        let base = build_doc(sc, &[n1.clone(), n2.clone()], &e2);
        let theirs = build_doc(sc, &[n3, n1.clone(), n2.clone()], &e23);
        let m1 = run_merge(&base, &base, &theirs);
        assert!(m1.conflicts.is_empty());
        assert_eq!(
            ordered_names(sc, &p_ref(&m1).wire_store),
            vec!["n3", "n1", "n2"]
        );
        let m2 = run_merge(&base, &build_doc(sc, &[n1, n2, n4], &e24), &theirs);
        assert!(m2.conflicts.is_empty());
        assert_eq!(
            ordered_names(sc, &p_ref(&m2).wire_store),
            vec!["n3", "n1", "n2", "n4"]
        );

        let (a0, b, a1, x, ins) = (
            frame((1, 1), "a0", (0, 1)),
            frame((1, 2), "b", (0, 1)),
            frame((1, 1), "a1", (0, 1)),
            frame((1, 3), "x", (0, 1)),
            frame((1, 1), "inserted", (0, 1)),
        );
        let db = build_doc(sc, &[a0.clone(), b.clone(), a1.clone()], &e2);
        let do_ = build_doc(sc, &[x, a0.clone(), b.clone(), a1.clone()], &e23);
        let dt = build_doc(sc, &[a0, ins, b, a1], &e2);
        let m3 = run_merge(&db, &do_, &dt);
        assert!(m3.conflicts.is_empty());
        let p3 = p_ref(&m3);
        assert_eq!(
            ordered_names(sc, &p3.wire_store),
            vec!["x", "a0", "inserted", "b", "a1"]
        );
        assert_eq!(node_name(sc, &p3.wire_store, (1, 1)).as_deref(), Some("a1"));
    }

    #[test]
    fn stale_mixed_schema_and_sidecar_emit_wire_schema_conflicts() {
        let dst = try_default_fig_schema()
            .expect("embedded fig.kiwi.bin schema")
            .clone();
        let mut src = dst.clone();
        add_str(&mut src, "NodeChange", "srcNote", 9999);
        add_str(&mut src, "NodeChange", "srcSide", 9998);
        let n1 = frame((1, 1), "n1", (0, 1));
        let base = build_doc(&src, from_ref(&n1), &[]);
        let mut ours = build_doc(&dst, from_ref(&n1), &[]);
        let rec = PluginDataRecord {
            plugin_id: "p".into(),
            key: "k".into(),
            value: "v".into(),
        };
        ours.preserved
            .as_mut()
            .unwrap()
            .plugin_data
            .insert(wg(1, 1), vec![rec]);
        let mut theirs = build_doc(&src, &[with_str(n1.clone(), "srcNote", "drop")], &[]);
        let f = src.field_of("NodeChange", "srcSide").unwrap();
        let bud = RequestMemoryBudget::default();
        let (enc, _) =
            encode_field_with_budget(&src, f, &KiwiValue::String("s".into()), &bud).unwrap();
        let raw = RawWireField { kiwi_bytes: enc };
        theirs
            .preserved
            .as_mut()
            .unwrap()
            .node_unmodeled_fields
            .insert(wg(1, 1), BTreeMap::from([("srcSide".into(), raw)]));
        let m = run_merge(&base, &ours, &theirs);
        assert!(has_c(&m, "n1", "preserved.wire_schema.srcNote"));
        assert!(has_c(&m, "n1", "preserved.wire_schema.srcSide"));
        let p = p_ref(&m);
        assert!(!p.baseline_node_digests.contains_key(&NodeId::new("n1")));
        assert!(!p.node_unmodeled_fields.contains_key(&wg(1, 1)));
        assert!(
            p.wire_store.has_node(wg(1, 1)) && decode_node(&dst, &p.wire_store, (1, 1)).is_some()
        );
        let mut src2 = dst.clone();
        add_str(&mut src2, "NodeChange", "other", 9997);
        let m3 = run_merge(
            &base,
            &build_doc(&dst, from_ref(&n1), &[]),
            &build_doc(&src2, &[n1], &[]),
        );
        assert!(has_c(&m3, "preserved:schema", "preserved.wire_schema"));
    }

    #[test]
    fn wire_blob_schema_conflict_and_dedup_gap_preserve_metadata() {
        let mut dst = try_default_fig_schema()
            .expect("embedded fig.kiwi.bin schema")
            .clone();
        dst.defs[dst.defs_by_name["Blob"]].kind = KiwiDefKind::Message;
        let mut src = dst.clone();
        add_str(&mut src, "Blob", "srcBlobTag", 9);
        let (n1, b0) = (frame((1, 1), "n1", (0, 1)), bare_blob(b"same"));
        let tagged = with_str(b0.clone(), "srcBlobTag", "meta");
        let b_src = build_doc_blobs(&src, from_ref(&n1), from_ref(&b0), &[]);
        let o_dst = build_doc_blobs(&dst, from_ref(&n1), from_ref(&b0), &[]);
        let t_src = build_doc_blobs(&src, from_ref(&n1), &[b0.clone(), tagged], &[]);
        assert!(has_c(
            &run_merge(&b_src, &o_dst, &t_src),
            "blob:1",
            "preserved.wire_schema.srcBlobTag"
        ));

        let b2 = with_str(bare_blob(b"p2"), "srcBlobTag", "keep-me");
        let t_gap = build_doc_blobs(&src, &[n1], &[b0.clone(), b0, b2], &[]);
        let m = run_merge(&b_src, &b_src, &t_gap);
        assert!(m.conflicts.is_empty());
        let p = p_ref(&m);
        assert!(p.wire_store.has_blob(2) && !p.extra_blobs.contains_key(&2));
        let (b, l) = (RequestMemoryBudget::default(), DesignLimits::default());
        let rd = WireStoreReader::open(&src, &p.wire_store, &b, &l).unwrap();
        assert_eq!(rd.blob_payload(&p.wire_store, 1).unwrap(), Some(&[][..]));
        let e2 = rd.blob_entry_bytes(&p.wire_store, 2).unwrap().unwrap();
        let (v2, _) = decode_message_exact_with_limits(&src, "Blob", e2, &b, &l).unwrap();
        assert_eq!(
            v2.field("srcBlobTag"),
            Some(&KiwiValue::String("keep-me".into()))
        );
    }

    #[test]
    fn merge_enforces_limits_max_peak_request_bytes() {
        let doc = build_doc(
            try_default_fig_schema().expect("embedded fig.kiwi.bin schema"),
            &[frame((1, 1), "n1", (0, 1))],
            &[],
        );
        let mut plain = doc.clone();
        plain.preserved = None;
        let lim = DesignLimits {
            max_peak_request_bytes: 1,
            ..DesignLimits::default()
        };
        let bud = RequestMemoryBudget::default();
        for (b, o, t) in [(&doc, &doc, &doc), (&plain, &doc, &plain)] {
            let err = merge_scenes_with_budget_and_limits(b, o, t, &bud, &lim).unwrap_err();
            assert!(matches!(
                err,
                DesignError::LimitExceeded {
                    limit: "MAX_PEAK_REQUEST_BYTES",
                    ..
                }
            ));
        }
    }
}
