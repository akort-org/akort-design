use std::collections::BTreeSet;

use sha2::{Digest, Sha256};

use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, CornerRadii, NodeId, NodeRecord, SourceId, WireGuid, is_valid_source_id,
};
use crate::limits::MAX_AST_DEPTH;

mod expand;
mod inherit;
mod query;

pub use expand::{
    expand_scene, expand_scene_with_limits, expand_scene_with_limits_and_diagnostics,
    expand_subtree, expand_subtree_with_limits,
};
pub use query::{
    SLOT_ANCHOR_OVERRIDE_PREFIX, slot_anchor_override, validate_tree, validate_tree_with_limits,
};

pub const ORDER_KEY_MIN: u8 = b'!';
pub const ORDER_KEY_MAX: u8 = b'~';
const ORDER_KEY_MID: u8 = b'P';

pub fn is_valid_order_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .as_bytes()
            .iter()
            .all(|&b| (ORDER_KEY_MIN..=ORDER_KEY_MAX).contains(&b))
}

pub fn order_key_first() -> String {
    String::from(ORDER_KEY_MID as char)
}

fn push_order_key_above(out: &mut Vec<u8>, lower_tail: &[u8]) {
    let hi = u16::from(ORDER_KEY_MAX) + 1;
    for &b in lower_tail {
        let lo = u16::from(b);
        if hi - lo > 1 {
            let mid = (lo + (hi - lo) / 2) as u8;
            out.push(mid);
            return;
        }
        out.push(b);
    }
    out.push(ORDER_KEY_MID);
}

fn push_order_key_below(out: &mut Vec<u8>, upper_tail: &[u8]) -> DesignResult<()> {
    if let Some(pos) = upper_tail.iter().position(|&b| b > ORDER_KEY_MIN) {
        out.extend(std::iter::repeat_n(ORDER_KEY_MIN, pos));
        let diff = upper_tail[pos] - ORDER_KEY_MIN;
        if diff > 1 {
            out.push(ORDER_KEY_MIN + diff / 2);
        } else {
            out.push(ORDER_KEY_MIN);
            out.push(ORDER_KEY_MID);
        }
        return Ok(());
    }
    if upper_tail.len() >= 2 {
        out.extend(std::iter::repeat_n(ORDER_KEY_MIN, upper_tail.len() / 2));
        return Ok(());
    }
    Err(DesignError::Validation(
        "no valid order key exists strictly below minimum boundary key".to_owned(),
    ))
}

/// Computes a deterministic fractional ASCII order key strictly between `lower` and `upper`.
///
/// Generated keys use printable ASCII bytes in `'!'..='~'` and never end in `'!'` unless
/// only `'!'`-repeated boundary keys exist strictly below `upper`.
pub fn order_key_between(lower: Option<&str>, upper: Option<&str>) -> DesignResult<String> {
    if let Some(l) = lower
        && !is_valid_order_key(l)
    {
        return Err(DesignError::Validation(format!(
            "invalid lower order key `{l}`: expected non-empty ASCII in '!'..'~'"
        )));
    }
    if let Some(u) = upper
        && !is_valid_order_key(u)
    {
        return Err(DesignError::Validation(format!(
            "invalid upper order key `{u}`: expected non-empty ASCII in '!'..'~'"
        )));
    }

    let mut out = Vec::new();
    match (lower, upper) {
        (None, None) => return Ok(order_key_first()),
        (Some(l), None) => {
            push_order_key_above(&mut out, l.as_bytes());
        }
        (None, Some(u)) => {
            push_order_key_below(&mut out, u.as_bytes())?;
        }
        (Some(l), Some(u)) => {
            if l >= u {
                return Err(DesignError::Validation(format!(
                    "lower order key `{l}` must be strictly less than upper order key `{u}`"
                )));
            }
            let lb = l.as_bytes();
            let ub = u.as_bytes();
            let mut idx = 0usize;
            loop {
                match (lb.get(idx).copied(), ub.get(idx).copied()) {
                    (Some(lo), Some(hi)) if lo == hi => {
                        out.push(lo);
                        idx += 1;
                    }
                    (Some(lo), Some(hi)) => {
                        if hi - lo > 1 {
                            out.push(lo + (hi - lo) / 2);
                        } else {
                            out.push(lo);
                            push_order_key_above(&mut out, &lb[idx + 1..]);
                        }
                        break;
                    }
                    (None, Some(_)) => {
                        push_order_key_below(&mut out, &ub[idx..])?;
                        break;
                    }
                    (None, None) | (Some(_), None) => {
                        return Err(DesignError::Validation(format!(
                            "no valid order key exists between `{l}` and `{u}`"
                        )));
                    }
                }
            }
        }
    }

    String::from_utf8(out)
        .map_err(|err| DesignError::Internal(format!("order key utf8 error: {err}")))
}

