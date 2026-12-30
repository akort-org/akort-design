use std::collections::{BTreeMap, BTreeSet};

use crate::ir::{
    CodeConnectEntry, DiffValue, NodeId, NumberSemantic, PageMeta, SharedStyle, VariableCollection,
    VariableDef, VariableMode, VariableType,
};
use crate::vcs::MergeEntityKey;
use crate::vcs::scoped::{display_scoped_id, remap_shared_style};
use crate::vcs::token_refs::ref_base;

use super::conflict_values::{MergeState, opt_diff_value};
use super::index::{
    MergedNodeEntry, collection_mode_matches, find_collection_in, find_style_in,
    token_ref_exists_in,
};
use super::invariants::{
    collect_node_token_refs, collect_page_token_ref, collect_style_token_refs,
};
use super::node_fields::remap_id_str;

fn merge_variable_modes(
    col_target: &str,
    base: &[VariableMode],
    ours: &[VariableMode],
    theirs: &[VariableMode],
    state: &mut MergeState,
) -> Vec<VariableMode> {
    let b_map: BTreeMap<&str, &VariableMode> = base.iter().map(|m| (m.id.as_str(), m)).collect();
    let o_map: BTreeMap<&str, &VariableMode> = ours.iter().map(|m| (m.id.as_str(), m)).collect();
    let t_map: BTreeMap<&str, &VariableMode> = theirs.iter().map(|m| (m.id.as_str(), m)).collect();

    let all_ids: BTreeSet<&str> = b_map
        .keys()
        .chain(o_map.keys())
        .chain(t_map.keys())
        .copied()
        .collect();
    let mut merged_map: BTreeMap<String, VariableMode> = BTreeMap::new();
    for id in all_ids {
        match (b_map.get(id), o_map.get(id), t_map.get(id)) {
            (None, Some(o), None) => {
                state.auto_merged_count += 1;
                merged_map.insert(id.to_owned(), (*o).clone());
            }
            (None, None, Some(t)) => {
                state.auto_merged_count += 1;
                merged_map.insert(id.to_owned(), (*t).clone());
            }
            (None, Some(o), Some(t)) => {
                if o == t {
                    state.auto_merged_count += 1;
                } else {
                    state.push_conflict(
                        col_target,
                        format!("modes.{id}"),
                        DiffValue::Null,
                        DiffValue::from_serializable(o),
                        DiffValue::from_serializable(t),
                    );
                }
                merged_map.insert(id.to_owned(), (*o).clone());
            }
            (Some(b), Some(o), None) => {
                if o == b {
                    state.auto_merged_count += 1;
                } else {
                    state.push_conflict(
                        col_target,
                        format!("modes.{id}"),
                        DiffValue::from_serializable(b),
                        DiffValue::from_serializable(o),
                        DiffValue::Null,
                    );
                    merged_map.insert(id.to_owned(), (*o).clone());
                }
            }
            (Some(b), None, Some(t)) => {
                if t == b {
                    state.auto_merged_count += 1;
                } else {
                    state.push_conflict(
                        col_target,
                        format!("modes.{id}"),
                        DiffValue::from_serializable(b),
                        DiffValue::Null,
                        DiffValue::from_serializable(t),
                    );
                }
            }
            (Some(b), Some(o), Some(t)) => {
                let name = state.merge_field(
                    col_target,
                    &format!("modes.{id}.name"),
                    &b.name,
                    &o.name,
                    &t.name,
                );
                merged_map.insert(
                    id.to_owned(),
                    VariableMode {
                        id: id.to_owned(),
                        name,
                    },
                );
            }
            _ => {}
        }
    }

    let surviving: BTreeSet<String> = merged_map.keys().cloned().collect();
    let b_order: Vec<String> = base.iter().map(|m| m.id.clone()).collect();
    let o_order: Vec<String> = ours.iter().map(|m| m.id.clone()).collect();
    let t_order: Vec<String> = theirs.iter().map(|m| m.id.clone()).collect();
    let empty_keys = BTreeMap::new();
    let ordered = state.merge_ordered_ids(
        col_target,
        "modes",
        &b_order,
        &o_order,
        &t_order,
        &surviving,
        &empty_keys,
    );
    ordered
        .into_iter()
        .filter_map(|id| merged_map.remove(&id))
        .collect()
}

