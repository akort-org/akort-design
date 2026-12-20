use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::error::{DesignError, DesignResult};
use crate::fs::WorkspaceFs;
use crate::ir::{
    AkDesignDocument, CompiledFigArtifact, CompiledGeometry, ConstraintAxis, LayoutMode, NodeId,
    NodeKind, NodeRecord, OccurrenceId, OverrideValue, Paint, PaintKind, PreparedRenderData,
    PreservedFigData, ResolvedView, SharedStyle, SizingMode, ThemeOverlay, VariableCollection,
    VariableValue, ViewportSpec, WireGuid,
};
use crate::layout::materialize_node_bindings;
use crate::limits::{MAX_FIG_INPUT_BYTES, RequestMemoryBudget};
use crate::linker::{LinkedProject, build_cache_key_for_project, sha256_hex};
use crate::split_io::{compute_baseline_digests, compute_legacy_baseline_digests};
use crate::text_icons::CosmicTextShaper;

pub const COMPILER_VERSION: &str = concat!("akort-design-", env!("CARGO_PKG_VERSION"), "-r4");
pub const SCHEMA_VERSION: &str = "fig-kiwi-101";
pub const DESIGN_CACHE_DIR: &str = ".akort/design-cache";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InvalidationReport {
    pub invalidated_nodes: BTreeSet<NodeId>,
    pub removed_nodes: BTreeSet<NodeId>,
    pub invalidated_collections: BTreeSet<String>,
    pub invalidated_variables: BTreeSet<String>,
    pub invalidated_styles: BTreeSet<String>,
    pub has_active_override: bool,
    pub is_clean_roundtrip: bool,
}

pub fn cache_rel_path(cache_key: &str) -> String {
    format!("{DESIGN_CACHE_DIR}/{cache_key}.fig")
}

pub fn compute_project_cache_key(
    linked: &LinkedProject,
    overlay: Option<&ThemeOverlay>,
    theme_sha256: Option<&str>,
    viewport: Option<&ViewportSpec>,
) -> DesignResult<String> {
    build_cache_key_for_project(
        linked,
        COMPILER_VERSION,
        SCHEMA_VERSION,
        overlay,
        theme_sha256,
        viewport,
    )
}

pub fn lookup_cached_fig(
    fs: &dyn WorkspaceFs,
    cache_key: &str,
) -> DesignResult<Option<CompiledFigArtifact>> {
    let rel_path = cache_rel_path(cache_key);
    if !fs.exists(&rel_path)? {
        return Ok(None);
    }
    let bytes = match fs.read_bytes(&rel_path, MAX_FIG_INPUT_BYTES) {
        Ok(bytes) => bytes,
        Err(DesignError::NotFound(_)) => return Ok(None),
        Err(err) => return Err(err),
    };
    let sha256 = sha256_hex(&bytes);
    Ok(Some(CompiledFigArtifact {
        path: rel_path,
        sha256,
        bytes_len: bytes.len(),
        cache_hit: true,
    }))
}

pub fn store_cached_fig(
    fs: &dyn WorkspaceFs,
    cache_key: &str,
    fig_bytes: &[u8],
) -> DesignResult<CompiledFigArtifact> {
    if fig_bytes.len() > MAX_FIG_INPUT_BYTES {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_FIG_INPUT_BYTES",
            actual: fig_bytes.len() as u64,
            max: MAX_FIG_INPUT_BYTES as u64,
        });
    }
    let rel_path = cache_rel_path(cache_key);
    fs.write_atomic(&rel_path, fig_bytes)?;
    Ok(CompiledFigArtifact {
        path: rel_path,
        sha256: sha256_hex(fig_bytes),
        bytes_len: fig_bytes.len(),
        cache_hit: false,
    })
}

