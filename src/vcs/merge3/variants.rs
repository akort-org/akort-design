use std::collections::{BTreeMap, BTreeSet};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, InstanceOverride, NodeId, NodeKind, NodeRecord, OverrideValue, PropertyValue,
    is_absent,
};
use crate::limits::DesignLimits;
use crate::scene::tree::SLOT_ANCHOR_OVERRIDE_PREFIX;

fn parse_variant_pairs(name: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for part in name.split(',') {
        if let Some((k, v)) = part.split_once('=') {
            let key = k.trim();
            let val = v.trim();
            if !key.is_empty() {
                map.insert(key.to_owned(), val.to_owned());
            }
        }
    }
    map
}

const EMPTY_SLOT_OVERRIDE_PREFIX: &str = "__akort_empty_slot__:";
pub(super) const PROP_TARGET_PREFIX: &str = "@prop:";

pub(super) fn split_prop_override_target(target_path: &str) -> Option<(Option<&str>, &str)> {
    if let Some(def_id) = target_path.strip_prefix(PROP_TARGET_PREFIX) {
        return Some((None, def_id));
    }
    target_path
        .rsplit_once("/@prop:")
        .map(|(prefix, def_id)| (Some(prefix), def_id))
}

fn is_prop_component_swap(ov: &InstanceOverride) -> bool {
    ov.target_path
        .strip_prefix(PROP_TARGET_PREFIX)
        .is_some_and(|def_id| !def_id.is_empty())
        && matches!(ov.value, OverrideValue::ComponentSwap(_))
}

fn is_single_seg_retargeted_prop_swap(ov: &InstanceOverride) -> bool {
    if !matches!(ov.value, OverrideValue::ComponentSwap(_)) {
        return false;
    }
    let Some((Some(prefix), def_id)) = split_prop_override_target(&ov.target_path) else {
        return false;
    };
    !def_id.is_empty() && !prefix.is_empty() && !prefix.contains('/')
}

fn instance_matches_swap_prop(node: &NodeRecord, def_id: &str) -> bool {
    node.kind == NodeKind::Instance
        && node
            .component_prop_refs
            .get("OVERRIDDEN_SYMBOL_ID")
            .map(String::as_str)
            == Some(def_id)
}

fn is_internal_slot_override(target_path: &str, value: &OverrideValue) -> bool {
    if let Some(slot_name) = target_path.strip_prefix(EMPTY_SLOT_OVERRIDE_PREFIX)
        && !slot_name.is_empty()
        && matches!(value, OverrideValue::Property(PropertyValue::Array(arr)) if arr.is_empty())
    {
        return true;
    }
    if let Some(slot_name) = target_path.strip_prefix(SLOT_ANCHOR_OVERRIDE_PREFIX)
        && !slot_name.is_empty()
        && matches!(value, OverrideValue::Property(PropertyValue::String(_)))
    {
        return true;
    }
    false
}

pub(super) fn select_component_variant<'a>(
    doc: &'a AkDesignDocument,
    set_node: &'a NodeRecord,
    overrides: &[InstanceOverride],
) -> Option<&'a NodeRecord> {
    let mut requested: BTreeMap<String, String> = BTreeMap::new();
    for ov in overrides {
        if is_internal_slot_override(&ov.target_path, &ov.value) {
            continue;
        }
        if let OverrideValue::Property(val) = &ov.value {
            match val {
                PropertyValue::Object(obj) => {
                    for (k, v) in obj {
                        let s = match v {
                            PropertyValue::String(st) => st.clone(),
                            other => serde_json::to_string(other).unwrap_or_default(),
                        };
                        requested.insert(k.clone(), s);
                    }
                }
                PropertyValue::String(st) if !ov.target_path.is_empty() => {
                    requested.insert(ov.target_path.clone(), st.clone());
                }
                other if !ov.target_path.is_empty() => {
                    requested.insert(
                        ov.target_path.clone(),
                        serde_json::to_string(other).unwrap_or_default(),
                    );
                }
                _ => {}
            }
        }
    }

    let variants: Vec<&NodeRecord> = set_node
        .children
        .iter()
        .filter_map(|cid| doc.nodes.get(cid))
        .filter(|n| n.kind == NodeKind::Component)
        .collect();
    if variants.is_empty() {
        return None;
    }

    if !requested.is_empty() {
        let mut best: Option<(usize, &NodeRecord)> = None;
        for variant in &variants {
            let pairs = parse_variant_pairs(&variant.name);
            let mut matched_count = 0usize;
            let mut mismatch = false;
            for (k, v) in &requested {
                match pairs.get(k) {
                    Some(actual) if actual == v => matched_count += 1,
                    Some(_) => {
                        mismatch = true;
                        break;
                    }
                    None => {}
                }
            }
            if !mismatch && matched_count > 0 {
                let replace = match best {
                    None => true,
                    Some((prev_score, _)) => matched_count > prev_score,
                };
                if replace {
                    best = Some((matched_count, *variant));
                }
            }
        }
        if let Some((_, chosen)) = best {
            return Some(chosen);
        }
    }

    Some(variants[0])
}

