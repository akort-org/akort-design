use std::collections::{BTreeMap, BTreeSet};

use serde_json::json;

use crate::ir::{
    AkDesignDocument, LayoutMode, LintFixOp, LintFixPlan, LintIssue, ModuleKind, NodeId,
    NodeRecord, PaintKind, ParsedModule, ProjectSourceIndex, ResolvedView, SharedStyle,
    SharedStyleKind, TextStyle, VariableCollection, normalize_f32,
};
use crate::linker::LinkedProject;
use crate::lint::rules::{
    LintConfig, RULE_CONSISTENT_RADIUS, RULE_CONSISTENT_SPACING, RULE_CONSISTENT_TYPOGRAPHY,
    RULE_NO_DETACHED_OPACITY, RULE_NO_HARDCODED_COLORS, RULE_PIXEL_PERFECT, collect_color_tokens,
    collect_float_tokens_by_keyword, find_matching_color_token, find_matching_float_token,
    find_matching_text_style, has_binding, is_on_grid, nearest_grid_value, nearest_scale_value,
};

fn is_fractional(v: f32) -> bool {
    v.is_finite() && (v - v.round()).abs() > 1e-3
}

fn push_float_op_if_changed(
    ops: &mut Vec<LintFixOp>,
    node_id: &NodeId,
    property: &str,
    current: f32,
    target: f32,
) {
    let target = normalize_f32(target);
    if !target.is_finite() || (current - target).abs() <= 1e-4 {
        return;
    }
    ops.push(LintFixOp {
        node_id: node_id.clone(),
        property: property.to_owned(),
        replacement: json!(target),
    });
}

type ModuleScope<'a> = (
    Option<&'a ProjectSourceIndex>,
    &'a BTreeMap<&'a str, &'a ParsedModule>,
);

fn find_owner_module<'m>(
    doc: &AkDesignDocument,
    node_id: &NodeId,
    source_index: Option<&ProjectSourceIndex>,
    modules: &'m BTreeMap<&'m str, &'m ParsedModule>,
) -> Option<&'m ParsedModule> {
    if let Some(file) = source_index
        .and_then(|i| i.node_to_file.get(node_id))
        .map(|s| s.file.as_str())
        && let Some(module) = modules.get(file)
    {
        return Some(*module);
    }
    if let Some(file) = doc
        .provenance
        .as_ref()
        .and_then(|p| p.node_sources.get(node_id))
        .map(|s| s.file.as_str())
        && let Some(module) = modules.get(file)
    {
        return Some(*module);
    }
    modules
        .values()
        .find(|m| m.document.nodes.contains_key(node_id))
        .copied()
}

fn parse_canonical_token_ref<'a>(
    doc: &'a AkDesignDocument,
    canonical_tok: &'a str,
) -> (Option<&'a str>, &'a str) {
    let body = canonical_tok.strip_prefix('$').unwrap_or(canonical_tok);
    let mut best: Option<(usize, &'a str, &'a str)> = None;
    for (col_key, col) in &doc.collections {
        if let Some(rest) = body
            .strip_prefix(col_key.as_str())
            .and_then(|s| s.strip_prefix('.'))
            && !rest.is_empty()
            && best.is_none_or(|(len, key, _)| {
                col_key.len() > len || (col_key.len() == len && col_key.as_str() < key)
            })
        {
            best = Some((col_key.len(), col_key.as_str(), rest));
        }
        if col.name != *col_key
            && let Some(rest) = body
                .strip_prefix(col.name.as_str())
                .and_then(|s| s.strip_prefix('.'))
            && !rest.is_empty()
            && best.is_none_or(|(len, key, _)| {
                col.name.len() > len || (col.name.len() == len && col_key.as_str() < key)
            })
        {
            best = Some((col.name.len(), col_key.as_str(), rest));
        }
    }
    if let Some((_, col_key, var_name)) = best {
        return (Some(col_key), var_name);
    }
    match body.split_once('.') {
        Some((col_key, var_name)) if !col_key.is_empty() && !var_name.is_empty() => {
            (Some(col_key), var_name)
        }
        _ => (None, body),
    }
}