pub fn compute_invalidation_closure(
    doc: &AkDesignDocument,
    overlay: Option<&ThemeOverlay>,
    viewport: Option<&ViewportSpec>,
) -> InvalidationReport {
    let has_active_override = viewport.is_some()
        || overlay.is_some_and(|ov| {
            !ov.token_overrides.is_empty()
                || ov.theme_file.is_some()
                || ov
                    .active_modes
                    .iter()
                    .any(|(col_name, mode)| is_non_default_mode(doc, col_name, mode))
        });

    let Some(preserved) = doc.preserved.as_ref() else {
        return InvalidationReport {
            invalidated_nodes: doc.nodes.keys().cloned().collect(),
            removed_nodes: BTreeSet::new(),
            invalidated_collections: BTreeSet::new(),
            invalidated_variables: BTreeSet::new(),
            invalidated_styles: BTreeSet::new(),
            has_active_override,
            is_clean_roundtrip: false,
        };
    };

    let current = compute_baseline_digests(doc);
    let legacy = compute_legacy_baseline_digests(doc);
    let mut invalidated_collections = BTreeSet::new();
    let mut diffed_variables = BTreeSet::new();
    let mut invalidated_styles = BTreeSet::new();
    let mut whole_collection_invalidated = BTreeSet::new();

    diff_digest_maps_with_legacy(
        &current.collections,
        &legacy.collections,
        &preserved.baseline_collection_digests,
        &mut invalidated_collections,
    );
    diff_digest_maps_with_legacy(
        &current.variables,
        &legacy.variables,
        &preserved.baseline_variable_digests,
        &mut diffed_variables,
    );
    diff_digest_maps_with_legacy(
        &current.styles,
        &legacy.styles,
        &preserved.baseline_style_digests,
        &mut invalidated_styles,
    );

    let mut invalidated_variables = diffed_variables.clone();

    // Invalidate an entire collection when added/removed, metadata changed, or no per-variable diff explains it.
    for col_key in &invalidated_collections {
        let prefix = format!("{col_key}.");
        if !current.collections.contains_key(col_key)
            || !preserved.baseline_collection_digests.contains_key(col_key)
            || !diffed_variables.iter().any(|v| v.starts_with(&prefix))
            || collection_metadata_changed(doc, preserved, col_key)
        {
            whole_collection_invalidated.insert(col_key.clone());
        }
    }

    if let Some(ov) = overlay {
        for (col_name, mode) in &ov.active_modes {
            if is_non_default_mode(doc, col_name, mode) {
                let col_key = find_collection(doc, col_name)
                    .map_or_else(|| col_name.clone(), |(k, _)| k.to_owned());
                invalidated_collections.insert(col_key.clone());
                whole_collection_invalidated.insert(col_key);
            }
        }
        for raw_key in ov.token_overrides.keys() {
            let matches = match_token_in_doc(doc, raw_key);
            if matches.is_empty() {
                let stripped = strip_token_sigil(raw_key);
                if !stripped.is_empty() {
                    invalidated_variables.insert(stripped.to_owned());
                    if stripped.contains('/') {
                        invalidated_variables.insert(stripped.replace('/', "."));
                    }
                }
            } else {
                for (col_key, var_key) in matches {
                    invalidated_variables.insert(format!("{col_key}.{var_key}"));
                }
            }
        }
    }

    for col_key in &whole_collection_invalidated {
        if let Some(col) = doc.collections.get(col_key) {
            for var_key in col.variables.keys() {
                invalidated_variables.insert(format!("{col_key}.{var_key}"));
            }
        }
    }

    propagate_variable_aliases(doc, &mut invalidated_variables);

    let token_ctx = TokenInvalidationCtx {
        doc,
        invalidated_collections: &invalidated_collections,
        whole_collection_invalidated: &whole_collection_invalidated,
        invalidated_variables: &invalidated_variables,
    };

    for (style_key, style) in &doc.styles {
        if style_references_invalidated_token(style, &token_ctx) {
            invalidated_styles.insert(style_key.clone());
        }
    }

    let mut invalidated_nodes = BTreeSet::new();
    let mut removed_nodes = BTreeSet::new();
    let mut queue = VecDeque::new();

    if preserved.baseline_node_digests.is_empty() && !doc.nodes.is_empty() {
        for nid in doc.nodes.keys() {
            enqueue_node(nid, doc, &mut invalidated_nodes, &mut queue);
        }
    } else {
        for (nid, cur_digest) in &current.nodes {
            let matches_baseline = preserved.baseline_node_digests.get(nid).is_some_and(|b| {
                b == cur_digest || legacy.nodes.get(nid).is_some_and(|leg| b == leg)
            });
            if !matches_baseline {
                enqueue_node(nid, doc, &mut invalidated_nodes, &mut queue);
            }
        }

        removed_nodes = preserved
            .baseline_node_digests
            .keys()
            .filter(|k| !current.nodes.contains_key(*k))
            .cloned()
            .collect();
        if !removed_nodes.is_empty() {
            for (nid, node) in &doc.nodes {
                if node
                    .component_id
                    .as_ref()
                    .is_some_and(|cid| removed_nodes.contains(cid))
                {
                    enqueue_node(nid, doc, &mut invalidated_nodes, &mut queue);
                }
            }
        }

        for (nid, node) in &doc.nodes {
            if node_references_invalidated_resource(node, &token_ctx, &invalidated_styles) {
                enqueue_node(nid, doc, &mut invalidated_nodes, &mut queue);
            }
        }

        if viewport.is_some() {
            for page in &doc.pages {
                let has_explicit_artboard = page
                    .root_children
                    .iter()
                    .any(|cid| doc.nodes.get(cid).is_some_and(|n| n.is_artboard));
                for root_id in &page.root_children {
                    if let Some(node) = doc.nodes.get(root_id) {
                        let is_target = if has_explicit_artboard {
                            node.is_artboard
                        } else {
                            node.kind == NodeKind::Frame
                        };
                        if is_target {
                            enqueue_node(root_id, doc, &mut invalidated_nodes, &mut queue);
                        }
                    }
                }
            }
        }
    }

    let mut component_instances: BTreeMap<NodeId, Vec<NodeId>> = BTreeMap::new();
    for (nid, node) in &doc.nodes {
        if let Some(comp_id) = &node.component_id {
            if doc.nodes.contains_key(comp_id) {
                component_instances
                    .entry(comp_id.clone())
                    .or_default()
                    .push(nid.clone());
            } else if let Some(target) = doc.nodes.values().find(|n| {
                n.source_id
                    .as_ref()
                    .is_some_and(|s| s.as_str() == comp_id.as_str())
            }) {
                component_instances
                    .entry(target.id.clone())
                    .or_default()
                    .push(nid.clone());
            }
        }
    }

    while let Some(nid) = queue.pop_front() {
        let Some(node) = doc.nodes.get(&nid) else {
            continue;
        };

        if let Some(pid) = &node.parent
            && let Some(parent) = doc.nodes.get(pid)
        {
            let parent_is_al = is_auto_layout(parent);
            if parent.layout_sizing_h == SizingMode::Hug
                || parent.layout_sizing_v == SizingMode::Hug
                || parent_is_al
                || matches!(parent.kind, NodeKind::BooleanOperation | NodeKind::Group)
            {
                enqueue_node(pid, doc, &mut invalidated_nodes, &mut queue);
            }
            if parent_is_al {
                for sib_id in &parent.children {
                    enqueue_node(sib_id, doc, &mut invalidated_nodes, &mut queue);
                }
            }
        }

        if is_auto_layout(node) {
            for cid in &node.children {
                enqueue_node(cid, doc, &mut invalidated_nodes, &mut queue);
            }
        } else {
            for cid in &node.children {
                if let Some(child) = doc.nodes.get(cid)
                    && (child.layout_sizing_h == SizingMode::Fill
                        || child.layout_sizing_v == SizingMode::Fill
                        || child.constraints.horizontal != ConstraintAxis::Min
                        || child.constraints.vertical != ConstraintAxis::Min)
                {
                    enqueue_node(cid, doc, &mut invalidated_nodes, &mut queue);
                }
            }
        }

        let mut cur_id = Some(&nid);
        let mut walk_seen: BTreeSet<&NodeId> = BTreeSet::new();
        while let Some(cid) = cur_id {
            if !walk_seen.insert(cid) {
                break;
            }
            let Some(cnode) = doc.nodes.get(cid) else {
                break;
            };
            if matches!(cnode.kind, NodeKind::Component | NodeKind::ComponentSet)
                && let Some(instances) = component_instances.get(cid)
            {
                for inst_id in instances {
                    enqueue_subtree(inst_id, doc, &mut invalidated_nodes, &mut queue);
                }
            }
            cur_id = cnode.parent.as_ref();
        }
    }

    let is_clean_roundtrip = invalidated_nodes.is_empty()
        && removed_nodes.is_empty()
        && invalidated_collections.is_empty()
        && invalidated_variables.is_empty()
        && invalidated_styles.is_empty()
        && !has_active_override;

    InvalidationReport {
        invalidated_nodes,
        removed_nodes,
        invalidated_collections,
        invalidated_variables,
        invalidated_styles,
        has_active_override,
        is_clean_roundtrip,
    }
}