/// Conflict-free 3-way merge of token subtype metadata: a missing value never clears a present
/// one (`.fig` cannot carry it), a one-sided change wins, and ours wins a double change.
fn merge_semantic(
    base: Option<NumberSemantic>,
    ours: Option<NumberSemantic>,
    theirs: Option<NumberSemantic>,
) -> Option<NumberSemantic> {
    if ours == base {
        theirs.or(ours)
    } else {
        ours.or(theirs)
    }
}

/// Equality that ignores `semantic`, so metadata-only edits never raise existence conflicts.
fn same_variable(a: &VariableDef, b: &VariableDef) -> bool {
    let strip = |var: &VariableDef| VariableDef {
        semantic: None,
        ..var.clone()
    };
    a == b || strip(a) == strip(b)
}

/// Collection counterpart of [`same_variable`].
fn same_collection(a: &VariableCollection, b: &VariableCollection) -> bool {
    a.name == b.name
        && a.default_mode == b.default_mode
        && a.modes == b.modes
        && a.variables.len() == b.variables.len()
        && a.variables
            .iter()
            .zip(&b.variables)
            .all(|((ak, av), (bk, bv))| ak == bk && same_variable(av, bv))
}

/// Ours for a token both sides added, filling a missing `semantic` from theirs.
fn ours_with_semantic(ours: &VariableDef, theirs: &VariableDef) -> VariableDef {
    let mut out = ours.clone();
    if ours.var_type == theirs.var_type {
        out.semantic = merge_semantic(None, ours.semantic, theirs.semantic);
    }
    out
}

fn merge_variable_def(
    token_target: &str,
    b: &VariableDef,
    o: &VariableDef,
    t: &VariableDef,
    state: &mut MergeState,
) -> VariableDef {
    let name = state.merge_field(token_target, "name", &b.name, &o.name, &t.name);
    let var_type = state.merge_field(
        token_target,
        "var_type",
        &b.var_type,
        &o.var_type,
        &t.var_type,
    );
    VariableDef {
        name,
        var_type,
        values_by_mode: state.merge_btree_map(
            token_target,
            "mode",
            &b.values_by_mode,
            &o.values_by_mode,
            &t.values_by_mode,
        ),
        description: state.merge_field(
            token_target,
            "description",
            &b.description,
            &o.description,
            &t.description,
        ),
        // A number subtype is meaningless once the token stops being a number.
        semantic: merge_semantic(b.semantic, o.semantic, t.semantic)
            .filter(|_| var_type == VariableType::Float),
        usage: state.merge_field(token_target, "usage", &b.usage, &o.usage, &t.usage),
    }
}

