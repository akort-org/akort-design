mod conflict_values;
mod guid_reconcile;
mod index;
mod invariants;
mod node_fields;
mod node_values;
mod order;
mod preserved_baselines;
mod preserved_wire;
mod preserved_wire_store;
mod resources;
mod variants;

pub use conflict_values::{MergeConflict, MergeResult};
pub use invariants::{validate_document_invariants, validate_document_invariants_with_limits};

pub(crate) use invariants::{collect_node_token_refs, collect_paint_token_refs};

use std::collections::{BTreeMap, BTreeSet};

use crate::error::DesignResult;
use crate::ir::{
    AkDesignDocument, DiffValue, Effect, InstanceOverride, NodeId, NodeKind, NodeRecord,
    NodeSummary, OverrideValue, PageMeta, Paint, Stroke, TextRun, VariableMode, VariableValue,
    VertexStyle,
};
use crate::limits::{DesignLimits, RequestMemoryBudget};
use crate::vcs::MergeEntityKey;
use crate::vcs::semantic_diff::collect_ambiguous_source_ids;

use conflict_values::{MergeState, break_reparent_cycles, merge_pages};
use guid_reconcile::{reconcile_wire_guids, remap_theirs_branch_blobs};
use index::{
    EntityOrigin, LogicalParent, MergeDocIndex, MergedNodeEntry, ParentRef, allocate_fresh_node_id,
    build_id_remap, compute_surviving_keys, find_resurrectable_variant_key,
    lookup_resurrection_source,
};
use node_fields::{clone_node_for_output, merge_three_nodes, node_semantically_equal};
use order::reconcile_sibling_order_keys;
use preserved_baselines::merge_provenance;
use preserved_wire::{PreservedMergeContext, merge_preserved, merge_preserved_blobs_with_remap};
use resources::{
    merge_code_connect, merge_collections, merge_styles, preserve_referenced_deleted_pinned_modes,
    preserve_referenced_deleted_styles, preserve_referenced_deleted_tokens,
};

/// Performs a property-level 3-way merge of `ours` and `theirs` against `base` under default budget and limits; fails with `LimitExceeded` or `Validation`.
pub fn merge_scenes(
    base: &AkDesignDocument,
    ours: &AkDesignDocument,
    theirs: &AkDesignDocument,
) -> DesignResult<MergeResult> {
    merge_scenes_with_budget_and_limits(
        base,
        ours,
        theirs,
        &RequestMemoryBudget::default(),
        &DesignLimits::default(),
    )
}

/// Same as [`merge_scenes`], charging cloned documents and preserved wire merges to `budget`.
pub fn merge_scenes_with_budget(
    base: &AkDesignDocument,
    ours: &AkDesignDocument,
    theirs: &AkDesignDocument,
    budget: &RequestMemoryBudget,
) -> DesignResult<MergeResult> {
    merge_scenes_with_budget_and_limits(base, ours, theirs, budget, &DesignLimits::default())
}

fn mb<K, V>(m: &BTreeMap<K, V>) -> usize {
    let e = std::mem::size_of::<(K, V)>() + 64;
    usize::from(!m.is_empty()).saturating_mul(640usize.saturating_add(m.len().saturating_mul(e)))
}

