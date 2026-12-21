mod conflict_values;
mod guid_reconcile;
mod index;
mod invariants;
mod node_fields;
mod order;
mod preserved_baselines;
mod preserved_wire;
mod resources;
mod variants;

pub use conflict_values::{MergeConflict, MergeResult};
pub use invariants::{validate_document_invariants, validate_document_invariants_with_limits};

use std::collections::{BTreeMap, BTreeSet};

use crate::error::DesignResult;
use crate::ir::{AkDesignDocument, DiffValue, NodeId, NodeKind, NodeRecord, NodeSummary};
use crate::vcs::MergeEntityKey;
use crate::vcs::semantic_diff::collect_ambiguous_source_ids;

use conflict_values::{MergeState, break_reparent_cycles, merge_pages};
use guid_reconcile::reconcile_wire_guids;
use index::{
    EntityOrigin, LogicalParent, MergeDocIndex, MergedNodeEntry, ParentRef, allocate_fresh_node_id,
    build_id_remap, compute_surviving_keys, find_resurrectable_variant_key,
    lookup_resurrection_source,
};
use node_fields::{clone_node_for_output, merge_three_nodes, node_semantically_equal};
use order::reconcile_sibling_order_keys;
use preserved_baselines::merge_provenance;
use preserved_wire::{
    PreservedMergeContext, merge_preserved, merge_preserved_blobs_with_remap,
    remap_theirs_branch_blobs,
};
use resources::{
    merge_code_connect, merge_collections, merge_styles, preserve_referenced_deleted_pinned_modes,
    preserve_referenced_deleted_styles, preserve_referenced_deleted_tokens,
};

pub fn merge_scenes(
    base: &AkDesignDocument,
    ours: &AkDesignDocument,
    theirs: &AkDesignDocument,
) -> DesignResult<MergeResult> {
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
            base_n.preserved.as_deref().map(|b| &b.blobs),
            &o_p.blobs,
            &t_p.blobs,
        )?;
        (Some(blobs), remap)
    } else {
        (None, BTreeMap::new())
    };
    let theirs_opaque_blob_conflicts = remap_theirs_branch_blobs(&mut theirs_n, &theirs_blob_remap);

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
    )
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

    validate_document_invariants(&document)?;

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