pub(super) fn scope_overrides_for_child(
    child: &NodeRecord,
    outer_overrides: &[InstanceOverride],
) -> Vec<InstanceOverride> {
    if outer_overrides.is_empty() {
        return Vec::new();
    }
    let mut scoped = Vec::new();
    for ov in outer_overrides {
        if ov.target_path.is_empty() {
            continue;
        }
        if let Some(def_id) = ov.target_path.strip_prefix(PROP_TARGET_PREFIX) {
            if def_id.is_empty() || !matches!(ov.value, OverrideValue::ComponentSwap(_)) {
                continue;
            }
            if child.kind != NodeKind::Instance {
                scoped.push(ov.clone());
            } else if instance_matches_swap_prop(child, def_id) {
                scoped.push(InstanceOverride {
                    target_path: String::new(),
                    value: ov.value.clone(),
                });
            }
            continue;
        }
        if let Some((first, rest)) = ov.target_path.split_once('/') {
            if node_matches_override_segment(child, first) {
                scoped.push(InstanceOverride {
                    target_path: rest.to_owned(),
                    value: ov.value.clone(),
                });
            } else if child.kind != NodeKind::Instance && is_single_seg_retargeted_prop_swap(ov) {
                scoped.push(ov.clone());
            }
        } else if matches!(ov.value, OverrideValue::ComponentSwap(_)) {
            if child.kind != NodeKind::Instance {
                scoped.push(ov.clone());
            } else if node_matches_override_segment(child, &ov.target_path) {
                scoped.push(InstanceOverride {
                    target_path: String::new(),
                    value: ov.value.clone(),
                });
            }
        } else if matches!(ov.value, OverrideValue::Property(_))
            && node_matches_override_segment(child, &ov.target_path)
        {
            scoped.push(InstanceOverride {
                target_path: String::new(),
                value: ov.value.clone(),
            });
        }
    }
    scoped
}

fn resolve_instance_target_node<'a>(
    doc: &'a AkDesignDocument,
    inst: &NodeRecord,
    outer_overrides: &[InstanceOverride],
) -> Option<&'a NodeRecord> {
    let swapped = outer_overrides.iter().rev().find_map(|ov| {
        if ov.target_path.is_empty()
            && let OverrideValue::ComponentSwap(id) = &ov.value
        {
            doc.nodes
                .get(id)
                .filter(|n| matches!(n.kind, NodeKind::Component | NodeKind::ComponentSet))
        } else {
            None
        }
    });
    match swapped {
        Some(node) => Some(node),
        None => doc.nodes.get(inst.component_id.as_ref()?),
    }
}

pub(super) fn resolve_instance_target_component<'a>(
    doc: &'a AkDesignDocument,
    inst: &NodeRecord,
    outer_overrides: &[InstanceOverride],
) -> Option<&'a NodeRecord> {
    let target = resolve_instance_target_node(doc, inst, outer_overrides)?;
    match target.kind {
        NodeKind::Component => Some(target),
        NodeKind::ComponentSet => {
            if outer_overrides.is_empty() {
                select_component_variant(doc, target, &inst.instance_overrides)
            } else {
                let mut combined = inst.instance_overrides.clone();
                combined.extend(outer_overrides.iter().cloned());
                select_component_variant(doc, target, &combined)
            }
        }
        _ => None,
    }
}