fn collection_has_var(col: &VariableCollection, var_name: &str) -> bool {
    col.variables.contains_key(var_name) || col.variables.values().any(|v| v.name == var_name)
}

fn find_matching_collection_in_module<'a>(
    module: &'a ParsedModule,
    col_key_opt: Option<&str>,
    var_name: &str,
) -> Option<&'a str> {
    for (col_key, col) in &module.document.collections {
        let col_matches = match col_key_opt {
            None => true,
            Some(target) => col_key == target || col.name == target,
        };
        if col_matches && collection_has_var(col, var_name) {
            return Some(col_key.as_str());
        }
    }
    None
}

fn count_matching_collections_in_module(module: &ParsedModule, var_name: &str) -> usize {
    module
        .document
        .collections
        .values()
        .filter(|col| collection_has_var(col, var_name))
        .count()
}

fn collect_token_matches_in_subtree<'a>(
    module_path: &'a str,
    modules: &'a BTreeMap<&'a str, &'a ParsedModule>,
    col_key_opt: Option<&str>,
    var_name: &str,
    visited: &mut BTreeSet<&'a str>,
    is_root: bool,
    out: &mut Vec<(bool, &'a str)>,
) {
    if !visited.insert(module_path) {
        return;
    }
    let Some(module) = modules.get(module_path) else {
        return;
    };
    if let Some(col_key) = find_matching_collection_in_module(module, col_key_opt, var_name) {
        out.push((is_root, col_key));
    }
    if module.kind == ModuleKind::Token {
        for use_decl in &module.uses {
            collect_token_matches_in_subtree(
                use_decl.module_path.as_str(),
                modules,
                col_key_opt,
                var_name,
                visited,
                false,
                out,
            );
        }
    }
}

fn count_var_matches_in_subtree<'a>(
    module_path: &'a str,
    modules: &'a BTreeMap<&'a str, &'a ParsedModule>,
    var_name: &str,
    visited: &mut BTreeSet<&'a str>,
) -> usize {
    if !visited.insert(module_path) {
        return 0;
    }
    let Some(module) = modules.get(module_path) else {
        return 0;
    };
    let mut count = count_matching_collections_in_module(module, var_name);
    if module.kind == ModuleKind::Token {
        for use_decl in &module.uses {
            count += count_var_matches_in_subtree(
                use_decl.module_path.as_str(),
                modules,
                var_name,
                visited,
            );
        }
    }
    count
}

fn rewrite_token_for_node(
    doc: &AkDesignDocument,
    node_id: &NodeId,
    canonical_tok: &str,
    module_scope: Option<ModuleScope<'_>>,
) -> Option<String> {
    let Some((source_index, modules)) = module_scope else {
        return Some(canonical_tok.to_owned());
    };
    let Some(owner_mod) = find_owner_module(doc, node_id, source_index, modules) else {
        return Some(canonical_tok.to_owned());
    };

    let (col_key_opt, var_name) = parse_canonical_token_ref(doc, canonical_tok);
    if var_name.is_empty() {
        return None;
    }

    if let Some(col_key) = find_matching_collection_in_module(owner_mod, col_key_opt, var_name) {
        if count_matching_collections_in_module(owner_mod, var_name) == 1 {
            return Some(var_name.to_owned());
        }
        return Some(format!("{col_key}.{var_name}"));
    }

    let mut best: Option<(bool, &str, &str, &str)> = None;
    for use_decl in &owner_mod.uses {
        let mut visited = BTreeSet::new();
        let mut matches = Vec::new();
        collect_token_matches_in_subtree(
            use_decl.module_path.as_str(),
            modules,
            col_key_opt,
            var_name,
            &mut visited,
            true,
            &mut matches,
        );
        let Some((is_direct, col_key)) = matches
            .iter()
            .copied()
            .find(|(direct, _)| *direct)
            .or_else(|| matches.first().copied())
        else {
            continue;
        };
        let candidate = (
            !is_direct,
            use_decl.alias.as_str(),
            use_decl.module_path.as_str(),
        );
        let replace = match best {
            None => true,
            Some((best_direct, best_alias, best_path, _)) => {
                candidate < (!best_direct, best_alias, best_path)
            }
        };
        if replace {
            best = Some((
                is_direct,
                use_decl.alias.as_str(),
                use_decl.module_path.as_str(),
                col_key,
            ));
        }
    }

    if let Some((_, alias, target_path, col_key)) = best {
        let mut visited = BTreeSet::new();
        if count_var_matches_in_subtree(target_path, modules, var_name, &mut visited) == 1 {
            return Some(format!("{alias}.{var_name}"));
        }
        return Some(format!("{alias}.{col_key}.{var_name}"));
    }

    None
}

