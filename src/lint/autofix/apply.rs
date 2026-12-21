use std::collections::BTreeMap;

use crate::ir::{
    AkDesignDocument, FixReplacement, LayoutMode, LintFixOp, LintFixPlan, NodeId, NodeRecord,
    PaintKind, ParsedModule, ProjectSourceIndex, normalize_f32,
};
use crate::lint::rules::{
    LintConfig, RADIUS_SHORTHAND_BINDING_KEYS, find_matching_float_token, has_binding, is_on_grid,
    nearest_grid_value, nearest_scale_value, radius_fields_for, spacing_fields_for,
};

use super::{ModuleScope, push_float_op_if_changed, rewrite_token_for_node};

fn is_fractional(v: f32) -> bool {
    v.is_finite() && (v - v.round()).abs() > 1e-3
}

fn parent_controls_child_position(doc: &AkDesignDocument, node: &NodeRecord) -> bool {
    if node.layout_positioning_absolute {
        return false;
    }
    node.parent
        .as_ref()
        .and_then(|pid| doc.nodes.get(pid))
        .is_some_and(|parent| {
            parent
                .auto_layout
                .as_ref()
                .is_some_and(|al| al.mode != LayoutMode::None)
        })
}

pub(super) fn plan_pixel_fixes(
    doc: &AkDesignDocument,
    node_id: &NodeId,
    node: &NodeRecord,
    ops: &mut Vec<LintFixOp>,
) {
    // Only snap local authored coordinates (never write world LayoutBox.x/y into local transform),
    // and omit positional fixes when the parent's auto-layout places the child.
    if !parent_controls_child_position(doc, node) {
        if is_fractional(node.transform.m02) {
            push_float_op_if_changed(
                ops,
                node_id,
                "transform.m02",
                node.transform.m02,
                node.transform.m02.round(),
            );
        }
        if is_fractional(node.transform.m12) {
            push_float_op_if_changed(
                ops,
                node_id,
                "transform.m12",
                node.transform.m12,
                node.transform.m12.round(),
            );
        }
    }

    if is_fractional(node.width) {
        push_float_op_if_changed(ops, node_id, "width", node.width, node.width.round());
    }

    if is_fractional(node.height) {
        push_float_op_if_changed(ops, node_id, "height", node.height, node.height.round());
    }
}

pub(super) fn plan_radius_fixes(
    doc: &AkDesignDocument,
    node_id: &NodeId,
    node: &NodeRecord,
    radius_tokens: &[(String, f32)],
    config: &LintConfig,
    module_scope: Option<ModuleScope<'_>>,
    ops: &mut Vec<LintFixOp>,
) {
    if has_binding(node, RADIUS_SHORTHAND_BINDING_KEYS) {
        return;
    }
    for (spec, val) in radius_fields_for(&node.corner_radii) {
        if val <= 0.0 || has_binding(node, spec.accepted_keys) {
            continue;
        }
        if let Some((tok_name, tok_val)) =
            find_matching_float_token(val, radius_tokens, config.radius_match_tolerance)
            && let Some(rewritten) = rewrite_token_for_node(doc, node_id, tok_name, module_scope)
        {
            ops.push(LintFixOp {
                node_id: node_id.clone(),
                property: format!("variable_bindings.fields.{}", spec.bind_key),
                replacement: FixReplacement::String(rewritten),
            });
            push_float_op_if_changed(ops, node_id, spec.field_prop, val, tok_val);
        } else if !config
            .radius_scale
            .iter()
            .any(|&s| (val - s).abs() <= config.radius_match_tolerance)
            && let Some(nearest) = nearest_scale_value(val, &config.radius_scale)
        {
            push_float_op_if_changed(ops, node_id, spec.field_prop, val, nearest);
        }
    }
}