fn estimate_document_clone_bytes(doc: &AkDesignDocument) -> usize {
    use std::mem::size_of as sz;
    let opt = |o: &Option<String>| o.as_ref().map_or(0, String::len);
    let oid = |o: &Option<NodeId>| o.as_ref().map_or(0, |id| id.as_str().len());
    let nid = |v: &[NodeId]| {
        std::mem::size_of_val(v) + v.iter().map(|id| id.as_str().len()).sum::<usize>()
    };
    let sv = |a: &[String]| std::mem::size_of_val(a) + a.iter().map(String::len).sum::<usize>();
    let sm = |m: &BTreeMap<String, String>| {
        m.iter()
            .fold(mb(m), |a, (k, v)| a.saturating_add(k.len() + v.len()))
    };
    let mut t = doc.name.len() + doc.pages.len() * sz::<PageMeta>();
    let mut add = |x: usize| t = t.saturating_add(x);
    for p in &doc.pages {
        add(p.id.as_str().len() + p.name.len() + nid(&p.root_children));
    }
    add(mb(&doc.nodes) + mb(&doc.collections) + mb(&doc.styles) + mb(&doc.code_connect));
    for (id, n) in &doc.nodes {
        add(id.as_str().len() + n.id.as_str().len() + n.name.len() + n.order_key.len());
        add(nid(&n.children)
            + n.source_id.as_ref().map_or(0, |s| s.as_str().len())
            + oid(&n.parent));
        add(oid(&n.component_id) + opt(&n.icon_name) + opt(&n.image_asset) + opt(&n.slot_name));
        add(n.fills.len() * sz::<Paint>()
            + n.strokes.len() * sz::<Stroke>()
            + n.effects.len() * sz::<Effect>()
            + n.export_presets.len() * sz::<crate::ir::ExportPreset>()
            + mb(&n.component_props));
        add(n.instance_overrides.len() * sz::<InstanceOverride>()
            + sm(&n.style_refs)
            + sm(&n.variable_bindings.fields)
            + sm(&n.pinned_modes)
            + sm(&n.component_prop_refs));
        if let Some(tx) = &n.text {
            let f = &tx.default_style.font;
            add(tx.content.len()
                + f.family.len()
                + f.style.len()
                + tx.runs.len() * sz::<TextRun>());
        }
        if let Some(v) = &n.vector {
            let b = (v.fill_geometry_blobs.len() + v.stroke_geometry_blobs.len()) * 4;
            let p = sv(&v.path_commands) + sv(&v.path_winding_rules) + sv(&v.stroke_path_commands);
            add(opt(&v.winding_rule)
                + b
                + p
                + sv(&v.baked_stroke_paths)
                + sv(&v.baked_stroke_windings)
                + sv(&v.outline)
                + v.vertex_styles.len() * sz::<VertexStyle>());
        }
        for (k, p) in &n.component_props {
            add(k.len()
                + p.name.len()
                + p.default_value.estimated_heap_bytes()
                + sv(&p.variant_options));
        }
        for ov in &n.instance_overrides {
            add(ov.target_path.len());
            match &ov.value {
                OverrideValue::Text(s) | OverrideValue::Icon(s) | OverrideValue::ImageAsset(s) => {
                    add(s.len())
                }
                OverrideValue::ComponentSwap(id) => add(id.as_str().len()),
                OverrideValue::Fills(ps) | OverrideValue::StrokePaints(ps) => {
                    add(ps.len() * sz::<Paint>())
                }
                OverrideValue::Property(pv) => add(pv.estimated_heap_bytes()),
                OverrideValue::Layer(layer) => add(layer.heap_bytes()),
                OverrideValue::Visible(_)
                | OverrideValue::Opacity(_)
                | OverrideValue::Size { .. } => {}
            }
        }
    }
    for (k, col) in &doc.collections {
        add(k.len() + col.name.len() + col.default_mode.len() + mb(&col.variables));
        add(col.modes.len() * sz::<VariableMode>());
        for m in &col.modes {
            add(m.id.len() + m.name.len());
        }
        for (vk, v) in &col.variables {
            add(vk.len() + v.name.len() + opt(&v.description) + mb(&v.values_by_mode));
            for (mk, mv) in &v.values_by_mode {
                let x = match mv {
                    VariableValue::String(s) => s.len(),
                    VariableValue::Alias { collection, name } => collection.len() + name.len(),
                    _ => 0,
                };
                add(mk.len() + x);
            }
        }
    }
    for (k, s) in &doc.styles {
        let tf = s
            .text_style
            .as_ref()
            .map_or(0, |ts| ts.font.family.len() + ts.font.style.len());
        add(k.len()
            + s.name.len()
            + tf
            + s.paints.len() * sz::<Paint>()
            + s.effects.len() * sz::<Effect>());
    }
    for (k, e) in &doc.code_connect {
        add(k.len() + e.node_id.len() + e.source.len() + e.component_name.len() + sm(&e.prop_map));
    }
    if let Some(p) = &doc.provenance {
        add(opt(&p.root_manifest) + sm(&p.module_files) + mb(&p.node_sources));
        add(p
            .node_sources
            .keys()
            .map(|id| id.as_str().len())
            .sum::<usize>());
    }
    t
}

