use std::collections::{BTreeMap, BTreeSet};

use crate::ir::{AkDesignDocument, NodeId, NodeKind, NodeRecord, PageMeta, WireGuid};
use crate::scene::mint_wire_guid;
use crate::vcs::MergeEntityKey;

use super::index::{EntityOrigin, MergeDocIndex, MergedNodeEntry};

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

fn json_object_as_wire_guid(map: &serde_json::Map<String, serde_json::Value>) -> Option<WireGuid> {
    let session_id = map
        .get("sessionID")
        .or_else(|| map.get("session_id"))
        .and_then(serde_json::Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())?;
    let local_id = map
        .get("localID")
        .or_else(|| map.get("local_id"))
        .and_then(serde_json::Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())?;
    Some(WireGuid::new(session_id, local_id))
}

fn json_references_any_guid(value: &serde_json::Value, guids: &BTreeSet<WireGuid>) -> bool {
    if guids.is_empty() {
        return false;
    }
    match value {
        serde_json::Value::Object(map) => {
            if let Some(g) = json_object_as_wire_guid(map)
                && guids.contains(&g)
            {
                return true;
            }
            map.values().any(|v| json_references_any_guid(v, guids))
        }
        serde_json::Value::Array(items) => items
            .iter()
            .any(|item| json_references_any_guid(item, guids)),
        _ => false,
    }
}

pub(super) fn remap_wire_guid_raw_changes(
    map: &BTreeMap<WireGuid, serde_json::Value>,
    remap: &BTreeMap<WireGuid, WireGuid>,
) -> BTreeMap<WireGuid, serde_json::Value> {
    if remap.is_empty() {
        return map.clone();
    }
    let remapped_old_guids: BTreeSet<WireGuid> = remap.keys().copied().collect();
    let mut out = BTreeMap::new();
    for (&guid, val) in map {
        if remap.contains_key(&guid) || json_references_any_guid(val, &remapped_old_guids) {
            continue;
        }
        out.insert(guid, val.clone());
    }
    out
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
            guids.extend(p.raw_node_changes.keys().copied());
            guids.extend(p.source_to_wire.values().copied());
        }
    }
    guids
}

fn lookup_branch_wire_guid(doc: &AkDesignDocument, node: Option<&NodeRecord>) -> Option<WireGuid> {
    let n = node?;
    n.wire_guid.or_else(|| {
        doc.preserved
            .as_deref()
            .and_then(|p| p.source_to_wire.get(&n.id).copied())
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
        let b_pg = base_n
            .preserved
            .as_deref()
            .and_then(|p| p.source_to_wire.get(&page.id).copied());
        let o_pg = ours_n
            .preserved
            .as_deref()
            .and_then(|p| p.source_to_wire.get(&page.id).copied());
        let t_pg = theirs_n
            .preserved
            .as_deref()
            .and_then(|p| p.source_to_wire.get(&page.id).copied());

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
        let b_guid = lookup_branch_wire_guid(base_n, b_node);
        let o_guid = lookup_branch_wire_guid(ours_n, o_node);
        let t_guid = lookup_branch_wire_guid(theirs_n, t_node);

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

        surviving_meta.insert(
            entry.record.id.clone(),
            SurvivingEntityMeta {
                origin: entry.origin,
                wire_guid: final_guid,
                ours_old_id: o_node.map(|n| n.id.clone()),
                theirs_old_id: t_node.map(|n| n.id.clone()),
                base_old_id: b_node.map(|n| n.id.clone()),
            },
        );
    }

    (plan, surviving_meta)
}