pub fn build_prepared_render_data(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    invalidation: &InvalidationReport,
    shaper: &CosmicTextShaper,
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<PreparedRenderData>> {
    if invalidation.is_clean_roundtrip && doc.preserved.is_some() {
        return Ok(None);
    }

    let mut prepared = PreparedRenderData {
        invalidated_nodes: invalidation.invalidated_nodes.clone(),
        ..Default::default()
    };

    for (occ_id, layout_box) in &resolved.layout {
        let (src_id, effective_node) = if let Some(exp) = resolved.instances.get(occ_id) {
            let src_id = &exp.source_node_id;
            let node =
                materialize_node_bindings(&exp.effective_node, occ_id, Some(src_id), resolved);
            (src_id, node)
        } else {
            let Some(raw_node) = lookup_node_for_occurrence(doc, occ_id) else {
                continue;
            };
            let src_id = &raw_node.id;
            let node = materialize_node_bindings(raw_node, occ_id, Some(src_id), resolved);
            (src_id, node)
        };

        if !should_populate_geometry(doc, resolved, invalidation, occ_id, src_id) {
            continue;
        }

        let derived_text = if matches!(effective_node.kind, NodeKind::Text | NodeKind::TextPath)
            && let Some(text_data) = effective_node.text.as_ref()
        {
            let shaped = shaper.shape_text_with_budget(
                text_data,
                Some(layout_box.width),
                Some(layout_box.height),
                budget,
            )?;
            for run in &shaped.runs {
                if !prepared.font_faces.contains_key(&run.face_id)
                    && let Some((face, res)) = shaper.font_face_with_budget(&run.face_id, budget)?
                {
                    prepared.font_faces.insert(run.face_id.clone(), face);
                    prepared.budget_guard.push(res);
                }
            }
            // ReservationHandle wraps Arc<MemoryReservation>, so cloning shares the existing budget charge.
            prepared.budget_guard.extend(shaped.budget_guard.clone());
            Some(shaped)
        } else {
            None
        };

        prepared.geometries.insert(
            occ_id.clone(),
            CompiledGeometry {
                node_id: occ_id.clone(),
                layout: *layout_box,
                derived_text,
            },
        );
    }

    prepared.normalize();
    Ok(Some(prepared))
}

struct TokenInvalidationCtx<'a> {
    doc: &'a AkDesignDocument,
    invalidated_collections: &'a BTreeSet<String>,
    whole_collection_invalidated: &'a BTreeSet<String>,
    invalidated_variables: &'a BTreeSet<String>,
}