pub fn generate_order_keys(count: usize) -> Vec<String> {
    if count == 0 {
        return Vec::new();
    }
    let span = usize::from(ORDER_KEY_MAX - ORDER_KEY_MIN);
    if count < span {
        let mut keys: Vec<String> = Vec::with_capacity(count);
        for i in 1..=count {
            let offset = (i * span) / (count + 1);
            let byte = (ORDER_KEY_MIN + 1).max(ORDER_KEY_MIN + offset as u8);
            keys.push(String::from(byte as char));
        }
        if keys.windows(2).all(|w| w[0] < w[1]) {
            return keys;
        }
    }

    let mut keys: Vec<String> = Vec::with_capacity(count);
    for _ in 0..count {
        let next = match keys.last() {
            None => order_key_first(),
            Some(prev) => {
                let mut out = Vec::with_capacity(prev.len() + 1);
                push_order_key_above(&mut out, prev.as_bytes());
                String::from_utf8(out).unwrap_or_else(|_| order_key_first())
            }
        };
        keys.push(next);
    }
    keys
}

pub fn slugify_source_id(name: &str) -> String {
    let mut segments = Vec::new();
    for raw_seg in name.split('.') {
        let mut clean = String::new();
        let mut last_dash = false;
        for ch in raw_seg.chars() {
            let lower = ch.to_ascii_lowercase();
            if lower.is_ascii_lowercase() || lower.is_ascii_digit() {
                clean.push(lower);
                last_dash = false;
            } else if !clean.is_empty() && !last_dash {
                clean.push('-');
                last_dash = true;
            }
        }
        while clean.ends_with('-') {
            clean.pop();
        }
        if clean.is_empty() {
            continue;
        }
        if !clean.as_bytes()[0].is_ascii_lowercase() {
            clean.insert_str(0, "n-");
        }
        segments.push(clean);
    }
    if segments.is_empty() {
        "node".to_owned()
    } else {
        segments.join(".")
    }
}

pub fn disambiguate_source_id(base: &str, used: &BTreeSet<String>) -> SourceId {
    let slug = if is_valid_source_id(base) {
        base.to_owned()
    } else {
        slugify_source_id(base)
    };
    if !used.contains(&slug) {
        return SourceId::new_unchecked(slug);
    }
    let mut suffix = 2u64;
    loop {
        let candidate = format!("{slug}-{suffix}");
        if !used.contains(&candidate) {
            return SourceId::new_unchecked(candidate);
        }
        suffix = suffix.saturating_add(1);
    }
}

pub fn mint_wire_guid(seed: &str, used: &BTreeSet<WireGuid>) -> WireGuid {
    let mut attempt = 0u64;
    loop {
        let mut hasher = Sha256::new();
        hasher.update(b"akort-design:wire-guid:v1\0");
        hasher.update(seed.as_bytes());
        hasher.update(b"\0");
        hasher.update(attempt.to_le_bytes());
        let digest = hasher.finalize();
        let session_id = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]);
        let local_id = u32::from_be_bytes([digest[4], digest[5], digest[6], digest[7]]);
        let candidate = WireGuid::new(session_id, local_id);
        if (session_id != 0 || local_id != 0) && !used.contains(&candidate) {
            return candidate;
        }
        attempt = attempt.saturating_add(1);
    }
}

pub fn ancestors(doc: &AkDesignDocument, node_id: &NodeId) -> DesignResult<Vec<NodeId>> {
    if !doc.nodes.contains_key(node_id) {
        return Err(DesignError::NotFound(format!("node `{node_id}` not found")));
    }
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    seen.insert(node_id.clone());

    let mut depth = 0usize;
    let mut current = doc.nodes.get(node_id).and_then(|n| n.parent.clone());
    while let Some(parent_id) = current {
        depth += 1;
        if depth > MAX_AST_DEPTH {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_AST_DEPTH",
                actual: depth as u64,
                max: MAX_AST_DEPTH as u64,
            });
        }
        if !seen.insert(parent_id.clone()) {
            return Err(DesignError::Validation(format!(
                "cycle detected while walking ancestors of `{node_id}` at `{parent_id}`"
            )));
        }
        out.push(parent_id.clone());
        current = doc.nodes.get(&parent_id).and_then(|n| n.parent.clone());
    }
    Ok(out)
}

pub fn subtree_ids(doc: &AkDesignDocument, root_id: &NodeId) -> DesignResult<Vec<NodeId>> {
    if !doc.nodes.contains_key(root_id) {
        return Err(DesignError::NotFound(format!("node `{root_id}` not found")));
    }
    let mut result = Vec::new();
    let mut active = BTreeSet::new();
    collect_subtree(doc, root_id, 0, &mut active, &mut result)?;
    Ok(result)
}

