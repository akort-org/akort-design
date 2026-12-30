use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use super::baselines::{
    BaselineDigests, Charged, HeapMeter, ReconciledBaselines, SourceBaselines, synced_color_profile,
};
use super::declared_pages;
use super::envelope::{
    has_retained_collection_record, has_retained_style_record, has_retained_variable_record,
    has_retained_wire_record,
};
use crate::error::DesignResult;
use crate::ir::{
    AkDesignDocument, ModuleKind, NodeId, ParsedModule, PreservedFigData, SourceId, WireGuid,
    local_id, split_scoped_id,
};
use crate::limits::RequestMemoryBudget;

#[derive(Default)]
pub(super) struct OldNodeIndices<'a> {
    pub(super) old_id_to_wg: BTreeMap<&'a NodeId, WireGuid>,
    pub(super) wg_to_old_ids: BTreeMap<WireGuid, Vec<&'a NodeId>>,
    pub(super) old_source_id_to_old_id: BTreeMap<&'a SourceId, Option<&'a NodeId>>,
    pub(super) old_file_local_to_old_id: BTreeMap<(&'a str, String), &'a NodeId>,
    pub(super) old_page_name_to_id: BTreeMap<&'a str, &'a NodeId>,
}

impl<'a> OldNodeIndices<'a> {
    fn track_wire_guid(
        &mut self,
        id: &'a NodeId,
        wg: WireGuid,
        meter: &mut HeapMeter,
    ) -> DesignResult<()> {
        const ID_REF_BYTES: usize = std::mem::size_of::<&NodeId>();
        if !self.old_id_to_wg.contains_key(id) {
            meter.charge_insert(&self.old_id_to_wg, 0)?;
            self.old_id_to_wg.insert(id, wg);
        }
        if let Some(ids) = self.wg_to_old_ids.get_mut(&wg) {
            if !ids.contains(&id) {
                meter.charge(2 * ID_REF_BYTES)?;
                ids.push(id);
            }
        } else {
            meter.charge_insert(&self.wg_to_old_ids, 4 * ID_REF_BYTES)?;
            self.wg_to_old_ids.insert(wg, vec![id]);
        }
        Ok(())
    }

    fn track_unique_source_id(
        &mut self,
        sid: &'a SourceId,
        id: &'a NodeId,
        meter: &mut HeapMeter,
    ) -> DesignResult<()> {
        match self.old_source_id_to_old_id.get_mut(sid) {
            None => {
                meter.charge_insert(&self.old_source_id_to_old_id, 0)?;
                self.old_source_id_to_old_id.insert(sid, Some(id));
            }
            Some(slot) => {
                if slot.is_some_and(|existing| existing != id) {
                    *slot = None;
                }
            }
        }
        Ok(())
    }

    fn track_file_local(
        &mut self,
        rel_path: &'a str,
        local: String,
        id: &'a NodeId,
        meter: &mut HeapMeter,
    ) -> DesignResult<()> {
        if !self
            .old_file_local_to_old_id
            .contains_key(&(rel_path, local.clone()))
        {
            meter.charge_insert(&self.old_file_local_to_old_id, local.len())?;
            self.old_file_local_to_old_id.insert((rel_path, local), id);
        }
        Ok(())
    }
}

pub(super) fn build_old_node_indices<'a>(
    preserved: &'a PreservedFigData,
    project_modules: Option<&'a BTreeMap<String, ParsedModule>>,
    project_preservation: Option<&'a PreservedFigData>,
    budget: &RequestMemoryBudget,
) -> DesignResult<Charged<OldNodeIndices<'a>>> {
    let mut meter = HeapMeter::new(budget)?;
    let mut indices = OldNodeIndices::default();

    for (id, &wg) in &preserved.source_to_wire {
        indices.track_wire_guid(id, wg, &mut meter)?;
    }
    if let Some(pp) = project_preservation {
        for (id, &wg) in &pp.source_to_wire {
            indices.track_wire_guid(id, wg, &mut meter)?;
        }
    }
    if let Some(modules) = project_modules {
        for (rel_path, module) in modules {
            if module.kind == ModuleKind::Theme {
                continue;
            }
            for page in declared_pages(module) {
                let name = page.name.as_str();
                if !name.is_empty() && !indices.old_page_name_to_id.contains_key(name) {
                    meter.charge_insert(&indices.old_page_name_to_id, 0)?;
                    indices.old_page_name_to_id.insert(name, &page.id);
                }
            }
            for (id, node) in &module.document.nodes {
                if let Some(wg) = node.wire_guid {
                    indices.track_wire_guid(id, wg, &mut meter)?;
                }
                indices.track_file_local(
                    rel_path.as_str(),
                    local_id(id).into_owned(),
                    id,
                    &mut meter,
                )?;
                if let Some(sid) = &node.source_id {
                    indices.track_unique_source_id(sid, id, &mut meter)?;
                    indices.track_file_local(
                        rel_path.as_str(),
                        sid.as_str().to_owned(),
                        id,
                        &mut meter,
                    )?;
                }
            }
        }
    }

    Ok(meter.finish(indices))
}