pub(super) fn merge_collections(
    base: &BTreeMap<String, VariableCollection>,
    ours: &BTreeMap<String, VariableCollection>,
    theirs: &BTreeMap<String, VariableCollection>,
    state: &mut MergeState,
) -> BTreeMap<String, VariableCollection> {
    let col_names: BTreeSet<&String> = base
        .keys()
        .chain(ours.keys())
        .chain(theirs.keys())
        .collect();
    let mut out = BTreeMap::new();

    for col_name in col_names {
        let col_target = format!("collection:{col_name}");
        match (base.get(col_name), ours.get(col_name), theirs.get(col_name)) {
            (None, Some(o), None) => {
                state.auto_merged_count += 1;
                out.insert(col_name.clone(), o.clone());
            }
            (None, None, Some(t)) => {
                state.auto_merged_count += 1;
                out.insert(col_name.clone(), t.clone());
            }
            (None, Some(o), Some(t)) => {
                if same_collection(o, t) {
                    state.auto_merged_count += 1;
                } else {
                    state.push_conflict(
                        &col_target,
                        "existence",
                        DiffValue::Null,
                        DiffValue::from_serializable(o),
                        DiffValue::from_serializable(t),
                    );
                }
                let mut merged = o.clone();
                for (vk, var) in &mut merged.variables {
                    if let Some(tv) = t.variables.get(vk) {
                        *var = ours_with_semantic(var, tv);
                    }
                }
                out.insert(col_name.clone(), merged);
            }
            (Some(b), Some(o), None) => {
                if same_collection(o, b) {
                    state.auto_merged_count += 1;
                } else {
                    state.push_conflict(
                        &col_target,
                        "existence",
                        DiffValue::from_serializable(b),
                        DiffValue::from_serializable(o),
                        DiffValue::Null,
                    );
                    out.insert(col_name.clone(), o.clone());
                }
            }
            (Some(b), None, Some(t)) => {
                if same_collection(t, b) {
                    state.auto_merged_count += 1;
                } else {
                    state.push_conflict(
                        &col_target,
                        "existence",
                        DiffValue::from_serializable(b),
                        DiffValue::Null,
                        DiffValue::from_serializable(t),
                    );
                }
            }
            (Some(b), Some(o), Some(t)) => {
                let name = state.merge_field(&col_target, "name", &b.name, &o.name, &t.name);
                let default_mode = state.merge_field(
                    &col_target,
                    "default_mode",
                    &b.default_mode,
                    &o.default_mode,
                    &t.default_mode,
                );
                let modes = merge_variable_modes(&col_target, &b.modes, &o.modes, &t.modes, state);
                let var_keys: BTreeSet<&String> = b
                    .variables
                    .keys()
                    .chain(o.variables.keys())
                    .chain(t.variables.keys())
                    .collect();
                let mut variables = BTreeMap::new();
                for vk in var_keys {
                    let tok_target = format!("token:{col_name}.{vk}");
                    match (
                        b.variables.get(vk),
                        o.variables.get(vk),
                        t.variables.get(vk),
                    ) {
                        (None, Some(ov), None) => {
                            state.auto_merged_count += 1;
                            variables.insert(vk.clone(), ov.clone());
                        }
                        (None, None, Some(tv)) => {
                            state.auto_merged_count += 1;
                            variables.insert(vk.clone(), tv.clone());
                        }
                        (None, Some(ov), Some(tv)) => {
                            if same_variable(ov, tv) {
                                state.auto_merged_count += 1;
                            } else {
                                state.push_conflict(
                                    &tok_target,
                                    "existence",
                                    DiffValue::Null,
                                    DiffValue::from_serializable(ov),
                                    DiffValue::from_serializable(tv),
                                );
                            }
                            variables.insert(vk.clone(), ours_with_semantic(ov, tv));
                        }
                        (Some(bv), Some(ov), None) => {
                            if same_variable(ov, bv) {
                                state.auto_merged_count += 1;
                            } else {
                                state.push_conflict(
                                    &tok_target,
                                    "existence",
                                    DiffValue::from_serializable(bv),
                                    DiffValue::from_serializable(ov),
                                    DiffValue::Null,
                                );
                                variables.insert(vk.clone(), ov.clone());
                            }
                        }
                        (Some(bv), None, Some(tv)) => {
                            if same_variable(tv, bv) {
                                state.auto_merged_count += 1;
                            } else {
                                state.push_conflict(
                                    &tok_target,
                                    "existence",
                                    DiffValue::from_serializable(bv),
                                    DiffValue::Null,
                                    DiffValue::from_serializable(tv),
                                );
                            }
                        }
                        (Some(bv), Some(ov), Some(tv)) => {
                            variables.insert(
                                vk.clone(),
                                merge_variable_def(&tok_target, bv, ov, tv, state),
                            );
                        }
                        _ => {}
                    }
                }
                out.insert(
                    col_name.clone(),
                    VariableCollection {
                        name,
                        default_mode,
                        modes,
                        variables,
                    },
                );
            }
            _ => {}
        }
    }

    out
}

