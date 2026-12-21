use std::collections::{BTreeMap, BTreeSet};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, InstanceOverride, NodeId, NodeKind, NodeRecord, OverrideValue, PropertyValue,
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

pub(super) fn scope_overrides_for_slot_children(
    inst: &NodeRecord,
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
        if is_prop_component_swap(ov) {
            scoped.push(ov.clone());
            continue;
        }
        if ov.target_path.starts_with(PROP_TARGET_PREFIX) {
            continue;
        }
        if let Some((first, rest)) = ov.target_path.split_once('/') {
            if node_matches_override_segment(inst, first) {
                scoped.push(InstanceOverride {
                    target_path: rest.to_owned(),
                    value: ov.value.clone(),
                });
            } else if is_single_seg_retargeted_prop_swap(ov) {
                scoped.push(ov.clone());
            }
        } else if matches!(ov.value, OverrideValue::ComponentSwap(_)) {
            scoped.push(ov.clone());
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

pub(super) fn collect_relevant_property_overrides(
    doc: &AkDesignDocument,
    comp: &NodeRecord,
    local_overrides: &[InstanceOverride],
    outer_overrides: &[InstanceOverride],
) -> Vec<InstanceOverride> {
    if local_overrides.is_empty() && outer_overrides.is_empty() {
        return Vec::new();
    }
    let direct_children: Vec<&NodeRecord> = comp
        .children
        .iter()
        .filter_map(|cid| doc.nodes.get(cid))
        .collect();
    if direct_children.is_empty() {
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
        if direct_children
            .iter()
            .any(|child| node_matches_override_segment(child, first_seg))
        {
            relevant.push(ov.clone());
        }
    }
    relevant
}

pub(super) fn canonical_property_override_key(
    overrides: &[InstanceOverride],
) -> Vec<(String, String)> {
    if overrides.is_empty() {
        return Vec::new();
    }
    overrides
        .iter()
        .filter_map(|ov| match &ov.value {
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
            | OverrideValue::Size { .. } => None,
        })
        .collect()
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

    let initial_props =
        collect_relevant_property_overrides(doc, selected_comp, inst_overrides, &[]);
    let mut steps_remaining = limits.max_expanded_instances;

    if segments.len() == 1 {
        let seg = segments[0];
        let mut stack: Vec<(&NodeId, Vec<InstanceOverride>, usize)> = selected_comp
            .children
            .iter()
            .map(|cid| (cid, initial_props.clone(), 1usize))
            .collect();
        let mut visited: BTreeSet<(&NodeId, Vec<(String, String)>)> = BTreeSet::new();
        while let Some((nid, cur_outer, depth)) = stack.pop() {
            if !visited.insert((nid, canonical_property_override_key(&cur_outer))) {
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
            let child_outer = scope_overrides_for_child(node, &cur_outer);
            if !node.children.is_empty() {
                let children_outer = if node.kind == NodeKind::Instance {
                    scope_overrides_for_slot_children(node, &cur_outer)
                } else {
                    child_outer.clone()
                };
                for child_id in &node.children {
                    stack.push((child_id, children_outer.clone(), depth));
                }
            }
            if node.kind == NodeKind::Instance
                && depth < limits.max_instance_depth
                && let Some(sub_comp) = resolve_instance_target_component(doc, node, &child_outer)
            {
                let combined = collect_relevant_property_overrides(
                    doc,
                    sub_comp,
                    &node.instance_overrides,
                    &child_outer,
                );
                for child_id in &sub_comp.children {
                    stack.push((child_id, combined.clone(), depth + 1));
                }
            }
        }
        return false;
    }

    let mut candidates: Vec<(&NodeId, Vec<InstanceOverride>, usize)> = selected_comp
        .children
        .iter()
        .map(|cid| (cid, initial_props.clone(), 1usize))
        .collect();
    for (idx, seg) in segments.iter().enumerate() {
        let mut matched: Vec<(&NodeRecord, Vec<InstanceOverride>, usize)> = Vec::new();
        let mut seen: BTreeSet<(&NodeId, Vec<(String, String)>)> = BTreeSet::new();
        for (cid, cur_outer, depth) in candidates {
            if !seen.insert((cid, canonical_property_override_key(&cur_outer))) {
                continue;
            }
            if steps_remaining == 0 {
                return false;
            }
            steps_remaining -= 1;
            if let Some(node) = doc.nodes.get(cid)
                && node_matches_override_segment(node, seg)
            {
                matched.push((node, cur_outer, depth));
            }
        }
        if matched.is_empty() {
            return false;
        }
        if idx + 1 == segments.len() {
            return true;
        }
        if is_property_override && idx + 2 == segments.len() {
            let prop_seg = segments[idx + 1];
            for (node, cur_outer, _) in &matched {
                if node.kind == NodeKind::Instance {
                    let child_outer = scope_overrides_for_child(node, cur_outer);
                    if let Some(sub_target) = resolve_instance_target_node(doc, node, &child_outer)
                        && is_valid_component_property_target(doc, sub_target, prop_seg)
                    {
                        return true;
                    }
                }
            }
        }
        let mut next_candidates = Vec::new();
        for (node, cur_outer, depth) in matched {
            let child_outer = scope_overrides_for_child(node, &cur_outer);
            if !node.children.is_empty() {
                let children_outer = if node.kind == NodeKind::Instance {
                    scope_overrides_for_slot_children(node, &cur_outer)
                } else {
                    child_outer.clone()
                };
                for child_id in &node.children {
                    next_candidates.push((child_id, children_outer.clone(), depth));
                }
            }
            if node.kind == NodeKind::Instance
                && depth < limits.max_instance_depth
                && let Some(sub_comp) = resolve_instance_target_component(doc, node, &child_outer)
            {
                let combined = collect_relevant_property_overrides(
                    doc,
                    sub_comp,
                    &node.instance_overrides,
                    &child_outer,
                );
                for child_id in &sub_comp.children {
                    next_candidates.push((child_id, combined.clone(), depth + 1));
                }
            }
        }
        candidates = next_candidates;
    }
    false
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
                | OverrideValue::Size { .. } => false,
            };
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
            if !override_target_exists_in_component(
                doc,
                selected_comp,
                &node.instance_overrides,
                &ov.target_path,
                is_prop,
                limits,
            ) {
                return Err(DesignError::Validation(format!(
                    "instance `{}` instance_overrides[{ov_idx}] target_path `{}` does not resolve inside component `{}`",
                    node.id, ov.target_path, selected_comp.id
                )));
            }
        }
    }
    Ok(())
}
