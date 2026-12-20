pub mod extract;
pub mod split_import;
pub mod sync_back;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Debug;

use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::error::{DesignError, DesignResult};
use crate::fs::FileDigest;
use crate::ir::{
    AkDesignDocument, DocumentColorProfile, FilePrecondition, ModuleKind, NodeId, NodeRecord,
    OverrideValue, Paint, PaintKind, ParsedModule, PreservedFigData, SourceId, SplitProject,
    VariableCollection, VariableDef, VariableMode, VariableValue, WireGuid, is_valid_source_id,
};
use crate::limits::MAX_SOURCE_BYTES;
use crate::linker::{LoadedManifest, LoadedModule, MANIFEST_FILE, ProjectGraph, link_project};

pub use extract::extract_component;
pub use split_import::{plan_single_file_import, split_import, split_import_with_digests};
pub use sync_back::sync_back_with_assets as plan_sync_back_with_assets;
pub use sync_back::{sync_back, sync_back_with_assets, validate_merged_modules};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BaselineDigests {
    pub nodes: BTreeMap<NodeId, String>,
    pub collections: BTreeMap<String, String>,
    pub variables: BTreeMap<String, String>,
    pub styles: BTreeMap<String, String>,
}

pub fn compute_baseline_digests(doc: &AkDesignDocument) -> BaselineDigests {
    compute_baseline_digests_inner(doc, true)
}

pub fn compute_legacy_baseline_digests(doc: &AkDesignDocument) -> BaselineDigests {
    compute_baseline_digests_inner(doc, false)
}

fn compute_baseline_digests_inner(
    doc: &AkDesignDocument,
    canonicalize_refs: bool,
) -> BaselineDigests {
    let mut nodes = BTreeMap::new();
    for (node_id, node) in &doc.nodes {
        let mut canonical = node.clone();
        if canonicalize_refs {
            canonicalize_node_token_refs(&mut canonical, &doc.collections);
        }
        canonical.normalize();
        canonical.order_key = String::new();
        canonical.wire_guid = None;
        canonical.source_id = None;
        if !canonicalize_refs && let Some(vec_data) = &mut canonical.vector {
            vec_data.path_winding_rules.clear();
            vec_data.stroke_path_commands.clear();
            vec_data.baked_stroke_paths.clear();
            vec_data.baked_stroke_windings.clear();
        }
        if canonical
            .parent
            .as_ref()
            .is_some_and(|pid| !doc.nodes.contains_key(pid))
        {
            canonical.parent = None;
        }
        nodes.insert(node_id.clone(), sha256_canonical_json(&canonical));
    }

    let mut collections = BTreeMap::new();
    let mut variables = BTreeMap::new();
    for (col_name, col) in &doc.collections {
        let mut canonical_col = col.clone();
        for mode in &mut canonical_col.modes {
            mode.id = mode.name.clone();
        }
        if canonical_col.default_mode.is_empty() {
            canonical_col.default_mode = canonical_col
                .modes
                .first()
                .map(|m| m.name.clone())
                .unwrap_or_else(|| "default".to_owned());
        }
        if canonical_col.modes.is_empty() {
            canonical_col.modes.push(VariableMode {
                id: canonical_col.default_mode.clone(),
                name: canonical_col.default_mode.clone(),
            });
        }
        let col_label = canonical_col.name.clone();
        for var_def in canonical_col.variables.values_mut() {
            canonicalize_variable_def(var_def, &doc.collections, &col_label);
        }
        canonical_col.normalize();
        collections.insert(col_name.clone(), sha256_canonical_json(&canonical_col));
        for (var_key, var_def) in &canonical_col.variables {
            variables.insert(
                format!("{col_name}.{var_key}"),
                sha256_canonical_json(var_def),
            );
        }
    }

    let mut styles = BTreeMap::new();
    let raw_style_paints = (!canonicalize_refs
        && doc
            .styles
            .values()
            .any(|s| s.kind == crate::ir::SharedStyleKind::Text && s.paints.is_empty()))
    .then(|| {
        doc.preserved
            .as_deref()
            .map(crate::kiwi::convert::RawStylePaintDecoder::new)
    })
    .flatten();
    for (style_name, style) in &doc.styles {
        let mut canonical_style = style.clone();
        if canonicalize_refs {
            if canonical_style.kind == crate::ir::SharedStyleKind::Text {
                canonical_style.paints.clear();
            }
            for paint in &mut canonical_style.paints {
                canonicalize_paint_token_refs(paint, &doc.collections);
            }
            if let Some(ts) = &mut canonical_style.text_style
                && let Some(tok) = &mut ts.color_token
            {
                canonicalize_token_ref_str(tok, &doc.collections);
            }
        } else if canonical_style.kind == crate::ir::SharedStyleKind::Text
            && canonical_style.paints.is_empty()
        {
            if let Some(raw_paints) = raw_style_paints
                .as_ref()
                .and_then(|d| d.decode_fill_paints(style_name))
            {
                canonical_style.paints = raw_paints;
            } else if let Some(ts) = &canonical_style.text_style
                && let Some(color) = ts.color
            {
                canonical_style.paints.push(Paint {
                    visible: true,
                    opacity: 1.0,
                    blend_mode: crate::ir::BlendMode::Normal,
                    kind: PaintKind::Solid {
                        color,
                        token_ref: ts.color_token.clone(),
                    },
                });
            }
        }
        canonical_style.normalize();
        styles.insert(style_name.clone(), sha256_canonical_json(&canonical_style));
    }

    BaselineDigests {
        nodes,
        collections,
        variables,
        styles,
    }
}