#[allow(clippy::too_many_arguments)]
pub(super) fn merge_styles(
    base: &BTreeMap<String, SharedStyle>,
    ours: &BTreeMap<String, SharedStyle>,
    theirs: &BTreeMap<String, SharedStyle>,
    base_remap: &BTreeMap<NodeId, NodeId>,
    ours_remap: &BTreeMap<NodeId, NodeId>,
    theirs_remap: &BTreeMap<NodeId, NodeId>,
    state: &mut MergeState,
) -> BTreeMap<String, SharedStyle> {
    let remap_map = |src: &BTreeMap<String, SharedStyle>, remap: &BTreeMap<NodeId, NodeId>| {
        src.iter()
            .map(|(k, v)| (k.clone(), remap_shared_style(v, remap)))
            .collect::<BTreeMap<_, _>>()
    };
    let base_s = remap_map(base, base_remap);
    let ours_s = remap_map(ours, ours_remap);
    let theirs_s = remap_map(theirs, theirs_remap);
    let names: BTreeSet<&String> = base_s
        .keys()
        .chain(ours_s.keys())
        .chain(theirs_s.keys())
        .collect();
    let mut out = BTreeMap::new();
    for name in names {
        let target = format!("style:{name}");
        match (base_s.get(name), ours_s.get(name), theirs_s.get(name)) {
            (None, Some(o), None) => {
                state.auto_merged_count += 1;
                out.insert(name.clone(), o.clone());
            }
            (None, None, Some(t)) => {
                state.auto_merged_count += 1;
                out.insert(name.clone(), t.clone());
            }
            (None, Some(o), Some(t)) => {
                if o == t {
                    state.auto_merged_count += 1;
                } else {
                    state.push_conflict(
                        &target,
                        "existence",
                        DiffValue::Null,
                        DiffValue::from_serializable(o),
                        DiffValue::from_serializable(t),
                    );
                }
                out.insert(name.clone(), o.clone());
            }
            (Some(b), Some(o), None) => {
                if o == b {
                    state.auto_merged_count += 1;
                } else {
                    state.push_conflict(
                        &target,
                        "existence",
                        DiffValue::from_serializable(b),
                        DiffValue::from_serializable(o),
                        DiffValue::Null,
                    );
                    out.insert(name.clone(), o.clone());
                }
            }
            (Some(b), None, Some(t)) => {
                if t == b {
                    state.auto_merged_count += 1;
                } else {
                    state.push_conflict(
                        &target,
                        "existence",
                        DiffValue::from_serializable(b),
                        DiffValue::Null,
                        DiffValue::from_serializable(t),
                    );
                }
            }
            (Some(b), Some(o), Some(t)) => {
                out.insert(
                    name.clone(),
                    SharedStyle {
                        name: state.merge_field(&target, "name", &b.name, &o.name, &t.name),
                        kind: state.merge_field(&target, "kind", &b.kind, &o.kind, &t.kind),
                        paints: state
                            .merge_field(&target, "paints", &b.paints, &o.paints, &t.paints),
                        text_style: state.merge_field(
                            &target,
                            "text_style",
                            &b.text_style,
                            &o.text_style,
                            &t.text_style,
                        ),
                        effects: state
                            .merge_field(&target, "effects", &b.effects, &o.effects, &t.effects),
                        documentation: state.merge_field(
                            &target,
                            "documentation",
                            &b.documentation,
                            &o.documentation,
                            &t.documentation,
                        ),
                        guides: state
                            .merge_field(&target, "guides", &b.guides, &o.guides, &t.guides),
                    },
                );
            }
            _ => {}
        }
    }
    out
}

fn remap_code_connect_map(
    src: &BTreeMap<String, CodeConnectEntry>,
    remap: &BTreeMap<NodeId, NodeId>,
) -> BTreeMap<String, CodeConnectEntry> {
    let mut out = BTreeMap::new();
    for (key, entry) in src {
        let new_key = remap_id_str(key, remap);
        let mut cloned = entry.clone();
        cloned.node_id = remap_id_str(&entry.node_id, remap);
        out.insert(new_key, cloned);
    }
    out
}

#[allow(clippy::too_many_arguments)]
pub(super) fn merge_code_connect(
    base: &BTreeMap<String, CodeConnectEntry>,
    ours: &BTreeMap<String, CodeConnectEntry>,
    theirs: &BTreeMap<String, CodeConnectEntry>,
    base_remap: &BTreeMap<NodeId, NodeId>,
    ours_remap: &BTreeMap<NodeId, NodeId>,
    theirs_remap: &BTreeMap<NodeId, NodeId>,
    state: &mut MergeState,
) -> BTreeMap<String, CodeConnectEntry> {
    let base_cc = remap_code_connect_map(base, base_remap);
    let ours_cc = remap_code_connect_map(ours, ours_remap);
    let theirs_cc = remap_code_connect_map(theirs, theirs_remap);
    let keys: BTreeSet<&String> = base_cc
        .keys()
        .chain(ours_cc.keys())
        .chain(theirs_cc.keys())
        .collect();
    let mut out = BTreeMap::new();
    for key in keys {
        let target = format!("code_connect:{}", display_scoped_id(key));
        match (base_cc.get(key), ours_cc.get(key), theirs_cc.get(key)) {
            (None, Some(o), None) => {
                state.auto_merged_count += 1;
                out.insert(key.clone(), o.clone());
            }
            (None, None, Some(t)) => {
                state.auto_merged_count += 1;
                out.insert(key.clone(), t.clone());
            }
            (None, Some(o), Some(t)) => {
                if o == t {
                    state.auto_merged_count += 1;
                } else {
                    state.push_conflict(
                        &target,
                        "existence",
                        DiffValue::Null,
                        DiffValue::from_serializable(o),
                        DiffValue::from_serializable(t),
                    );
                }
                out.insert(key.clone(), o.clone());
            }
            (Some(b), Some(o), None) => {
                if o == b {
                    state.auto_merged_count += 1;
                } else {
                    state.push_conflict(
                        &target,
                        "existence",
                        DiffValue::from_serializable(b),
                        DiffValue::from_serializable(o),
                        DiffValue::Null,
                    );
                    out.insert(key.clone(), o.clone());
                }
            }
            (Some(b), None, Some(t)) => {
                if t == b {
                    state.auto_merged_count += 1;
                } else {
                    state.push_conflict(
                        &target,
                        "existence",
                        DiffValue::from_serializable(b),
                        DiffValue::Null,
                        DiffValue::from_serializable(t),
                    );
                }
            }
            (Some(b), Some(o), Some(t)) => {
                out.insert(
                    key.clone(),
                    CodeConnectEntry {
                        node_id: state
                            .merge_field(&target, "node_id", &b.node_id, &o.node_id, &t.node_id),
                        source: state
                            .merge_field(&target, "source", &b.source, &o.source, &t.source),
                        component_name: state.merge_field(
                            &target,
                            "component_name",
                            &b.component_name,
                            &o.component_name,
                            &t.component_name,
                        ),
                        label: state.merge_field(&target, "label", &b.label, &o.label, &t.label),
                        prop_map: state.merge_btree_map(
                            &target,
                            "prop_map",
                            &b.prop_map,
                            &o.prop_map,
                            &t.prop_map,
                        ),
                    },
                );
            }
            _ => {}
        }
    }
    out
}