/// 3-way merges `base`, `ours`, and `theirs` under `budget` and clamped `limits`, favoring `ours` on conflicts and validating output invariants (`# Errors`: `LimitExceeded`, `Codec`, `Validation`).
pub fn merge_scenes_with_budget_and_limits(
    base: &AkDesignDocument,
    ours: &AkDesignDocument,
    theirs: &AkDesignDocument,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
) -> DesignResult<MergeResult> {
    let clamped_limits = limits.clamped_to_hard_ceilings();
    let eff_budget = budget.with_effective_cap(clamped_limits.max_peak_request_bytes);
    let clone_bytes = estimate_document_clone_bytes(base)
        .saturating_add(estimate_document_clone_bytes(ours))
        .saturating_add(estimate_document_clone_bytes(theirs));
    let _clone_res = eff_budget.try_reserve(clone_bytes)?;
    let mut base_n = base.clone();
    base_n.normalize();
    let mut ours_n = ours.clone();
    ours_n.normalize();
    let mut theirs_n = theirs.clone();
    theirs_n.normalize();

    // Reconcile colliding blob indices on `theirs` BEFORE comparing/merging vectors and sidecars.
    let (premerged_blobs, theirs_blob_remap) = if let (Some(o_p), Some(t_p)) =
        (ours_n.preserved.as_deref(), theirs_n.preserved.as_deref())
    {
        let (blobs, remap) = merge_preserved_blobs_with_remap(
            base_n.preserved.as_deref(),
            o_p,
            t_p,
            &eff_budget,
            &clamped_limits,
        )?;
        (Some(blobs), remap)
    } else {
        (None, BTreeMap::new())
    };
    let theirs_opaque_blob_conflicts = remap_theirs_branch_blobs(
        &mut theirs_n,
        &theirs_blob_remap,
        &eff_budget,
        &clamped_limits,
    )?;

    let mut state = MergeState::default();

    let doc_name = state.merge_field(
        "document",
        "name",
        &base_n.name,
        &ours_n.name,
        &theirs_n.name,
    );
    let doc_version = state.merge_field(
        "document",
        "version",
        &base_n.version,
        &ours_n.version,
        &theirs_n.version,
    );
    let doc_color_profile = state.merge_field(
        "document",
        "color_profile",
        &base_n.color_profile,
        &ours_n.color_profile,
        &theirs_n.color_profile,
    );

    let ambiguous_source_ids = collect_ambiguous_source_ids(&[&base_n, &ours_n, &theirs_n]);
    let base_idx = MergeDocIndex::build(&base_n, &ambiguous_source_ids);
    let ours_idx = MergeDocIndex::build(&ours_n, &ambiguous_source_ids);
    let theirs_idx = MergeDocIndex::build(&theirs_n, &ambiguous_source_ids);

    let all_node_keys: BTreeSet<MergeEntityKey> = base_idx
        .by_key
        .keys()
        .chain(ours_idx.by_key.keys())
        .chain(theirs_idx.by_key.keys())
        .cloned()
        .collect();

    let mut used_output_ids: BTreeSet<NodeId> = BTreeSet::new();
    let mut reserved_ids: BTreeSet<NodeId> = BTreeSet::new();
    for doc in [&base_n, &ours_n, &theirs_n] {
        for page in &doc.pages {
            reserved_ids.insert(page.id.clone());
            let is_canvas_node = doc
                .nodes
                .get(&page.id)
                .is_some_and(|n| n.kind == NodeKind::Canvas);
            if !is_canvas_node {
                used_output_ids.insert(page.id.clone());
            }
        }
        for id in doc.nodes.keys() {
            reserved_ids.insert(id.clone());
        }
        if let Some(preserved) = &doc.preserved {
            for id in preserved.source_to_wire.keys() {
                reserved_ids.insert(id.clone());
            }
            for id in preserved.baseline_node_digests.keys() {
                reserved_ids.insert(id.clone());
            }
        }
    }

    // Reserve surviving (including resurrected) RawNode IDs first so raw nodes keep their identity.
    let surviving_keys = compute_surviving_keys(&all_node_keys, &base_idx, &ours_idx, &theirs_idx);
    let mut allocation_order: Vec<&MergeEntityKey> = Vec::with_capacity(all_node_keys.len());
    allocation_order.extend(
        all_node_keys
            .iter()
            .filter(|k| matches!(k, MergeEntityKey::RawNode(_)) && surviving_keys.contains(*k)),
    );
    allocation_order.extend(
        all_node_keys
            .iter()
            .filter(|k| matches!(k, MergeEntityKey::Source(_)) && surviving_keys.contains(*k)),
    );
    allocation_order.extend(
        all_node_keys
            .iter()
            .filter(|k| !surviving_keys.contains(*k)),
    );

    let mut key_to_output_id: BTreeMap<MergeEntityKey, NodeId> = BTreeMap::new();
    for key in allocation_order {
        let preferred = ours_idx
            .by_key
            .get(key)
            .or_else(|| theirs_idx.by_key.get(key))
            .or_else(|| base_idx.by_key.get(key))
            .map(|n| n.id.clone())
            .unwrap_or_else(|| NodeId::new(key.as_str()));
        let chosen = if !preferred.as_str().is_empty() && used_output_ids.insert(preferred.clone())
        {
            reserved_ids.insert(preferred.clone());
            preferred
        } else {
            allocate_fresh_node_id(key, &mut used_output_ids, &mut reserved_ids)
        };
        key_to_output_id.insert(key.clone(), chosen);
    }

    let base_remap = build_id_remap(&base_idx, &key_to_output_id);
    let ours_remap = build_id_remap(&ours_idx, &key_to_output_id);
    let theirs_remap = build_id_remap(&theirs_idx, &key_to_output_id);

    let mut merged_nodes: BTreeMap<MergeEntityKey, MergedNodeEntry> = BTreeMap::new();
    let mut existence_conflicts: BTreeSet<MergeEntityKey> = BTreeSet::new();

    for key in &all_node_keys {
        let b = base_idx.by_key.get(key).copied();
        let o = ours_idx.by_key.get(key).copied();
        let t = theirs_idx.by_key.get(key).copied();
        let out_id = key_to_output_id[key].clone();

        match (b, o, t) {
            (None, Some(on), None) => {
                state.auto_merged_count += 1;
                let op = ours_idx.parent_ref(on);
                merged_nodes.insert(
                    key.clone(),
                    MergedNodeEntry {
                        record: clone_node_for_output(
                            &ours_idx,
                            on,
                            out_id,
                            &key_to_output_id,
                            &ours_remap,
                        ),
                        parent: op.clone(),
                        parent_from_theirs: false,
                        base_parent: None,
                        ours_parent: Some(op),
                        theirs_parent: None,
                        origin: EntityOrigin::Ours,
                    },
                );
            }
            (None, None, Some(tn)) => {
                state.auto_merged_count += 1;
                let tp = theirs_idx.parent_ref(tn);
                merged_nodes.insert(
                    key.clone(),
                    MergedNodeEntry {
                        record: clone_node_for_output(
                            &theirs_idx,
                            tn,
                            out_id,
                            &key_to_output_id,
                            &theirs_remap,
                        ),
                        parent: tp.clone(),
                        parent_from_theirs: true,
                        base_parent: None,
                        ours_parent: None,
                        theirs_parent: Some(tp),
                        origin: EntityOrigin::Theirs,
                    },
                );
            }
            (None, Some(on), Some(tn)) => {
                if node_semantically_equal(&ours_idx, on, &theirs_idx, tn) {
                    state.auto_merged_count += 1;
                } else {
                    existence_conflicts.insert(key.clone());
                    state.push_conflict(
                        key.to_string(),
                        "existence",
                        DiffValue::Null,
                        DiffValue::from(NodeSummary::from_node(on)),
                        DiffValue::from(NodeSummary::from_node(tn)),
                    );
                }
                let op = ours_idx.parent_ref(on);
                let tp = theirs_idx.parent_ref(tn);
                merged_nodes.insert(
                    key.clone(),
                    MergedNodeEntry {
                        record: clone_node_for_output(
                            &ours_idx,
                            on,
                            out_id,
                            &key_to_output_id,
                            &ours_remap,
                        ),
                        parent: op.clone(),
                        parent_from_theirs: false,
                        base_parent: None,
                        ours_parent: Some(op),
                        theirs_parent: Some(tp),
                        origin: EntityOrigin::Ours,
                    },
                );
            }
            (Some(bn), Some(on), None) => {
                if node_semantically_equal(&base_idx, bn, &ours_idx, on) {
                    state.auto_merged_count += 1;
                } else {
                    existence_conflicts.insert(key.clone());
                    state.push_conflict(
                        key.to_string(),
                        "existence",
                        DiffValue::from(NodeSummary::from_node(bn)),
                        DiffValue::from(NodeSummary::from_node(on)),
                        DiffValue::Null,
                    );
                    let bp = base_idx.parent_ref(bn);
                    let op = ours_idx.parent_ref(on);
                    merged_nodes.insert(
                        key.clone(),
                        MergedNodeEntry {
                            record: clone_node_for_output(
                                &ours_idx,
                                on,
                                out_id,
                                &key_to_output_id,
                                &ours_remap,
                            ),
                            parent: op.clone(),
                            parent_from_theirs: false,
                            base_parent: Some(bp),
                            ours_parent: Some(op),
                            theirs_parent: None,
                            origin: EntityOrigin::Ours,
                        },
                    );
                }
            }
            (Some(bn), None, Some(tn)) => {
                if node_semantically_equal(&base_idx, bn, &theirs_idx, tn) {
                    state.auto_merged_count += 1;
                } else {
                    existence_conflicts.insert(key.clone());
                    state.push_conflict(
                        key.to_string(),
                        "existence",
                        DiffValue::from(NodeSummary::from_node(bn)),
                        DiffValue::Null,
                        DiffValue::from(NodeSummary::from_node(tn)),
                    );
                }
            }
            (Some(bn), Some(on), Some(tn)) => {
                let entry = merge_three_nodes(
                    key,
                    bn,
                    on,
                    tn,
                    &base_idx,
                    &ours_idx,
                    &theirs_idx,
                    &key_to_output_id,
                    &base_remap,
                    &ours_remap,
                    &theirs_remap,
                    &mut state,
                );
                merged_nodes.insert(key.clone(), entry);
            }
            _ => {}
        }
    }

    // Resurrect deleted ancestor, component, or ComponentSet variant nodes required by surviving nodes.
    let output_id_to_key: BTreeMap<&NodeId, &MergeEntityKey> =
        key_to_output_id.iter().map(|(key, id)| (id, key)).collect();
    loop {
        let mut sets_with_variant: BTreeSet<MergeEntityKey> = BTreeSet::new();
        for entry in merged_nodes.values() {
            if entry.record.kind == NodeKind::Component
                && let LogicalParent::Node(p_key) = entry.parent.logical()
            {
                sets_with_variant.insert(p_key);
            }
        }
        let mut needed: BTreeSet<MergeEntityKey> = BTreeSet::new();
        for entry in merged_nodes.values() {
            if let ParentRef::Node(p_key) = &entry.parent
                && !merged_nodes.contains_key(p_key)
                && (ours_idx.by_key.contains_key(p_key)
                    || theirs_idx.by_key.contains_key(p_key)
                    || base_idx.by_key.contains_key(p_key))
            {
                needed.insert(p_key.clone());
            }
            if entry.record.kind == NodeKind::Instance
                && let Some(cid) = &entry.record.component_id
                && let Some(&comp_key) = output_id_to_key.get(cid)
            {
                if !merged_nodes.contains_key(comp_key)
                    && (ours_idx.by_key.contains_key(comp_key)
                        || theirs_idx.by_key.contains_key(comp_key)
                        || base_idx.by_key.contains_key(comp_key))
                {
                    needed.insert(comp_key.clone());
                } else if merged_nodes
                    .get(comp_key)
                    .is_some_and(|target| target.record.kind == NodeKind::ComponentSet)
                    && !sets_with_variant.contains(comp_key)
                    && let Some(variant_key) = find_resurrectable_variant_key(
                        comp_key,
                        &entry.record.instance_overrides,
                        entry.origin == EntityOrigin::Theirs,
                        &base_idx,
                        &ours_idx,
                        &theirs_idx,
                        |k| merged_nodes.contains_key(k),
                    )
                {
                    needed.insert(variant_key);
                }
            }
        }
        if needed.is_empty() {
            break;
        }
        for dep_key in needed {
            let Some((src_idx, src_node, origin)) =
                lookup_resurrection_source(&dep_key, &base_idx, &ours_idx, &theirs_idx)
            else {
                continue;
            };
            let src_remap = match origin {
                EntityOrigin::Ours => &ours_remap,
                EntityOrigin::Theirs => &theirs_remap,
                EntityOrigin::Base | EntityOrigin::Merged => &base_remap,
            };
            let out_id = key_to_output_id[&dep_key].clone();
            let p_ref = src_idx.parent_ref(src_node);
            merged_nodes.insert(
                dep_key.clone(),
                MergedNodeEntry {
                    record: clone_node_for_output(
                        src_idx,
                        src_node,
                        out_id,
                        &key_to_output_id,
                        src_remap,
                    ),
                    parent: p_ref.clone(),
                    parent_from_theirs: false,
                    base_parent: base_idx
                        .by_key
                        .get(&dep_key)
                        .map(|n| base_idx.parent_ref(n)),
                    ours_parent: ours_idx
                        .by_key
                        .get(&dep_key)
                        .map(|n| ours_idx.parent_ref(n)),
                    theirs_parent: theirs_idx
                        .by_key
                        .get(&dep_key)
                        .map(|n| theirs_idx.parent_ref(n)),
                    origin,
                },
            );
            if existence_conflicts.insert(dep_key.clone()) {
                state.push_conflict(
                    dep_key.to_string(),
                    "existence",
                    base_idx.by_key.get(&dep_key).map_or(DiffValue::Null, |n| {
                        DiffValue::from(NodeSummary::from_node(n))
                    }),
                    ours_idx.by_key.get(&dep_key).map_or(DiffValue::Null, |n| {
                        DiffValue::from(NodeSummary::from_node(n))
                    }),
                    theirs_idx
                        .by_key
                        .get(&dep_key)
                        .map_or(DiffValue::Null, |n| {
                            DiffValue::from(NodeSummary::from_node(n))
                        }),
                );
            }
        }
    }

    break_reparent_cycles(&mut merged_nodes, &mut state);

    let order_keys: BTreeMap<MergeEntityKey, String> = merged_nodes
        .iter()
        .map(|(k, e)| (k.clone(), e.record.order_key.clone()))
        .collect();

    let mut roots_by_page: BTreeMap<String, BTreeSet<MergeEntityKey>> = BTreeMap::new();
    let mut children_by_parent: BTreeMap<MergeEntityKey, BTreeSet<MergeEntityKey>> =
        BTreeMap::new();
    for (key, entry) in &merged_nodes {
        match &entry.parent {
            ParentRef::Node(p_key) => {
                children_by_parent
                    .entry(p_key.clone())
                    .or_default()
                    .insert(key.clone());
            }
            ParentRef::Page { page_id, .. } => {
                roots_by_page
                    .entry(page_id.as_str().to_owned())
                    .or_default()
                    .insert(key.clone());
            }
            ParentRef::None => {}
        }
    }

    let pages = merge_pages(
        &base_n,
        &ours_n,
        &theirs_n,
        &base_idx,
        &ours_idx,
        &theirs_idx,
        &mut roots_by_page,
        &order_keys,
        &key_to_output_id,
        &mut state,
    );

    let empty_children: BTreeSet<MergeEntityKey> = BTreeSet::new();
    for (key, entry) in &mut merged_nodes {
        entry.record.parent = match &entry.parent {
            ParentRef::Node(p_key) => Some(
                key_to_output_id
                    .get(p_key)
                    .cloned()
                    .unwrap_or_else(|| NodeId::new(p_key.as_str())),
            ),
            ParentRef::Page {
                page_id,
                explicit_parent,
            } => explicit_parent.then(|| page_id.clone()),
            ParentRef::None => None,
        };
        let surviving_children = children_by_parent.get(key).unwrap_or(&empty_children);
        let b_children = base_idx
            .by_key
            .get(key)
            .map(|n| base_idx.resolved_children_keys(n))
            .unwrap_or_default();
        let o_children = ours_idx
            .by_key
            .get(key)
            .map(|n| ours_idx.resolved_children_keys(n))
            .unwrap_or_default();
        let t_children = theirs_idx
            .by_key
            .get(key)
            .map(|n| theirs_idx.resolved_children_keys(n))
            .unwrap_or_default();
        let key_label = key.to_string();
        let ordered_children = state.merge_ordered_ids(
            &key_label,
            "children",
            &b_children,
            &o_children,
            &t_children,
            surviving_children,
            &order_keys,
        );
        entry.record.children = ordered_children
            .into_iter()
            .filter_map(|k| key_to_output_id.get(&k).cloned())
            .collect();
    }

    let mut collections = merge_collections(
        &base_n.collections,
        &ours_n.collections,
        &theirs_n.collections,
        &mut state,
    );
    let mut styles = merge_styles(&base_n.styles, &ours_n.styles, &theirs_n.styles, &mut state);
    let code_connect = merge_code_connect(
        &base_n.code_connect,
        &ours_n.code_connect,
        &theirs_n.code_connect,
        &base_remap,
        &ours_remap,
        &theirs_remap,
        &mut state,
    );

    preserve_referenced_deleted_styles(
        &merged_nodes,
        &mut styles,
        &base_n.styles,
        &ours_n.styles,
        &theirs_n.styles,
        &mut state,
    );
    preserve_referenced_deleted_pinned_modes(
        &merged_nodes,
        &mut collections,
        &base_n.collections,
        &ours_n.collections,
        &theirs_n.collections,
        &mut state,
    );
    preserve_referenced_deleted_tokens(
        &merged_nodes,
        &styles,
        &mut collections,
        &base_n.collections,
        &ours_n.collections,
        &theirs_n.collections,
        &mut state,
    );

    let (guid_plan, surviving_meta) = reconcile_wire_guids(
        &mut merged_nodes,
        &pages,
        &base_n,
        &ours_n,
        &theirs_n,
        &base_idx,
        &ours_idx,
        &theirs_idx,
    );

    let mut nodes: BTreeMap<NodeId, NodeRecord> = merged_nodes
        .into_values()
        .map(|entry| (entry.record.id.clone(), entry.record))
        .collect();

    for page in &pages {
        reconcile_sibling_order_keys(&page.root_children, &mut nodes);
    }
    let parent_child_lists: Vec<Vec<NodeId>> = nodes
        .values()
        .filter(|n| !n.children.is_empty())
        .map(|n| n.children.clone())
        .collect();
    for children in &parent_child_lists {
        reconcile_sibling_order_keys(children, &mut nodes);
    }

    let surviving_node_ids: BTreeSet<NodeId> = nodes.keys().cloned().collect();
    let surviving_ids_with_pages: BTreeSet<NodeId> = surviving_node_ids
        .iter()
        .cloned()
        .chain(pages.iter().map(|p| p.id.clone()))
        .collect();
    let surviving_collections: BTreeSet<String> = collections.keys().cloned().collect();
    let surviving_styles: BTreeSet<String> = styles.keys().cloned().collect();

    let preserved_ctx = PreservedMergeContext {
        base_remap: &base_remap,
        ours_remap: &ours_remap,
        theirs_remap: &theirs_remap,
        guid_plan: &guid_plan,
        merged_color_profile: doc_color_profile,
        premerged_blobs,
        theirs_blob_remap: &theirs_blob_remap,
        theirs_opaque_blob_conflicts: &theirs_opaque_blob_conflicts,
        surviving_ids: &surviving_ids_with_pages,
        surviving_collections: &surviving_collections,
        surviving_styles: &surviving_styles,
        surviving_meta: &surviving_meta,
    };
    let preserved = merge_preserved(
        base_n.preserved.as_deref(),
        ours_n.preserved.as_deref(),
        theirs_n.preserved.as_deref(),
        preserved_ctx,
        &nodes,
        &mut state,
        &eff_budget,
        &clamped_limits,
    )?
    .map(Into::into);

    let provenance = merge_provenance(
        &base_n.provenance,
        &ours_n.provenance,
        &theirs_n.provenance,
        &ours_remap,
        &theirs_remap,
        &surviving_node_ids,
    );

    let mut document = AkDesignDocument {
        name: doc_name,
        version: doc_version,
        color_profile: doc_color_profile,
        pages,
        nodes,
        collections,
        styles,
        code_connect,
        preserved,
        provenance,
    };
    document.normalize();

    validate_document_invariants_with_limits(&document, &clamped_limits)?;

    state.conflicts.sort_by(|a, b| {
        a.node_id
            .cmp(&b.node_id)
            .then_with(|| a.property.cmp(&b.property))
    });

    Ok(MergeResult {
        document,
        conflicts: state.conflicts,
        auto_merged_count: state.auto_merged_count,
    })
}