fn canonicalize_token_ref_str(
    tok: &mut String,
    doc_collections: &BTreeMap<String, VariableCollection>,
) {
    let raw = tok.strip_prefix('$').unwrap_or(tok.as_str());
    if let Some((col, var)) = split_doc_collection_var(doc_collections, raw) {
        *tok = format!("{col}.{var}");
    } else if raw.len() != tok.len() {
        *tok = raw.to_owned();
    }
}

fn canonicalize_paint_token_refs(
    paint: &mut crate::ir::Paint,
    doc_collections: &BTreeMap<String, VariableCollection>,
) {
    match &mut paint.kind {
        PaintKind::Solid {
            token_ref: Some(tok),
            ..
        } => canonicalize_token_ref_str(tok, doc_collections),
        PaintKind::GradientLinear { stops, .. }
        | PaintKind::GradientRadial { stops, .. }
        | PaintKind::GradientAngular { stops, .. }
        | PaintKind::GradientDiamond { stops, .. } => {
            for stop in stops {
                if let Some(tok) = &mut stop.token_ref {
                    canonicalize_token_ref_str(tok, doc_collections);
                }
            }
        }
        PaintKind::Solid {
            token_ref: None, ..
        }
        | PaintKind::Image { .. }
        | PaintKind::Video { .. }
        | PaintKind::Pattern { .. }
        | PaintKind::Custom { .. } => {}
    }
}

fn canonicalize_node_token_refs(
    node: &mut NodeRecord,
    doc_collections: &BTreeMap<String, VariableCollection>,
) {
    for paint in &mut node.fills {
        canonicalize_paint_token_refs(paint, doc_collections);
    }
    for stroke in &mut node.strokes {
        canonicalize_paint_token_refs(&mut stroke.paint, doc_collections);
    }
    if let Some(text) = &mut node.text {
        if let Some(tok) = &mut text.default_style.color_token {
            canonicalize_token_ref_str(tok, doc_collections);
        }
        for run in &mut text.runs {
            if let Some(tok) = &mut run.style.color_token {
                canonicalize_token_ref_str(tok, doc_collections);
            }
        }
    }
    for tok in node.variable_bindings.fields.values_mut() {
        canonicalize_token_ref_str(tok, doc_collections);
    }
    for ov in &mut node.instance_overrides {
        if let crate::ir::OverrideValue::Fills(paints) = &mut ov.value {
            for paint in paints {
                canonicalize_paint_token_refs(paint, doc_collections);
            }
        }
    }
}

fn canonicalize_variable_def(
    var_def: &mut VariableDef,
    doc_collections: &BTreeMap<String, VariableCollection>,
    col_name: &str,
) {
    for val in var_def.values_by_mode.values_mut() {
        if let VariableValue::Alias { collection, name } = val {
            canonicalize_variable_alias(doc_collections, col_name, collection, name);
        }
    }
    var_def.normalize();
}