fn diff_digest_maps_with_legacy<K: Ord + Clone>(
    current: &BTreeMap<K, String>,
    legacy: &BTreeMap<K, String>,
    baseline: &BTreeMap<K, String>,
    out: &mut BTreeSet<K>,
) {
    for (k, cur_digest) in current {
        let matches_baseline = baseline
            .get(k)
            .is_some_and(|b| b == cur_digest || legacy.get(k).is_some_and(|leg| b == leg));
        if !matches_baseline {
            out.insert(k.clone());
        }
    }
    for k in baseline.keys() {
        if !current.contains_key(k) {
            out.insert(k.clone());
        }
    }
}

fn primary_raw_nc_json(val: &serde_json::Value) -> Option<&serde_json::Value> {
    match val {
        serde_json::Value::Object(_) => Some(val),
        serde_json::Value::Array(arr) => arr
            .iter()
            .rev()
            .find(|v| v.get("phase").and_then(serde_json::Value::as_str) != Some("REMOVED"))
            .or_else(|| arr.last()),
        _ => None,
    }
}

fn json_wire_guid(val: &serde_json::Value) -> Option<WireGuid> {
    let sid = u32::try_from(val.get("sessionID")?.as_u64()?).ok()?;
    let lid = u32::try_from(val.get("localID")?.as_u64()?).ok()?;
    Some(WireGuid {
        session_id: sid,
        local_id: lid,
    })
}

