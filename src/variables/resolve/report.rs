use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, CapabilityDiagnostic, McpResolvedSharedStyle, McpStructuredContent,
    McpToolResult, McpVariableCollectionSummary, McpVariableDefsContent, NodeId, NodeKind,
    OccurrenceId, ResolvedTokens, ThemeOverlay, VariableCollection, VariableMode, VariableValue,
};
use crate::limits::{DEFAULT_MAX_MATRIX, DesignLimits};
use crate::variables::export::{TokenExportFormat, export_tokens_scoped};

use super::bindings::{
    build_global_active_modes, build_parent_map, effective_modes_with_parent_map,
};
use super::overlay::{
    apply_mode_map, collection_mode_ids, find_collection, lookup_effective_raw_value,
    parse_token_ref_target, resolve_alias_target,
};
use super::unresolved::UnresolvedRefs;
use super::{ResolveCtx, ResolvedSharedStyle};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct VariableCollectionSummary {
    pub name: String,
    pub default_mode: String,
    pub active_mode: String,
    pub modes: Vec<VariableMode>,
    pub variable_count: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct VariableDefsReport {
    pub node_id: Option<String>,
    pub active_modes: BTreeMap<String, String>,
    pub collections: BTreeMap<String, VariableCollectionSummary>,
    pub values: BTreeMap<String, VariableValue>,
    pub styles: BTreeMap<String, ResolvedSharedStyle>,
    pub bindings: BTreeMap<OccurrenceId, BTreeMap<String, VariableValue>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub formatted: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<CapabilityDiagnostic>,
}

pub fn enumerate_mode_matrices(
    doc: &AkDesignDocument,
    max_matrix: usize,
) -> DesignResult<Vec<BTreeMap<String, String>>> {
    let mut axes: Vec<(String, Vec<String>)> = Vec::new();
    for (col_key, col) in &doc.collections {
        let modes = collection_mode_ids(col);
        if !modes.is_empty() {
            axes.push((col_key.clone(), modes));
        }
    }

    let mut total: u64 = 1;
    for (_, modes) in &axes {
        total = total.saturating_mul(modes.len() as u64);
    }
    if total > max_matrix as u64 {
        return Err(DesignError::LimitExceeded {
            limit: "max_matrix",
            actual: total,
            max: max_matrix as u64,
        });
    }

    let mut matrices = vec![BTreeMap::new()];
    for (col_key, modes) in axes {
        let mut next = Vec::with_capacity(matrices.len() * modes.len());
        for existing in &matrices {
            for mode in &modes {
                let mut combo = existing.clone();
                combo.insert(col_key.clone(), mode.clone());
                next.push(combo);
            }
        }
        matrices = next;
    }
    Ok(matrices)
}

#[allow(clippy::too_many_arguments)]
fn collect_expanded_node_defs(
    ctx: &ResolveCtx<'_>,
    occ_id: &OccurrenceId,
    node_id: &NodeId,
    inherited_modes: &BTreeMap<String, String>,
    bindings: &mut BTreeMap<OccurrenceId, BTreeMap<String, VariableValue>>,
    pinned_cols: &mut BTreeSet<String>,
    queue: &mut VecDeque<(String, BTreeMap<String, String>)>,
    used_style_modes: &mut BTreeMap<String, BTreeMap<String, String>>,
    visiting: &mut BTreeSet<NodeId>,
    visited_count: &mut usize,
    max_expanded_instances: usize,
    instance_depth: usize,
    max_instance_depth: usize,
    absent: &mut UnresolvedRefs,
) -> DesignResult<()> {
    if !visiting.insert(node_id.clone()) {
        return Ok(());
    }
    let Some(node) = ctx.doc.nodes.get(node_id) else {
        visiting.remove(node_id);
        return Ok(());
    };
    let next_count = visited_count.saturating_add(1);
    if next_count > max_expanded_instances {
        visiting.remove(node_id);
        return Err(DesignError::LimitExceeded {
            limit: "MAX_EXPANDED_INSTANCES",
            actual: next_count as u64,
            max: max_expanded_instances as u64,
        });
    }
    *visited_count = next_count;

    for col in node.pinned_modes.keys() {
        if let Some((col_key, _)) = find_collection(ctx.doc, col) {
            pinned_cols.insert(col_key.to_owned());
        }
    }
    let mut node_modes = inherited_modes.clone();
    if !node.pinned_modes.is_empty() {
        let label = format!("node `{node_id}` pinned_modes");
        apply_mode_map(ctx.doc, &node.pinned_modes, &mut node_modes, &label)?;
    }

    let mut node_used_tokens = BTreeSet::new();
    let mut node_used_styles = BTreeSet::new();
    let props = ctx.resolve_node_or_stored(
        node,
        &node_modes,
        &mut node_used_tokens,
        &mut node_used_styles,
        absent,
    )?;
    if !props.is_empty() {
        let entry = bindings.entry(occ_id.clone()).or_default();
        for (k, v) in props {
            entry.entry(k).or_insert(v);
        }
    }
    for tok in node_used_tokens {
        queue.push_back((tok, node_modes.clone()));
    }
    for style_key in node_used_styles {
        used_style_modes
            .entry(style_key)
            .or_insert_with(|| node_modes.clone());
    }

    // Component root merges with or_insert so already-recorded instance bindings win.
    if node.kind == NodeKind::Instance
        && let Some(comp_id) = &node.component_id
        && ctx.doc.nodes.contains_key(comp_id)
    {
        let next_depth = instance_depth.saturating_add(1);
        if next_depth > max_instance_depth {
            visiting.remove(node_id);
            return Err(DesignError::LimitExceeded {
                limit: "MAX_INSTANCE_DEPTH",
                actual: next_depth as u64,
                max: max_instance_depth as u64,
            });
        }
        if let Err(err) = collect_expanded_node_defs(
            ctx,
            occ_id,
            comp_id,
            &node_modes,
            bindings,
            pinned_cols,
            queue,
            used_style_modes,
            visiting,
            visited_count,
            max_expanded_instances,
            next_depth,
            max_instance_depth,
            absent,
        ) {
            visiting.remove(node_id);
            return Err(err);
        }
    }

    for child_id in &node.children {
        let child_occ = occ_id.child(child_id.as_str());
        if let Err(err) = collect_expanded_node_defs(
            ctx,
            &child_occ,
            child_id,
            &node_modes,
            bindings,
            pinned_cols,
            queue,
            used_style_modes,
            visiting,
            visited_count,
            max_expanded_instances,
            instance_depth,
            max_instance_depth,
            absent,
        ) {
            visiting.remove(node_id);
            return Err(err);
        }
    }

    visiting.remove(node_id);
    Ok(())
}

pub fn get_variable_defs(
    doc: &AkDesignDocument,
    node_id: Option<&str>,
    overlay: Option<&ThemeOverlay>,
    format: Option<&str>,
) -> DesignResult<VariableDefsReport> {
    get_variable_defs_with_limits(doc, node_id, overlay, format, &DesignLimits::default())
}

pub fn get_variable_defs_with_limits(
    doc: &AkDesignDocument,
    node_id: Option<&str>,
    overlay: Option<&ThemeOverlay>,
    format: Option<&str>,
    limits: &DesignLimits,
) -> DesignResult<VariableDefsReport> {
    let clamped = limits.clamped_to_hard_ceilings();
    let max_expanded_instances = clamped.max_expanded_instances;
    let max_instance_depth = clamped.max_instance_depth;
    let ctx = ResolveCtx::new(doc, overlay)?;
    let parent_map = build_parent_map(doc);
    let mut absent = UnresolvedRefs::default();

    let (report_node_id, active_modes, values, styles, bindings, collections, allowed_cols) =
        match node_id {
            None => {
                let active_modes = build_global_active_modes(doc, overlay)?;
                let mut values = BTreeMap::new();
                let mut collections = BTreeMap::new();
                for (col_key, col) in &doc.collections {
                    for var_name in col.variables.keys() {
                        let val = ctx.resolve_variable(col_key, var_name, &active_modes)?;
                        values.insert(format!("{col_key}.{var_name}"), val);
                    }
                    collections.insert(
                        col_key.clone(),
                        summarize_collection(col_key, col, &active_modes),
                    );
                }
                let mut styles = BTreeMap::new();
                let mut ignored_tokens = BTreeSet::new();
                for (style_key, style) in &doc.styles {
                    styles.insert(
                        style_key.clone(),
                        ctx.resolve_style(
                            style_key,
                            style,
                            &active_modes,
                            &mut ignored_tokens,
                            &mut absent,
                        )?,
                    );
                }
                let mut bindings = BTreeMap::new();
                let mut ignored_styles = BTreeSet::new();
                for (nid, node) in &doc.nodes {
                    let node_modes =
                        effective_modes_with_parent_map(doc, nid, overlay, &parent_map)?;
                    let props = ctx.resolve_node_or_stored(
                        node,
                        &node_modes,
                        &mut ignored_tokens,
                        &mut ignored_styles,
                        &mut absent,
                    )?;
                    if !props.is_empty() {
                        bindings.insert(OccurrenceId::new(nid.as_str()), props);
                    }
                }
                (
                    None,
                    active_modes,
                    values,
                    styles,
                    bindings,
                    collections,
                    None,
                )
            }
            Some(raw_id) => {
                let root_id = find_node_id(doc, raw_id)?;
                let mut root_modes =
                    effective_modes_with_parent_map(doc, &root_id, overlay, &parent_map)?;
                if let Some(root_node) = doc.nodes.get(&root_id)
                    && root_node.kind == NodeKind::Instance
                    && let Some(comp_id) = &root_node.component_id
                    && let Some(comp_node) = doc.nodes.get(comp_id)
                    && !comp_node.pinned_modes.is_empty()
                {
                    let label = format!("node `{comp_id}` pinned_modes");
                    apply_mode_map(doc, &comp_node.pinned_modes, &mut root_modes, &label)?;
                }
                let subtree = collect_subtree_ids(doc, &root_id)?;

                let mut queue: VecDeque<(String, BTreeMap<String, String>)> = VecDeque::new();
                let mut used_style_modes: BTreeMap<String, BTreeMap<String, String>> =
                    BTreeMap::new();
                let mut bindings = BTreeMap::new();
                let mut pinned_cols = BTreeSet::new();
                let mut visiting = BTreeSet::new();
                let mut visited_count = 0usize;
                for nid in &subtree {
                    let node = &doc.nodes[nid];
                    for col in node.pinned_modes.keys() {
                        if let Some((col_key, _)) = find_collection(doc, col) {
                            pinned_cols.insert(col_key.to_owned());
                        }
                    }
                    let node_modes =
                        effective_modes_with_parent_map(doc, nid, overlay, &parent_map)?;
                    let occ_id = OccurrenceId::new(nid.as_str());
                    let mut node_used_tokens = BTreeSet::new();
                    let mut node_used_styles = BTreeSet::new();
                    let props = ctx.resolve_node_or_stored(
                        node,
                        &node_modes,
                        &mut node_used_tokens,
                        &mut node_used_styles,
                        &mut absent,
                    )?;
                    if !props.is_empty() {
                        bindings.insert(occ_id.clone(), props);
                    }
                    for tok in node_used_tokens {
                        queue.push_back((tok, node_modes.clone()));
                    }
                    for style_key in node_used_styles {
                        used_style_modes
                            .entry(style_key)
                            .or_insert_with(|| node_modes.clone());
                    }
                    if node.kind == NodeKind::Instance
                        && let Some(comp_id) = &node.component_id
                        && doc.nodes.contains_key(comp_id)
                    {
                        visiting.insert(nid.clone());
                        let res = collect_expanded_node_defs(
                            &ctx,
                            &occ_id,
                            comp_id,
                            &node_modes,
                            &mut bindings,
                            &mut pinned_cols,
                            &mut queue,
                            &mut used_style_modes,
                            &mut visiting,
                            &mut visited_count,
                            max_expanded_instances,
                            1,
                            max_instance_depth,
                            &mut absent,
                        );
                        visiting.remove(nid);
                        res?;
                    }
                }

                let mut seen_states: BTreeSet<(String, BTreeMap<String, String>)> = BTreeSet::new();
                let mut expanded_token_modes: BTreeMap<String, BTreeMap<String, String>> =
                    BTreeMap::new();
                while let Some((key, item_modes)) = queue.pop_front() {
                    if !seen_states.insert((key.clone(), item_modes.clone())) {
                        continue;
                    }
                    expanded_token_modes
                        .entry(key.clone())
                        .or_insert_with(|| item_modes.clone());
                    if let Ok((col_key, var_name)) = parse_token_ref_target(doc, &key)
                        && let Some(VariableValue::Alias { collection, name }) =
                            lookup_effective_raw_value(
                                doc,
                                &col_key,
                                &var_name,
                                &item_modes,
                                &ctx.overrides,
                            )
                        && let Ok((tc, tn)) = resolve_alias_target(doc, &collection, &name)
                    {
                        let target_key = format!("{tc}.{tn}");
                        let next_state = (target_key, item_modes);
                        if !seen_states.contains(&next_state) {
                            queue.push_back(next_state);
                        }
                    }
                }

                let mut values = BTreeMap::new();
                let mut relevant_cols = pinned_cols;
                for (key, token_modes) in &expanded_token_modes {
                    let (col_key, var_name) = parse_token_ref_target(doc, key)?;
                    let val = ctx.resolve_variable(&col_key, &var_name, token_modes)?;
                    values.insert(format!("{col_key}.{var_name}"), val);
                    relevant_cols.insert(col_key);
                }

                let mut filtered_active_modes = BTreeMap::new();
                for col_key in &relevant_cols {
                    if let Some(mode) = root_modes.get(col_key) {
                        filtered_active_modes.insert(col_key.clone(), mode.clone());
                    }
                }

                let mut collections = BTreeMap::new();
                for col_key in &relevant_cols {
                    if let Some(col) = doc.collections.get(col_key) {
                        collections.insert(
                            col_key.clone(),
                            summarize_collection(col_key, col, &filtered_active_modes),
                        );
                    }
                }

                let mut styles = BTreeMap::new();
                let mut style_tokens = BTreeSet::new();
                for (style_key, style_modes) in &used_style_modes {
                    if let Some(style) = doc.styles.get(style_key) {
                        styles.insert(
                            style_key.clone(),
                            ctx.resolve_style(
                                style_key,
                                style,
                                style_modes,
                                &mut style_tokens,
                                &mut absent,
                            )?,
                        );
                    }
                }

                (
                    Some(root_id.as_str().to_owned()),
                    filtered_active_modes,
                    values,
                    styles,
                    bindings,
                    collections,
                    Some(relevant_cols),
                )
            }
        };

    let (resolved_format, formatted) = match format {
        Some(fmt_str) => {
            let fmt = TokenExportFormat::parse(fmt_str)?;
            let mut tokens = ResolvedTokens {
                active_modes: active_modes.clone(),
                values: values.clone(),
                ..ResolvedTokens::default()
            };
            tokens.normalize();
            let text = export_tokens_scoped(doc, &tokens, overlay, allowed_cols.as_ref(), fmt)?;
            (Some(fmt.as_str().to_owned()), Some(text))
        }
        None => (None, None),
    };

    Ok(VariableDefsReport {
        node_id: report_node_id,
        active_modes,
        collections,
        values,
        styles,
        bindings,
        format: resolved_format,
        formatted,
        diagnostics: absent.diagnostics().collect(),
    })
}

pub fn get_variable_defs_mcp(
    doc: &AkDesignDocument,
    node_id: Option<&str>,
    overlay: Option<&ThemeOverlay>,
    format: Option<&str>,
) -> DesignResult<McpToolResult> {
    get_variable_defs_mcp_with_limits(doc, node_id, overlay, format, &DesignLimits::default())
}

pub fn get_variable_defs_mcp_with_limits(
    doc: &AkDesignDocument,
    node_id: Option<&str>,
    overlay: Option<&ThemeOverlay>,
    format: Option<&str>,
    limits: &DesignLimits,
) -> DesignResult<McpToolResult> {
    let report = get_variable_defs_with_limits(doc, node_id, overlay, format, limits)?;
    let text = match &report.formatted {
        Some(rendered) => rendered.clone(),
        None => serde_json::to_string_pretty(&report).map_err(|err| {
            DesignError::Internal(format!("failed to serialize variable defs: {err}"))
        })?,
    };
    let collections = report
        .collections
        .into_iter()
        .map(|(k, v)| {
            (
                k,
                McpVariableCollectionSummary {
                    name: v.name,
                    default_mode: v.default_mode,
                    active_mode: v.active_mode,
                    modes: v.modes,
                    variable_count: v.variable_count,
                },
            )
        })
        .collect();
    let styles = report
        .styles
        .into_iter()
        .map(|(k, v)| {
            (
                k,
                McpResolvedSharedStyle {
                    name: v.name,
                    kind: v.kind,
                    paints: v.paints,
                    text_style: v.text_style,
                    effects: v.effects,
                },
            )
        })
        .collect();
    let structured = McpStructuredContent::VariableDefs(Box::new(McpVariableDefsContent {
        node_id: report.node_id,
        active_modes: report.active_modes,
        collections,
        values: report.values,
        styles,
        bindings: report.bindings,
        format: report.format,
        formatted: report.formatted,
        diagnostics: report.diagnostics,
    }));
    Ok(McpToolResult::ok(text, structured))
}

pub fn default_max_matrix() -> usize {
    DEFAULT_MAX_MATRIX
}

fn find_node_id(doc: &AkDesignDocument, raw_id: &str) -> DesignResult<NodeId> {
    match doc.find_node(raw_id) {
        crate::ir::FoundNode::One(id) if doc.nodes.contains_key(&id) => Ok(id),
        crate::ir::FoundNode::One(_) | crate::ir::FoundNode::None => {
            Err(DesignError::NotFound(format!("node `{raw_id}` not found")))
        }
        crate::ir::FoundNode::Many(addrs) => Err(DesignError::InvalidParams(
            crate::ir::scoped_id::ambiguous_node_message(raw_id, &addrs),
        )),
    }
}

fn collect_subtree_ids(doc: &AkDesignDocument, root_id: &NodeId) -> DesignResult<Vec<NodeId>> {
    let mut order = Vec::new();
    let mut visited = BTreeSet::new();
    let mut stack = vec![root_id.clone()];
    while let Some(nid) = stack.pop() {
        if !visited.insert(nid.clone()) {
            continue;
        }
        let Some(node) = doc.nodes.get(&nid) else {
            return Err(DesignError::Validation(format!(
                "subtree references missing child node `{nid}`"
            )));
        };
        order.push(nid);
        for child in node.children.iter().rev() {
            stack.push(child.clone());
        }
    }
    Ok(order)
}

fn summarize_collection(
    col_key: &str,
    col: &VariableCollection,
    active_modes: &BTreeMap<String, String>,
) -> VariableCollectionSummary {
    let active_mode = active_modes
        .get(col_key)
        .cloned()
        .unwrap_or_else(|| col.default_mode.clone());
    VariableCollectionSummary {
        name: if col.name.is_empty() {
            col_key.to_owned()
        } else {
            col.name.clone()
        },
        default_mode: col.default_mode.clone(),
        active_mode,
        modes: col.modes.clone(),
        variable_count: col.variables.len(),
    }
}