/// First node in document order that explicitly carries each wire GUID.
pub(super) fn claimed_wire_guids<'a>(
    doc: &'a AkDesignDocument,
    budget: &RequestMemoryBudget,
) -> DesignResult<Charged<BTreeMap<WireGuid, &'a NodeId>>> {
    let mut meter = HeapMeter::new(budget)?;
    let mut claimed: BTreeMap<WireGuid, &'a NodeId> = BTreeMap::new();
    for (node_id, node) in &doc.nodes {
        if let Some(wg) = node.wire_guid
            && !claimed.contains_key(&wg)
        {
            meter.charge_insert(&claimed, 0)?;
            claimed.insert(wg, node_id);
        }
    }
    Ok(meter.finish(claimed))
}

fn lookup_baseline_for_wg<'a>(
    wg: WireGuid,
    preferred_id: &'a NodeId,
    wg_to_old_ids: &BTreeMap<WireGuid, Vec<&'a NodeId>>,
    source_nodes: &'a BTreeMap<NodeId, String>,
) -> Option<(&'a NodeId, &'a String)> {
    let old_ids = wg_to_old_ids.get(&wg)?;
    if old_ids.contains(&preferred_id)
        && let Some(digest) = source_nodes.get(preferred_id)
    {
        return Some((preferred_id, digest));
    }
    old_ids
        .iter()
        .find_map(|&old_id| source_nodes.get(old_id).map(|digest| (old_id, digest)))
}

fn lookup_old_id_by_file_local<'a>(
    new_id: &NodeId,
    doc: &AkDesignDocument,
    indices: &OldNodeIndices<'a>,
) -> Option<&'a NodeId> {
    if let Some((local, rel_path)) = split_scoped_id(new_id.as_str())
        && let Some(&old_id) = indices
            .old_file_local_to_old_id
            .get(&(rel_path.as_str(), local.into_owned()))
    {
        return Some(old_id);
    }
    if let Some(file) = doc
        .provenance
        .as_ref()
        .and_then(|prov| prov.node_sources.get(new_id))
        .map(|span| span.file.as_str())
        .filter(|file| !file.is_empty())
        && let Some(&old_id) = indices
            .old_file_local_to_old_id
            .get(&(file, local_id(new_id).into_owned()))
    {
        return Some(old_id);
    }
    None
}