fn canonicalize_variable_alias(
    doc_collections: &BTreeMap<String, VariableCollection>,
    current_col_name: &str,
    collection: &mut String,
    name: &mut String,
) {
    if let Some(stripped) = collection.strip_prefix('$') {
        *collection = stripped.to_owned();
    }
    if let Some(stripped) = name.strip_prefix('$') {
        *name = stripped.to_owned();
    }
    if collection.is_empty() {
        if let Some((c, v)) = split_doc_collection_var(doc_collections, name) {
            *collection = c;
            *name = v;
        } else if !name.contains('.') {
            *collection = current_col_name.to_owned();
        }
    } else if let Some(local_col) = doc_collections
        .get(collection.as_str())
        .or_else(|| doc_collections.values().find(|c| c.name == *collection))
    {
        let has_var = local_col.variables.contains_key(name.as_str())
            || local_col.variables.values().any(|v| v.name == *name);
        if !has_var && let Some((c, v)) = split_doc_collection_var(doc_collections, name) {
            *collection = c;
            *name = v;
        }
    }
}

fn split_doc_collection_var(
    doc_collections: &BTreeMap<String, VariableCollection>,
    raw: &str,
) -> Option<(String, String)> {
    let mut best_exact: Option<(usize, String, String)> = None;
    let mut best_prefix: Option<(usize, String, String)> = None;

    for (col_key, col) in doc_collections {
        for prefix in [col_key.as_str(), col.name.as_str()] {
            if prefix.is_empty() {
                continue;
            }
            let Some(rest) = crate::linker::strip_collection_prefix(raw, prefix) else {
                continue;
            };
            let prefix_len = prefix.len();
            let exact_var = if col.variables.contains_key(rest) {
                Some(rest.to_owned())
            } else {
                col.variables
                    .iter()
                    .find(|(_, v)| v.name == rest)
                    .map(|(vk, _)| vk.clone())
            };
            if let Some(var_key) = exact_var {
                if best_exact
                    .as_ref()
                    .is_none_or(|(best_len, _, _)| prefix_len > *best_len)
                {
                    best_exact = Some((prefix_len, col_key.clone(), var_key));
                }
            } else if best_prefix
                .as_ref()
                .is_none_or(|(best_len, _, _)| prefix_len > *best_len)
            {
                best_prefix = Some((prefix_len, col_key.clone(), rest.to_owned()));
            }
        }
    }

    best_exact.or(best_prefix).map(|(_, c, v)| (c, v))
}

pub fn populate_baseline_digests(preserved: &mut PreservedFigData, doc: &AkDesignDocument) {
    sync_preserved_color_profile(preserved, doc);
    let digests = compute_baseline_digests(doc);
    preserved.baseline_node_digests = digests.nodes;
    preserved.baseline_collection_digests = digests.collections;
    preserved.baseline_variable_digests = digests.variables;
    preserved.baseline_style_digests = digests.styles;
}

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