pub(super) fn plan_spacing_fixes(
    doc: &AkDesignDocument,
    node_id: &NodeId,
    node: &NodeRecord,
    spacing_tokens: &[(String, f32)],
    config: &LintConfig,
    module_scope: Option<ModuleScope<'_>>,
    ops: &mut Vec<LintFixOp>,
) {
    let Some(al) = &node.auto_layout else {
        return;
    };
    if al.mode == LayoutMode::None || config.spacing_grid <= 0.0 {
        return;
    }
    for (spec, val) in spacing_fields_for(al) {
        if val <= 0.0
            || has_binding(node, spec.accepted_keys)
            || is_on_grid(val, config.spacing_grid, 1e-2)
        {
            continue;
        }
        if let Some((tok_name, tok_val)) = find_matching_float_token(val, spacing_tokens, 1e-2)
            && let Some(rewritten) = rewrite_token_for_node(doc, node_id, tok_name, module_scope)
        {
            ops.push(LintFixOp {
                node_id: node_id.clone(),
                property: format!("variable_bindings.fields.{}", spec.bind_key),
                replacement: FixReplacement::String(rewritten),
            });
            push_float_op_if_changed(ops, node_id, spec.field_prop, val, tok_val);
        } else {
            let snapped = nearest_grid_value(val, config.spacing_grid);
            push_float_op_if_changed(ops, node_id, spec.field_prop, val, snapped);
        }
    }
}

fn value_as_f32(value: &FixReplacement) -> Option<f32> {
    value.as_f32().filter(|v| v.is_finite()).map(normalize_f32)
}

fn apply_f32_field(field: &mut f32, target: f32) -> bool {
    let normalized = normalize_f32(target);
    if !normalized.is_finite() || (*field - normalized).abs() <= 1e-4 {
        return false;
    }
    *field = normalized;
    true
}

fn apply_fix_op_to_node(node: &mut NodeRecord, op: &LintFixOp) -> bool {
    let prop = op.property.as_str();
    if let Some(rest) = prop.strip_prefix("fills.")
        && let Some(idx_str) = rest.strip_suffix(".token_ref")
        && let Ok(idx) = idx_str.parse::<usize>()
        && let Some(tok) = op.replacement.as_str()
        && let Some(fill) = node.fills.get_mut(idx)
        && let PaintKind::Solid { token_ref, .. } = &mut fill.kind
    {
        if token_ref.as_deref() == Some(tok) {
            false
        } else {
            *token_ref = Some(tok.to_owned());
            true
        }
    } else if let Some(rest) = prop.strip_prefix("strokes.")
        && let Some(idx_str) = rest.strip_suffix(".paint.token_ref")
        && let Ok(idx) = idx_str.parse::<usize>()
        && let Some(tok) = op.replacement.as_str()
        && let Some(stroke) = node.strokes.get_mut(idx)
        && let PaintKind::Solid { token_ref, .. } = &mut stroke.paint.kind
    {
        if token_ref.as_deref() == Some(tok) {
            false
        } else {
            *token_ref = Some(tok.to_owned());
            true
        }
    } else if let Some(key) = prop.strip_prefix("variable_bindings.fields.")
        && let Some(tok) = op.replacement.as_str()
    {
        match node.variable_bindings.fields.get(key) {
            Some(existing) if existing == tok => false,
            _ => {
                node.variable_bindings
                    .fields
                    .insert(key.to_owned(), tok.to_owned());
                true
            }
        }
    } else if let Some(key) = prop.strip_prefix("style_refs.")
        && let Some(style_key) = op.replacement.as_str()
    {
        match node.style_refs.get(key) {
            Some(existing) if existing == style_key => false,
            _ => {
                node.style_refs.insert(key.to_owned(), style_key.to_owned());
                true
            }
        }
    } else {
        match prop {
            "text.default_style.color_token" => {
                if let Some(tok) = op.replacement.as_str()
                    && let Some(text) = &mut node.text
                {
                    if text.default_style.color_token.as_deref() == Some(tok) {
                        false
                    } else {
                        text.default_style.color_token = Some(tok.to_owned());
                        true
                    }
                } else {
                    false
                }
            }
            "transform.m02" => value_as_f32(&op.replacement)
                .is_some_and(|v| apply_f32_field(&mut node.transform.m02, v)),
            "transform.m12" => value_as_f32(&op.replacement)
                .is_some_and(|v| apply_f32_field(&mut node.transform.m12, v)),
            "width" => {
                value_as_f32(&op.replacement).is_some_and(|v| apply_f32_field(&mut node.width, v))
            }
            "height" => {
                value_as_f32(&op.replacement).is_some_and(|v| apply_f32_field(&mut node.height, v))
            }
            "opacity" => value_as_f32(&op.replacement).is_some_and(|v| {
                if !node.opacity.is_finite() {
                    node.opacity = normalize_f32(v);
                    true
                } else {
                    apply_f32_field(&mut node.opacity, v)
                }
            }),
            "corner_radii.top_left" => value_as_f32(&op.replacement)
                .is_some_and(|v| apply_f32_field(&mut node.corner_radii.top_left, v)),
            "corner_radii.top_right" => value_as_f32(&op.replacement)
                .is_some_and(|v| apply_f32_field(&mut node.corner_radii.top_right, v)),
            "corner_radii.bottom_right" => value_as_f32(&op.replacement)
                .is_some_and(|v| apply_f32_field(&mut node.corner_radii.bottom_right, v)),
            "corner_radii.bottom_left" => value_as_f32(&op.replacement)
                .is_some_and(|v| apply_f32_field(&mut node.corner_radii.bottom_left, v)),
            "auto_layout.gap" => match (&mut node.auto_layout, value_as_f32(&op.replacement)) {
                (Some(al), Some(v)) => apply_f32_field(&mut al.gap, v),
                _ => false,
            },
            "auto_layout.counter_axis_spacing" => {
                match (&mut node.auto_layout, value_as_f32(&op.replacement)) {
                    (Some(al), Some(v)) => {
                        let target = normalize_f32(v);
                        if al
                            .counter_axis_spacing
                            .is_some_and(|cur| (cur - target).abs() <= 1e-4)
                        {
                            false
                        } else {
                            al.counter_axis_spacing = Some(target);
                            true
                        }
                    }
                    _ => false,
                }
            }
            "auto_layout.padding.top" => {
                match (&mut node.auto_layout, value_as_f32(&op.replacement)) {
                    (Some(al), Some(v)) => apply_f32_field(&mut al.padding.top, v),
                    _ => false,
                }
            }
            "auto_layout.padding.right" => {
                match (&mut node.auto_layout, value_as_f32(&op.replacement)) {
                    (Some(al), Some(v)) => apply_f32_field(&mut al.padding.right, v),
                    _ => false,
                }
            }
            "auto_layout.padding.bottom" => {
                match (&mut node.auto_layout, value_as_f32(&op.replacement)) {
                    (Some(al), Some(v)) => apply_f32_field(&mut al.padding.bottom, v),
                    _ => false,
                }
            }
            "auto_layout.padding.left" => {
                match (&mut node.auto_layout, value_as_f32(&op.replacement)) {
                    (Some(al), Some(v)) => apply_f32_field(&mut al.padding.left, v),
                    _ => false,
                }
            }
            _ => false,
        }
    }
}