fn collect_subtree(
    doc: &AkDesignDocument,
    node_id: &NodeId,
    depth: usize,
    active: &mut BTreeSet<NodeId>,
    out: &mut Vec<NodeId>,
) -> DesignResult<()> {
    if depth > MAX_AST_DEPTH {
        return Err(DesignError::LimitExceeded {
            limit: "MAX_AST_DEPTH",
            actual: depth as u64,
            max: MAX_AST_DEPTH as u64,
        });
    }
    if !active.insert(node_id.clone()) {
        return Err(DesignError::Validation(format!(
            "cycle detected in subtree at node `{node_id}`"
        )));
    }
    let node = doc
        .nodes
        .get(node_id)
        .ok_or_else(|| DesignError::NotFound(format!("node `{node_id}` not found")))?;
    out.push(node_id.clone());
    for child_id in &node.children {
        collect_subtree(doc, child_id, depth + 1, active, out)?;
    }
    active.remove(node_id);
    Ok(())
}

pub fn find_nodes<F>(
    doc: &AkDesignDocument,
    root: Option<&NodeId>,
    pred: F,
) -> DesignResult<Vec<NodeId>>
where
    F: Fn(&NodeRecord) -> bool,
{
    let candidates = if let Some(root_id) = root {
        subtree_ids(doc, root_id)?
    } else {
        let mut ordered = Vec::new();
        let mut visited = BTreeSet::new();
        for page in &doc.pages {
            for root_id in &page.root_children {
                if doc.nodes.contains_key(root_id) {
                    for id in subtree_ids(doc, root_id)? {
                        if visited.insert(id.clone()) {
                            ordered.push(id);
                        }
                    }
                }
            }
        }
        for (node_id, node) in &doc.nodes {
            let is_root = node
                .parent
                .as_ref()
                .is_none_or(|p| !doc.nodes.contains_key(p));
            if is_root && !visited.contains(node_id) {
                for id in subtree_ids(doc, node_id)? {
                    if visited.insert(id.clone()) {
                        ordered.push(id);
                    }
                }
            }
        }
        for node_id in doc.nodes.keys() {
            if visited.insert(node_id.clone()) {
                ordered.push(node_id.clone());
            }
        }
        ordered
    };

    let mut matched = Vec::new();
    for id in candidates {
        if let Some(node) = doc.nodes.get(&id)
            && pred(node)
        {
            matched.push(id);
        }
    }
    Ok(matched)
}

pub(crate) fn is_fill_style_key(key: &str) -> bool {
    matches!(key, "fill" | "fills" | "fill_style" | "fillStyle" | "paint")
}

pub(crate) fn is_stroke_style_key(key: &str) -> bool {
    matches!(key, "stroke" | "strokes" | "stroke_style" | "strokeStyle")
}

pub(crate) fn is_effect_style_key(key: &str) -> bool {
    matches!(key, "effect" | "effects" | "effect_style" | "effectStyle")
}

pub(crate) fn is_fill_binding_field(field: &str) -> bool {
    matches!(field, "fill" | "fills" | "fill.color")
        || field.starts_with("fills[")
        || field.starts_with("fills.")
        || field.starts_with("fills/")
}

pub(crate) fn is_stroke_binding_field(field: &str) -> bool {
    matches!(field, "stroke" | "strokes" | "stroke.color")
        || field.starts_with("strokes[")
        || field.starts_with("strokes.")
        || field.starts_with("strokes/")
}

pub(crate) fn is_opacity_binding_field(field: &str) -> bool {
    matches!(field, "opacity" | "OPACITY")
}

pub(crate) fn is_size_binding_field(field: &str) -> bool {
    matches!(field, "width" | "WIDTH" | "height" | "HEIGHT")
}

fn is_radius_binding_field(field: &str) -> bool {
    matches!(
        field,
        "corner_radius"
            | "cornerRadius"
            | "CORNER_RADIUS"
            | "corner_radii"
            | "radius"
            | "topLeftRadius"
            | "topRightRadius"
            | "bottomRightRadius"
            | "bottomLeftRadius"
            | "top_left_radius"
            | "top_right_radius"
            | "bottom_right_radius"
            | "bottom_left_radius"
            | "RECTANGLE_TOP_LEFT_CORNER_RADIUS"
            | "RECTANGLE_TOP_RIGHT_CORNER_RADIUS"
            | "RECTANGLE_BOTTOM_RIGHT_CORNER_RADIUS"
            | "RECTANGLE_BOTTOM_LEFT_CORNER_RADIUS"
    ) || field.starts_with("corner_radius.")
}