fn collection_metadata_changed(
    doc: &AkDesignDocument,
    preserved: &PreservedFigData,
    col_key: &str,
) -> bool {
    let Some(col) = doc.collections.get(col_key) else {
        return true;
    };

    let resolved_default = col
        .modes
        .iter()
        .find(|m| m.id == col.default_mode || m.name == col.default_mode)
        .map_or(col.default_mode.as_str(), |m| m.name.as_str());

    if let Some(baseline_modes) = preserved.mode_order.get(col_key) {
        let baseline_default = baseline_modes.first().map_or("default", String::as_str);
        if resolved_default != baseline_default
            || col.modes.len() != baseline_modes.len()
            || col
                .modes
                .iter()
                .zip(baseline_modes.iter())
                .any(|(cur, base)| cur.name != *base)
        {
            return true;
        }
    }

    if let Some(raw_nc) = preserved
        .resource_guids
        .get(&format!("collection:{col_key}"))
        .and_then(|guid| preserved.raw_node_changes.get(guid))
        .and_then(primary_raw_nc_json)
    {
        if let Some(raw_name) = raw_nc.get("name").and_then(serde_json::Value::as_str)
            && raw_name != col.name
        {
            return true;
        }
        if let Some(modes_arr) = raw_nc
            .get("variableSetModes")
            .and_then(serde_json::Value::as_array)
        {
            let mut raw_modes: Vec<(usize, &str, &str)> = modes_arr
                .iter()
                .enumerate()
                .filter_map(|(idx, m)| {
                    m.get("id").and_then(json_wire_guid)?;
                    let mname = m
                        .get("name")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("Mode");
                    let sort_pos = m
                        .get("sortPosition")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("");
                    Some((idx, sort_pos, mname))
                })
                .collect();
            raw_modes.sort_by(|a, b| {
                a.1.is_empty()
                    .cmp(&b.1.is_empty())
                    .then_with(|| a.1.cmp(b.1))
                    .then_with(|| a.0.cmp(&b.0))
            });
            let raw_default = raw_modes.first().map_or("default", |(_, _, n)| *n);
            if resolved_default != raw_default
                || raw_modes.len() != col.modes.len()
                || raw_modes
                    .iter()
                    .zip(col.modes.iter())
                    .any(|((_, _, rn), cm)| *rn != cm.name)
            {
                return true;
            }
        }
        if let Some(raw_default_mode_id) = raw_nc.get("defaultModeID").and_then(json_wire_guid) {
            let expected_mode_guid = preserved
                .resource_guids
                .get(&format!("mode:{col_key}:{resolved_default}"))
                .copied()
                .or_else(|| {
                    raw_nc
                        .get("variableSetModes")
                        .and_then(serde_json::Value::as_array)
                        .and_then(|arr| {
                            arr.iter().find_map(|m| {
                                let name = m.get("name").and_then(serde_json::Value::as_str)?;
                                (name == resolved_default)
                                    .then(|| m.get("id").and_then(json_wire_guid))
                                    .flatten()
                            })
                        })
                });
            if expected_mode_guid != Some(raw_default_mode_id) {
                return true;
            }
        }
    }

    let prefix = format!("{col_key}.");
    let baseline_var_count = preserved
        .baseline_variable_digests
        .keys()
        .filter(|k| k.starts_with(&prefix))
        .count();
    baseline_var_count != col.variables.len()
        || col.variables.keys().any(|var_key| {
            !preserved
                .baseline_variable_digests
                .contains_key(&format!("{prefix}{var_key}"))
        })
}

fn is_auto_layout(node: &NodeRecord) -> bool {
    node.auto_layout
        .as_ref()
        .is_some_and(|al| al.mode != LayoutMode::None)
}

fn find_collection<'a>(
    doc: &'a AkDesignDocument,
    name: &str,
) -> Option<(&'a str, &'a VariableCollection)> {
    if let Some((k, v)) = doc.collections.get_key_value(name) {
        return Some((k.as_str(), v));
    }
    doc.collections
        .iter()
        .find(|(_, c)| !c.name.is_empty() && c.name == name)
        .map(|(k, v)| (k.as_str(), v))
}

fn find_style<'a>(doc: &'a AkDesignDocument, name: &str) -> Option<(&'a str, &'a SharedStyle)> {
    if let Some((k, v)) = doc.styles.get_key_value(name) {
        return Some((k.as_str(), v));
    }
    doc.styles
        .iter()
        .find(|(_, s)| !s.name.is_empty() && s.name == name)
        .map(|(k, v)| (k.as_str(), v))
}