fn collect_override_root_targets<'a>(
    doc: &'a AkDesignDocument,
    comp: &'a NodeRecord,
) -> Vec<&'a NodeRecord> {
    let mut targets = Vec::new();
    let mut stack: Vec<(&NodeId, bool)> = comp.children.iter().map(|cid| (cid, true)).collect();
    let mut seen: BTreeSet<&NodeId> = BTreeSet::new();
    while let Some((nid, is_direct)) = stack.pop() {
        if !seen.insert(nid) {
            continue;
        }
        let Some(node) = doc.nodes.get(nid) else {
            continue;
        };
        if is_direct || node.kind == NodeKind::Instance {
            targets.push(node);
        }
        for child_id in &node.children {
            stack.push((child_id, false));
        }
    }
    targets
}

pub(super) fn collect_relevant_property_overrides(
    doc: &AkDesignDocument,
    comp: &NodeRecord,
    local_overrides: &[InstanceOverride],
    outer_overrides: &[InstanceOverride],
) -> Vec<InstanceOverride> {
    if local_overrides.is_empty() && outer_overrides.is_empty() {
        return Vec::new();
    }
    let root_targets = collect_override_root_targets(doc, comp);
    if root_targets.is_empty() {
        return Vec::new();
    }
    let mut relevant = Vec::new();
    for ov in local_overrides.iter().chain(outer_overrides.iter()) {
        if !matches!(
            ov.value,
            OverrideValue::Property(_) | OverrideValue::ComponentSwap(_)
        ) || is_internal_slot_override(&ov.target_path, &ov.value)
            || ov.target_path.is_empty()
        {
            continue;
        }
        if is_prop_component_swap(ov)
            || is_single_seg_retargeted_prop_swap(ov)
            || (!ov.target_path.contains('/')
                && !ov.target_path.starts_with(PROP_TARGET_PREFIX)
                && matches!(ov.value, OverrideValue::ComponentSwap(_)))
        {
            relevant.push(ov.clone());
            continue;
        }
        if ov.target_path.starts_with(PROP_TARGET_PREFIX) {
            continue;
        }
        let first_seg = ov
            .target_path
            .split_once('/')
            .map_or(ov.target_path.as_str(), |(first, _)| first);
        if root_targets
            .iter()
            .any(|target| node_matches_override_segment(target, first_seg))
        {
            relevant.push(ov.clone());
        }
    }
    relevant
}

fn canonical_override_entry(ov: &InstanceOverride) -> Option<(String, String)> {
    match &ov.value {
        OverrideValue::Property(val) => {
            let mut norm = val.clone();
            norm.normalize();
            let serialized = serde_json::to_string(&norm).unwrap_or_default();
            Some((ov.target_path.clone(), serialized))
        }
        OverrideValue::ComponentSwap(id) => {
            Some((ov.target_path.clone(), format!("component:{id}")))
        }
        OverrideValue::Text(_)
        | OverrideValue::Icon(_)
        | OverrideValue::ImageAsset(_)
        | OverrideValue::Visible(_)
        | OverrideValue::Fills(_)
        | OverrideValue::StrokePaints(_)
        | OverrideValue::Opacity(_)
        | OverrideValue::Size { .. }
        | OverrideValue::Layer(_) => None,
    }
}