fn plan_color_fixes(
    doc: &AkDesignDocument,
    node_id: &NodeId,
    node: &NodeRecord,
    color_tokens: &[(String, crate::ir::ColorRgba)],
    tolerance: f32,
    module_scope: Option<ModuleScope<'_>>,
    ops: &mut Vec<LintFixOp>,
) {
    if color_tokens.is_empty() {
        return;
    }
    for (idx, fill) in node.fills.iter().enumerate() {
        if !fill.visible {
            continue;
        }
        let bind_key = format!("fills.{idx}.color");
        if has_binding(node, &["fill", "fills", bind_key.as_str()]) {
            continue;
        }
        if let PaintKind::Solid { color, token_ref } = &fill.kind
            && token_ref.is_none()
            && let Some(tok_name) = find_matching_color_token(*color, color_tokens, tolerance)
            && let Some(rewritten) = rewrite_token_for_node(doc, node_id, tok_name, module_scope)
        {
            ops.push(LintFixOp {
                node_id: node_id.clone(),
                property: format!("fills.{idx}.token_ref"),
                replacement: json!(rewritten),
            });
        }
    }
    for (idx, stroke) in node.strokes.iter().enumerate() {
        if !stroke.paint.visible {
            continue;
        }
        let bind_key = format!("strokes.{idx}.paint.color");
        if has_binding(node, &["stroke", "strokes", bind_key.as_str()]) {
            continue;
        }
        if let PaintKind::Solid { color, token_ref } = &stroke.paint.kind
            && token_ref.is_none()
            && let Some(tok_name) = find_matching_color_token(*color, color_tokens, tolerance)
            && let Some(rewritten) = rewrite_token_for_node(doc, node_id, tok_name, module_scope)
        {
            ops.push(LintFixOp {
                node_id: node_id.clone(),
                property: format!("strokes.{idx}.paint.token_ref"),
                replacement: json!(rewritten),
            });
        }
    }
    if let Some(text) = &node.text
        && text.default_style.color_token.is_none()
        && !has_binding(node, &["text.color", "color"])
        && let Some(color) = text.default_style.color
        && let Some(tok_name) = find_matching_color_token(color, color_tokens, tolerance)
        && let Some(rewritten) = rewrite_token_for_node(doc, node_id, tok_name, module_scope)
    {
        ops.push(LintFixOp {
            node_id: node_id.clone(),
            property: "text.default_style.color_token".to_owned(),
            replacement: json!(rewritten),
        });
    }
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

fn plan_pixel_fixes(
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

fn plan_radius_fixes(
    doc: &AkDesignDocument,
    node_id: &NodeId,
    node: &NodeRecord,
    radius_tokens: &[(String, f32)],
    config: &LintConfig,
    module_scope: Option<ModuleScope<'_>>,
    ops: &mut Vec<LintFixOp>,
) {
    if has_binding(node, &["corner_radii", "corner_radius", "radius"]) {
        return;
    }
    let corners: [(&str, f32, &str); 4] = [
        (
            "top_left",
            node.corner_radii.top_left,
            "corner_radii.top_left",
        ),
        (
            "top_right",
            node.corner_radii.top_right,
            "corner_radii.top_right",
        ),
        (
            "bottom_right",
            node.corner_radii.bottom_right,
            "corner_radii.bottom_right",
        ),
        (
            "bottom_left",
            node.corner_radii.bottom_left,
            "corner_radii.bottom_left",
        ),
    ];
    for (_, val, prop) in corners {
        if val <= 0.0 || has_binding(node, &[prop]) {
            continue;
        }
        if let Some((tok_name, tok_val)) =
            find_matching_float_token(val, radius_tokens, config.radius_match_tolerance)
            && let Some(rewritten) = rewrite_token_for_node(doc, node_id, tok_name, module_scope)
        {
            ops.push(LintFixOp {
                node_id: node_id.clone(),
                property: format!("variable_bindings.fields.{prop}"),
                replacement: json!(rewritten),
            });
            push_float_op_if_changed(ops, node_id, prop, val, tok_val);
        } else if !config
            .radius_scale
            .iter()
            .any(|&s| (val - s).abs() <= config.radius_match_tolerance)
            && let Some(nearest) = nearest_scale_value(val, &config.radius_scale)
        {
            push_float_op_if_changed(ops, node_id, prop, val, nearest);
        }
    }
}

fn plan_spacing_fixes(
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
    let mut fields: Vec<(&str, f32, &[&str])> = vec![
        ("auto_layout.gap", al.gap, &["gap", "auto_layout.gap"]),
        (
            "auto_layout.padding.top",
            al.padding.top,
            &["padding", "padding.top", "auto_layout.padding.top"],
        ),
        (
            "auto_layout.padding.right",
            al.padding.right,
            &["padding", "padding.right", "auto_layout.padding.right"],
        ),
        (
            "auto_layout.padding.bottom",
            al.padding.bottom,
            &["padding", "padding.bottom", "auto_layout.padding.bottom"],
        ),
        (
            "auto_layout.padding.left",
            al.padding.left,
            &["padding", "padding.left", "auto_layout.padding.left"],
        ),
    ];
    if let Some(cas) = al.counter_axis_spacing {
        fields.push((
            "auto_layout.counter_axis_spacing",
            cas,
            &["counter_axis_spacing", "auto_layout.counter_axis_spacing"],
        ));
    }
    for (prop, val, keys) in fields {
        if val <= 0.0 || has_binding(node, keys) || is_on_grid(val, config.spacing_grid, 1e-2) {
            continue;
        }
        if let Some((tok_name, tok_val)) = find_matching_float_token(val, spacing_tokens, 1e-2)
            && let Some(rewritten) = rewrite_token_for_node(doc, node_id, tok_name, module_scope)
        {
            ops.push(LintFixOp {
                node_id: node_id.clone(),
                property: format!("variable_bindings.fields.{prop}"),
                replacement: json!(rewritten),
            });
            push_float_op_if_changed(ops, node_id, prop, val, tok_val);
        } else {
            let snapped = nearest_grid_value(val, config.spacing_grid);
            push_float_op_if_changed(ops, node_id, prop, val, snapped);
        }
    }
}

pub fn generate_fix_plan(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    issues: &[LintIssue],
) -> LintFixPlan {
    generate_fix_plan_with_config(doc, resolved, issues, &LintConfig::default())
}

pub fn generate_fix_plan_with_config(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    issues: &[LintIssue],
    config: &LintConfig,
) -> LintFixPlan {
    generate_fix_plan_inner(doc, resolved, issues, config, None)
}

pub fn generate_fix_plan_for_modules(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    issues: &[LintIssue],
    source_index: Option<&ProjectSourceIndex>,
    modules: &BTreeMap<String, ParsedModule>,
    config: &LintConfig,
) -> LintFixPlan {
    let module_refs: BTreeMap<&str, &ParsedModule> =
        modules.iter().map(|(k, v)| (k.as_str(), v)).collect();
    generate_fix_plan_inner(
        doc,
        resolved,
        issues,
        config,
        Some((source_index, &module_refs)),
    )
}

pub fn generate_fix_plan_for_linked_project(
    linked: &LinkedProject,
    resolved: &ResolvedView,
    issues: &[LintIssue],
    config: &LintConfig,
) -> LintFixPlan {
    let module_refs: BTreeMap<&str, &ParsedModule> = linked
        .graph
        .modules
        .iter()
        .map(|(k, m)| (k.as_str(), &m.parsed))
        .collect();
    generate_fix_plan_inner(
        &linked.document,
        resolved,
        issues,
        config,
        Some((Some(&linked.source_index), &module_refs)),
    )
}

fn generate_fix_plan_inner(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    issues: &[LintIssue],
    config: &LintConfig,
    module_scope: Option<ModuleScope<'_>>,
) -> LintFixPlan {
    let color_tokens = collect_color_tokens(resolved);
    let radius_tokens = collect_float_tokens_by_keyword(resolved, &["radius", "radii", "corner"]);
    let spacing_tokens =
        collect_float_tokens_by_keyword(resolved, &["space", "spacing", "gap", "pad"]);
    let text_styles: Vec<(&str, &SharedStyle, &TextStyle)> = doc
        .styles
        .iter()
        .filter_map(|(k, s)| {
            if s.kind == SharedStyleKind::Text {
                s.text_style.as_ref().map(|ts| (k.as_str(), s, ts))
            } else {
                None
            }
        })
        .collect();

    let mut ops = Vec::new();
    let mut visited_rule_node: BTreeSet<(String, String)> = BTreeSet::new();

    for issue in issues {
        let Some(raw_node_id) = issue.node_id.as_deref() else {
            continue;
        };
        if !visited_rule_node.insert((issue.rule.clone(), raw_node_id.to_owned())) {
            continue;
        }
        let node_id = NodeId::new(raw_node_id);
        let Some(node) = doc.nodes.get(&node_id) else {
            continue;
        };

        match issue.rule.as_str() {
            RULE_NO_HARDCODED_COLORS => {
                plan_color_fixes(
                    doc,
                    &node_id,
                    node,
                    &color_tokens,
                    config.color_match_tolerance,
                    module_scope,
                    &mut ops,
                );
            }
            RULE_PIXEL_PERFECT => {
                plan_pixel_fixes(doc, &node_id, node, &mut ops);
            }
            RULE_CONSISTENT_RADIUS => {
                plan_radius_fixes(
                    doc,
                    &node_id,
                    node,
                    &radius_tokens,
                    config,
                    module_scope,
                    &mut ops,
                );
            }
            RULE_CONSISTENT_SPACING => {
                plan_spacing_fixes(
                    doc,
                    &node_id,
                    node,
                    &spacing_tokens,
                    config,
                    module_scope,
                    &mut ops,
                );
            }
            RULE_CONSISTENT_TYPOGRAPHY => {
                if !node.style_refs.contains_key("text")
                    && !node.style_refs.contains_key("text_style")
                    && let Some(text) = &node.text
                    && let Some((style_key, _)) =
                        find_matching_text_style(&text.default_style, &text_styles)
                {
                    ops.push(LintFixOp {
                        node_id,
                        property: "style_refs.text".to_owned(),
                        replacement: json!(style_key),
                    });
                }
            }
            RULE_NO_DETACHED_OPACITY => {
                if !node.opacity.is_finite() {
                    ops.push(LintFixOp {
                        node_id,
                        property: "opacity".to_owned(),
                        replacement: json!(1.0_f32),
                    });
                } else if !(0.0..=1.0).contains(&node.opacity) {
                    let clamped = node.opacity.clamp(0.0, 1.0);
                    push_float_op_if_changed(&mut ops, &node_id, "opacity", node.opacity, clamped);
                }
            }
            _ => {}
        }
    }

    ops.sort_by(|a, b| {
        a.node_id
            .cmp(&b.node_id)
            .then_with(|| a.property.cmp(&b.property))
    });
    let mut seen: BTreeSet<(NodeId, String)> = BTreeSet::new();
    ops.retain(|op| seen.insert((op.node_id.clone(), op.property.clone())));

    let touched_nodes: BTreeSet<&NodeId> = ops.iter().map(|op| &op.node_id).collect();
    let summary = format!(
        "{} fix operation(s) across {} node(s)",
        ops.len(),
        touched_nodes.len()
    );

    LintFixPlan { ops, summary }
}

fn value_as_f32(value: &serde_json::Value) -> Option<f32> {
    value.as_f64().map(|v| normalize_f32(v as f32))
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
