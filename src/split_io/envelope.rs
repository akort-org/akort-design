use std::collections::{BTreeMap, BTreeSet};

use super::baselines::{
    BaselineDigests, compute_baseline_digests, has_any_baselines, populate_baseline_digests,
    reconcile_preserved_baselines,
};
use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, DocumentColorProfile, ModuleKind, NodeId, ParsedModule, PreservedFigData,
    SourceId, SplitProject, WireGuid,
};
use crate::linker::{LoadedManifest, LoadedModule, MANIFEST_FILE, ProjectGraph, link_project};

pub fn serialize_fig_envelope_sidecar(
    preserved: &PreservedFigData,
    doc: &AkDesignDocument,
) -> DesignResult<Vec<u8>> {
    let mut out = preserved.clone();
    if !has_any_baselines(&out) {
        populate_baseline_digests(&mut out, doc);
    } else {
        let source_baselines = BaselineDigests {
            nodes: out.baseline_node_digests.clone(),
            collections: out.baseline_collection_digests.clone(),
            variables: out.baseline_variable_digests.clone(),
            styles: out.baseline_style_digests.clone(),
        };
        let tracked_source_to_wire_guids: BTreeSet<WireGuid> =
            out.source_to_wire.values().copied().collect();
        let indices = build_old_node_indices(&out, None);
        reconcile_preserved_baselines(
            &mut out,
            doc,
            None,
            &source_baselines,
            &indices,
            &tracked_source_to_wire_guids,
        );
    }
    encode_fig_envelope_sidecar(&out)
}

pub fn serialize_sync_back_fig_envelope_sidecar(
    edited_doc: &AkDesignDocument,
    project: &SplitProject,
) -> DesignResult<Option<Vec<u8>>> {
    let Some(base_preserved) = edited_doc
        .preserved
        .as_deref()
        .or(project.preservation.as_deref())
    else {
        return Ok(None);
    };

    let mut out = base_preserved.clone();
    let indices = build_old_node_indices(&out, Some(project));
    let mut tracked_source_to_wire_guids: BTreeSet<WireGuid> =
        out.source_to_wire.values().copied().collect();

    let source_baselines = if has_any_baselines(&out) {
        BaselineDigests {
            nodes: out.baseline_node_digests.clone(),
            collections: out.baseline_collection_digests.clone(),
            variables: out.baseline_variable_digests.clone(),
            styles: out.baseline_style_digests.clone(),
        }
    } else if edited_doc.preserved.is_some()
        && let Some(project_preserved) = project.preservation.as_deref()
        && has_any_baselines(project_preserved)
    {
        if tracked_source_to_wire_guids.is_empty() {
            tracked_source_to_wire_guids.extend(project_preserved.source_to_wire.values().copied());
        }
        carry_over_project_baselines(&out, project_preserved, &indices)
    } else {
        if tracked_source_to_wire_guids.is_empty()
            && let Some(project_preserved) = project.preservation.as_deref()
        {
            tracked_source_to_wire_guids.extend(project_preserved.source_to_wire.values().copied());
        }
        compute_retained_pre_edit_baselines(
            &out,
            edited_doc,
            project,
            &indices,
            &tracked_source_to_wire_guids,
        )
    };

    reconcile_preserved_baselines(
        &mut out,
        edited_doc,
        Some(project),
        &source_baselines,
        &indices,
        &tracked_source_to_wire_guids,
    );

    encode_fig_envelope_sidecar(&out).map(Some)
}

fn encode_fig_envelope_sidecar(preserved: &PreservedFigData) -> DesignResult<Vec<u8>> {
    let canonical_value = serde_json::to_value(preserved).map_err(|err| {
        DesignError::Codec(format!(
            "failed to encode fig envelope sidecar value: {err}"
        ))
    })?;
    serde_json::to_vec_pretty(&canonical_value).map_err(|err| {
        DesignError::Codec(format!("failed to serialize fig envelope sidecar: {err}"))
    })
}