fn find_token_in_collections(
    collections: &BTreeMap<String, VariableCollection>,
    raw_ref: &str,
) -> Option<(String, String, VariableCollection, VariableDef)> {
    let trimmed = ref_base(raw_ref.trim());
    let normalized = trimmed.strip_prefix('$').unwrap_or(trimmed);
    for sep in ['.', '/'] {
        if let Some((col_name, var_key)) = normalized.split_once(sep)
            && let Some((col_key, col)) = find_collection_in(collections, col_name)
            && let Some(var) = col.variables.get(var_key)
        {
            return Some((
                col_key.to_owned(),
                var_key.to_owned(),
                col.clone(),
                var.clone(),
            ));
        }
    }
    for (col_name, col) in collections {
        if let Some(var) = col.variables.get(normalized) {
            return Some((
                col_name.clone(),
                normalized.to_owned(),
                col.clone(),
                var.clone(),
            ));
        }
    }
    None
}

pub(super) fn preserve_referenced_deleted_styles(
    merged_nodes: &BTreeMap<MergeEntityKey, MergedNodeEntry>,
    merged_styles: &mut BTreeMap<String, SharedStyle>,
    base_styles: &BTreeMap<String, SharedStyle>,
    ours_styles: &BTreeMap<String, SharedStyle>,
    theirs_styles: &BTreeMap<String, SharedStyle>,
    state: &mut MergeState,
) {
    let mut resurrected = BTreeSet::new();
    for entry in merged_nodes.values() {
        for style_name in entry.record.style_refs.values() {
            if find_style_in(merged_styles, style_name).is_some() {
                continue;
            }
            let found = find_style_in(ours_styles, style_name)
                .or_else(|| find_style_in(theirs_styles, style_name))
                .or_else(|| find_style_in(base_styles, style_name));
            if let Some((style_key, style)) = found {
                let style_key = style_key.to_owned();
                merged_styles.insert(style_key.clone(), style.clone());
                let target = format!("style:{style_key}");
                if resurrected.insert(target.clone()) {
                    state.push_conflict(
                        target,
                        "existence",
                        opt_diff_value(base_styles.get(&style_key)),
                        opt_diff_value(ours_styles.get(&style_key)),
                        opt_diff_value(theirs_styles.get(&style_key)),
                    );
                }
            }
        }
    }
}