fn is_non_default_mode(doc: &AkDesignDocument, col_name: &str, mode: &str) -> bool {
    match find_collection(doc, col_name) {
        Some((_, col)) => col.default_mode != mode,
        None => true,
    }
}

fn strip_token_sigil(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix('$')
        .or_else(|| trimmed.strip_prefix('@'))
        .unwrap_or(trimmed)
        .trim()
}

fn find_var_key_in_collection<'a>(col: &'a VariableCollection, name: &str) -> Option<&'a str> {
    if let Some((k, _)) = col.variables.get_key_value(name) {
        return Some(k.as_str());
    }
    col.variables
        .iter()
        .find(|(_, v)| !v.name.is_empty() && v.name == name)
        .map(|(k, _)| k.as_str())
}

fn match_token_in_doc(doc: &AkDesignDocument, raw: &str) -> Vec<(String, String)> {
    let stripped = strip_token_sigil(raw);
    if stripped.is_empty() {
        return Vec::new();
    }

    let mut best_qualified: Option<(usize, String, String)> = None;
    for (col_key, col) in &doc.collections {
        for prefix in [col_key.as_str(), col.name.as_str()] {
            if prefix.is_empty() {
                continue;
            }
            let Some(rest) = stripped
                .strip_prefix(prefix)
                .and_then(|s| s.strip_prefix('.').or_else(|| s.strip_prefix('/')))
            else {
                continue;
            };
            if let Some(var_key) = find_var_key_in_collection(col, rest)
                && best_qualified
                    .as_ref()
                    .is_none_or(|(best_len, _, _)| prefix.len() > *best_len)
            {
                best_qualified = Some((prefix.len(), col_key.clone(), var_key.to_owned()));
            }
        }
    }
    if let Some((_, col_key, var_key)) = best_qualified {
        return vec![(col_key, var_key)];
    }

    let mut bare_matches = Vec::new();
    for (col_key, col) in &doc.collections {
        if let Some(var_key) = find_var_key_in_collection(col, stripped) {
            bare_matches.push((col_key.clone(), var_key.to_owned()));
        }
    }
    bare_matches
}

fn resolve_alias_targets(
    doc: &AkDesignDocument,
    current_col_key: &str,
    collection: &str,
    name: &str,
) -> Vec<String> {
    let col_s = strip_token_sigil(collection);
    let name_s = strip_token_sigil(name);
    if name_s.is_empty() {
        return Vec::new();
    }

    if col_s.is_empty() {
        let matched = match_token_in_doc(doc, name_s);
        if !matched.is_empty() {
            return matched
                .into_iter()
                .map(|(c, v)| format!("{c}.{v}"))
                .collect();
        }
        let mut fallback = Vec::new();
        if !name_s.contains('.') && !name_s.contains('/') {
            fallback.push(format!("{current_col_key}.{name_s}"));
        }
        fallback.push(name_s.to_owned());
        if name_s.contains('/') {
            fallback.push(name_s.replace('/', "."));
        }
        return fallback;
    }

    if let Some((col_key, col)) = find_collection(doc, col_s)
        && let Some(var_key) = find_var_key_in_collection(col, name_s)
    {
        return vec![format!("{col_key}.{var_key}")];
    }
    let combined = format!("{col_s}.{name_s}");
    let matched = match_token_in_doc(doc, &combined);
    if !matched.is_empty() {
        return matched
            .into_iter()
            .map(|(c, v)| format!("{c}.{v}"))
            .collect();
    }
    vec![combined]
}

fn propagate_variable_aliases(
    doc: &AkDesignDocument,
    invalidated_variables: &mut BTreeSet<String>,
) {
    let mut reverse_aliases: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (col_key, col) in &doc.collections {
        for (var_key, var_def) in &col.variables {
            let dependent = format!("{col_key}.{var_key}");
            for val in var_def.values_by_mode.values() {
                if let VariableValue::Alias { collection, name } = val {
                    for target in resolve_alias_targets(doc, col_key, collection, name) {
                        reverse_aliases
                            .entry(target)
                            .or_default()
                            .push(dependent.clone());
                    }
                }
            }
        }
    }

    let mut queue: VecDeque<String> = invalidated_variables.iter().cloned().collect();
    while let Some(target) = queue.pop_front() {
        if let Some(dependents) = reverse_aliases.get(&target) {
            for dep in dependents {
                if invalidated_variables.insert(dep.clone()) {
                    queue.push_back(dep.clone());
                }
            }
        }
    }
}