fn inherit_component_properties(
    effective_inst: &mut NodeRecord,
    resolved_comp: &NodeRecord,
    comp_swapped: bool,
    override_flags: query::OverrideFlags,
) {
    let query::OverrideFlags {
        fills_overridden,
        strokes_overridden,
        opacity_overridden,
        size_overridden,
        component_swapped: _,
    } = override_flags;
    if effective_inst.auto_layout.is_none() {
        effective_inst.auto_layout = resolved_comp.auto_layout.clone();
    }

    let skip_fill_inheritance = if comp_swapped {
        if !fills_overridden {
            effective_inst.fills = resolved_comp.fills.clone();
            effective_inst
                .style_refs
                .retain(|k, _| !is_fill_style_key(k));
            effective_inst
                .variable_bindings
                .fields
                .retain(|k, _| !is_fill_binding_field(k));
        }
        fills_overridden
    } else {
        let skip = fills_overridden || !effective_inst.fills.is_empty();
        if !skip {
            effective_inst.fills = resolved_comp.fills.clone();
        }
        skip
    };

    let skip_stroke_inheritance = if comp_swapped {
        if !strokes_overridden {
            effective_inst.strokes = resolved_comp.strokes.clone();
            effective_inst.stroke_weights = resolved_comp.stroke_weights;
            effective_inst
                .style_refs
                .retain(|k, _| !is_stroke_style_key(k));
            effective_inst
                .variable_bindings
                .fields
                .retain(|k, _| !is_stroke_binding_field(k));
        }
        strokes_overridden
    } else {
        let skip = strokes_overridden || !effective_inst.strokes.is_empty();
        if !strokes_overridden && effective_inst.strokes.is_empty() {
            effective_inst.strokes = resolved_comp.strokes.clone();
        }
        skip
    };

    if effective_inst.stroke_weights.is_none() {
        effective_inst.stroke_weights = resolved_comp.stroke_weights;
    }

    if comp_swapped {
        effective_inst.effects = resolved_comp.effects.clone();
        effective_inst
            .style_refs
            .retain(|k, _| !is_effect_style_key(k));
        effective_inst.corner_radii = resolved_comp.corner_radii;
        effective_inst.corner_smoothing = resolved_comp.corner_smoothing;
        effective_inst
            .variable_bindings
            .fields
            .retain(|k, _| !is_radius_binding_field(k));
    } else {
        if effective_inst.effects.is_empty() {
            effective_inst.effects = resolved_comp.effects.clone();
        }
        if effective_inst.corner_radii == CornerRadii::default() {
            effective_inst.corner_radii = resolved_comp.corner_radii;
        }
        if effective_inst.corner_smoothing == 0.0 {
            effective_inst.corner_smoothing = resolved_comp.corner_smoothing;
        }
    }

    if !effective_inst.clips_content {
        effective_inst.clips_content = resolved_comp.clips_content;
    }
    if !size_overridden && (!effective_inst.width.is_finite() || effective_inst.width <= 0.0) {
        effective_inst.width = resolved_comp.width;
    }
    if !size_overridden && (!effective_inst.height.is_finite() || effective_inst.height <= 0.0) {
        effective_inst.height = resolved_comp.height;
    }
    if effective_inst.min_width.is_none() {
        effective_inst.min_width = resolved_comp.min_width;
    }
    if effective_inst.max_width.is_none() {
        effective_inst.max_width = resolved_comp.max_width;
    }
    if effective_inst.min_height.is_none() {
        effective_inst.min_height = resolved_comp.min_height;
    }
    if effective_inst.max_height.is_none() {
        effective_inst.max_height = resolved_comp.max_height;
    }

    let has_own_fill_style = effective_inst
        .style_refs
        .keys()
        .any(|k| is_fill_style_key(k));
    let has_own_stroke_style = effective_inst
        .style_refs
        .keys()
        .any(|k| is_stroke_style_key(k));

    for (style_key, style_val) in &resolved_comp.style_refs {
        if (skip_fill_inheritance || has_own_fill_style) && is_fill_style_key(style_key) {
            continue;
        }
        if (skip_stroke_inheritance || has_own_stroke_style) && is_stroke_style_key(style_key) {
            continue;
        }
        effective_inst
            .style_refs
            .entry(style_key.clone())
            .or_insert_with(|| style_val.clone());
    }
    for (field, token) in &resolved_comp.variable_bindings.fields {
        if (skip_fill_inheritance || has_own_fill_style) && is_fill_binding_field(field) {
            continue;
        }
        if (skip_stroke_inheritance || has_own_stroke_style) && is_stroke_binding_field(field) {
            continue;
        }
        if opacity_overridden && is_opacity_binding_field(field) {
            continue;
        }
        if size_overridden && is_size_binding_field(field) {
            continue;
        }
        effective_inst
            .variable_bindings
            .fields
            .entry(field.clone())
            .or_insert_with(|| token.clone());
    }
}