#[allow(clippy::too_many_arguments)]
pub(super) fn reconcile_preserved_baselines(
    preserved: &PreservedFigData,
    doc: &AkDesignDocument,
    project_preservation: Option<&PreservedFigData>,
    source_baselines: &SourceBaselines<'_>,
    indices: &OldNodeIndices<'_>,
    tracked_source_to_wire_guids: &BTreeSet<WireGuid>,
    new_to_old_id: Option<&BTreeMap<NodeId, NodeId>>,
    budget: &RequestMemoryBudget,
) -> DesignResult<Charged<ReconciledBaselines<'static>>> {
    let mut meter = HeapMeter::new(budget)?;
    let explicitly_claimed_wgs = claimed_wire_guids(doc, budget)?;

    let mut new_source_to_wire: BTreeMap<NodeId, WireGuid> = BTreeMap::new();
    let active_page_ids: BTreeSet<&NodeId> = doc.pages.iter().map(|p| &p.id).collect();
    for page in &doc.pages {
        let lookup_page_wg =
            |id: &NodeId| {
                preserved.source_to_wire.get(id).copied().or_else(|| {
                    project_preservation.and_then(|pp| pp.source_to_wire.get(id).copied())
                })
            };
        let direct_wg = lookup_page_wg(&page.id).or_else(|| {
            new_to_old_id
                .and_then(|map| map.get(&page.id))
                .and_then(lookup_page_wg)
        });
        if let Some(wg) = direct_wg {
            meter.charge_insert(&new_source_to_wire, page.id.as_str().len())?;
            new_source_to_wire.insert(page.id.clone(), wg);
        } else if let Some(&old_page_id) = indices.old_page_name_to_id.get(page.name.as_str())
            && !active_page_ids.contains(old_page_id)
            && let Some(wg) = lookup_page_wg(old_page_id)
        {
            meter.charge_insert(&new_source_to_wire, page.id.as_str().len())?;
            new_source_to_wire.insert(page.id.clone(), wg);
        }
    }

    let is_wg_claimed_by_other = |wg: WireGuid, target_id: &NodeId| -> bool {
        explicitly_claimed_wgs
            .value
            .get(&wg)
            .is_some_and(|&owner| owner != target_id)
    };
    let is_old_id_claimed_by_other = |old_id: &NodeId, target_id: &NodeId| -> bool {
        indices
            .old_id_to_wg
            .get(old_id)
            .is_some_and(|&wg| is_wg_claimed_by_other(wg, target_id))
    };

    let strict_wire_records = preserved.has_any_wire_records();
    let mut new_baseline_nodes: BTreeMap<NodeId, String> = BTreeMap::new();

    for (new_id, node) in &doc.nodes {
        let (resolved_wg, matched_old_id, matched_digest) = if let Some(wg) = node.wire_guid {
            if let Some((old_id, digest)) =
                lookup_baseline_for_wg(wg, new_id, &indices.wg_to_old_ids, source_baselines.nodes)
            {
                (Some(wg), Some(old_id), Some(digest))
            } else {
                let fallback_old_id = indices
                    .wg_to_old_ids
                    .get(&wg)
                    .and_then(|ids| ids.first().copied());
                let fallback_digest =
                    if fallback_old_id.is_none() && !indices.old_id_to_wg.contains_key(new_id) {
                        source_baselines.nodes.get(new_id)
                    } else {
                        None
                    };
                let matched_id = fallback_old_id.or_else(|| fallback_digest.map(|_| new_id));
                (Some(wg), matched_id, fallback_digest)
            }
        } else if let Some(&wg) = indices.old_id_to_wg.get(new_id)
            && !is_wg_claimed_by_other(wg, new_id)
        {
            if let Some(digest) = source_baselines.nodes.get(new_id) {
                (Some(wg), Some(new_id), Some(digest))
            } else if let Some((old_id, digest)) =
                lookup_baseline_for_wg(wg, new_id, &indices.wg_to_old_ids, source_baselines.nodes)
            {
                (Some(wg), Some(old_id), Some(digest))
            } else {
                (Some(wg), Some(new_id), None)
            }
        } else if let Some(old_id) = new_to_old_id.and_then(|map| map.get(new_id))
            && !is_old_id_claimed_by_other(old_id, new_id)
        {
            let wg = indices.old_id_to_wg.get(old_id).copied();
            let digest = source_baselines.nodes.get(old_id).or_else(|| {
                wg.and_then(|g| {
                    lookup_baseline_for_wg(
                        g,
                        old_id,
                        &indices.wg_to_old_ids,
                        source_baselines.nodes,
                    )
                    .map(|(_, d)| d)
                })
            });
            (wg, Some(old_id), digest)
        } else if let Some(old_id) = lookup_old_id_by_file_local(new_id, doc, indices)
            && (old_id == new_id || !doc.nodes.contains_key(old_id))
            && !is_old_id_claimed_by_other(old_id, new_id)
        {
            let wg = indices.old_id_to_wg.get(old_id).copied();
            let digest = source_baselines.nodes.get(old_id).or_else(|| {
                wg.and_then(|g| {
                    lookup_baseline_for_wg(
                        g,
                        old_id,
                        &indices.wg_to_old_ids,
                        source_baselines.nodes,
                    )
                    .map(|(_, d)| d)
                })
            });
            (wg, Some(old_id), digest)
        } else if let Some(sid) = &node.source_id
            && let Some(Some(old_id)) = indices.old_source_id_to_old_id.get(sid).copied()
            && !doc.nodes.contains_key(old_id)
            && !is_old_id_claimed_by_other(old_id, new_id)
        {
            let wg = indices.old_id_to_wg.get(old_id).copied();
            let digest = source_baselines.nodes.get(old_id).or_else(|| {
                wg.and_then(|g| {
                    lookup_baseline_for_wg(
                        g,
                        old_id,
                        &indices.wg_to_old_ids,
                        source_baselines.nodes,
                    )
                    .map(|(_, d)| d)
                })
            });
            (wg, Some(old_id), digest)
        } else if !is_old_id_claimed_by_other(new_id, new_id)
            && let Some(digest) = source_baselines.nodes.get(new_id)
        {
            (None, Some(new_id), Some(digest))
        } else {
            (None, None, None)
        };

        if let Some(digest) = matched_digest
            && (!strict_wire_records
                || resolved_wg.is_some_and(|wg| has_retained_wire_record(preserved, wg)))
        {
            meter.charge_insert(&new_baseline_nodes, new_id.as_str().len() + digest.len())?;
            new_baseline_nodes.insert(new_id.clone(), digest.clone());
        }

        if let Some(wg) = resolved_wg {
            let was_renamed = matched_old_id.is_some_and(|old_id| old_id != new_id);
            if tracked_source_to_wire_guids.contains(&wg)
                || has_retained_wire_record(preserved, wg)
                || was_renamed
            {
                meter.charge_insert(&new_source_to_wire, new_id.as_str().len())?;
                new_source_to_wire.insert(new_id.clone(), wg);
            }
        }
    }

    let strict_collection_records = preserved.has_any_wire_records()
        || preserved
            .resource_guids
            .keys()
            .any(|k| k.starts_with("collection:"))
        || !preserved.mode_order.is_empty();
    let mut new_baseline_collections: BTreeMap<String, String> = BTreeMap::new();
    for (col_key, col) in &doc.collections {
        if let Some(digest) = source_baselines.collections.get(col_key)
            && (!strict_collection_records
                || has_retained_collection_record(preserved, col_key, &col.name))
        {
            meter.charge_insert(&new_baseline_collections, col_key.len() + digest.len())?;
            new_baseline_collections.insert(col_key.clone(), digest.clone());
        }
    }

    let strict_variable_records = preserved.has_any_wire_records()
        || preserved
            .resource_guids
            .keys()
            .any(|k| k.starts_with("variable:"));
    let mut new_baseline_variables: BTreeMap<String, String> = BTreeMap::new();
    for (col_key, col) in &doc.collections {
        for (var_key, var_def) in &col.variables {
            let composite = format!("{col_key}.{var_key}");
            if let Some(digest) = source_baselines.variables.get(&composite)
                && (!strict_variable_records
                    || has_retained_variable_record(
                        preserved,
                        col_key,
                        &col.name,
                        var_key,
                        &var_def.name,
                    ))
            {
                meter.charge_insert(&new_baseline_variables, composite.len() + digest.len())?;
                new_baseline_variables.insert(composite, digest.clone());
            }
        }
    }

    let strict_style_records = preserved.has_any_wire_records()
        || preserved
            .resource_guids
            .keys()
            .any(|k| k.starts_with("style:"));
    let mut new_baseline_styles: BTreeMap<String, String> = BTreeMap::new();
    for (style_key, style) in &doc.styles {
        if let Some(digest) = source_baselines.styles.get(style_key)
            && (!strict_style_records
                || has_retained_style_record(preserved, style_key, &style.name))
        {
            meter.charge_insert(&new_baseline_styles, style_key.len() + digest.len())?;
            new_baseline_styles.insert(style_key.clone(), digest.clone());
        }
    }

    Ok(meter.finish(ReconciledBaselines {
        color_profile: synced_color_profile(preserved, doc),
        source_to_wire: Cow::Owned(new_source_to_wire),
        digests: BaselineDigests {
            nodes: new_baseline_nodes,
            collections: new_baseline_collections,
            variables: new_baseline_variables,
            styles: new_baseline_styles,
        },
    }))
}