fn token_ref_is_invalidated(raw_ref: &str, ctx: &TokenInvalidationCtx<'_>) -> bool {
    let stripped = strip_token_sigil(raw_ref);
    if stripped.is_empty() {
        return false;
    }
    if ctx.invalidated_variables.contains(stripped) {
        return true;
    }
    if stripped.contains('/')
        && ctx
            .invalidated_variables
            .contains(&stripped.replace('/', "."))
    {
        return true;
    }

    let matches = match_token_in_doc(ctx.doc, raw_ref);
    if !matches.is_empty() {
        return matches.into_iter().any(|(col_key, var_key)| {
            ctx.whole_collection_invalidated.contains(&col_key)
                || ctx
                    .invalidated_variables
                    .contains(&format!("{col_key}.{var_key}"))
                || ctx.invalidated_variables.contains(&var_key)
        });
    }

    for col in ctx.whole_collection_invalidated {
        if let Some(rest) = stripped.strip_prefix(col.as_str())
            && (rest.starts_with('.') || rest.starts_with('/'))
        {
            return true;
        }
    }
    let dot_suffix = format!(".{stripped}");
    ctx.invalidated_variables
        .iter()
        .any(|var_key| var_key.ends_with(&dot_suffix))
}

fn paint_references_invalidated_token(paint: &Paint, ctx: &TokenInvalidationCtx<'_>) -> bool {
    match &paint.kind {
        PaintKind::Solid {
            token_ref: Some(tok),
            ..
        } => token_ref_is_invalidated(tok, ctx),
        PaintKind::GradientLinear { stops, .. }
        | PaintKind::GradientRadial { stops, .. }
        | PaintKind::GradientAngular { stops, .. }
        | PaintKind::GradientDiamond { stops, .. } => stops.iter().any(|stop| {
            stop.token_ref
                .as_deref()
                .is_some_and(|tok| token_ref_is_invalidated(tok, ctx))
        }),
        _ => false,
    }
}

fn style_references_invalidated_token(style: &SharedStyle, ctx: &TokenInvalidationCtx<'_>) -> bool {
    if style
        .paints
        .iter()
        .any(|paint| paint_references_invalidated_token(paint, ctx))
    {
        return true;
    }
    style
        .text_style
        .as_ref()
        .and_then(|ts| ts.color_token.as_deref())
        .is_some_and(|tok| token_ref_is_invalidated(tok, ctx))
}

fn style_ref_is_invalidated(
    style_ref: &str,
    doc: &AkDesignDocument,
    invalidated_styles: &BTreeSet<String>,
) -> bool {
    if invalidated_styles.contains(style_ref) {
        return true;
    }
    find_style(doc, style_ref).is_some_and(|(key, _)| invalidated_styles.contains(key))
}

fn node_references_invalidated_resource(
    node: &NodeRecord,
    ctx: &TokenInvalidationCtx<'_>,
    invalidated_styles: &BTreeSet<String>,
) -> bool {
    if node
        .variable_bindings
        .fields
        .values()
        .any(|tok| token_ref_is_invalidated(tok, ctx))
    {
        return true;
    }
    if node
        .fills
        .iter()
        .any(|paint| paint_references_invalidated_token(paint, ctx))
    {
        return true;
    }
    if node
        .strokes
        .iter()
        .any(|stroke| paint_references_invalidated_token(&stroke.paint, ctx))
    {
        return true;
    }
    if let Some(text) = &node.text {
        if text
            .default_style
            .color_token
            .as_deref()
            .is_some_and(|tok| token_ref_is_invalidated(tok, ctx))
        {
            return true;
        }
        if text.runs.iter().any(|run| {
            run.style
                .color_token
                .as_deref()
                .is_some_and(|tok| token_ref_is_invalidated(tok, ctx))
        }) {
            return true;
        }
    }
    if node.instance_overrides.iter().any(|ov| {
        matches!(
            &ov.value,
            OverrideValue::Fills(paints)
                if paints
                    .iter()
                    .any(|paint| paint_references_invalidated_token(paint, ctx))
        )
    }) {
        return true;
    }
    if node.pinned_modes.keys().any(|col_name| {
        ctx.invalidated_collections.contains(col_name)
            || find_collection(ctx.doc, col_name)
                .is_some_and(|(col_key, _)| ctx.invalidated_collections.contains(col_key))
    }) {
        return true;
    }
    node.style_refs
        .values()
        .any(|style_ref| style_ref_is_invalidated(style_ref, ctx.doc, invalidated_styles))
}