pub(super) fn has_retained_wire_record(preserved: &PreservedFigData, wg: WireGuid) -> bool {
    preserved.raw_node_changes.contains_key(&wg)
        || preserved.node_unmodeled_fields.contains_key(&wg)
        || preserved.node_field_presence.contains_key(&wg)
        || preserved.derived_text.contains_key(&wg)
        || preserved.saved_geometry.contains_key(&wg)
        || preserved.plugin_data.contains_key(&wg)
        || preserved.shared_plugin_data.contains_key(&wg)
}

fn same_retained_wire_record(a: &PreservedFigData, b: &PreservedFigData, wg: WireGuid) -> bool {
    a.raw_node_changes.get(&wg) == b.raw_node_changes.get(&wg)
        && a.node_unmodeled_fields.get(&wg) == b.node_unmodeled_fields.get(&wg)
        && a.node_field_presence.get(&wg) == b.node_field_presence.get(&wg)
        && a.derived_text.get(&wg) == b.derived_text.get(&wg)
        && a.saved_geometry.get(&wg) == b.saved_geometry.get(&wg)
        && a.plugin_data.get(&wg) == b.plugin_data.get(&wg)
        && a.shared_plugin_data.get(&wg) == b.shared_plugin_data.get(&wg)
}

pub(super) fn has_retained_node_record(
    preserved: &PreservedFigData,
    wg: WireGuid,
    tracked_source_to_wire_guids: &BTreeSet<WireGuid>,
) -> bool {
    if has_retained_wire_record(preserved, wg) {
        return true;
    }
    if !preserved.raw_node_changes.is_empty() {
        return false;
    }
    tracked_source_to_wire_guids.contains(&wg)
}

pub(super) fn has_retained_collection_record(
    preserved: &PreservedFigData,
    col_key: &str,
    col_name: &str,
) -> bool {
    let check = |key: &str| {
        let guid_key = format!("collection:{key}");
        if let Some(&wg) = preserved.resource_guids.get(&guid_key) {
            return preserved.raw_node_changes.is_empty()
                || has_retained_wire_record(preserved, wg);
        }
        preserved.mode_order.contains_key(key)
    };
    check(col_key) || (!col_name.is_empty() && col_name != col_key && check(col_name))
}

pub(super) fn has_retained_variable_record(
    preserved: &PreservedFigData,
    col_key: &str,
    col_name: &str,
    var_key: &str,
    var_name: &str,
) -> bool {
    let check = |col: &str, var: &str| {
        let guid_key = format!("variable:{col}:{var}");
        preserved.resource_guids.get(&guid_key).is_some_and(|&wg| {
            preserved.raw_node_changes.is_empty() || has_retained_wire_record(preserved, wg)
        })
    };
    if check(col_key, var_key) {
        return true;
    }
    if !var_name.is_empty() && var_name != var_key && check(col_key, var_name) {
        return true;
    }
    if !col_name.is_empty() && col_name != col_key {
        if check(col_name, var_key) {
            return true;
        }
        if !var_name.is_empty() && var_name != var_key && check(col_name, var_name) {
            return true;
        }
    }
    false
}

pub(super) fn has_retained_style_record(
    preserved: &PreservedFigData,
    style_key: &str,
    style_name: &str,
) -> bool {
    let check = |key: &str| {
        let guid_key = format!("style:{key}");
        preserved.resource_guids.get(&guid_key).is_some_and(|&wg| {
            preserved.raw_node_changes.is_empty() || has_retained_wire_record(preserved, wg)
        })
    };
    check(style_key) || (!style_name.is_empty() && style_name != style_key && check(style_name))
}

fn find_variable_resource_guid(
    preserved: &PreservedFigData,
    composite_key: &str,
) -> Option<WireGuid> {
    for (idx, _) in composite_key.match_indices('.') {
        let col = &composite_key[..idx];
        let var = &composite_key[idx + 1..];
        if let Some(&wg) = preserved
            .resource_guids
            .get(&format!("variable:{col}:{var}"))
        {
            return Some(wg);
        }
    }
    None
}