pub fn apply_fix_plan(doc: &mut AkDesignDocument, plan: &LintFixPlan) -> usize {
    let mut applied = 0usize;
    for op in &plan.ops {
        if let Some(node) = doc.nodes.get_mut(&op.node_id)
            && apply_fix_op_to_node(node, op)
        {
            applied += 1;
        }
    }
    applied
}

pub fn apply_fix_plan_to_modules(
    modules: &mut BTreeMap<String, ParsedModule>,
    source_index: Option<&ProjectSourceIndex>,
    plan: &LintFixPlan,
) -> usize {
    let mut applied = 0usize;
    for op in &plan.ops {
        let indexed_file = source_index
            .and_then(|idx| idx.node_to_file.get(&op.node_id))
            .map(|span| span.file.as_str());
        let has_indexed = indexed_file.is_some_and(|file| {
            modules
                .get(file)
                .is_some_and(|m| m.document.nodes.contains_key(&op.node_id))
        });

        let node_opt = if has_indexed && let Some(file) = indexed_file {
            modules
                .get_mut(file)
                .and_then(|m| m.document.nodes.get_mut(&op.node_id))
        } else {
            modules
                .values_mut()
                .find_map(|m| m.document.nodes.get_mut(&op.node_id))
        };

        if let Some(node) = node_opt
            && apply_fix_op_to_node(node, op)
        {
            applied += 1;
        }
    }
    applied
}