fn enqueue_node(
    nid: &NodeId,
    doc: &AkDesignDocument,
    invalidated: &mut BTreeSet<NodeId>,
    queue: &mut VecDeque<NodeId>,
) {
    if doc.nodes.contains_key(nid) && invalidated.insert(nid.clone()) {
        queue.push_back(nid.clone());
    }
}

fn enqueue_subtree(
    root_id: &NodeId,
    doc: &AkDesignDocument,
    invalidated: &mut BTreeSet<NodeId>,
    queue: &mut VecDeque<NodeId>,
) {
    let mut stack = vec![root_id.clone()];
    let mut visited = BTreeSet::new();
    while let Some(nid) = stack.pop() {
        if !visited.insert(nid.clone()) {
            continue;
        }
        enqueue_node(&nid, doc, invalidated, queue);
        if let Some(node) = doc.nodes.get(&nid) {
            for cid in &node.children {
                stack.push(cid.clone());
            }
        }
    }
}

fn lookup_node_for_occurrence<'a>(
    doc: &'a AkDesignDocument,
    occ_id: &OccurrenceId,
) -> Option<&'a NodeRecord> {
    let direct = NodeId::new(occ_id.as_str());
    if let Some(node) = doc.nodes.get(&direct) {
        return Some(node);
    }
    if let Some(node) = doc.nodes.values().find(|n| {
        n.source_id
            .as_ref()
            .is_some_and(|s| s.as_str() == occ_id.as_str())
    }) {
        return Some(node);
    }
    let seg = occ_id.as_str().rsplit('/').next()?;
    if seg != occ_id.as_str() {
        let seg_id = NodeId::new(seg);
        if let Some(node) = doc.nodes.get(&seg_id) {
            return Some(node);
        }
        return doc
            .nodes
            .values()
            .find(|n| n.source_id.as_ref().is_some_and(|s| s.as_str() == seg));
    }
    None
}

fn should_populate_geometry(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    invalidation: &InvalidationReport,
    occ_id: &OccurrenceId,
    src_id: &NodeId,
) -> bool {
    if doc.preserved.is_none() || invalidation.invalidated_nodes.contains(src_id) {
        return true;
    }
    let Some(exp) = resolved.instances.get(occ_id) else {
        return false;
    };
    if let Some(comp_id) = &exp.component_id
        && invalidation.invalidated_nodes.contains(comp_id)
    {
        return true;
    }
    let is_instanced_occ = exp.component_id.is_some() || occ_id.as_str().contains('/');
    if !is_instanced_occ {
        return false;
    }

    let mut seen: BTreeSet<&OccurrenceId> = BTreeSet::new();
    seen.insert(occ_id);
    let mut cur_parent = exp.parent.as_ref();
    while let Some(parent_occ) = cur_parent {
        if !seen.insert(parent_occ) {
            break;
        }
        if let Some(parent_exp) = resolved.instances.get(parent_occ) {
            let is_inst_ancestor = parent_exp.effective_node.kind == NodeKind::Instance
                || parent_exp.component_id.is_some();
            if is_inst_ancestor
                && (invalidation
                    .invalidated_nodes
                    .contains(&parent_exp.source_node_id)
                    || parent_exp
                        .component_id
                        .as_ref()
                        .is_some_and(|cid| invalidation.invalidated_nodes.contains(cid)))
            {
                return true;
            }
            if !is_inst_ancestor {
                break;
            }
            cur_parent = parent_exp.parent.as_ref();
        } else {
            let parent_nid = NodeId::new(parent_occ.as_str());
            if doc
                .nodes
                .get(&parent_nid)
                .is_some_and(|n| n.kind == NodeKind::Instance)
                && invalidation.invalidated_nodes.contains(&parent_nid)
            {
                return true;
            }
            break;
        }
    }
    false
}