fn sync_preserved_color_profile(preserved: &mut PreservedFigData, doc: &AkDesignDocument) {
    if doc.color_profile != DocumentColorProfile::Srgb
        || preserved.color_profile == DocumentColorProfile::Srgb
    {
        preserved.color_profile = doc.color_profile;
    }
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

fn has_any_baselines(preserved: &PreservedFigData) -> bool {
    !preserved.baseline_node_digests.is_empty()
        || !preserved.baseline_collection_digests.is_empty()
        || !preserved.baseline_variable_digests.is_empty()
        || !preserved.baseline_style_digests.is_empty()
}

fn has_retained_wire_record(preserved: &PreservedFigData, wg: WireGuid) -> bool {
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

fn has_retained_node_record(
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

fn has_retained_collection_record(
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

fn has_retained_variable_record(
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

fn has_retained_style_record(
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

struct OldNodeIndices {
    old_id_to_wg: BTreeMap<NodeId, WireGuid>,
    wg_to_old_ids: BTreeMap<WireGuid, Vec<NodeId>>,
    old_source_id_to_old_id: BTreeMap<SourceId, NodeId>,
    old_page_name_to_id: BTreeMap<String, NodeId>,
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

fn lookup_baseline_for_wg(
    wg: WireGuid,
    preferred_id: &NodeId,
    wg_to_old_ids: &BTreeMap<WireGuid, Vec<NodeId>>,
    source_nodes: &BTreeMap<NodeId, String>,
) -> Option<(NodeId, String)> {
    if let Some(old_ids) = wg_to_old_ids.get(&wg) {
        if old_ids.contains(preferred_id)
            && let Some(digest) = source_nodes.get(preferred_id)
        {
            return Some((preferred_id.clone(), digest.clone()));
        }
        for old_id in old_ids {
            if let Some(digest) = source_nodes.get(old_id) {
                return Some((old_id.clone(), digest.clone()));
            }
        }
    }
    None
}

fn reconcile_preserved_baselines(
    out: &mut PreservedFigData,
    doc: &AkDesignDocument,
    project: Option<&SplitProject>,
    source_baselines: &BaselineDigests,
    indices: &OldNodeIndices,
    tracked_source_to_wire_guids: &BTreeSet<WireGuid>,
) {
    let mut explicitly_claimed_wgs: BTreeMap<WireGuid, NodeId> = BTreeMap::new();
    for (node_id, node) in &doc.nodes {
        if let Some(wg) = node.wire_guid {
            explicitly_claimed_wgs
                .entry(wg)
                .or_insert_with(|| node_id.clone());
        }
    }

    let mut new_source_to_wire: BTreeMap<NodeId, WireGuid> = BTreeMap::new();
    let active_page_ids: BTreeSet<&NodeId> = doc.pages.iter().map(|p| &p.id).collect();
    for page in &doc.pages {
        let direct_wg = out.source_to_wire.get(&page.id).copied().or_else(|| {
            project
                .and_then(|p| p.preservation.as_deref())
                .and_then(|pp| pp.source_to_wire.get(&page.id).copied())
        });
        if let Some(wg) = direct_wg {
            new_source_to_wire.insert(page.id.clone(), wg);
        } else if let Some(old_page_id) = indices.old_page_name_to_id.get(&page.name)
            && !active_page_ids.contains(old_page_id)
            && let Some(wg) = out.source_to_wire.get(old_page_id).copied().or_else(|| {
                project
                    .and_then(|p| p.preservation.as_deref())
                    .and_then(|pp| pp.source_to_wire.get(old_page_id).copied())
            })
        {
            new_source_to_wire.insert(page.id.clone(), wg);
        }
    }

    let is_wg_claimed_by_other = |wg: WireGuid, target_id: &NodeId| -> bool {
        explicitly_claimed_wgs
            .get(&wg)
            .is_some_and(|owner| owner != target_id)
    };
    let is_old_id_claimed_by_other = |old_id: &NodeId, target_id: &NodeId| -> bool {
        indices
            .old_id_to_wg
            .get(old_id)
            .is_some_and(|&wg| is_wg_claimed_by_other(wg, target_id))
    };

    let strict_wire_records = !out.raw_node_changes.is_empty();
    let mut new_baseline_nodes: BTreeMap<NodeId, String> = BTreeMap::new();

    for (new_id, node) in &doc.nodes {
        let (resolved_wg, matched_old_id, matched_digest) = if let Some(wg) = node.wire_guid {
            if let Some((old_id, digest)) =
                lookup_baseline_for_wg(wg, new_id, &indices.wg_to_old_ids, &source_baselines.nodes)
            {
                (Some(wg), Some(old_id), Some(digest))
            } else {
                let fallback_old_id = indices
                    .wg_to_old_ids
                    .get(&wg)
                    .and_then(|ids| ids.first().cloned());
                let fallback_digest =
                    if fallback_old_id.is_none() && !indices.old_id_to_wg.contains_key(new_id) {
                        source_baselines.nodes.get(new_id).cloned()
                    } else {
                        None
                    };
                let matched_id =
                    fallback_old_id.or_else(|| fallback_digest.as_ref().map(|_| new_id.clone()));
                (Some(wg), matched_id, fallback_digest)
            }
        } else if let Some(&wg) = indices.old_id_to_wg.get(new_id)
            && !is_wg_claimed_by_other(wg, new_id)
        {
            if let Some(digest) = source_baselines.nodes.get(new_id) {
                (Some(wg), Some(new_id.clone()), Some(digest.clone()))
            } else if let Some((old_id, digest)) =
                lookup_baseline_for_wg(wg, new_id, &indices.wg_to_old_ids, &source_baselines.nodes)
            {
                (Some(wg), Some(old_id), Some(digest))
            } else {
                (Some(wg), Some(new_id.clone()), None)
            }
        } else if let Some(sid) = &node.source_id
            && let Some(old_id) = indices.old_source_id_to_old_id.get(sid)
            && !doc.nodes.contains_key(old_id)
            && !is_old_id_claimed_by_other(old_id, new_id)
        {
            let wg = indices.old_id_to_wg.get(old_id).copied();
            let digest = source_baselines.nodes.get(old_id).cloned().or_else(|| {
                wg.and_then(|g| {
                    lookup_baseline_for_wg(
                        g,
                        old_id,
                        &indices.wg_to_old_ids,
                        &source_baselines.nodes,
                    )
                    .map(|(_, d)| d)
                })
            });
            (wg, Some(old_id.clone()), digest)
        } else if !is_old_id_claimed_by_other(new_id, new_id)
            && let Some(digest) = source_baselines.nodes.get(new_id)
        {
            (None, Some(new_id.clone()), Some(digest.clone()))
        } else {
            (None, None, None)
        };

        if let Some(digest) = matched_digest
            && (!strict_wire_records
                || resolved_wg.is_some_and(|wg| has_retained_wire_record(out, wg)))
        {
            new_baseline_nodes.insert(new_id.clone(), digest);
        }

        if let Some(wg) = resolved_wg {
            let was_renamed = matched_old_id
                .as_ref()
                .is_some_and(|old_id| old_id != new_id);
            if tracked_source_to_wire_guids.contains(&wg)
                || has_retained_wire_record(out, wg)
                || was_renamed
            {
                new_source_to_wire.insert(new_id.clone(), wg);
            }
        }
    }

    let strict_collection_records = !out.raw_node_changes.is_empty()
        || out
            .resource_guids
            .keys()
            .any(|k| k.starts_with("collection:"))
        || !out.mode_order.is_empty();
    let mut new_baseline_collections = BTreeMap::new();
    for (col_key, col) in &doc.collections {
        if let Some(digest) = source_baselines.collections.get(col_key)
            && (!strict_collection_records
                || has_retained_collection_record(out, col_key, &col.name))
        {
            new_baseline_collections.insert(col_key.clone(), digest.clone());
        }
    }

    let strict_variable_records = !out.raw_node_changes.is_empty()
        || out
            .resource_guids
            .keys()
            .any(|k| k.starts_with("variable:"));
    let mut new_baseline_variables = BTreeMap::new();
    for (col_key, col) in &doc.collections {
        for (var_key, var_def) in &col.variables {
            let composite = format!("{col_key}.{var_key}");
            if let Some(digest) = source_baselines.variables.get(&composite)
                && (!strict_variable_records
                    || has_retained_variable_record(
                        out,
                        col_key,
                        &col.name,
                        var_key,
                        &var_def.name,
                    ))
            {
                new_baseline_variables.insert(composite, digest.clone());
            }
        }
    }

    let strict_style_records = !out.raw_node_changes.is_empty()
        || out.resource_guids.keys().any(|k| k.starts_with("style:"));
    let mut new_baseline_styles = BTreeMap::new();
    for (style_key, style) in &doc.styles {
        if let Some(digest) = source_baselines.styles.get(style_key)
            && (!strict_style_records || has_retained_style_record(out, style_key, &style.name))
        {
            new_baseline_styles.insert(style_key.clone(), digest.clone());
        }
    }

    out.source_to_wire = new_source_to_wire;
    out.baseline_node_digests = new_baseline_nodes;
    out.baseline_collection_digests = new_baseline_collections;
    out.baseline_variable_digests = new_baseline_variables;
    out.baseline_style_digests = new_baseline_styles;
    sync_preserved_color_profile(out, doc);
}

pub fn is_kebab_case(s: &str) -> bool {
    let bytes = s.as_bytes();
    !bytes.is_empty()
        && bytes[0].is_ascii_lowercase()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

pub fn is_pascal_case(s: &str) -> bool {
    let bytes = s.as_bytes();
    !bytes.is_empty()
        && bytes[0].is_ascii_uppercase()
        && bytes[1..].iter().all(|b| b.is_ascii_alphanumeric())
}

pub fn to_kebab_case(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut prev_was_sep = true;

    for (idx, &ch) in chars.iter().enumerate() {
        if !ch.is_ascii_alphanumeric() {
            if !prev_was_sep && !out.is_empty() {
                out.push('-');
                prev_was_sep = true;
            }
            continue;
        }
        if ch.is_ascii_uppercase() && idx > 0 {
            let prev = chars[idx - 1];
            let next_is_lower = chars
                .get(idx + 1)
                .is_some_and(|next| next.is_ascii_lowercase());
            let boundary = (prev.is_ascii_lowercase() || prev.is_ascii_digit())
                || (prev.is_ascii_uppercase() && next_is_lower);
            if boundary && !prev_was_sep && !out.is_empty() {
                out.push('-');
            }
        }
        out.push(ch.to_ascii_lowercase());
        prev_was_sep = false;
    }

    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        return "item".to_owned();
    }
    if out.as_bytes()[0].is_ascii_digit() {
        return format!("n-{out}");
    }
    out
}

pub fn disambiguate_filename(base: &str, used: &mut BTreeSet<String>) -> String {
    let stem = if is_kebab_case(base) {
        base.to_owned()
    } else {
        to_kebab_case(base)
    };
    if used.insert(stem.clone()) {
        return stem;
    }
    let mut suffix = 2_u32;
    loop {
        let candidate = format!("{stem}-{suffix}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
        suffix = suffix.saturating_add(1);
    }
}

pub fn disambiguate_source_id(base: &str, used: &mut BTreeSet<String>) -> SourceId {
    let stem = if is_valid_source_id(base) {
        base.to_owned()
    } else {
        let segments: Vec<String> = base
            .split('.')
            .filter(|seg| !seg.trim().is_empty())
            .map(to_kebab_case)
            .collect();
        if segments.is_empty() {
            to_kebab_case(base)
        } else {
            segments.join(".")
        }
    };
    if used.insert(stem.clone()) {
        return SourceId::new_unchecked(stem);
    }
    let mut suffix = 2_u32;
    loop {
        let candidate = format!("{stem}-{suffix}");
        if used.insert(candidate.clone()) {
            return SourceId::new_unchecked(candidate);
        }
        suffix = suffix.saturating_add(1);
    }
}

pub(crate) fn sha256_canonical_json<T: Serialize + Debug>(value: &T) -> String {
    let bytes = serde_json::to_value(value)
        .and_then(|val| serde_json::to_vec(&val))
        .unwrap_or_else(|_| format!("{value:?}").into_bytes());
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

pub(crate) fn precondition_for(
    rel_path: &str,
    existing_digests: &BTreeMap<String, FileDigest>,
) -> FilePrecondition {
    existing_digests
        .get(rel_path)
        .map_or(FilePrecondition::Absent, FilePrecondition::from_digest)
}

pub(crate) fn require_existing_precondition(
    rel_path: &str,
    existing_digests: &BTreeMap<String, FileDigest>,
) -> DesignResult<FilePrecondition> {
    existing_digests
        .get(rel_path)
        .map(FilePrecondition::from_digest)
        .ok_or_else(|| {
            DesignError::Validation(format!(
                "missing existing file digest precondition for `{rel_path}`"
            ))
        })
}

pub(crate) fn check_source_size(actual_len: usize, limit_label: &'static str) -> DesignResult<()> {
    if actual_len > MAX_SOURCE_BYTES {
        return Err(DesignError::LimitExceeded {
            limit: limit_label,
            actual: actual_len as u64,
            max: MAX_SOURCE_BYTES as u64,
        });
    }
    Ok(())
}

pub(crate) fn paint_uses_token(paint: &Paint) -> bool {
    match &paint.kind {
        PaintKind::Solid { token_ref, .. } => token_ref.is_some(),
        PaintKind::GradientLinear { stops, .. }
        | PaintKind::GradientRadial { stops, .. }
        | PaintKind::GradientAngular { stops, .. }
        | PaintKind::GradientDiamond { stops, .. } => {
            stops.iter().any(|stop| stop.token_ref.is_some())
        }
        PaintKind::Image { .. }
        | PaintKind::Pattern { .. }
        | PaintKind::Video { .. }
        | PaintKind::Custom { .. } => false,
    }
}

pub(crate) fn node_uses_tokens_or_styles(node: &NodeRecord) -> bool {
    if !node.variable_bindings.fields.is_empty()
        || !node.pinned_modes.is_empty()
        || !node.style_refs.is_empty()
    {
        return true;
    }
    if node.fills.iter().any(paint_uses_token) {
        return true;
    }
    if node
        .strokes
        .iter()
        .any(|stroke| paint_uses_token(&stroke.paint))
    {
        return true;
    }
    if let Some(text) = &node.text
        && (text.default_style.color_token.is_some()
            || text.runs.iter().any(|run| run.style.color_token.is_some()))
    {
        return true;
    }
    node.instance_overrides.iter().any(|ov| match &ov.value {
        OverrideValue::Fills(paints) => paints.iter().any(paint_uses_token),
        OverrideValue::Text(_)
        | OverrideValue::Icon(_)
        | OverrideValue::ImageAsset(_)
        | OverrideValue::Visible(_)
        | OverrideValue::Property(_) => false,
    })
}

pub(crate) fn module_alias_from_path(rel_path: &str) -> String {
    let file_name = rel_path.rsplit('/').next().unwrap_or(rel_path);
    let stem = file_name.strip_suffix(".akdesign").unwrap_or(file_name);
    if is_kebab_case(stem) {
        stem.to_owned()
    } else {
        to_kebab_case(stem)
    }
}
