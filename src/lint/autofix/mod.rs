mod apply;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};

use crate::ir::{
    AkDesignDocument, FixReplacement, LintFixOp, LintFixPlan, LintIssue, ModuleKind, NodeId,
    NodeRecord, PaintKind, ParsedModule, ProjectSourceIndex, ResolvedView, SharedStyle,
    SharedStyleKind, TextStyle, VariableCollection, normalize_f32,
};
use crate::linker::LinkedProject;
use crate::lint::rules::{
    LintConfig, RULE_CONSISTENT_RADIUS, RULE_CONSISTENT_SPACING, RULE_CONSISTENT_TYPOGRAPHY,
    RULE_NO_DETACHED_OPACITY, RULE_NO_HARDCODED_COLORS, RULE_PIXEL_PERFECT, collect_color_tokens,
    collect_float_tokens_by_keyword, find_matching_color_token, find_matching_text_style,
    has_binding,
};

pub use apply::{apply_fix_plan, apply_fix_plan_to_modules};

use apply::{plan_pixel_fixes, plan_radius_fixes, plan_spacing_fixes};

pub(super) fn push_float_op_if_changed(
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
        replacement: FixReplacement::from(target),
    });
}

pub(super) type ModuleScope<'a> = (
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

pub(super) fn rewrite_token_for_node(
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
                replacement: FixReplacement::String(rewritten),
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
                replacement: FixReplacement::String(rewritten),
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
            replacement: FixReplacement::String(rewritten),
        });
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
                        replacement: FixReplacement::from(style_key),
                    });
                }
            }
            RULE_NO_DETACHED_OPACITY => {
                if !node.opacity.is_finite() {
                    ops.push(LintFixOp {
                        node_id,
                        property: "opacity".to_owned(),
                        replacement: FixReplacement::from(1.0_f32),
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