pub(super) fn canonical_property_override_key(
    overrides: &[InstanceOverride],
) -> Vec<(String, String)> {
    if overrides.is_empty() {
        return Vec::new();
    }
    overrides
        .iter()
        .filter_map(canonical_override_entry)
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum OverrideScopeState {
    AtCompRoot,
    MidFullPath,
    ElidedToInstanceOnly,
}

#[derive(Clone)]
pub(super) struct ActiveOverride {
    ov: InstanceOverride,
    state: OverrideScopeState,
}

type ActiveOverrideKey = Vec<(String, String, OverrideScopeState)>;

pub(super) fn active_overrides_from_root(overrides: Vec<InstanceOverride>) -> Vec<ActiveOverride> {
    overrides
        .into_iter()
        .map(|ov| ActiveOverride {
            ov,
            state: OverrideScopeState::AtCompRoot,
        })
        .collect()
}

pub(super) fn active_override_values(overrides: &[ActiveOverride]) -> Vec<InstanceOverride> {
    overrides.iter().map(|entry| entry.ov.clone()).collect()
}

fn canonical_active_override_key(overrides: &[ActiveOverride]) -> ActiveOverrideKey {
    if overrides.is_empty() {
        return Vec::new();
    }
    overrides
        .iter()
        .filter_map(|entry| {
            canonical_override_entry(&entry.ov).map(|(path, val)| (path, val, entry.state))
        })
        .collect()
}

pub(super) fn scope_active_overrides_for_node(
    node: &NodeRecord,
    outer: &[ActiveOverride],
    as_instance: bool,
) -> Vec<ActiveOverride> {
    if outer.is_empty() {
        return Vec::new();
    }
    let mut scoped = Vec::new();
    for entry in outer {
        let ov = &entry.ov;
        if ov.target_path.is_empty() {
            continue;
        }
        if let Some(def_id) = ov.target_path.strip_prefix(PROP_TARGET_PREFIX) {
            if def_id.is_empty() || !matches!(ov.value, OverrideValue::ComponentSwap(_)) {
                continue;
            }
            if !as_instance {
                scoped.push(ActiveOverride {
                    ov: ov.clone(),
                    state: OverrideScopeState::AtCompRoot,
                });
            } else if instance_matches_swap_prop(node, def_id) {
                scoped.push(ActiveOverride {
                    ov: InstanceOverride {
                        target_path: String::new(),
                        value: ov.value.clone(),
                    },
                    state: OverrideScopeState::AtCompRoot,
                });
            }
            continue;
        }
        if let Some((first, rest)) = ov.target_path.split_once('/') {
            if as_instance {
                if node_matches_override_segment(node, first) {
                    scoped.push(ActiveOverride {
                        ov: InstanceOverride {
                            target_path: rest.to_owned(),
                            value: ov.value.clone(),
                        },
                        state: OverrideScopeState::AtCompRoot,
                    });
                }
            } else {
                match entry.state {
                    OverrideScopeState::AtCompRoot => {
                        if node_matches_override_segment(node, first) {
                            scoped.push(ActiveOverride {
                                ov: InstanceOverride {
                                    target_path: rest.to_owned(),
                                    value: ov.value.clone(),
                                },
                                state: OverrideScopeState::MidFullPath,
                            });
                        }
                        scoped.push(ActiveOverride {
                            ov: ov.clone(),
                            state: OverrideScopeState::ElidedToInstanceOnly,
                        });
                    }
                    OverrideScopeState::MidFullPath => {
                        if node_matches_override_segment(node, first) {
                            scoped.push(ActiveOverride {
                                ov: InstanceOverride {
                                    target_path: rest.to_owned(),
                                    value: ov.value.clone(),
                                },
                                state: OverrideScopeState::MidFullPath,
                            });
                        }
                    }
                    OverrideScopeState::ElidedToInstanceOnly => {
                        scoped.push(entry.clone());
                    }
                }
            }
        } else if matches!(
            ov.value,
            OverrideValue::ComponentSwap(_) | OverrideValue::Property(_)
        ) {
            if as_instance {
                if node_matches_override_segment(node, &ov.target_path) {
                    scoped.push(ActiveOverride {
                        ov: InstanceOverride {
                            target_path: String::new(),
                            value: ov.value.clone(),
                        },
                        state: OverrideScopeState::AtCompRoot,
                    });
                }
            } else if entry.state != OverrideScopeState::MidFullPath {
                scoped.push(ActiveOverride {
                    ov: ov.clone(),
                    state: OverrideScopeState::ElidedToInstanceOnly,
                });
            }
        }
    }
    scoped
}

struct PathCandidate<'a> {
    node_id: &'a NodeId,
    outer: Vec<ActiveOverride>,
    depth: usize,
    from_comp_root: bool,
}