fn push_unique_node_id(map: &mut BTreeMap<WireGuid, Vec<NodeId>>, wg: WireGuid, id: &NodeId) {
    let entries = map.entry(wg).or_default();
    if !entries.contains(id) {
        entries.push(id.clone());
    }
}

pub(super) struct OldNodeIndices {
    pub(super) old_id_to_wg: BTreeMap<NodeId, WireGuid>,
    pub(super) wg_to_old_ids: BTreeMap<WireGuid, Vec<NodeId>>,
    pub(super) old_source_id_to_old_id: BTreeMap<SourceId, NodeId>,
    pub(super) old_page_name_to_id: BTreeMap<String, NodeId>,
}

fn build_old_node_indices(
    out: &PreservedFigData,
    project: Option<&SplitProject>,
) -> OldNodeIndices {
    let mut old_id_to_wg: BTreeMap<NodeId, WireGuid> = BTreeMap::new();
    let mut wg_to_old_ids: BTreeMap<WireGuid, Vec<NodeId>> = BTreeMap::new();
    let mut old_source_id_to_old_id: BTreeMap<SourceId, NodeId> = BTreeMap::new();
    let mut old_page_name_to_id: BTreeMap<String, NodeId> = BTreeMap::new();

    for (id, &wg) in &out.source_to_wire {
        old_id_to_wg.entry(id.clone()).or_insert(wg);
        push_unique_node_id(&mut wg_to_old_ids, wg, id);
    }
    if let Some(proj) = project {
        if let Some(pp) = &proj.preservation {
            for (id, &wg) in &pp.source_to_wire {
                old_id_to_wg.entry(id.clone()).or_insert(wg);
                push_unique_node_id(&mut wg_to_old_ids, wg, id);
            }
        }
        for module in proj.modules.values() {
            if module.kind == ModuleKind::Theme {
                continue;
            }
            for page in &module.document.pages {
                if !page.name.is_empty() {
                    old_page_name_to_id
                        .entry(page.name.clone())
                        .or_insert_with(|| page.id.clone());
                }
            }
            for (id, node) in &module.document.nodes {
                if let Some(wg) = node.wire_guid {
                    old_id_to_wg.entry(id.clone()).or_insert(wg);
                    push_unique_node_id(&mut wg_to_old_ids, wg, id);
                }
                if let Some(sid) = &node.source_id {
                    old_source_id_to_old_id
                        .entry(sid.clone())
                        .or_insert_with(|| id.clone());
                }
            }
        }
    }

    OldNodeIndices {
        old_id_to_wg,
        wg_to_old_ids,
        old_source_id_to_old_id,
        old_page_name_to_id,
    }
}

fn carry_over_project_baselines(
    out: &PreservedFigData,
    project_preserved: &PreservedFigData,
    indices: &OldNodeIndices,
) -> BaselineDigests {
    let envelope_matches = out.schema_blob == project_preserved.schema_blob
        && out.container_version == project_preserved.container_version;
    let mut carried = BaselineDigests::default();

    for (old_id, digest) in &project_preserved.baseline_node_digests {
        let wg = out
            .source_to_wire
            .get(old_id)
            .or_else(|| project_preserved.source_to_wire.get(old_id))
            .or_else(|| indices.old_id_to_wg.get(old_id))
            .copied();
        let matches = match wg {
            Some(g) => same_retained_wire_record(out, project_preserved, g),
            None => envelope_matches,
        };
        if matches {
            carried.nodes.insert(old_id.clone(), digest.clone());
        }
    }

    for (col_key, digest) in &project_preserved.baseline_collection_digests {
        let guid_key = format!("collection:{col_key}");
        let out_wg = out.resource_guids.get(&guid_key).copied();
        let proj_wg = project_preserved.resource_guids.get(&guid_key).copied();
        let matches = out_wg == proj_wg
            && out.mode_order.get(col_key) == project_preserved.mode_order.get(col_key)
            && match out_wg {
                Some(g) => same_retained_wire_record(out, project_preserved, g),
                None => envelope_matches,
            };
        if matches {
            carried.collections.insert(col_key.clone(), digest.clone());
        }
    }

    for (composite_key, digest) in &project_preserved.baseline_variable_digests {
        let out_wg = find_variable_resource_guid(out, composite_key);
        let proj_wg = find_variable_resource_guid(project_preserved, composite_key);
        let matches = out_wg == proj_wg
            && match out_wg {
                Some(g) => same_retained_wire_record(out, project_preserved, g),
                None => envelope_matches,
            };
        if matches {
            carried
                .variables
                .insert(composite_key.clone(), digest.clone());
        }
    }

    for (style_key, digest) in &project_preserved.baseline_style_digests {
        let guid_key = format!("style:{style_key}");
        let out_wg = out.resource_guids.get(&guid_key).copied();
        let proj_wg = project_preserved.resource_guids.get(&guid_key).copied();
        let matches = out_wg == proj_wg
            && match out_wg {
                Some(g) => same_retained_wire_record(out, project_preserved, g),
                None => envelope_matches,
            };
        if matches {
            carried.styles.insert(style_key.clone(), digest.clone());
        }
    }

    carried
}