pub(super) fn preserve_referenced_deleted_pinned_modes(
    merged_nodes: &BTreeMap<MergeEntityKey, MergedNodeEntry>,
    merged_collections: &mut BTreeMap<String, VariableCollection>,
    base_cols: &BTreeMap<String, VariableCollection>,
    ours_cols: &BTreeMap<String, VariableCollection>,
    theirs_cols: &BTreeMap<String, VariableCollection>,
    state: &mut MergeState,
) {
    let mut resurrected_cols = BTreeSet::new();
    let mut resurrected_modes = BTreeSet::new();
    for entry in merged_nodes.values() {
        for (col_ref, mode_ref) in &entry.record.pinned_modes {
            let resolved_col_key =
                if let Some((k, _)) = find_collection_in(merged_collections, col_ref) {
                    Some(k.to_owned())
                } else {
                    let found_col = find_collection_in(ours_cols, col_ref)
                        .or_else(|| find_collection_in(theirs_cols, col_ref))
                        .or_else(|| find_collection_in(base_cols, col_ref));
                    if let Some((col_key, col)) = found_col {
                        let col_key = col_key.to_owned();
                        merged_collections.insert(col_key.clone(), col.clone());
                        let target = format!("collection:{col_key}");
                        if resurrected_cols.insert(target.clone()) {
                            state.push_conflict(
                                target,
                                "existence",
                                opt_diff_value(base_cols.get(&col_key)),
                                opt_diff_value(ours_cols.get(&col_key)),
                                opt_diff_value(theirs_cols.get(&col_key)),
                            );
                        }
                        Some(col_key)
                    } else {
                        None
                    }
                };

            let Some(col_key) = resolved_col_key else {
                continue;
            };
            if let Some(col) = merged_collections.get_mut(&col_key)
                && collection_mode_matches(col, mode_ref).is_none()
            {
                let find_mode = |cols: &BTreeMap<String, VariableCollection>| {
                    cols.get(&col_key).and_then(|c| {
                        c.modes
                            .iter()
                            .find(|m| {
                                m.name == *mode_ref
                                    || m.id == *mode_ref
                                    || m.name.eq_ignore_ascii_case(mode_ref)
                                    || m.id.eq_ignore_ascii_case(mode_ref)
                            })
                            .cloned()
                    })
                };
                if let Some(mode) = find_mode(ours_cols)
                    .or_else(|| find_mode(theirs_cols))
                    .or_else(|| find_mode(base_cols))
                {
                    let mode_id = mode.id.clone();
                    col.modes.push(mode);
                    let dedup_key = (col_key.clone(), mode_id.clone());
                    if resurrected_modes.insert(dedup_key) {
                        state.push_conflict(
                            format!("collection:{col_key}"),
                            format!("modes.{mode_id}"),
                            opt_diff_value(find_mode(base_cols).as_ref()),
                            opt_diff_value(find_mode(ours_cols).as_ref()),
                            opt_diff_value(find_mode(theirs_cols).as_ref()),
                        );
                    }
                }
            }
        }
    }
}

pub(super) fn preserve_referenced_deleted_tokens(
    merged_nodes: &BTreeMap<MergeEntityKey, MergedNodeEntry>,
    merged_styles: &BTreeMap<String, SharedStyle>,
    merged_pages: &[PageMeta],
    merged_collections: &mut BTreeMap<String, VariableCollection>,
    [base_cols, ours_cols, theirs_cols]: [&BTreeMap<String, VariableCollection>; 3],
    state: &mut MergeState,
) {
    let mut refs = Vec::new();
    for entry in merged_nodes.values() {
        collect_node_token_refs(&entry.record, &mut refs);
    }
    for style in merged_styles.values() {
        collect_style_token_refs(style, &mut refs);
    }
    for page in merged_pages {
        collect_page_token_ref(page, &mut refs);
    }

    let mut resurrected = BTreeSet::new();
    for (_, raw_ref) in refs {
        if token_ref_exists_in(merged_collections, &raw_ref) {
            continue;
        }
        let found = find_token_in_collections(ours_cols, &raw_ref)
            .or_else(|| find_token_in_collections(theirs_cols, &raw_ref))
            .or_else(|| find_token_in_collections(base_cols, &raw_ref));
        if let Some((col_name, var_key, src_col, src_var)) = found {
            let entry_col = merged_collections
                .entry(col_name.clone())
                .or_insert_with(|| VariableCollection {
                    name: src_col.name.clone(),
                    default_mode: src_col.default_mode.clone(),
                    modes: src_col.modes.clone(),
                    variables: BTreeMap::new(),
                });
            entry_col.variables.insert(var_key.clone(), src_var);
            let tok_target = format!("token:{col_name}.{var_key}");
            if resurrected.insert(tok_target.clone()) {
                let b_val = base_cols
                    .get(&col_name)
                    .and_then(|c| c.variables.get(&var_key));
                let o_val = ours_cols
                    .get(&col_name)
                    .and_then(|c| c.variables.get(&var_key));
                let t_val = theirs_cols
                    .get(&col_name)
                    .and_then(|c| c.variables.get(&var_key));
                state.push_conflict(
                    tok_target,
                    "existence",
                    opt_diff_value(b_val),
                    opt_diff_value(o_val),
                    opt_diff_value(t_val),
                );
            }
        }
    }
}