#[cfg(test)]
mod budget_and_sidecar_tests {
    use super::*;
    use crate::error::DesignError;
    use crate::ir::{DerivedTextData, PreservedFigData, SourceId, WireGuid};
    use crate::kiwi::schema_table::{
        KiwiField, KiwiFieldType, KiwiValue, decode_message_exact_with_limits,
        encode_binary_schema, encode_message_strict_with_budget, try_default_fig_schema,
    };

    #[test]
    fn merge_reserves_modeled_document_clone_bytes_before_cloning() {
        let doc = AkDesignDocument {
            name: "n".repeat(2 * 1024 * 1024),
            version: 1,
            ..AkDesignDocument::default()
        };
        let err = merge_scenes_with_budget_and_limits(
            &doc,
            &doc,
            &doc,
            &RequestMemoryBudget::new(1),
            &DesignLimits::default(),
        )
        .unwrap_err();
        assert!(matches!(
            err,
            DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                ..
            }
        ));
        let roomy = RequestMemoryBudget::new(64 * 1024 * 1024);
        let _ =
            merge_scenes_with_budget_and_limits(&doc, &doc, &doc, &roomy, &DesignLimits::default())
                .unwrap();
        assert!(roomy.peak_bytes() >= 6 * 1024 * 1024);
        assert_eq!(roomy.current_bytes(), 0);
    }

    #[test]
    fn derived_text_transcode_uses_target_renamed_definition() {
        let mut src = try_default_fig_schema()
            .expect("embedded fig.kiwi.bin schema")
            .clone();
        let add_note = |sc: &mut crate::kiwi::schema_table::KiwiSchema, def: &str, id: u32| {
            let d = &mut sc.defs[sc.defs_by_name[def]];
            let idx = d.fields.len();
            d.fields.push(KiwiField {
                name: "dtNote".into(),
                field_type: Some(KiwiFieldType::String),
                is_array: false,
                value: id,
            });
            d.fields_by_id.insert(id, idx);
            d.fields_by_name.insert("dtNote".into(), idx);
        };
        add_note(&mut src, "DerivedTextData", 77);
        let mut dst = src.clone();
        let mut v2 = dst.defs[dst.defs_by_name["DerivedTextData"]].clone();
        v2.name = "DerivedTextDataV2".into();
        let note_idx = v2.fields_by_name["dtNote"];
        v2.fields[note_idx].value = 88;
        v2.fields_by_id.remove(&77);
        v2.fields_by_id.insert(88, note_idx);
        let v2_idx = dst.defs.len();
        dst.defs.push(v2);
        dst.defs_by_name.insert("DerivedTextDataV2".into(), v2_idx);
        let nc = &mut dst.defs[dst.defs_by_name["NodeChange"]];
        let dt_fi = nc.fields_by_name["derivedTextData"];
        nc.fields[dt_fi].field_type = Some(KiwiFieldType::Named("DerivedTextDataV2".into()));

        let mk_doc = |sc: &crate::kiwi::schema_table::KiwiSchema, dt: Option<Vec<u8>>| {
            let g = WireGuid::new(1, 1);
            let mut derived_text = BTreeMap::new();
            if let Some(raw_kiwi_bytes) = dt {
                derived_text.insert(
                    g,
                    DerivedTextData {
                        raw_kiwi_bytes,
                        ..DerivedTextData::default()
                    },
                );
            }
            let preserved = PreservedFigData {
                schema_blob: encode_binary_schema(sc).unwrap(),
                container_version: 21,
                derived_text,
                source_to_wire: BTreeMap::from([
                    (NodeId::new("page-1"), WireGuid::new(0, 1)),
                    (NodeId::new("n1"), g),
                ]),
                ..PreservedFigData::default()
            };
            AkDesignDocument {
                name: "dt".into(),
                version: 1,
                pages: vec![PageMeta {
                    id: NodeId::new("page-1"),
                    name: "P1".into(),
                    background: None,
                    background_token: None,
                    root_children: vec![NodeId::new("n1")],
                }],
                nodes: BTreeMap::from([(
                    NodeId::new("n1"),
                    NodeRecord {
                        id: NodeId::new("n1"),
                        source_id: Some(SourceId::new("root.n1").unwrap()),
                        kind: NodeKind::Frame,
                        name: "n1".into(),
                        width: 10.0,
                        height: 10.0,
                        visible: true,
                        opacity: 1.0,
                        order_key: "a0".into(),
                        wire_guid: Some(g),
                        ..NodeRecord::default()
                    },
                )]),
                preserved: Some(preserved.into()),
                ..AkDesignDocument::default()
            }
        };
        let (bud, lim) = (RequestMemoryBudget::default(), DesignLimits::default());
        let dt_val = KiwiValue::Object(BTreeMap::from([(
            "dtNote".into(),
            KiwiValue::String("hello-v2".into()),
        )]));
        let (src_bytes, _) =
            encode_message_strict_with_budget(&src, "DerivedTextData", &dt_val, &bud).unwrap();
        let merged = merge_scenes_with_budget_and_limits(
            &mk_doc(&src, None),
            &mk_doc(&dst, None),
            &mk_doc(&src, Some(src_bytes)),
            &bud,
            &lim,
        )
        .unwrap();
        assert!(merged.conflicts.is_empty());
        let out_bytes = &merged.document.preserved.as_ref().unwrap().derived_text
            [&WireGuid::new(1, 1)]
            .raw_kiwi_bytes;
        let (decoded, _) =
            decode_message_exact_with_limits(&dst, "DerivedTextDataV2", out_bytes, &bud, &lim)
                .unwrap();
        assert_eq!(
            decoded.field("dtNote"),
            Some(&KiwiValue::String("hello-v2".into()))
        );
    }
}
