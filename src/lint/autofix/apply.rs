use std::collections::BTreeMap;

use crate::ir::{
    AkDesignDocument, BindingField, FixReplacement, LintFixOp, LintFixPlan, NodeId, NodeRecord,
    PaintKind, ParsedModule, ProjectSourceIndex, normalize_f32, split_scoped_id,
};
use crate::lint::rules::StyleFix;

use super::{ModuleScope, push_float_op_if_changed, rewrite_token_for_node};

/// Plans one fix of a style finding on the node that states the value.
pub(super) fn push_style_fix(
    doc: &AkDesignDocument,
    node_id: &NodeId,
    fix: &StyleFix,
    module_scope: Option<ModuleScope<'_>>,
    ops: &mut Vec<LintFixOp>,
) {
    match fix {
        StyleFix::Set {
            property,
            current,
            target,
        } => push_float_op_if_changed(ops, node_id, property, *current, *target),
        StyleFix::Bind {
            bind_key,
            property,
            current,
            token,
            token_value,
            otherwise,
        } => {
            if let Some(rewritten) = rewrite_token_for_node(doc, node_id, token, module_scope) {
                ops.push(LintFixOp {
                    node_id: node_id.clone(),
                    property: format!("variable_bindings.fields.{bind_key}"),
                    replacement: FixReplacement::String(rewritten),
                });
                push_float_op_if_changed(ops, node_id, property, *current, *token_value);
            } else if let Some(target) = otherwise {
                push_float_op_if_changed(ops, node_id, property, *current, *target);
            }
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
                node.state_binding(key);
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
                let changed = if !node.opacity.is_finite() {
                    node.opacity = normalize_f32(v);
                    true
                } else {
                    apply_f32_field(&mut node.opacity, v)
                };
                if changed {
                    node.state_opacity(node.opacity);
                }
                changed
            }),
            "corner_radii.top_left" => value_as_f32(&op.replacement).is_some_and(|v| {
                // A corner that an instance leaves to its component is fixed there.
                node.states(BindingField::CornerRadiusTopLeft)
                    && apply_f32_field(&mut node.corner_radii.top_left, v)
            }),
            "corner_radii.top_right" => value_as_f32(&op.replacement).is_some_and(|v| {
                node.states(BindingField::CornerRadiusTopRight)
                    && apply_f32_field(&mut node.corner_radii.top_right, v)
            }),
            "corner_radii.bottom_right" => value_as_f32(&op.replacement).is_some_and(|v| {
                node.states(BindingField::CornerRadiusBottomRight)
                    && apply_f32_field(&mut node.corner_radii.bottom_right, v)
            }),
            "corner_radii.bottom_left" => value_as_f32(&op.replacement).is_some_and(|v| {
                node.states(BindingField::CornerRadiusBottomLeft)
                    && apply_f32_field(&mut node.corner_radii.bottom_left, v)
            }),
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
        let scope = split_scoped_id(op.node_id.as_str());
        let indexed_file = source_index
            .and_then(|idx| idx.node_to_file.get(&op.node_id))
            .map(|span| span.file.as_str())
            .or_else(|| scope.as_ref().map(|(_, file)| file.as_str()));
        // The plan names nodes of the linked document, a module knows them by their local ids.
        let id_there = indexed_file.and_then(|file| {
            let nodes = &modules.get(file)?.document.nodes;
            let local = scope.as_ref().map(|(local, _)| NodeId::new(local.as_ref()));
            let names = [Some(op.node_id.clone()), local];
            names
                .into_iter()
                .flatten()
                .find(|id| nodes.contains_key(id))
        });

        let node_opt = if let (Some(id), Some(file)) = (&id_there, indexed_file) {
            modules
                .get_mut(file)
                .and_then(|m| m.document.nodes.get_mut(id))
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