fn node_matches_override_segment(node: &NodeRecord, seg: &str) -> bool {
    node.id.as_str() == seg
        || node.source_id.as_ref().is_some_and(|s| s.as_str() == seg)
        || (!node.name.is_empty() && node.name == seg)
}

pub(super) fn is_valid_component_property_target(
    doc: &AkDesignDocument,
    comp: &NodeRecord,
    prop_name: &str,
) -> bool {
    if comp.component_props.contains_key(prop_name) {
        return true;
    }
    if comp.kind == NodeKind::ComponentSet {
        for child_id in &comp.children {
            if let Some(variant) = doc.nodes.get(child_id)
                && variant.kind == NodeKind::Component
            {
                if variant.component_props.contains_key(prop_name) {
                    return true;
                }
                for part in variant.name.split(',') {
                    if let Some((k, _)) = part.split_once('=')
                        && k.trim() == prop_name
                    {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// The instance's own component when `target_path` names it by id or source id; descendants are not searched.
pub(super) fn component_named_by_target<'a>(
    comp_node: &'a NodeRecord,
    selected_comp: &'a NodeRecord,
    target_path: &str,
) -> Option<&'a NodeRecord> {
    [comp_node, selected_comp].into_iter().find(|comp| {
        comp.id.as_str() == target_path
            || comp
                .source_id
                .as_ref()
                .is_some_and(|s| s.as_str() == target_path)
    })
}

fn override_target_exists_in_component(
    doc: &AkDesignDocument,
    selected_comp: &NodeRecord,
    inst_overrides: &[InstanceOverride],
    target_path: &str,
    is_property_override: bool,
    limits: &DesignLimits,
) -> bool {
    let segments: Vec<&str> = target_path.split('/').collect();
    if segments.is_empty() || segments.iter().any(|s| s.is_empty()) {
        return false;
    }

    let initial_props = active_overrides_from_root(collect_relevant_property_overrides(
        doc,
        selected_comp,
        inst_overrides,
        &[],
    ));
    let mut steps_remaining = limits.max_expanded_instances;

    if segments.len() == 1 {
        let seg = segments[0];
        let mut stack: Vec<(&NodeId, Vec<ActiveOverride>, usize)> = selected_comp
            .children
            .iter()
            .map(|cid| (cid, initial_props.clone(), 1usize))
            .collect();
        let mut visited: BTreeSet<(&NodeId, ActiveOverrideKey)> = BTreeSet::new();
        while let Some((nid, cur_outer, depth)) = stack.pop() {
            if !visited.insert((nid, canonical_active_override_key(&cur_outer))) {
                continue;
            }
            if steps_remaining == 0 {
                return false;
            }
            steps_remaining -= 1;
            let Some(node) = doc.nodes.get(nid) else {
                continue;
            };
            if node_matches_override_segment(node, seg) {
                return true;
            }
            let child_outer_active =
                scope_active_overrides_for_node(node, &cur_outer, node.kind == NodeKind::Instance);
            if !node.children.is_empty() {
                let children_outer = if node.kind == NodeKind::Instance {
                    scope_active_overrides_for_node(node, &cur_outer, false)
                } else {
                    child_outer_active.clone()
                };
                for child_id in &node.children {
                    stack.push((child_id, children_outer.clone(), depth));
                }
            }
            if node.kind == NodeKind::Instance && depth < limits.max_instance_depth {
                let child_outer = active_override_values(&child_outer_active);
                if let Some(sub_comp) = resolve_instance_target_component(doc, node, &child_outer) {
                    let combined = active_overrides_from_root(collect_relevant_property_overrides(
                        doc,
                        sub_comp,
                        &node.instance_overrides,
                        &child_outer,
                    ));
                    for child_id in &sub_comp.children {
                        stack.push((child_id, combined.clone(), depth + 1));
                    }
                }
            }
        }
        return false;
    }

    let mut candidates: Vec<PathCandidate<'_>> = selected_comp
        .children
        .iter()
        .map(|cid| PathCandidate {
            node_id: cid,
            outer: initial_props.clone(),
            depth: 1,
            from_comp_root: true,
        })
        .collect();
    for (idx, seg) in segments.iter().enumerate() {
        let is_last_segment = idx + 1 == segments.len();
        let mut matched: Vec<(&NodeRecord, Vec<ActiveOverride>, usize, bool)> = Vec::new();
        let mut seen: BTreeSet<(&NodeId, ActiveOverrideKey, bool)> = BTreeSet::new();
        let mut work: Vec<(PathCandidate<'_>, bool)> =
            candidates.into_iter().map(|cand| (cand, false)).collect();
        while let Some((cand, via_elision)) = work.pop() {
            if !seen.insert((
                cand.node_id,
                canonical_active_override_key(&cand.outer),
                via_elision,
            )) {
                continue;
            }
            if steps_remaining == 0 {
                return false;
            }
            steps_remaining -= 1;
            let Some(node) = doc.nodes.get(cand.node_id) else {
                continue;
            };
            // Wrapper-elided segments only match nested instances or a single-segment leaf inside a component.
            let can_match = !via_elision || node.kind == NodeKind::Instance || is_last_segment;
            if can_match && node_matches_override_segment(node, seg) {
                if is_last_segment {
                    return true;
                }
                matched.push((node, cand.outer.clone(), cand.depth, via_elision));
            }
            if cand.from_comp_root && node.kind != NodeKind::Instance && !node.children.is_empty() {
                let child_outer = scope_active_overrides_for_node(node, &cand.outer, false);
                for child_id in &node.children {
                    work.push((
                        PathCandidate {
                            node_id: child_id,
                            outer: child_outer.clone(),
                            depth: cand.depth,
                            from_comp_root: true,
                        },
                        true,
                    ));
                }
            }
        }
        if matched.is_empty() {
            return false;
        }
        if is_property_override && idx + 2 == segments.len() {
            let prop_seg = segments[idx + 1];
            for (node, cur_outer, _, _) in &matched {
                if node.kind == NodeKind::Instance {
                    let child_outer = active_override_values(&scope_active_overrides_for_node(
                        node, cur_outer, true,
                    ));
                    if let Some(sub_target) = resolve_instance_target_node(doc, node, &child_outer)
                        && is_valid_component_property_target(doc, sub_target, prop_seg)
                    {
                        return true;
                    }
                }
            }
        }
        let mut next_candidates = Vec::new();
        for (node, cur_outer, depth, via_elision) in matched {
            let child_outer_active =
                scope_active_overrides_for_node(node, &cur_outer, node.kind == NodeKind::Instance);
            if !node.children.is_empty() && !(via_elision && node.kind == NodeKind::Instance) {
                let children_outer = if node.kind == NodeKind::Instance {
                    scope_active_overrides_for_node(node, &cur_outer, false)
                } else {
                    child_outer_active.clone()
                };
                for child_id in &node.children {
                    next_candidates.push(PathCandidate {
                        node_id: child_id,
                        outer: children_outer.clone(),
                        depth,
                        from_comp_root: false,
                    });
                }
            }
            if node.kind == NodeKind::Instance && depth < limits.max_instance_depth {
                let child_outer = active_override_values(&child_outer_active);
                if let Some(sub_comp) = resolve_instance_target_component(doc, node, &child_outer) {
                    let combined = active_overrides_from_root(collect_relevant_property_overrides(
                        doc,
                        sub_comp,
                        &node.instance_overrides,
                        &child_outer,
                    ));
                    for child_id in &sub_comp.children {
                        next_candidates.push(PathCandidate {
                            node_id: child_id,
                            outer: combined.clone(),
                            depth: depth + 1,
                            from_comp_root: true,
                        });
                    }
                }
            }
        }
        candidates = next_candidates;
    }
    false
}

/// Whether `path` leads through a layer that the `.fig` file lacks, such as one in an absent component.
fn names_absent_layer(doc: &AkDesignDocument, path: &str) -> bool {
    let mut layers = path.split('/').map(NodeId::new);
    layers.any(|layer| is_absent(doc, &layer))
}

pub(super) fn validate_instance_overrides_with_limits(
    doc: &AkDesignDocument,
    limits: &DesignLimits,
) -> DesignResult<()> {
    for node in doc.nodes.values() {
        if node.instance_overrides.is_empty() {
            continue;
        }
        if node.kind != NodeKind::Instance {
            return Err(DesignError::Validation(format!(
                "non-instance node `{}` of kind `{:?}` cannot carry instance_overrides",
                node.id, node.kind
            )));
        }
        let Some(comp_id) = &node.component_id else {
            return Err(DesignError::Validation(format!(
                "instance `{}` carries instance_overrides without a component_id",
                node.id
            )));
        };
        let Some(comp_node) = doc.nodes.get(comp_id) else {
            if is_absent(doc, comp_id) {
                continue;
            }
            return Err(DesignError::Validation(format!(
                "instance `{}` references missing component_id `{comp_id}`",
                node.id
            )));
        };
        let Some(selected_comp) = resolve_instance_target_component(doc, node, &[]) else {
            return Err(DesignError::Validation(format!(
                "instance `{}` component set `{comp_id}` contains no Component variants",
                node.id
            )));
        };
        for (ov_idx, ov) in node.instance_overrides.iter().enumerate() {
            let is_prop = match &ov.value {
                OverrideValue::Property(_) => true,
                OverrideValue::Text(_)
                | OverrideValue::Icon(_)
                | OverrideValue::ImageAsset(_)
                | OverrideValue::Visible(_)
                | OverrideValue::Fills(_)
                | OverrideValue::ComponentSwap(_)
                | OverrideValue::StrokePaints(_)
                | OverrideValue::Opacity(_)
                | OverrideValue::Size { .. }
                | OverrideValue::Layer(_) => false,
            };
            if names_absent_layer(doc, &ov.target_path) {
                continue;
            }
            if ov.target_path.is_empty() {
                if matches!(ov.value, OverrideValue::Property(PropertyValue::Object(_))) {
                    continue;
                }
                return Err(DesignError::Validation(format!(
                    "instance `{}` instance_overrides[{ov_idx}] has an empty target_path",
                    node.id
                )));
            }
            if let Some((prefix, def_id)) = split_prop_override_target(&ov.target_path) {
                if def_id.is_empty() {
                    return Err(DesignError::Validation(format!(
                        "instance `{}` instance_overrides[{ov_idx}] has an empty @prop target",
                        node.id
                    )));
                }
                match prefix {
                    None => continue,
                    Some(parent_path) => {
                        if !override_target_exists_in_component(
                            doc,
                            selected_comp,
                            &node.instance_overrides,
                            parent_path,
                            false,
                            limits,
                        ) {
                            return Err(DesignError::Validation(format!(
                                "instance `{}` instance_overrides[{ov_idx}] target_path `{}` does not resolve inside component `{}`",
                                node.id, ov.target_path, selected_comp.id
                            )));
                        }
                        continue;
                    }
                }
            }
            if is_prop && is_valid_component_property_target(doc, comp_node, &ov.target_path) {
                continue;
            }
            let named_comp = component_named_by_target(comp_node, selected_comp, &ov.target_path);
            if named_comp.is_some() && matches!(ov.value, OverrideValue::Fills(_)) {
                continue;
            }
            if !override_target_exists_in_component(
                doc,
                selected_comp,
                &node.instance_overrides,
                &ov.target_path,
                is_prop,
                limits,
            ) {
                if let Some(comp) = named_comp {
                    return Err(DesignError::Validation(format!(
                        "instance `{}` instance_overrides[{ov_idx}] targets component `{}` itself, where only Fills overrides are supported",
                        node.id, comp.id
                    )));
                }
                return Err(DesignError::Validation(format!(
                    "instance `{}` instance_overrides[{ov_idx}] target_path `{}` does not resolve inside component `{}`",
                    node.id, ov.target_path, selected_comp.id
                )));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "root_override_tests.rs"]
mod root_override_tests;