fn topo_sort_project_modules(modules: &BTreeMap<String, ParsedModule>) -> Vec<String> {
    fn dfs<'a>(
        rel_path: &'a str,
        modules: &'a BTreeMap<String, ParsedModule>,
        state: &mut BTreeMap<&'a str, u8>,
        order: &mut Vec<String>,
    ) {
        state.insert(rel_path, 1);
        if let Some(module) = modules.get(rel_path) {
            let mut deps: Vec<&str> = module.uses.iter().map(|u| u.module_path.as_str()).collect();
            deps.sort_unstable();
            deps.dedup();
            for dep in deps {
                if let Some((dep_key, dep_mod)) = modules.get_key_value(dep)
                    && dep_mod.kind != ModuleKind::Theme
                    && state.get(dep_key.as_str()).copied().unwrap_or(0) == 0
                {
                    dfs(dep_key.as_str(), modules, state, order);
                }
            }
        }
        state.insert(rel_path, 2);
        order.push(rel_path.to_owned());
    }

    let mut state: BTreeMap<&str, u8> = BTreeMap::new();
    let mut order = Vec::new();
    for (rel_path, module) in modules {
        if module.kind == ModuleKind::Theme {
            continue;
        }
        if state.get(rel_path.as_str()).copied().unwrap_or(0) == 0 {
            dfs(rel_path.as_str(), modules, &mut state, &mut order);
        }
    }
    order
}

fn reconstruct_pre_edit_document(project: &SplitProject) -> AkDesignDocument {
    let mut loaded_modules: BTreeMap<String, LoadedModule> = BTreeMap::new();
    let mut single_file_entry: Option<String> = None;
    for (rel_path, module) in &project.modules {
        if module.kind == ModuleKind::Theme {
            continue;
        }
        if module.kind == ModuleKind::SingleFile && single_file_entry.is_none() {
            single_file_entry = Some(rel_path.clone());
        }
        loaded_modules.insert(
            rel_path.clone(),
            LoadedModule {
                rel_path: rel_path.clone(),
                kind: module.kind,
                sha256: String::new(),
                byte_len: 0,
                parsed: module.clone(),
            },
        );
    }

    let is_single_file = single_file_entry.is_some() && loaded_modules.len() == 1;
    let entrypoint = if is_single_file {
        single_file_entry.unwrap_or_else(|| MANIFEST_FILE.to_owned())
    } else {
        MANIFEST_FILE.to_owned()
    };
    let topo_order = topo_sort_project_modules(&project.modules);
    let total_files = loaded_modules.len();
    let graph = ProjectGraph {
        manifest: LoadedManifest {
            manifest: project.manifest.clone(),
            max_artboards_per_screen: project.manifest.rules.max_artboards_per_screen,
            require_tokens: project.manifest.rules.require_tokens,
            manifest_path: (!is_single_file).then(|| MANIFEST_FILE.to_owned()),
            manifest_sha256: None,
            is_single_file,
        },
        entrypoint,
        modules: loaded_modules,
        topo_order,
        preservation: project.preservation.clone(),
        sidecar_digests: BTreeMap::new(),
        asset_digests: BTreeMap::new(),
        total_files,
        total_bytes: 0,
    };
    if let Ok(linked) = link_project(graph) {
        return linked.document;
    }

    let mut fallback = AkDesignDocument {
        name: project.manifest.name.clone(),
        version: 1,
        color_profile: project.manifest.color_profile.unwrap_or_default(),
        ..Default::default()
    };
    for module in project.modules.values() {
        if module.kind == ModuleKind::Theme {
            continue;
        }
        if module.document.version > fallback.version {
            fallback.version = module.document.version;
        }
        if module.document.color_profile == DocumentColorProfile::DisplayP3 {
            fallback.color_profile = DocumentColorProfile::DisplayP3;
        }
        fallback.pages.extend(module.document.pages.iter().cloned());
        for (id, node) in &module.document.nodes {
            fallback.nodes.insert(id.clone(), node.clone());
        }
        for (name, col) in &module.document.collections {
            fallback.collections.insert(name.clone(), col.clone());
        }
        for (name, style) in &module.document.styles {
            fallback.styles.insert(name.clone(), style.clone());
        }
    }
    fallback
}

fn compute_retained_pre_edit_baselines(
    out: &PreservedFigData,
    edited_doc: &AkDesignDocument,
    project: &SplitProject,
    indices: &OldNodeIndices,
    tracked_source_to_wire_guids: &BTreeSet<WireGuid>,
) -> BaselineDigests {
    let pre_edit_doc = reconstruct_pre_edit_document(project);
    let pre_digests = compute_baseline_digests(&pre_edit_doc);
    let mut initial = BaselineDigests::default();

    let mut explicitly_claimed_wgs: BTreeMap<WireGuid, NodeId> = BTreeMap::new();
    for (id, node) in &edited_doc.nodes {
        if let Some(wg) = node.wire_guid {
            explicitly_claimed_wgs
                .entry(wg)
                .or_insert_with(|| id.clone());
        }
    }

    for (old_id, digest) in pre_digests.nodes {
        let old_wg = out
            .source_to_wire
            .get(&old_id)
            .copied()
            .or_else(|| {
                project
                    .preservation
                    .as_deref()
                    .and_then(|pp| pp.source_to_wire.get(&old_id).copied())
            })
            .or_else(|| indices.old_id_to_wg.get(&old_id).copied())
            .or_else(|| pre_edit_doc.nodes.get(&old_id).and_then(|n| n.wire_guid))
            .or_else(|| {
                edited_doc
                    .nodes
                    .get(&old_id)
                    .and_then(|n| n.wire_guid)
                    .filter(|wg| {
                        explicitly_claimed_wgs
                            .get(wg)
                            .is_none_or(|owner| owner == &old_id)
                    })
            });
        if old_wg.is_some_and(|wg| has_retained_node_record(out, wg, tracked_source_to_wire_guids))
        {
            initial.nodes.insert(old_id, digest);
        }
    }

    for (col_key, col) in &pre_edit_doc.collections {
        if has_retained_collection_record(out, col_key, &col.name)
            && let Some(digest) = pre_digests.collections.get(col_key)
        {
            initial.collections.insert(col_key.clone(), digest.clone());
        }
        for (var_key, var_def) in &col.variables {
            if has_retained_variable_record(out, col_key, &col.name, var_key, &var_def.name) {
                let composite = format!("{col_key}.{var_key}");
                if let Some(digest) = pre_digests.variables.get(&composite) {
                    initial.variables.insert(composite, digest.clone());
                }
            }
        }
    }

    for (style_key, style) in &pre_edit_doc.styles {
        if has_retained_style_record(out, style_key, &style.name)
            && let Some(digest) = pre_digests.styles.get(style_key)
        {
            initial.styles.insert(style_key.clone(), digest.clone());
        }
    }

    initial
}
